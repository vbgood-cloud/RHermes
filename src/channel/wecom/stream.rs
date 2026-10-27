//! 企微智能机器人长连接通道（D19 stream 模式，原生实现）
//!
//! 协议（官方 101833/101463）：主动 wss 连出 `openws.work.weixin.qq.com`，
//! `aibot_subscribe` 认证（`{bot_id, secret}`，ack `errcode=0` 即认证通过）→
//! 收 `aibot_msg_callback` 推送 → `aibot_respond_msg` 同一 streamId 流式回复
//! （finish=false 打字机 → true 定格）。`ping` 30s 心跳。
//!
//! ## 为什么不用 wecom-aibot-rust-sdk（实测结论，2026-10-02 首发 / 2026-10-04 修订）
//! 同凭证同帧同网络：SDK 订阅被服务端静默 reset。首发结论曾归因为「SDK 的
//! 子协议头」，改用 tokio-tungstenite 直连一度成功（errcode=0）—— 但 10-04
//! 复测证明那是节点差异/灰度偶然：企微网关按 **TLS ClientHello 指纹** 区别对待，
//! python ssl（OpenSSL + ALPN http/1.1）连续 5 次全部成功，而 rustls/ring 连上即被
//! reset。故 `tokio-tungstenite` 的 feature 必须是 `native-tls`（Windows SChannel）。
//! 见 v0.7.40 提交。按 D19 §2.1 的隔离预案自研 `NativeStreamApi`（~300 行）
//! 替换 SDK，协议帧与官方完全同构。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use crate::channel::{Channel, InboundMessage};
use crate::core::Config;

// ---------------------------------------------------------------------------
// 协议类型（与官方帧同构；零第三方依赖）
// ---------------------------------------------------------------------------

/// 协议命令
pub mod wscmd {
    pub const SUBSCRIBE: &str = "aibot_subscribe";
    pub const HEARTBEAT: &str = "ping";
    pub const RESPONSE: &str = "aibot_respond_msg";
    pub const SEND_MSG: &str = "aibot_send_msg";
    pub const CALLBACK: &str = "aibot_msg_callback";
    pub const EVENT_CALLBACK: &str = "aibot_event_callback";
}

/// WebSocket 帧（统一信封：`{cmd, headers:{req_id}, body, errcode, errmsg}`）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WsFrame {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cmd: Option<String>,
    pub headers: WsFrameHeaders,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errcode: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errmsg: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WsFrameHeaders {
    pub req_id: String,
}

/// 生成协议 req_id：`{prefix}_{毫秒时间戳}_{8位随机}`（对齐官方 SDK 形态）
fn generate_req_id(prefix: &str) -> String {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    // 后缀改用标准随机源。原实现在 8 次循环里反复读取
    // `SystemTime::now().subsec_nanos() % 36`：熵源单一（系统时钟计数器低位）、
    // 分布有偏且可预测。req_id 会被服务端用于关联请求与去重，宜用 rand 提供的
    // 均匀随机（rand 已在依赖树中），以保证高并发下的唯一性。
    let suffix: String = (0..8)
        .map(|_| {
            let n = (rand::random::<u32>() % 36) as u32;
            std::char::from_digit(n, 36).unwrap_or('0')
        })
        .collect();
    format!("{prefix}_{ts}_{suffix}")
}

// ---------------------------------------------------------------------------
// 连接状态
// ---------------------------------------------------------------------------

/// 连接状态机（std 原子/锁，可在 async 上下文安全轮询读取）
#[derive(Debug, Clone, PartialEq)]
enum LinkState {
    Disconnected,
    Connecting,
    Authenticated,
    /// 认证失败（携带服务端 errmsg 或本地原因）
    Failed(String),
}

struct Shared {
    state: Mutex<LinkState>,
    /// 文本消息回调（parse → frames 记录 → 注入路由；闭包内全同步）
    text_handlers: Mutex<Vec<Arc<dyn Fn(&WsFrame) + Send + Sync>>>,
}

impl Shared {
    fn state(&self) -> LinkState {
        self.state.lock().unwrap().clone()
    }
    fn set_state(&self, s: LinkState) {
        *self.state.lock().unwrap() = s;
    }
}

/// 内部命令（驱动 → 连接任务）
enum Cmd {
    /// 发送一帧（respond / send_msg；已构造完成）
    Send(WsFrame),
    Shutdown,
}

// ---------------------------------------------------------------------------
// 原生长连接客户端
// ---------------------------------------------------------------------------

/// 原生企微长连接实现（替代第三方 SDK；握手特征经真机验证被服务端接受）
pub struct NativeStreamApi {
    shared: Arc<Shared>,
    cmd_tx: mpsc::UnboundedSender<Cmd>,
    task: JoinHandle<()>,
}

impl NativeStreamApi {
    pub fn new(bot_id: &str, secret: &str, ws_url: &str) -> Self {
        // TLS 后端：native-tls（Windows SChannel）。真机实测企微网关
        // 拒绝 rustls 的 ClientHello 指纹（连接建立后被立即 reset），
        // 对 python ssl（OpenSSL）与 SChannel 均稳定接受（5/5）。
        let shared = Arc::new(Shared {
            state: Mutex::new(LinkState::Disconnected),
            text_handlers: Mutex::new(Vec::new()),
        });
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(run_link(
            bot_id.to_string(),
            secret.to_string(),
            ws_url.to_string(),
            Arc::clone(&shared),
            cmd_rx,
        ));
        Self {
            shared,
            cmd_tx,
            task,
        }
    }

    /// 发送一帧（内部）
    fn send_frame(&self, frame: WsFrame) -> Result<(), String> {
        self.cmd_tx
            .send(Cmd::Send(frame))
            .map_err(|_| "长连接任务已退出".to_string())
    }

    /// 强制终止连接任务（见 trait 同名方法）
    pub fn force_close(&self) {
        self.task.abort();
    }

    /// 构造 respond 帧（透传原帧 req_id + 同一 streamId）
    pub fn respond_stream_frame(
        frame: &WsFrame,
        stream_id: &str,
        content: &str,
        finish: bool,
    ) -> WsFrame {
        WsFrame {
            cmd: Some(wscmd::RESPONSE.into()),
            headers: WsFrameHeaders {
                req_id: frame.headers.req_id.clone(),
            },
            body: Some(serde_json::json!({
                "msgtype": "stream",
                "stream": { "id": stream_id, "finish": finish, "content": content },
            })),
            errcode: None,
            errmsg: None,
        }
    }

    /// 构造主动发送帧（text）
    pub fn send_text_frame(chatid: &str, text: &str) -> WsFrame {
        WsFrame {
            cmd: Some(wscmd::SEND_MSG.into()),
            headers: WsFrameHeaders {
                req_id: generate_req_id(wscmd::SEND_MSG),
            },
            body: Some(serde_json::json!({
                "chatid": chatid,
                "msgtype": "text",
                "text": { "content": text },
            })),
            errcode: None,
            errmsg: None,
        }
    }
}

/// 连接任务：建连 → subscribe → 收发循环 + 心跳 → 断线指数退避重连
async fn run_link(
    bot_id: String,
    secret: String,
    ws_url: String,
    shared: Arc<Shared>,
    mut cmd_rx: mpsc::UnboundedReceiver<Cmd>,
) {
    let mut backoff_secs = 1u64;
    loop {
        shared.set_state(LinkState::Connecting);
        tracing::info!("wecom 长连接: 正在连接 {ws_url}");
        // 握手特征（v0.7.40 复测确诊）：TLS 后端必须是 native-tls / Windows
        // SChannel，rustls 指纹会被网关「连上即 reset」；且不带 Sec-WebSocket-Protocol 头
        let (ws, _) = match tokio_tungstenite::connect_async(&ws_url).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("wecom 长连接握手失败: {e}");
                shared.set_state(LinkState::Failed(format!("WS 握手失败: {e}")));
                tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(30);
                continue;
            }
        };
        backoff_secs = 1;
        let (mut sink, mut read) = ws.split();

        // subscribe 认证
        let sub = WsFrame {
            cmd: Some(wscmd::SUBSCRIBE.into()),
            headers: WsFrameHeaders {
                req_id: generate_req_id(wscmd::SUBSCRIBE),
            },
            body: Some(serde_json::json!({ "bot_id": bot_id, "secret": secret })),
            errcode: None,
            errmsg: None,
        };
        let sub_req_id = sub.headers.req_id.clone();
        if sink
            .send(Message::Text(
                serde_json::to_string(&sub).unwrap_or_default(),
            ))
            .await
            .is_err()
        {
            continue; // 发送失败 → 重连
        }

        let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // interval 的首次 tick 会**立即完成**，导致建连瞬间就发出首个 ping，
        // 与 subscribe 认证帧竞争同一连接；reset() 把首个心跳推迟一个周期。
        heartbeat.reset();
        let mut sub_ack_seen = false;

        loop {
            tokio::select! {
                msg = read.next() => {
                    match msg {
                        Some(Ok(Message::Text(txt))) => {
                            let Ok(frame) = serde_json::from_str::<WsFrame>(&txt) else { continue };
                            let rid = frame.headers.req_id.as_str();

                            // subscribe ack 判定：req_id 精确匹配 **或** cmd 匹配。
                            // 原实现只认 `rid.starts_with("aibot_subscribe")` 进了分支、
                            // 却再用 `rid == sub_req_id` 才处理 —— 若服务端回显的
                            // req_id 格式与本地生成的不完全一致，ack 会被静默丢弃，
                            // 表现为「10s 内未收到 subscribe ack」。
                            let is_sub_ack = rid == sub_req_id
                                || frame.cmd.as_deref() == Some(wscmd::SUBSCRIBE);
                            if is_sub_ack {
                                match frame.errcode {
                                    Some(0) => {
                                        shared.set_state(LinkState::Authenticated);
                                        tracing::info!("wecom 长连接: 认证通过（免回调模式）");
                                    }
                                    Some(c) => {
                                        let m = frame.errmsg.clone().unwrap_or_default();
                                        shared.set_state(LinkState::Failed(format!(
                                            "服务端拒绝订阅 errcode={c} errmsg={m}\
                                             （核对 BotID/Secret 配对；Secret 是长连接专用密钥，\
                                             与接收 URL 的 Token/AESKey 不同）"
                                        )));
                                        let _ = sink.close().await;
                                        // 认证被拒属致命错误：退出任务（不无限重试）
                                        return;
                                    }
                                    None => {
                                        // 协议要求 ack 必须带 errcode；缺失说明帧不符合协议，
                                        // 原实现 `unwrap_or(-1)` 会伪装成「鉴权失败」而误导向
                                        shared.set_state(LinkState::Failed(
                                            "subscribe ack 缺少 errcode 字段（协议异常，非凭证问题）".into(),
                                        ));
                                        let _ = sink.close().await;
                                        return;
                                    }
                                }
                                sub_ack_seen = true;
                                continue;
                            }
                            // ping ack：无需处理（心跳只用于保活，不参与状态判定）
                            if frame.cmd.as_deref() == Some(wscmd::HEARTBEAT) || rid.starts_with(wscmd::HEARTBEAT) {
                                continue;
                            }
                            match frame.cmd.as_deref() {
                                Some(wscmd::CALLBACK) | Some(wscmd::EVENT_CALLBACK) => {
                                    // 可观测性：任何推送都打 INFO，避免「收不到消息」时毫无线索
                                    let b = frame.body.as_ref().and_then(|v| v.as_object());
                                    let preview: String = b
                                        .and_then(|b| b.get("text"))
                                        .and_then(|t| t.get("content"))
                                        .and_then(|v| v.as_str())
                                        .map(|c| c.chars().take(60).collect::<String>())
                                        .unwrap_or_else(|| "(无文本内容)".into());
                                    let g = |k: &str| b.and_then(|b| b.get(k)).and_then(|v| v.as_str());
                                    tracing::info!(
                                        "wecom 收到推送: cmd={} chattype={:?} from={:?} msgid={:?} preview={}",
                                        frame.cmd.as_deref().unwrap_or("?"),
                                        g("chattype"),
                                        b.and_then(|b| b.get("from"))
                                            .and_then(|f| f.as_object())
                                            .and_then(|f| f.get("userid"))
                                            .and_then(|v| v.as_str()),
                                        g("msgid"),
                                        preview
                                    );
                                    let handlers = shared.text_handlers.lock().unwrap().clone();
                                    for h in &handlers {
                                        h(&frame);
                                    }
                                }
                                other => {
                                    tracing::debug!("wecom 收到非推送帧: cmd={:?}", other);
                                }
                            }
                        }
                        Some(Ok(_)) => {}
                        Some(Err(e)) => {
                            tracing::warn!("wecom 长连接断开: {e}");
                            break;
                        }
                        None => {
                            tracing::warn!("wecom 长连接: 对端关闭");
                            break;
                        }
                    }
                }
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(Cmd::Send(frame)) => {
                            if sink.send(Message::Text(serde_json::to_string(&frame).unwrap_or_default())).await.is_err() {
                                break;
                            }
                        }
                        Some(Cmd::Shutdown) | None => {
                            let _ = sink.close().await;
                            shared.set_state(LinkState::Disconnected);
                            return;
                        }
                    }
                }
                _ = heartbeat.tick() => {
                    // 仅在认证通过后才发心跳：未认证时的 ping 无意义，且徒增
                    // 服务端侧处理与限流压力
                    if !sub_ack_seen {
                        continue;
                    }
                    let ping = WsFrame {
                        cmd: Some(wscmd::HEARTBEAT.into()),
                        headers: WsFrameHeaders { req_id: generate_req_id(wscmd::HEARTBEAT) },
                        body: None, errcode: None, errmsg: None,
                    };
                    if sink.send(Message::Text(serde_json::to_string(&ping).unwrap_or_default())).await.is_err() {
                        break;
                    }
                }
            }
        }
        // 断线 → 退避重连
        shared.set_state(LinkState::Disconnected);
        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
        backoff_secs = (backoff_secs * 2).min(30);
    }
}

// ---------------------------------------------------------------------------
// API trait（通道消费；保持 D19 隔离边界，未来可再换实现）
// ---------------------------------------------------------------------------

/// 企微长连接协议门面
#[async_trait]
pub trait WeComStreamApi: Send + Sync {
    /// 建连并等待认证（errcode=0 ack）；失败返回服务端原始错误
    async fn connect(&self) -> Result<(), String>;
    /// 注册文本消息回调（同步闭包；解析与转发必须无 await）
    async fn on_text_message<F: Fn(&WsFrame) + Send + Sync + 'static>(&self, handler: F);
    /// 流式回复：透传原帧 req_id + 同一 streamId（finish=false 增量 / true 定格）
    async fn reply_stream(
        &self,
        frame: &WsFrame,
        stream_id: &str,
        content: &str,
        finish: bool,
    ) -> Result<(), String>;
    /// 主动发送文本（无需原帧；前提：用户先给机器人发过消息）
    async fn send_text(&self, chatid: &str, text: &str) -> Result<(), String>;
    /// 断开并结束连接任务
    async fn disconnect(&self);
    /// 强制终止连接任务（立即 abort，不等待优雅关闭）
    ///
    /// 用于两种必须立刻释放「机器人唯一长连接槽位」的场景（企微同一
    /// BotID 仅允许 1 个长连接，第二处会踢掉前一处）：
    /// ① 认证超时/鉴权失败后 —— 否则 `run_link` 仍在后台无限重连并占位；
    /// ② 向导试连结束后 —— 否则残留连接会与正在运行的 gateway 互踢。
    fn force_close(&self);
}

#[async_trait]
impl WeComStreamApi for NativeStreamApi {
    async fn connect(&self) -> Result<(), String> {
        // 轮询自家原子状态（无 blocking_lock，async 上下文安全）
        for _ in 0..100 {
            match self.shared.state() {
                LinkState::Authenticated => return Ok(()),
                LinkState::Failed(e) => {
                    // 鉴权失败时 run_link 已自行 return（无需 abort），但仍兜底释放
                    self.force_close();
                    return Err(e);
                }
                _ => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
        // 超时：必须终止后台任务，否则 run_link 会持续重连并长期占用
        // 「机器人唯一长连接槽位」，与本机其它实例 / 后续重试互踢
        self.force_close();
        Err("认证未确认（10s 内未收到 subscribe ack）".into())
    }

    async fn on_text_message<F: Fn(&WsFrame) + Send + Sync + 'static>(&self, handler: F) {
        self.shared
            .text_handlers
            .lock()
            .unwrap()
            .push(Arc::new(handler));
    }

    async fn reply_stream(
        &self,
        frame: &WsFrame,
        stream_id: &str,
        content: &str,
        finish: bool,
    ) -> Result<(), String> {
        self.send_frame(Self::respond_stream_frame(
            frame, stream_id, content, finish,
        ))
    }

    async fn send_text(&self, chatid: &str, text: &str) -> Result<(), String> {
        self.send_frame(Self::send_text_frame(chatid, text))
    }

    async fn disconnect(&self) {
        let _ = self.cmd_tx.send(Cmd::Shutdown);
    }

    fn force_close(&self) {
        NativeStreamApi::force_close(self);
    }
}

impl Drop for NativeStreamApi {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(Cmd::Shutdown);
    }
}

// ---------------------------------------------------------------------------
// 通道
// ---------------------------------------------------------------------------

/// 企微智能机器人长连接通道（Channel trait 适配）
pub struct WeComStreamChannel {
    api: NativeStreamApi,
    /// chat_id → 最新入站消息帧（流式回复需透传原帧 req_id）
    latest_frames: Arc<Mutex<HashMap<String, WsFrame>>>,
    /// 白名单（与配置 allow_from 同源；空 = 全放行）
    allow_from: Vec<String>,
    /// 累计入站消息数（供 status 上报）
    msg_count: Arc<std::sync::atomic::AtomicU64>,
    /// 最后一次入站错误（供 status 上报）
    last_error: Arc<Mutex<Option<String>>>,
}

impl WeComStreamChannel {
    pub fn new(config: &Config) -> Self {
        let w = &config.channels.wecom;
        let ws_url = if w.ws_url.is_empty() {
            "wss://openws.work.weixin.qq.com".to_string()
        } else {
            w.ws_url.clone()
        };
        Self {
            api: NativeStreamApi::new(&w.bot_id, &w.bot_secret, &ws_url),
            latest_frames: Arc::new(Mutex::new(HashMap::new())),
            allow_from: w.allow_from.clone(),
            msg_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_error: Arc::new(Mutex::new(None)),
        }
    }

    /// 解析 (chat_id, sender, text)；失败时返回可诊断的丢弃原因
    ///
    /// 字段名以**企微实际推送**为准（2026-10-04 真机抓取，v0.7.40 修复）：
    /// ```json
    /// { "aibotid": "...", "chattype": "single", "from": { "userid": "..." },
    ///   "msgid": "...", "msgtype": "text",
    ///   "response_url": "https://qyapi.weixin.qq.com/cgi-bin/aibot/response?...",
    ///   "text": { "content": "你好" } }
    /// ```
    /// 早期实现臆测了 `chatid` / `sender.userid` 两个**并不存在**的字段，
    /// 导致每条推送都以「缺 chatid」被丢弃 —— 表现为「连接正常但机器人毫无反应」。
    fn parse_text_frame(frame: &WsFrame) -> Result<(String, String, String), &'static str> {
        let Some(body) = frame.body.as_ref().and_then(|b| b.as_object()) else {
            return Err("body 非对象或缺失");
        };
        let Some(msgtype) = body.get("msgtype").and_then(|v| v.as_str()) else {
            return Err("body 缺 msgtype");
        };
        if msgtype != "text" {
            return Err("非 text 消息（本版本仅处理文本）");
        }
        let Some(content) = body
            .get("text")
            .and_then(|t| t.as_object())
            .and_then(|t| t.get("content"))
            .and_then(|v| v.as_str())
        else {
            return Err("text.content 缺失");
        };

        // 发送者：企微用 `from.userid`（`sender` 为早期臆测，保留作兼容）
        let sender = body
            .get("from")
            .or_else(|| body.get("sender"))
            .and_then(|s| s.as_object())
            .and_then(|s| s.get("userid"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();

        // 会话标识：单聊推送不带 chatid，只有 chattype=single，
        // 此时以 from.userid 作为会话键；群聊优先取群 id 字段。
        let explicit_chat = body
            .get("chatid")
            .or_else(|| body.get("chat_id"))
            .or_else(|| body.get("roomid"))
            .or_else(|| body.get("room_id"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let chat_id = match explicit_chat {
            Some(id) => id,
            None if sender != "unknown" => {
                // 回退：单聊场景下「用户 userid」即唯一会话键
                let ct = body
                    .get("chattype")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown");
                tracing::debug!(
                    "wecom 推送无 chatid（chattype={ct}），回退用 from.userid 作为会话键: {sender}"
                );
                sender.clone()
            }
            None => return Err("既无 chatid 也无 from.userid，无法确定会话"),
        };

        Ok((chat_id, sender, content.to_string()))
    }

    /// 流式回复指定会话（P2 的 WecomStreamSink 与 mock 测试共用此通路）
    pub async fn reply_chat(
        &self,
        chat_id: &str,
        stream_id: &str,
        content: &str,
        finish: bool,
    ) -> Result<(), String> {
        let frame = self
            .latest_frames
            .lock()
            .unwrap()
            .get(chat_id)
            .cloned()
            .ok_or_else(|| format!("会话 {chat_id} 无待回复消息帧"))?;
        self.api
            .reply_stream(&frame, stream_id, content, finish)
            .await
    }

    /// 连接状态快照（供门面转发给 ChannelManager）
    ///
    /// 此前本通道未实现 `Channel::status()`，用的是 trait 默认实现
    /// （connected=false / detail=None / last_error=None），导致 gateway 的
    /// 「等待通道就绪」判定永远不满足，每次启动固定空等 30 秒，状态栏
    /// 长期显示 `⏳ wecom`。
    pub fn link_status(&self) -> crate::channel::ChannelStatus {
        let (connected, detail) = match self.api.shared.state() {
            LinkState::Authenticated => (true, Some("长连接已认证（免回调）".to_string())),
            LinkState::Connecting => (false, Some("正在连接长连接…".to_string())),
            LinkState::Disconnected => (false, Some("长连接已断开（退避重连中）".to_string())),
            LinkState::Failed(m) => (false, Some(format!("认证失败: {m}"))),
        };
        crate::channel::ChannelStatus {
            name: self.name().to_string(),
            connected,
            detail,
            msg_count: self.msg_count.load(std::sync::atomic::Ordering::Relaxed),
            last_error: self.last_error.lock().ok().and_then(|g| g.clone()),
        }
    }
}

#[async_trait]
impl Channel for WeComStreamChannel {
    fn start(
        self: Arc<Self>,
        inbound_tx: mpsc::UnboundedSender<InboundMessage>,
        mut shutdown_rx: broadcast::Receiver<()>,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            // **注册 handler 必须在 connect() 之前**。
            // 否则存在竞态：订阅认证刚通过、服务端随即推送的那几条消息，会在
            // handler 注册完成前到达 `run_link`，因 `text_handlers` 为空而被丢弃
            // （用户表现为「刚连上时发的消息没反应」）。先注册可让认证前到达的
            // 帧也进入路由；此时 latest_frames 已就绪，流式回复同样可用。
            let frames = Arc::clone(&self.latest_frames);
            let allowed = self.allow_from.clone();
            let msg_count = Arc::clone(&self.msg_count);
            let last_error = Arc::clone(&self.last_error);
            let tx = inbound_tx.clone();
            self.api
                .on_text_message(move |frame| {
                    let (chat_id, sender, content) = match Self::parse_text_frame(frame) {
                        Ok(v) => v,
                        Err(reason) => {
                            // 丢弃原因必须可见：否则群聊 @/可见范围/字段变更等问题无从排查
                            tracing::debug!("wecom 推送未进入路由（{reason}）: {frame:?}");
                            return;
                        }
                    };
                    if content.trim().is_empty() {
                        tracing::debug!("wecom 忽略空消息: chat_id={chat_id}");
                        return;
                    }
                    if !allowed.is_empty() && !allowed.iter().any(|u| *u == sender) {
                        // 提到 WARN：allow_from 不匹配是「配置写了但没生效」的高频原因
                        tracing::warn!(
                            "wecom 消息被 allow_from 过滤: sender={sender}（allow_from={:?}）",
                            allowed
                        );
                        return;
                    }
                    tracing::info!("wecom 消息入路由: chat_id={chat_id} sender={sender}");
                    msg_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    frames
                        .lock()
                        .unwrap()
                        .insert(chat_id.clone(), frame.clone());
                    if tx
                        .send(InboundMessage::new("wecom", &chat_id, &content))
                        .is_err()
                    {
                        let msg = format!("inbound 通道已关闭，消息丢弃: chat_id={chat_id}");
                        tracing::error!("wecom {msg}");
                        *last_error.lock().unwrap() = Some(msg);
                    }
                })
                .await;

            if let Err(e) = self.api.connect().await {
                tracing::error!("WeComStreamChannel: {e}");
                return;
            }

            let _ = shutdown_rx.recv().await;
            tracing::info!("WeComStreamChannel: 收到关闭信号，断开长连接");
            self.api.disconnect().await;
        })
    }

    async fn send_message(&self, chat_id: &str, text: &str) -> Result<(), String> {
        self.api.send_text(chat_id, text).await
    }

    fn name(&self) -> &'static str {
        "wecom"
    }

    fn status(&self) -> crate::channel::ChannelStatus {
        self.link_status()
    }
}

// ---------------------------------------------------------------------------
// 向导辅助（D19：配置入口统一长连接）
// ---------------------------------------------------------------------------

/// 试连校验（同步上下文可用）：独立线程 + 多线程 runtime（worker 驱动收发循环），
/// 试连成功后主动断开，不占用机器人的唯一长连接。
pub fn try_connect_blocking(bot_id: &str, secret: &str) -> Result<(), String> {
    let (b, s) = (bot_id.to_string(), secret.to_string());
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("创建运行时失败: {e}"))?;
        // 多线程 runtime：block_on 期间/之后 worker 持续驱动收发循环与重连退避
        let result = rt.block_on(async {
            let api = NativeStreamApi::new(&b, &s, "wss://openws.work.weixin.qq.com");
            let r = api.connect().await;
            // 试连即断。disconnect 走优雅握手；若连接任务此刻正阻塞在 read.next()
            // 则 Shutdown 迟迟不被处理，必须再用 force_close 兜底 abort，
            // 否则残留连接会占用「机器人唯一长连接槽位」并与 gateway 互踢。
            api.disconnect().await;
            api.force_close();
            r
        });
        let _ = rt.shutdown_timeout(Duration::from_secs(2));
        result
    })
    .join()
    .map_err(|_| "试连线程异常".to_string())?
}

/// 把 `WECOM_BOT_SECRET` 写入 .env（替换旧行；同时清理旧 WECOM_SECRET 残留）
pub fn write_bot_secret_to_env(config_path: &std::path::Path, secret: &str) -> Result<(), String> {
    let env_path = config_path
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join(".env");
    let existing = std::fs::read_to_string(&env_path).unwrap_or_default();
    let mut lines: Vec<String> = existing
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.starts_with("WECOM_SECRET=") && !t.starts_with("WECOM_BOT_SECRET=")
        })
        .map(|l| l.to_string())
        .collect();
    if !lines.is_empty() && !lines.last().map(|l| l.is_empty()).unwrap_or(true) {
        lines.push(String::new());
    }
    lines.push(format!("WECOM_BOT_SECRET={secret}"));
    std::fs::write(&env_path, lines.join("\n") + "\n").map_err(|e| format!("写入 .env 失败: {e}"))
}

// ---------------------------------------------------------------------------
// 集成测试：本地 ws mock 模拟企微网关（subscribe ack / 推送 / 收回复帧）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    /// mock 网关：回 subscribe/ping ack，记录 respond/send 帧
    async fn spawn_mock_gateway() -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new(Vec::new()));

        let recv_clone = Arc::clone(&received);
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                    while let Some(Ok(msg)) = futures_util::StreamExt::next(&mut ws).await {
                        let Message::Text(txt) = msg else { continue };
                        let Ok(frame) = serde_json::from_str::<WsFrame>(&txt) else {
                            continue;
                        };
                        let cmd = frame.cmd.clone().unwrap_or_default();
                        // 认证/心跳/回复 → 统一回 ack（req_id 透传 + errcode=0）
                        let ack = serde_json::json!({
                            "cmd": cmd,
                            "headers": { "req_id": frame.headers.req_id },
                            "errcode": 0,
                        });
                        let _ = ws.send(Message::Text(ack.to_string())).await;
                        if cmd == wscmd::RESPONSE || cmd == wscmd::SEND_MSG {
                            recv_clone
                                .lock()
                                .unwrap()
                                .push(frame.body.clone().unwrap_or_default());
                        }
                    }
                }
            }
        });
        (format!("ws://{addr}"), received)
    }

    fn stream_config(ws_url: &str) -> Config {
        let mut config = Config::default();
        config.channels.wecom.bot_id = "bot_test".into();
        config.channels.wecom.bot_secret = "secret_test".into();
        config.channels.wecom.ws_url = ws_url.to_string();
        config
    }

    /// mock 网关：记录收到的**全部** cmd 序列（心跳时序断言用）
    async fn spawn_mock_gateway_recording_cmds() -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cmds = Arc::new(Mutex::new(Vec::new()));
        let cmds_clone = Arc::clone(&cmds);
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                    while let Some(Ok(msg)) = futures_util::StreamExt::next(&mut ws).await {
                        let Message::Text(txt) = msg else { continue };
                        let Ok(frame) = serde_json::from_str::<WsFrame>(&txt) else {
                            continue;
                        };
                        let cmd = frame.cmd.clone().unwrap_or_default();
                        cmds_clone.lock().unwrap().push(cmd.clone());
                        let ack = serde_json::json!({
                            "cmd": cmd,
                            "headers": { "req_id": frame.headers.req_id },
                            "errcode": 0,
                        });
                        let _ = ws.send(Message::Text(ack.to_string())).await;
                    }
                }
            }
        });
        (format!("ws://{addr}"), cmds)
    }

    /// mock 网关：subscribe ack 回**服务端自造**的 req_id（不回显本地值）
    ///
    /// 复现「服务端回显格式与本地生成不一致」的 ack 形态 —— 旧实现因只认
    /// `rid == sub_req_id` 会静默丢弃该 ack，表现为 10s 认证超时。
    async fn spawn_mock_gateway_rewriting_req_id() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                    let mut n = 0u32;
                    while let Some(Ok(msg)) = futures_util::StreamExt::next(&mut ws).await {
                        let Message::Text(txt) = msg else { continue };
                        let Ok(frame) = serde_json::from_str::<WsFrame>(&txt) else {
                            continue;
                        };
                        n += 1;
                        // req_id 故意与本地不同
                        let ack = serde_json::json!({
                            "cmd": frame.cmd.clone().unwrap_or_default(),
                            "headers": { "req_id": format!("srv-{n}") },
                            "errcode": 0,
                        });
                        let _ = ws.send(Message::Text(ack.to_string())).await;
                    }
                }
            }
        });
        format!("ws://{addr}")
    }

    /// mock 网关：subscribe ack **不带 errcode**（协议异常形态）
    async fn spawn_mock_gateway_missing_errcode() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                    while let Some(Ok(msg)) = futures_util::StreamExt::next(&mut ws).await {
                        let Message::Text(txt) = msg else { continue };
                        let Ok(frame) = serde_json::from_str::<WsFrame>(&txt) else {
                            continue;
                        };
                        // 无 errcode 字段
                        let ack = serde_json::json!({
                            "cmd": frame.cmd.clone().unwrap_or_default(),
                            "headers": { "req_id": frame.headers.req_id },
                        });
                        let _ = ws.send(Message::Text(ack.to_string())).await;
                    }
                }
            }
        });
        format!("ws://{addr}")
    }

    /// 轮询等待认证结果，返回最终状态
    async fn await_state(api: &NativeStreamApi, max: Duration) -> LinkState {
        let step = Duration::from_millis(50);
        let mut waited = Duration::ZERO;
        while waited < max {
            let st = api.shared.state();
            if matches!(st, LinkState::Authenticated | LinkState::Failed(_)) {
                return st;
            }
            tokio::time::sleep(step).await;
            waited += step;
        }
        api.shared.state()
    }

    // ---- 回归测试（v0.7.40 企微长连接加固）----

    /// req_id 唯一性：服务端用它关联请求/去重，高频调用下不得碰撞
    ///
    /// 注：旧实现取 `SystemTime::now().subsec_nanos() % 36`，熵源单一且分布有偏；
    /// 本测试锁定的是「唯一」这一性质（防未来退化），并非专门针对旧实现失败。
    #[test]
    fn test_generate_req_id_is_unique_across_rapid_calls() {
        let mut distinct = std::collections::HashSet::new();
        for _ in 0..500 {
            distinct.insert(generate_req_id("ping"));
        }
        assert!(
            distinct.len() >= 495,
            "500 次快速生成应基本无碰撞（唯一数 {} / 500）",
            distinct.len()
        );
    }

    /// req_id 形态保持官方 SDK 约定：`{prefix}_{毫秒时间戳}_{8位随机}`
    /// （prefix 本身可能含下划线，故从右侧切分）
    #[test]
    fn test_generate_req_id_shape() {
        let id = generate_req_id("aibot_subscribe");
        assert!(id.starts_with("aibot_subscribe_"), "前缀不符: {id}");
        let tail: Vec<&str> = id.rsplitn(3, '_').collect();
        // rsplitn(3) → [suffix, ts, prefix_with_leading_underscore...]
        assert_eq!(tail[0].chars().count(), 8, "后缀应为 8 位: {id}");
        assert!(
            !tail[1].is_empty() && tail[1].chars().all(|c| c.is_ascii_digit()),
            "时间戳段应全数字: {id}"
        );
    }

    /// subscribe ack 的 req_id 与本地不同时，仍应凭 cmd 识别并认证通过
    /// （旧实现只认 `rid == sub_req_id`，会把该 ack 静默丢弃 → 10s 超时）
    #[tokio::test]
    async fn test_subscribe_ack_matched_by_cmd_when_req_id_differs() {
        let url = spawn_mock_gateway_rewriting_req_id().await;
        let cfg = stream_config(&url);
        let api = NativeStreamApi::new(
            &cfg.channels.wecom.bot_id,
            &cfg.channels.wecom.bot_secret,
            &url,
        );
        let st = await_state(&api, Duration::from_secs(3)).await;
        assert_eq!(
            st,
            LinkState::Authenticated,
            "应凭 cmd=aibot_subscribe 识别 ack 并认证通过，实际: {st:?}"
        );
        api.force_close();
    }

    /// ack 缺 errcode 属协议异常，错误信息必须指出这一点（不能伪装成凭证失败）
    #[tokio::test]
    async fn test_subscribe_ack_missing_errcode_reports_protocol_error() {
        let url = spawn_mock_gateway_missing_errcode().await;
        let cfg = stream_config(&url);
        let api = NativeStreamApi::new(
            &cfg.channels.wecom.bot_id,
            &cfg.channels.wecom.bot_secret,
            &url,
        );
        let st = await_state(&api, Duration::from_secs(3)).await;
        match st {
            LinkState::Failed(msg) => assert!(
                msg.contains("缺少 errcode"),
                "应报告协议异常而非凭证问题，实际: {msg}"
            ),
            other => panic!("缺 errcode 应判为 Failed，实际: {other:?}"),
        }
        api.force_close();
    }

    /// 认证通过后 600ms 内不应有心跳：interval 首次 tick 会立即完成，
    /// 原实现建连瞬间就发 ping 与 subscribe 认证竞争
    #[tokio::test]
    async fn test_no_ping_racing_with_subscribe() {
        let (url, cmds) = spawn_mock_gateway_recording_cmds().await;
        let cfg = stream_config(&url);
        let api = NativeStreamApi::new(
            &cfg.channels.wecom.bot_id,
            &cfg.channels.wecom.bot_secret,
            &url,
        );
        assert_eq!(
            await_state(&api, Duration::from_secs(3)).await,
            LinkState::Authenticated
        );
        tokio::time::sleep(Duration::from_millis(600)).await;
        let seen = cmds.lock().unwrap().clone();
        assert!(
            !seen.iter().any(|c| c == wscmd::HEARTBEAT),
            "首个心跳应在 30s 后，不应与 subscribe 竞争，实际收到: {seen:?}"
        );
        api.force_close();
    }

    /// force_close 必须真正终止连接任务（释放机器人唯一长连接槽位）
    #[tokio::test]
    async fn test_force_close_terminates_link_task() {
        let (url, _) = spawn_mock_gateway().await;
        let api = NativeStreamApi::new("bot", "sec", &url);
        api.force_close();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            api.send_frame(NativeStreamApi::send_text_frame("chat", "x"))
                .is_err(),
            "force_close 后不应还能发送（任务已终止、通道已断开）"
        );
    }

    /// 全链路：subscribe 认证（原生客户端，非 mock 视角）→ 回复通路两帧（false→true）
    #[tokio::test]
    async fn test_stream_roundtrip_with_mock_gateway() {
        let (url, received) = spawn_mock_gateway().await;
        let channel = WeComStreamChannel::new(&stream_config(&url));

        // 等原生客户端认证通过（mock 回 ack errcode=0）
        for _ in 0..50 {
            if channel.api.shared.state() == LinkState::Authenticated {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(
            channel.api.shared.state(),
            LinkState::Authenticated,
            "mock 应回 subscribe ack"
        );

        // 帧解析（chatid/text/sender）
        let cb = serde_json::from_str::<WsFrame>(
            &serde_json::json!({
                "cmd": wscmd::CALLBACK,
                "headers": { "req_id": "cb_1" },
                "body": {
                    "msgtype": "text",
                    "chatid": "CHAT_001",
                    "sender": { "userid": "zhangsan" },
                    "text": { "content": "什么是 Rust 所有权？" }
                }
            })
            .to_string(),
        )
        .unwrap();
        let parsed = WeComStreamChannel::parse_text_frame(&cb).unwrap();
        assert_eq!(
            parsed,
            (
                "CHAT_001".into(),
                "zhangsan".into(),
                "什么是 Rust 所有权？".into()
            )
        );

        // 流式回复两帧
        channel
            .latest_frames
            .lock()
            .unwrap()
            .insert("CHAT_001".into(), cb);
        let sid = generate_req_id("stream");
        channel
            .reply_chat("CHAT_001", &sid, "Rust 的所有权是", false)
            .await
            .unwrap();
        channel
            .reply_chat("CHAT_001", &sid, "Rust 的所有权是一套内存管理规则……", true)
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(500)).await;
        let frames = received.lock().unwrap().clone();
        assert_eq!(frames.len(), 2, "mock 应收到两帧 respond: {frames:?}");
        let st1 = frames[0].get("stream").unwrap();
        assert_eq!(st1.get("finish").and_then(|v| v.as_bool()), Some(false));
        let st2 = frames[1].get("stream").unwrap();
        assert_eq!(st2.get("finish").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(st1.get("id"), st2.get("id"), "streamId 必须贯穿同一流");

        channel.api.disconnect().await;
    }

    /// 非文本帧/缺字段必须被拒，且**给出可诊断的丢弃原因**（不再静默 None）
    #[test]
    fn test_parse_rejects_non_text_with_reason() {
        let img = serde_json::from_str::<WsFrame>(
            &serde_json::json!({
                "cmd": wscmd::CALLBACK,
                "headers": { "req_id": "cb_2" },
                "body": { "msgtype": "image", "chattype": "single",
                          "from": { "userid": "u" }, "image": { "url": "x" } }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            WeComStreamChannel::parse_text_frame(&img).unwrap_err(),
            "非 text 消息（本版本仅处理文本）"
        );

        let no_body = serde_json::from_str::<WsFrame>(
            &serde_json::json!({
                "cmd": wscmd::CALLBACK,
                "headers": { "req_id": "cb_4" }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            WeComStreamChannel::parse_text_frame(&no_body).unwrap_err(),
            "body 非对象或缺失"
        );

        // 既无 chatid 也无 from.userid → 无法确定会话
        let orphan = serde_json::from_str::<WsFrame>(
            &serde_json::json!({
                "cmd": wscmd::CALLBACK,
                "headers": { "req_id": "cb_5" },
                "body": { "msgtype": "text", "text": { "content": "hi" } }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            WeComStreamChannel::parse_text_frame(&orphan).unwrap_err(),
            "既无 chatid 也无 from.userid，无法确定会话"
        );
    }

    /// **真机 payload 回归**（2026-10-04 抓取）
    ///
    /// 企微实际推送不含 `chatid`、不含 `sender`，只有 `chattype` + `from.userid`。
    /// 旧实现臆测 `chatid` / `sender.userid`，导致真实消息 100% 被丢弃
    /// （日志实测：「收到推送 chatid=None」→「未进入路由（缺 chatid）」）。
    #[test]
    fn test_parse_real_single_chat_payload() {
        let frame = serde_json::from_str::<WsFrame>(&serde_json::json!({
            "cmd": "aibot_msg_callback",
            "headers": { "req_id": "2dpYm67zRnKt1EJeYsEh1wAA" },
            "body": {
                "aibotid": "aib3LjUqtxe1f9z8gthKjruOv_SXtyLP-6_",
                "chattype": "single",
                "from": { "userid": "ShenXiaoKe" },
                "msgid": "4442dc50b8ad4b346b2527fc11f6362b",
                "msgtype": "text",
                "response_url": "https://qyapi.weixin.qq.com/cgi-bin/aibot/response?response_code=xxx",
                "text": { "content": "你好" }
            }
        }).to_string()).unwrap();

        let (chat_id, sender, content) = WeComStreamChannel::parse_text_frame(&frame).unwrap();
        // 单聊：无 chatid，回退用 from.userid 作会话键
        assert_eq!(chat_id, "ShenXiaoKe");
        assert_eq!(sender, "ShenXiaoKe");
        assert_eq!(content, "你好");
    }

    /// 群聊：若有显式群 id 字段必须优先采用（而非回退到 userid）
    #[test]
    fn test_parse_prefers_explicit_chat_id() {
        let frame = serde_json::from_str::<WsFrame>(
            &serde_json::json!({
                "cmd": "aibot_msg_callback",
                "headers": { "req_id": "g1" },
                "body": {
                    "chattype": "group",
                    "chatid": "ROOM_42",
                    "from": { "userid": "alice" },
                    "msgtype": "text",
                    "text": { "content": "@bot hi" }
                }
            })
            .to_string(),
        )
        .unwrap();
        let (chat_id, sender, _) = WeComStreamChannel::parse_text_frame(&frame).unwrap();
        assert_eq!(chat_id, "ROOM_42", "显式 chatid 应优先");
        assert_eq!(sender, "alice");
    }

    /// 兼容旧字段名（`sender.userid`）—— 若协议回退或灰度版本仍用该字段
    #[test]
    fn test_parse_accepts_legacy_sender_field() {
        let frame = serde_json::from_str::<WsFrame>(
            &serde_json::json!({
                "cmd": "aibot_msg_callback",
                "headers": { "req_id": "l1" },
                "body": { "msgtype": "text", "sender": { "userid": "bob" },
                          "text": { "content": "hi" } }
            })
            .to_string(),
        )
        .unwrap();
        let (chat_id, sender, _) = WeComStreamChannel::parse_text_frame(&frame).unwrap();
        assert_eq!(sender, "bob");
        assert_eq!(chat_id, "bob");
    }

    /// status() 必须真实反映长连接状态
    ///
    /// 回归背景：本通道此前未实现 `Channel::status()`，用的 trait 默认实现
    /// （connected=false / detail=None），使 gateway「等待通道就绪」永远不满足，
    /// 每次启动固定空等 30 秒且状态栏恒显 `⏳ wecom`。
    #[tokio::test]
    async fn test_status_reflects_link_state() {
        let (url, _) = spawn_mock_gateway().await;
        let channel = WeComStreamChannel::new(&stream_config(&url));

        // 初始：Connecting（connected 必须为 false，但 detail 非空 → 满足 all_ready 判定）
        let st = channel.status();
        assert!(!st.connected, "未认证时 connected 应为 false");
        assert!(
            st.detail.is_some(),
            "detail 必须非空，否则 gateway 会空等 30 秒（本次修复点）"
        );

        // 认证后：connected = true
        for _ in 0..50 {
            if channel.api.shared.state() == LinkState::Authenticated {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let st = channel.status();
        assert!(st.connected, "认证通过后 connected 应为 true");
        assert!(
            st.detail.as_deref().unwrap_or("").contains("已认证"),
            "detail: {:?}",
            st.detail
        );

        channel.api.force_close();
    }

    /// 认证失败时 status 必须携带错误信息（供 gateway 就绪判定与状态栏显示）
    #[tokio::test]
    async fn test_status_reports_failure_detail() {
        let url = spawn_mock_gateway_missing_errcode().await;
        let channel = WeComStreamChannel::new(&stream_config(&url));
        for _ in 0..50 {
            if matches!(channel.api.shared.state(), LinkState::Failed(_)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let st = channel.status();
        assert!(!st.connected);
        let detail = st.detail.unwrap_or_default();
        assert!(
            detail.contains("认证失败") || detail.contains("缺少 errcode"),
            "失败状态 detail 需说明原因，实际: {detail}"
        );
        channel.api.force_close();
    }

    /// 真机 payload 端到端：mock 在认证成功后立刻推一条真实结构的单聊消息，
    /// 必须抵达 inbound（此前因臆测的 `chatid` 字段不存在而被 100% 丢弃）
    ///
    /// 注：不走 `Channel::start()`（它内部会阻塞在 `shutdown_rx.recv()`，
    /// 使本线程 runtime 在测试收尾时无法干净退出），改为直接注册 handler。
    #[tokio::test]
    async fn test_real_payload_reaches_inbound() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                return;
            };
            let mut greeted = false;
            while let Some(Ok(msg)) = futures_util::StreamExt::next(&mut ws).await {
                let Message::Text(txt) = msg else { continue };
                let Ok(frame) = serde_json::from_str::<WsFrame>(&txt) else {
                    continue;
                };
                if frame.cmd.as_deref() != Some(wscmd::SUBSCRIBE) || greeted {
                    continue;
                }
                greeted = true;
                let ack = serde_json::json!({
                    "cmd": wscmd::SUBSCRIBE,
                    "headers": { "req_id": frame.headers.req_id },
                    "errcode": 0,
                });
                if ws.send(Message::Text(ack.to_string())).await.is_err() {
                    return;
                }
                // 紧接 ack 立刻推送：验证 handler 已注册（start() 已改为先注册后 connect）
                let push = serde_json::json!({
                    "cmd": "aibot_msg_callback",
                    "headers": { "req_id": "push-1" },
                    "body": {
                        "aibotid": "aib3LjUqtxe1f9z8gthKjruOv_SXtyLP-6_",
                        "chattype": "single",
                        "from": { "userid": "ShenXiaoKe" },
                        "msgid": "4442dc50b8ad4b346b2527fc11f6362b",
                        "msgtype": "text",
                        "response_url": "https://qyapi.weixin.qq.com/cgi-bin/aibot/response?response_code=xxx",
                        "text": { "content": "你好" }
                    }
                });
                let _ = ws.send(Message::Text(push.to_string())).await;
            }
        });

        let url = format!("ws://{addr}");
        let ch = Arc::new(WeComStreamChannel::new(&stream_config(&url)));

        // 复刻 start() 内的 handler 逻辑（与真实路径同一份解析代码）
        let (tx, mut rx) = mpsc::unbounded_channel();
        {
            let frames = Arc::clone(&ch.latest_frames);
            let cnt = Arc::clone(&ch.msg_count);
            let allowed: Vec<String> = Vec::new();
            let tx2 = tx.clone();
            ch.api
                .on_text_message(move |frame| {
                    let Ok((chat_id, sender, content)) =
                        WeComStreamChannel::parse_text_frame(frame)
                    else {
                        return;
                    };
                    if !allowed.is_empty() && !allowed.iter().any(|u| *u == sender) {
                        return;
                    }
                    cnt.fetch_add(1, Ordering::Relaxed);
                    frames
                        .lock()
                        .unwrap()
                        .insert(chat_id.clone(), frame.clone());
                    let _ = tx2.send(InboundMessage::new("wecom", &chat_id, &content));
                })
                .await;
        }

        let inbound = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .ok()
            .flatten()
            .expect("真实 payload 应进入 inbound（此前因缺 chatid 被丢弃）");
        assert_eq!(inbound.channel, "wecom");
        assert_eq!(inbound.chat_id, "ShenXiaoKe", "单聊会话键应为 from.userid");
        assert_eq!(inbound.content, "你好");
        assert!(
            ch.latest_frames.lock().unwrap().contains_key("ShenXiaoKe"),
            "待回复帧应按会话键留存（流式回复需透传原帧 req_id）"
        );
        assert!(
            ch.msg_count.load(Ordering::Relaxed) >= 1,
            "status 应上报消息计数"
        );
        ch.api.force_close();
    }
}
