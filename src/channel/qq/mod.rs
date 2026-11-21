//! QQ Bot 通道
//!
//! 通过 QQ 官方 Bot API 收发消息。
//! - 接收: WebSocket Gateway（事件推送，断线后优先 Resume 恢复会话）
//! - 发送: REST API（群聊 + C2C 私聊，被动回复携带 msg_id/msg_seq）

pub mod api;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::broadcast;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::channel::{Channel, ChannelStatus, InboundMessage};
use crate::core::Config;

use api::{C2cMessage, GroupMessage, QqApi, QqError};

/// 被动回复窗口（秒）：QQ 官方限制携带 msg_id 的被动回复约 5 分钟内有效，
/// 超时后回落为不带 msg_id 的主动消息（受主动消息频控约束）
const REPLY_WINDOW_SECS: u64 = 300;

/// 同一 msg_id 可携带 msg_seq 1..=MAX_MSG_SEQ 发送多条被动回复（QQ 官方上限 5 条）
const MAX_MSG_SEQ: u32 = 5;

/// 被动回复缓存容量上限（防内存膨胀；超限先清过期再淘汰最旧）
const REPLY_CACHE_CAP: usize = 128;

/// 重连鉴权决策结果（纯函数 [`plan_reconnect`] 的输出，便于单测）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReconnectPlan {
    /// 携带 session_id + 最后事件序号 seq 发送 OP 6 Resume，恢复原会话
    Resume { session_id: String, seq: u64 },
    /// 全新 Identify（无会话可恢复，或上次 Resume 失败后已清空会话）
    Identify,
}

/// 决定重连后的鉴权方式（纯函数）。
///
/// 依据 QQ 官方 Gateway 协议（与 Discord Gateway 同源）：
/// - READY 事件（OP 0）下发 `session_id`，此后每条 Dispatch 事件带递增序号 `s`；
/// - 断线重连后携带 token + session_id + 最后的 `s` 发送 OP 6 Resume，
///   可恢复会话并由服务端补发断线期间的事件；
/// - Resume 被拒绝（服务端直接断开，或重连后未收到 RESUMED）时必须清空
///   会话信息，回落全新 Identify（由调用方负责清空后再次进入本函数）。
fn plan_reconnect(session_id: Option<&str>, last_seq: Option<u64>) -> ReconnectPlan {
    match (session_id.filter(|s| !s.is_empty()), last_seq) {
        (Some(sid), Some(seq)) => ReconnectPlan::Resume {
            session_id: sid.to_string(),
            seq,
        },
        _ => ReconnectPlan::Identify,
    }
}

/// 被动回复缓存条目：记录某会话最近一条入站消息的 msg_id 与已用 msg_seq
struct ReplyTarget {
    msg_id: String,
    /// 下一次发送应使用的 msg_seq（从 1 开始递增）
    next_seq: u32,
    at: Instant,
}

pub struct QqChannel {
    api: QqApi,
    allowed_groups: Vec<String>,
    allow_private: bool,
    state: crate::channel::ChannelState,
    /// 被动回复缓存：chat_id（group_openid / user_openid）→ 最近入站消息
    reply_targets: Mutex<HashMap<String, ReplyTarget>>,
}

impl QqChannel {
    pub fn new(config: &Config) -> Result<Self, String> {
        let qq = &config.channels.qq;
        if qq.app_id.is_empty() || qq.app_secret.is_empty() {
            return Err(
                "QQ Bot 未配置（在 .env 中设置 QQ_BOT_APP_ID 和 QQ_BOT_APP_SECRET）".into(),
            );
        }

        Ok(Self {
            api: QqApi::new(&qq.app_id, &qq.app_secret, qq.sandbox),
            allowed_groups: qq.allowed_groups.clone(),
            allow_private: qq.allow_private_chat,
            state: crate::channel::ChannelState::new(),
            reply_targets: Mutex::new(HashMap::new()),
        })
    }

    fn is_group_allowed(&self, group_openid: &str) -> bool {
        if self.allowed_groups.is_empty() {
            return true;
        }
        self.allowed_groups.iter().any(|g| g == group_openid)
    }

    /// 记录入站消息的 msg_id，供后续被动回复引用
    fn record_reply_target(&self, chat_id: &str, msg_id: &str) {
        if msg_id.is_empty() {
            return;
        }
        if let Ok(mut map) = self.reply_targets.lock() {
            if map.len() >= REPLY_CACHE_CAP {
                // 先清掉已过窗口的条目，仍满则淘汰最旧一条
                map.retain(|_, t| t.at.elapsed().as_secs() < REPLY_WINDOW_SECS);
                while map.len() >= REPLY_CACHE_CAP {
                    let oldest = map
                        .iter()
                        .max_by_key(|(_, t)| t.at.elapsed())
                        .map(|(k, _)| k.clone());
                    match oldest {
                        Some(k) => {
                            map.remove(&k);
                        }
                        None => break,
                    }
                }
            }
            map.insert(
                chat_id.to_string(),
                ReplyTarget {
                    msg_id: msg_id.to_string(),
                    next_seq: 1,
                    at: Instant::now(),
                },
            );
        }
    }

    /// 取出被动回复参数 (msg_id, msg_seq)。
    ///
    /// - 窗口内且 msg_seq 配额（1..=5）未用尽 → 返回递增的 msg_seq；
    /// - 窗口外或配额用尽 → (None, None)，发送侧回落为主动消息。
    fn take_reply_params(&self, chat_id: &str) -> (Option<String>, Option<u32>) {
        if let Ok(mut map) = self.reply_targets.lock() {
            if let Some(t) = map.get_mut(chat_id) {
                if t.at.elapsed().as_secs() < REPLY_WINDOW_SECS && t.next_seq <= MAX_MSG_SEQ {
                    let seq = t.next_seq;
                    t.next_seq += 1;
                    return (Some(t.msg_id.clone()), Some(seq));
                }
                // 被动回复窗口过期或 msg_seq 配额（5 条）用尽：
                // 该会话后续回复将按主动消息发送（计费、受频率限制），提示运营侧
                tracing::warn!(
                    "QQ 被动回复窗口已关闭（chat_id={chat_id}，原因：{}），后续回复转主动消息（计费）",
                    if t.at.elapsed().as_secs() >= REPLY_WINDOW_SECS {
                        "窗口过期"
                    } else {
                        "msg_seq 配额用尽"
                    }
                );
            }
        }
        (None, None)
    }
}

#[async_trait]
impl Channel for QqChannel {
    fn name(&self) -> &'static str {
        "qq"
    }

    fn start(
        self: Arc<Self>,
        inbound_tx: mpsc::UnboundedSender<InboundMessage>,
        mut shutdown_rx: broadcast::Receiver<()>,
    ) -> tokio::task::JoinHandle<()> {
        tracing::info!("QQ 通道启动");

        tokio::spawn(async move {
            // 初始 Gateway WebSocket 地址（REST /gateway 下发，
            // 如 wss://api.sgroup.qq.com/websocket；https 前缀防御性转换为 wss）
            let mut gateway_ws_url = match self.api.get_gateway().await {
                Ok(url) => {
                    tracing::info!("QQ Gateway: {url}");
                    url.replace("https://", "wss://")
                        .replace("http://", "ws://")
                }
                Err(e) => {
                    tracing::error!("QQ 获取 Gateway 失败: {e}");
                    self.state.set_error(format!("Gateway 获取失败: {e}"));
                    return;
                }
            };

            // 会话恢复状态（跨重连保留）：
            // - session_id: READY 事件下发，Resume 必需
            // - last_seq:   最近一条 Dispatch 事件的序号 s，Resume 必需
            // - resume_url: READY 事件里的 resume_gateway_url（官方协议：重连优先用它）
            let mut session_id: Option<String> = None;
            let mut last_seq: Option<u64> = None;
            let mut resume_url: Option<String> = None;

            // 心跳 ticker 世代计数：新连接（或同连接重复 Hello）递增世代，
            // 旧 ticker 发现世代不匹配即退出，避免心跳叠加发送
            let heartbeat_generation = Arc::new(AtomicU64::new(0));

            // 连续连接失败计数（用于周期性重新解析 Gateway 地址）
            let mut connect_failures: u32 = 0;

            loop {
                if shutdown_rx.try_recv().is_ok() {
                    tracing::info!("QQ 通道收到关闭信号");
                    break;
                }

                // 每次重连前重新取 token：get_token 内部带缓存（过期前 60s
                // 提前刷新），正常路径命中缓存零开销；token 实际过期
                // （有效期 7200s）后必然刷新，保证 Identify/Resume 用的
                // 都是有效 token，修复长连接跨过期重连必失败的问题
                let token = match self.api.get_token().await {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::error!("QQ 获取 Token 失败: {e}");
                        self.state.set_error(format!("Token 获取失败: {e}"));
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        continue;
                    }
                };

                // 重连地址优先级：READY 里的 resume_gateway_url > 初始解析地址
                // （依据官方协议：Resume 需连回原会话所在的网关节点）
                let connect_url = resume_url.clone().unwrap_or_else(|| gateway_ws_url.clone());

                let ws_stream = match tokio_tungstenite::connect_async(&connect_url).await {
                    Ok((s, _)) => s,
                    Err(e) => {
                        tracing::error!("QQ WebSocket 连接失败: {e}");
                        self.state.set_error(format!("WS 连接失败: {e}"));
                        connect_failures += 1;
                        // 连续失败 3 次（且无 resume 会话）时重新解析 Gateway 地址，
                        // 避免初始地址过期导致永久重连失败
                        if connect_failures % 3 == 0 && resume_url.is_none() {
                            if let Ok(url) = self.api.get_gateway().await {
                                gateway_ws_url = url
                                    .replace("https://", "wss://")
                                    .replace("http://", "ws://");
                            }
                        }
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        continue;
                    }
                };
                connect_failures = 0;

                tracing::info!("QQ WebSocket 已连接（{connect_url}）");

                let (mut ws_sender, mut ws_receiver) = ws_stream.split();
                let (hb_tx, mut hb_rx) = mpsc::unbounded_channel::<()>();
                let mut heartbeat_interval = 30u64;
                // 本次连接是否已发送 Resume 但尚未收到确认（RESUMED）：
                // 断线时若仍为 true，说明会话已被服务端判定失效，
                // 需清空恢复信息，下次重连回落全新 Identify
                let mut resume_pending = false;
                // 是否因关闭信号退出内层循环（退出外层循环用）
                let mut shutdown_requested = false;

                loop {
                    tokio::select! {
                        biased;
                        _ = shutdown_rx.recv() => {
                            tracing::info!("QQ 通道收到关闭信号");
                            shutdown_requested = true;
                            break;
                        }
                        Some(_) = hb_rx.recv() => {
                            // 发送心跳（OP 1）
                            let heartbeat = serde_json::json!({"op": 1, "d": null});
                            if let Ok(hb) = serde_json::to_string(&heartbeat) {
                                if ws_sender.send(WsMessage::Text(hb.into())).await.is_err() {
                                    tracing::warn!("QQ 心跳发送失败");
                                    break;
                                }
                            }
                        }
                        msg_result = ws_receiver.next() => {
                            let Some(msg_result) = msg_result else { break; };

                    let msg = match msg_result {
                        Ok(m) => m,
                        Err(e) => {
                            tracing::warn!("QQ WS 读取错误: {e}");
                            break;
                        }
                    };

                    let text = match msg {
                        WsMessage::Text(t) => t.to_string(),
                        WsMessage::Binary(b) => String::from_utf8_lossy(&b).to_string(),
                        WsMessage::Ping(_) => continue,
                        WsMessage::Close(_) => {
                            tracing::info!("QQ WS 连接关闭");
                            break;
                        }
                        _ => continue,
                    };

                    // 解析事件
                    let event: Value = match serde_json::from_str(&text) {
                        Ok(v) => v,
                        Err(_) => continue,
                    };

                    let op = event.get("op").and_then(|v| v.as_u64()).unwrap_or(0);
                    match op {
                        10 => {
                            // Hello — 获取心跳间隔并完成鉴权（Identify / Resume）
                            if let Some(d) = event.get("d") {
                                heartbeat_interval =
                                    d.get("heartbeat_interval").and_then(|v| v.as_u64()).unwrap_or(30000);
                            }
                            // 递增心跳世代：终止旧连接/旧 Hello 启动的 ticker，
                            // 本次 Hello 启动的新 ticker 独占心跳发送
                            let ticker_gen = heartbeat_generation.fetch_add(1, Ordering::Relaxed) + 1;

                            // 鉴权决策：有 session_id + seq → Resume 恢复；否则全新 Identify
                            match plan_reconnect(session_id.as_deref(), last_seq) {
                                ReconnectPlan::Resume { session_id: sid, seq } => {
                                    tracing::info!("QQ 发送 Resume（session: {sid}, seq: {seq}）");
                                    let resume = serde_json::json!({
                                        "op": 6,
                                        "d": {
                                            "token": format!("QQBot {token}"),
                                            "session_id": sid,
                                            "seq": seq,
                                        }
                                    });
                                    if let Ok(resume_str) = serde_json::to_string(&resume) {
                                        let _ = ws_sender
                                            .send(WsMessage::Text(resume_str.into()))
                                            .await;
                                    }
                                    resume_pending = true;
                                }
                                ReconnectPlan::Identify => {
                                    let identify = serde_json::json!({
                                        "op": 2,
                                        "d": {
                                            "token": format!("QQBot {token}"),
                                            "intents": 1 | (1 << 25) | (1 << 30),
                                        }
                                    });
                                    if let Ok(identify_str) = serde_json::to_string(&identify) {
                                        let _ = ws_sender
                                            .send(WsMessage::Text(identify_str.into()))
                                            .await;
                                    }
                                }
                            }

                            // 启动本连接的心跳 ticker：
                            // 1) 世代不匹配（新 Hello/新连接已接管）→ 退出；
                            // 2) hb_tx 发送失败（接收端随连接循环销毁）→ 退出。
                            // 双保险确保旧 ticker 不残留、同连接不叠加
                            let interval_secs = (heartbeat_interval / 1000).max(10);
                            let tick_tx = hb_tx.clone();
                            let gen_shared = heartbeat_generation.clone();
                            tokio::spawn(async move {
                                loop {
                                    tokio::time::sleep(Duration::from_secs(interval_secs)).await;
                                    if gen_shared.load(Ordering::Relaxed) != ticker_gen {
                                        break;
                                    }
                                    if tick_tx.send(()).is_err() {
                                        break;
                                    }
                                }
                            });
                        }
                        0 => {
                            // Dispatch — 事件推送
                            let event_type = event.get("t").and_then(|v| v.as_str()).unwrap_or("");
                            let seq = event.get("s").and_then(|v| v.as_u64());
                            if seq.is_some() {
                                last_seq = seq;
                            }

                            match event_type {
                                "READY" => {
                                    // Identify 成功：记录会话信息，标记已连接
                                    if let Some(d) = event.get("d") {
                                        session_id = d
                                            .get("session_id")
                                            .and_then(|v| v.as_str())
                                            .map(|s| s.to_string());
                                        // 官方协议：resume_gateway_url 为该会话
                                        // 专用的重连地址（若下发则重连优先使用）
                                        resume_url = d
                                            .get("resume_gateway_url")
                                            .and_then(|v| v.as_str())
                                            .map(|u| {
                                                u.replace("https://", "wss://")
                                                    .replace("http://", "ws://")
                                            });
                                    }
                                    resume_pending = false;
                                    self.state.set_connected(true);
                                    self.state.clear_error();
                                    tracing::info!(
                                        "QQ Bot 已就绪 (session: {})",
                                        session_id.as_deref().unwrap_or("?")
                                    );
                                }
                                "RESUMED" => {
                                    // Resume 成功：会话恢复，服务端补发断线期间事件
                                    resume_pending = false;
                                    self.state.set_connected(true);
                                    self.state.clear_error();
                                    tracing::info!(
                                        "QQ 会话已恢复 (session: {})",
                                        session_id.as_deref().unwrap_or("?")
                                    );
                                }
                                "GROUP_AT_MESSAGE_CREATE" => {
                                    if let Some(d) = event.get("d") {
                                        if let Ok(group_msg) =
                                            serde_json::from_value::<GroupMessage>(d.clone())
                                        {
                                            self.handle_group_message(&group_msg, &inbound_tx);
                                        }
                                    }
                                }
                                "C2C_MESSAGE_CREATE" => {
                                    // 与 GROUP_AT_MESSAGE_CREATE 对称：用类型化结构体解析 d
                                    if let Some(d) = event.get("d") {
                                        match serde_json::from_value::<C2cMessage>(d.clone()) {
                                            Ok(msg) => {
                                                let user_openid = msg
                                                    .author
                                                    .and_then(|a| a.user_openid)
                                                    .unwrap_or_else(|| "unknown".to_string());
                                                if self.allow_private {
                                                    self.state.inc_msg();
                                                    // 记录 msg_id 供被动回复
                                                    self.record_reply_target(&user_openid, &msg.id);
                                                    let mut inbound = InboundMessage::new(
                                                        "qq",
                                                        &user_openid,
                                                        msg.content,
                                                    );
                                                    inbound
                                                        .metadata
                                                        .insert("msg_id".to_string(), msg.id);
                                                    if inbound_tx.send(inbound).is_err() {
                                                        tracing::warn!("QQ inbound_tx 已关闭");
                                                        break;
                                                    }
                                                }
                                            }
                                            Err(e) => {
                                                // 异常帧（缺 id/content 等必填字段）丢弃并留痕
                                                tracing::warn!("QQ C2C 消息解析失败: {e} (d={d})");
                                            }
                                        }
                                    }
                                }
                                _ => {
                                    tracing::debug!("QQ 事件: {event_type}");
                                }
                            }
                        }
                        11 => {
                            // Heartbeat ACK
                            tracing::trace!("QQ 心跳 ACK");
                        }
                        _ => {
                            tracing::debug!("QQ OP: {op}");
                        }
                    }
                    }
                    } // end select
                } // end loop

                tracing::warn!("QQ WebSocket 断开，5 秒后重连...");
                self.state.set_connected(false);

                if shutdown_requested {
                    break;
                }

                // Resume 发出后既没等到 RESUMED 也没等到 READY 就断线：
                // 会话已被服务端判定失效，清空恢复信息，下次重连全新 Identify
                if resume_pending {
                    tracing::info!("QQ Resume 未被确认，清空会话回落 Identify");
                    session_id = None;
                    last_seq = None;
                    resume_url = None;
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }

            self.state.set_connected(false);
            tracing::info!("QQ 通道已停止");
        })
    }

    async fn send_message(&self, chat_id: &str, text: &str) -> Result<(), String> {
        // 被动回复：携带最近入站消息的 msg_id + 递增 msg_seq
        // （QQ 官方要求群/私聊回复引用 msg_id 才能可靠送达，
        //   窗口外或配额用尽时自动回落为主动消息）
        let (msg_id, msg_seq) = self.take_reply_params(chat_id);
        let id_ref = msg_id.as_deref();

        // chat_id 可能是 group_openid 或 user_openid
        // 优先尝试群消息，失败再试 C2C
        match self.api.send_group_message(chat_id, text, id_ref, msg_seq).await {
            Ok(()) => Ok(()),
            Err(QqError::Api(_)) => {
                // 可能不是群，试 C2C
                self.api
                    .send_c2c_message(chat_id, text, id_ref, msg_seq)
                    .await
                    .map_err(|e| format!("{e}"))
            }
            Err(e) => Err(format!("{e}")),
        }
    }

    fn status(&self) -> ChannelStatus {
        let detail = if self.state_connected() {
            Some("已连接".to_string())
        } else {
            Some("未连接".to_string())
        };
        self.state.snapshot("qq", detail)
    }
}

// 辅助方法（避免 trait 中 &self 与 &Arc<Self> 冲突）
impl QqChannel {
    /// 读取连接状态（真实反映 ChannelState 原子位：
    /// READY/RESUMED 置位、断开复位，修复恒返回 false 的硬编码）
    fn state_connected(&self) -> bool {
        self.state.is_connected()
    }

    fn handle_group_message(
        &self,
        msg: &GroupMessage,
        inbound_tx: &mpsc::UnboundedSender<InboundMessage>,
    ) {
        if !self.is_group_allowed(&msg.group_openid) {
            tracing::debug!("QQ 群 {} 被过滤", msg.group_openid);
            return;
        }

        // 去掉 @bot 的内容（QQ 中 @bot 会在内容前后加空格）
        let content = msg.content.trim().to_string();
        if content.is_empty() {
            return;
        }

        self.state.inc_msg();
        // 记录 msg_id 供被动回复
        self.record_reply_target(&msg.group_openid, &msg.id);
        let chat_id = msg.group_openid.clone();
        let mut inbound = InboundMessage::new("qq", &chat_id, &content);
        inbound
            .metadata
            .insert("msg_id".to_string(), msg.id.clone());
        if let Some(ref author) = msg.author {
            if let Some(ref openid) = author.member_openid {
                inbound
                    .metadata
                    .insert("sender_id".to_string(), openid.clone());
            }
        }

        if inbound_tx.send(inbound).is_err() {
            tracing::warn!("QQ inbound_tx 已关闭");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造带凭证的测试通道（不发真实网络请求）
    fn test_channel() -> QqChannel {
        let mut config = Config::default();
        config.channels.qq.app_id = "123456".to_string();
        config.channels.qq.app_secret = "test-secret".to_string();
        QqChannel::new(&config).unwrap()
    }

    // 缺口1：状态标志真实读取 ChannelState 原子位，status() 不再恒"未连接"
    #[test]
    fn test_state_connected_reflects_channel_state() {
        let ch = test_channel();
        // 初始未连接
        assert!(!ch.state_connected());
        assert!(!ch.status().connected);
        assert_eq!(ch.status().detail.as_deref(), Some("未连接"));
        // READY/RESUMED 后置位
        ch.state.set_connected(true);
        assert!(ch.state_connected());
        let st = ch.status();
        assert!(st.connected);
        assert_eq!(st.detail.as_deref(), Some("已连接"));
        // 断开复位
        ch.state.set_connected(false);
        assert!(!ch.state_connected());
        assert_eq!(ch.status().detail.as_deref(), Some("未连接"));
    }

    // 缺口3：重连决策——有 session_id + seq → Resume
    #[test]
    fn test_plan_reconnect_with_session() {
        assert_eq!(
            plan_reconnect(Some("session-abc"), Some(42)),
            ReconnectPlan::Resume {
                session_id: "session-abc".to_string(),
                seq: 42,
            }
        );
    }

    // 缺口3：无会话 / seq 缺失 / 空 session → 全新 Identify
    // （含 Resume 失败清空会话后的回落路径）
    #[test]
    fn test_plan_reconnect_fallback_to_identify() {
        assert_eq!(plan_reconnect(None, None), ReconnectPlan::Identify);
        // 空 session_id 视为无会话
        assert_eq!(plan_reconnect(Some(""), Some(1)), ReconnectPlan::Identify);
        // 从未收到 Dispatch（无 seq）无法 Resume
        assert_eq!(plan_reconnect(Some("s"), None), ReconnectPlan::Identify);
        // Resume 失败清空 session 后：只剩 seq 也不 Resume
        assert_eq!(plan_reconnect(None, Some(9)), ReconnectPlan::Identify);
    }

    // 被动回复：msg_seq 从 1 递增，5 条配额用尽后回落主动消息
    #[test]
    fn test_reply_msg_seq_quota() {
        let ch = test_channel();
        ch.record_reply_target("group-1", "msgid-1");
        for expect in 1..=MAX_MSG_SEQ {
            let (id, seq) = ch.take_reply_params("group-1");
            assert_eq!(id.as_deref(), Some("msgid-1"));
            assert_eq!(seq, Some(expect));
        }
        // 第 6 条：配额用尽 → 不带 msg_id（主动消息）
        let (id, seq) = ch.take_reply_params("group-1");
        assert!(id.is_none());
        assert!(seq.is_none());
        // 其他会话不受影响
        assert!(ch.take_reply_params("group-2").0.is_none());
    }

    // 被动回复：同会话新消息刷新 msg_id 并重置 seq 配额
    #[test]
    fn test_reply_target_refreshed_by_new_message() {
        let ch = test_channel();
        ch.record_reply_target("group-1", "msgid-1");
        let _ = ch.take_reply_params("group-1");
        ch.record_reply_target("group-1", "msgid-2");
        let (id, seq) = ch.take_reply_params("group-1");
        assert_eq!(id.as_deref(), Some("msgid-2"));
        assert_eq!(seq, Some(1));
    }

    // 被动回复：空 msg_id 不入缓存
    #[test]
    fn test_reply_target_ignores_empty_msg_id() {
        let ch = test_channel();
        ch.record_reply_target("group-1", "");
        assert!(ch.take_reply_params("group-1").0.is_none());
    }

    // 被动回复：缓存容量上限触发清理路径（不 panic、可继续写入）
    #[test]
    fn test_reply_cache_cap_cleanup() {
        let ch = test_channel();
        for i in 0..(REPLY_CACHE_CAP + 20) {
            ch.record_reply_target(&format!("group-{i}"), &format!("msg-{i}"));
        }
        let map_len = ch.reply_targets.lock().unwrap().len();
        assert!(map_len <= REPLY_CACHE_CAP, "缓存应被限制在 {REPLY_CACHE_CAP} 内，实际 {map_len}");
        // 最新写入的条目应可用
        let (id, seq) = ch.take_reply_params(&format!("group-{}", REPLY_CACHE_CAP + 19));
        assert_eq!(id.as_deref(), Some(format!("msg-{}", REPLY_CACHE_CAP + 19)).as_deref());
        assert_eq!(seq, Some(1));
    }
}
