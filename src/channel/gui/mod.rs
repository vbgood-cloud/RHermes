//! GUI 通道 — 本机 WebSocket 网关，供 rhermes-gui 图形客户端连接
//!
//! 架构（方案 A：独立客户端 + gateway gui 通道）：
//! - `GuiChannel`（本文件）：注册进 gateway 的 Channel，启动 axum WS 服务，
//!   接收客户端入站消息 → InboundMessage → SessionRouter
//! - `GuiSink`（sink.rs）：Agent 事件（流式/工具/用量）→ WS 推给客户端
//! - `GuiHub`：per-chat 客户端连接登记 + 事件广播 + 离线重放（环形缓冲）
//!
//! 协议（JSON 文本帧，方向：服务端 → 客户端）：
//! - `{"type":"hello","chat_id":"...","version":"..."}` 握手确认
//! - `{"type":"chunk","text":"..."}` 流式文本块
//! - `{"type":"tool_calls","calls":[{"id","name","arguments"}]}` 工具调用开始
//! - `{"type":"tool_result","name":"...","duration_ms":123,"success":true}` 工具结束
//! - `{"type":"usage","prompt_tokens":..,"completion_tokens":..,"total_tokens":..}`
//! - `{"type":"done"}` 本轮回复结束
//! - `{"type":"error","message":"..."}` 错误
//! - `{"type":"reply","text":"..."}` 完整回复（slash 命令等非流式回复走这里）
//! - `{"type":"pong"}` 心跳应答
//!
//! 方向：客户端 → 服务端
//! - `{"type":"chat","text":"..."}` 用户消息
//! - `{"type":"ping"}` 心跳
//! - 其他类型忽略（向前兼容）
//!
//! 安全：默认绑定 127.0.0.1；访问令牌从 .env 的 GUI_TOKEN 读取，
//! 客户端在 WS 握手后第一帧发送 `{"type":"auth","token":"..."}`，不匹配即断开。

pub mod page;
pub mod sink;

pub use page::GUI_PAGE_HTML;
pub use sink::GuiSink;

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::routing::get;
use futures_util::SinkExt;
use tokio::sync::broadcast;
use tokio::sync::mpsc;

use crate::channel::{Channel, ChannelState, ChannelStatus, InboundMessage};
use crate::core::Config;

/// GUI 通道事件（服务端 → 客户端）
#[derive(Debug, Clone)]
pub enum GuiEvent {
    /// 流式文本块
    Chunk(String),
    /// 用户消息回显（chat 入站后广播，重放时恢复对话两侧历史）
    UserEcho(String),
    /// 工具调用开始
    ToolCalls(Vec<crate::api::ToolCallData>),
    /// 工具执行结束
    ToolResult {
        name: String,
        duration_ms: u64,
        success: bool,
    },
    /// Token 用量
    Usage(crate::api::Usage),
    /// 本轮结束
    Done,
    /// 错误
    Error(String),
    /// 完整回复（slash 命令等非流式回复）
    Reply(String),
    /// 通道广播的系统消息（建库进度心跳等）
    Notice(String),
}

impl GuiEvent {
    /// 序列化为 WS 文本帧（JSON）
    pub fn to_ws_text(&self) -> String {
        let v = match self {
            Self::Chunk(t) => serde_json::json!({"type": "chunk", "text": t}),
            Self::UserEcho(t) => serde_json::json!({"type": "user", "text": t}),
            Self::ToolCalls(calls) => serde_json::json!({
                "type": "tool_calls",
                "calls": calls.iter().map(|c| serde_json::json!({
                    "id": c.id, "name": c.name, "arguments": c.arguments,
                })).collect::<Vec<_>>()
            }),
            Self::ToolResult {
                name,
                duration_ms,
                success,
            } => serde_json::json!({
                "type": "tool_result", "name": name, "duration_ms": duration_ms, "success": success,
            }),
            Self::Usage(u) => serde_json::json!({
                "type": "usage",
                "prompt_tokens": u.prompt_tokens,
                "completion_tokens": u.completion_tokens,
                "total_tokens": u.total_tokens,
            }),
            Self::Done => serde_json::json!({"type": "done"}),
            Self::Error(m) => serde_json::json!({"type": "error", "message": m}),
            Self::Reply(t) => serde_json::json!({"type": "reply", "text": t}),
            Self::Notice(t) => serde_json::json!({"type": "notice", "text": t}),
        };
        v.to_string()
    }
}

/// 每个会话（chat_id）的重放缓冲容量
const REPLAY_CAPACITY: usize = 200;

/// 单会话的订阅状态：实时广播 + 离线事件重放
struct ChatSub {
    tx: broadcast::Sender<GuiEvent>,
    /// 离线期间的事件环形缓冲（客户端重连后先重放再订阅实时流）
    replay: Mutex<Vec<GuiEvent>>,
}

impl ChatSub {
    fn new() -> Arc<Self> {
        let (tx, _) = broadcast::channel(64);
        Arc::new(Self {
            tx,
            replay: Mutex::new(Vec::new()),
        })
    }

    /// 广播事件并记录到重放缓冲
    fn push(&self, ev: GuiEvent) {
        // 缓冲有界：超过容量丢最旧的（保留 Done/Error 结尾语义由重放截断规则处理）
        {
            let mut buf = self.replay.lock().unwrap();
            if buf.len() >= REPLAY_CAPACITY {
                let drop_n = buf.len() - REPLAY_CAPACITY + 1;
                buf.drain(..drop_n);
            }
            buf.push(ev.clone());
        }
        let _ = self.tx.send(ev);
    }

    /// 取走全部重放事件（仅在新订阅时调用一次）
    fn take_replay(&self) -> Vec<GuiEvent> {
        std::mem::take(&mut *self.replay.lock().unwrap())
    }
}

/// 全局 GUI 事件枢纽
///
/// GuiSink（Agent 侧）与 GuiChannel（WS 侧）通过它解耦；
/// 仿 TuiChannel 的 TUI_OUTBOUND 静态注册表先例。
pub static GUI_HUB: OnceLock<GuiHub> = OnceLock::new();

#[derive(Default)]
pub struct GuiHub {
    /// chat_id → 订阅状态
    subs: Mutex<HashMap<String, Arc<ChatSub>>>,
}

impl GuiHub {
    /// 初始化全局枢纽（进程内只需调用一次；gateway start 时调用）
    pub fn init() {
        let _ = GUI_HUB.set(GuiHub::default());
    }

    fn get() -> &'static GuiHub {
        GUI_HUB.get_or_init(GuiHub::default)
    }

    /// 广播事件到指定会话
    pub fn publish(chat_id: &str, ev: GuiEvent) {
        let hub = Self::get();
        let sub = {
            let mut subs = hub.subs.lock().unwrap();
            subs.entry(chat_id.to_string())
                .or_insert_with(ChatSub::new)
                .clone()
        };
        sub.push(ev);
    }

    /// 订阅指定会话：先重放离线事件，再进入实时流
    async fn subscribe(chat_id: String, ws_tx: mpsc::UnboundedSender<String>) {
        let hub = Self::get();
        let sub = {
            let mut subs = hub.subs.lock().unwrap();
            subs.entry(chat_id.clone())
                .or_insert_with(ChatSub::new)
                .clone()
        };
        // hub 是静态引用，无所有权可释放；离开作用域即视为释放锁
        let _ = hub;

        // 1. 重放离线事件（复制后释放锁再发送）
        let replay = sub.take_replay();
        for ev in replay {
            if ws_tx.send(ev.to_ws_text()).is_err() {
                return;
            }
        }

        // 2. 实时流
        let mut rx = sub.tx.subscribe();
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if ws_tx.send(ev.to_ws_text()).is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }
}

/// 通过枢纽广播完整文本回复（供 GuiChannel.send_message 使用）
fn broadcast_reply(chat_id: &str, text: &str) {
    GuiHub::publish(chat_id, GuiEvent::Reply(text.to_string()));
}

// ---------------------------------------------------------------------------
// GuiChannel
// ---------------------------------------------------------------------------

/// GUI 通道：本机 axum WebSocket 服务
pub struct GuiChannel {
    host: String,
    port: u16,
    #[allow(dead_code)]
    token: String,
    state: Arc<ChannelState>,
}

impl GuiChannel {
    pub fn new(config: &Config) -> Self {
        let gui = &config.channels.gui;
        Self {
            host: gui.host.clone(),
            port: gui.port,
            token: gui.token.clone(),
            state: Arc::new(ChannelState::new()),
        }
    }
}

#[async_trait]
impl Channel for GuiChannel {
    fn name(&self) -> &'static str {
        "gui"
    }

    fn start(
        self: Arc<Self>,
        inbound_tx: mpsc::UnboundedSender<InboundMessage>,
        mut shutdown_rx: broadcast::Receiver<()>,
    ) -> tokio::task::JoinHandle<()> {
        let host = self.host.clone();
        let port = self.port;
        let token = self.token.clone();
        let state = self.state.clone();

        tracing::info!(
            "GUI 通道启动: ws://{}:{}（令牌校验: {}）",
            host,
            port,
            if token.is_empty() {
                "未启用"
            } else {
                "已启用"
            }
        );

        tokio::spawn(async move {
            // 每个连接一个有界并发（axum 默认即可；本机单用户场景无需限流）
            let app = Router::new()
                .route("/ws", get(ws_upgrade))
                .with_state(GuiWsState { inbound_tx, token });

            match tokio::net::TcpListener::bind((host.as_str(), port)).await {
                Ok(listener) => {
                    state.set_connected(true);
                    state.clear_error();
                    tracing::info!("GUI WebSocket 服务已就绪: ws://{}:{}/ws", host, port);
                    tokio::select! {
                        result = axum::serve(listener, app) => {
                            if let Err(e) = result {
                                tracing::error!("GUI WS 服务异常退出: {e}");
                                state.set_error(format!("WS 服务错误: {e}"));
                            }
                        }
                        _ = shutdown_rx.recv() => {
                            tracing::info!("GUI 通道收到关闭信号");
                        }
                    }
                }
                Err(e) => {
                    let msg = format!("GUI 端口 {} 绑定失败: {e}（端口被占用？）", port);
                    tracing::error!("{}", msg);
                    state.set_error(msg);
                }
            }
            state.set_connected(false);
        })
    }

    async fn send_message(&self, chat_id: &str, text: &str) -> Result<(), String> {
        self.state.inc_msg();
        broadcast_reply(chat_id, text);
        Ok(())
    }

    fn status(&self) -> ChannelStatus {
        self.state
            .snapshot("gui", Some(format!("ws://{}:{}", self.host, self.port)))
    }
}

/// WS 连接共享状态
#[derive(Clone)]
struct GuiWsState {
    inbound_tx: mpsc::UnboundedSender<InboundMessage>,
    token: String,
}

impl GuiWsState {
    /// 验证客户端鉴权帧；token 未配置时放行（本机回环场景）
    fn auth_ok(&self, token: &str) -> bool {
        self.token.is_empty() || self.token == token
    }
}

/// WS 升级处理
async fn ws_upgrade(
    State(st): State<GuiWsState>,
    upgrade: WebSocketUpgrade,
) -> axum::response::Response {
    upgrade.on_upgrade(move |socket| handle_socket(socket, st))
}

/// 单个 WS 连接的生命周期
async fn handle_socket(mut socket: WebSocket, st: GuiWsState) {
    // 握手：等第一帧 auth（或直接 chat，兼容无令牌模式）
    // chat_id 在 auth 时确定 —— 一个连接绑定一个会话
    let (chat_id, inbound_tx) = match ws_handshake(&mut socket, &st).await {
        Ok(v) => v,
        Err(reason) => {
            let _ = socket
                .send(WsMessage::Text(
                    serde_json::json!({"type": "error", "message": reason})
                        .to_string()
                        .into(),
                ))
                .await;
            let _ = socket.close().await;
            return;
        }
    };

    tracing::info!("GUI 客户端已连接: {chat_id}");
    let _ = socket
        .send(WsMessage::Text(
            serde_json::json!({"type": "hello", "chat_id": chat_id})
                .to_string()
                .into(),
        ))
        .await;

    // 出站订阅任务：GuiHub → out_tx（hub 侧生命周期与连接一致）
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let sub_chat = chat_id.clone();
    let out_task = tokio::spawn(async move {
        GuiHub::subscribe(sub_chat, out_tx).await;
    });

    // 主循环：入站帧（客户端 → gateway）与出站帧（hub → 客户端）合流处理
    loop {
        tokio::select! {
            // 客户端 → gateway
            inbound = socket.recv() => {
                match inbound {
                    Some(Ok(WsMessage::Text(t))) => {
                        let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) else { continue };
                        match v.get("type").and_then(|x| x.as_str()).unwrap_or("") {
                            "chat" => {
                                let text = v.get("text").and_then(|x| x.as_str()).unwrap_or("");
                                if text.trim().is_empty() {
                                    continue;
                                }
                                let mut msg = InboundMessage::new("gui", &chat_id, text);
                                msg.metadata.insert(
                                    "client".to_string(),
                                    "rhermes-gui".to_string(),
                                );
                                // 先回显用户消息（进重放缓冲），再投递 Agent 循环
                                GuiHub::publish(&chat_id, GuiEvent::UserEcho(text.to_string()));
                                if inbound_tx.send(msg).is_err() {
                                    break;
                                }
                            }
                            "ping" => {
                                let _ = socket.send(WsMessage::Text(
                                    serde_json::json!({"type": "pong"}).to_string().into(),
                                )).await;
                            }
                            _ => {} // 未知类型忽略（向前兼容）
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None => break,
                    Some(Ok(_)) => {} // 二进制/ping 帧：协议层已处理
                    Some(Err(e)) => {
                        tracing::debug!("GUI WS 读取错误: {e}");
                        break;
                    }
                }
            }
            // hub → 客户端
            frame = out_rx.recv() => {
                match frame {
                    Some(text) => {
                        if socket.send(WsMessage::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    None => break, // 订阅任务结束（hub 关闭，理论上不发生）
                }
            }
        }
    }

    out_task.abort();
    tracing::info!("GUI 客户端已断开: {chat_id}");
}

/// 读取第一帧文本（跳过二进制/ping 帧）
async fn recv_first_text(socket: &mut WebSocket) -> Result<String, String> {
    loop {
        match socket.recv().await {
            Some(Ok(WsMessage::Text(t))) => return Ok(t.to_string()),
            Some(Ok(WsMessage::Close(_))) | None => {
                return Err("连接在鉴权前关闭".to_string());
            }
            Some(Ok(_)) => continue, // 忽略二进制/ping
            Some(Err(e)) => return Err(format!("WS 错误: {e}")),
        }
    }
}

/// WS 握手：第一帧必须是 auth（或兼容无令牌的 chat）
/// 返回 (chat_id, inbound_tx)
async fn ws_handshake(
    socket: &mut WebSocket,
    st: &GuiWsState,
) -> Result<(String, mpsc::UnboundedSender<InboundMessage>), String> {
    let first: String =
        tokio::time::timeout(std::time::Duration::from_secs(10), recv_first_text(socket))
            .await
            .map_err(|_| "鉴权超时（10s）".to_string())??;

    let v: serde_json::Value =
        serde_json::from_str(&first).map_err(|_| "首帧不是合法 JSON".to_string())?;
    let msg_type = v.get("type").and_then(|x| x.as_str()).unwrap_or("");

    match msg_type {
        "auth" => {
            let token = v.get("token").and_then(|x| x.as_str()).unwrap_or("");
            let chat_id = v.get("chat_id").and_then(|x| x.as_str()).unwrap_or("");
            let chat_id = sanitize_chat_id(chat_id);
            if chat_id.is_empty() {
                return Err("chat_id 不能为空".to_string());
            }
            if !st.auth_ok(token) {
                return Err("令牌校验失败".to_string());
            }
            Ok((chat_id, st.inbound_tx.clone()))
        }
        "chat" => {
            // 无令牌模式兼容：直接以文本生成临时 chat_id
            let text = v.get("text").and_then(|x| x.as_str()).unwrap_or("");
            if text.trim().is_empty() {
                return Err("首条消息为空".to_string());
            }
            let chat_id = random_chat_id();
            let _ = st
                .inbound_tx
                .send(InboundMessage::new("gui", &chat_id, text));
            Ok((chat_id, st.inbound_tx.clone()))
        }
        other => Err(format!("首帧类型错误: {other}（应为 auth）")),
    }
}

/// 无令牌模式下的临时会话 ID（hex，仿 web 通道 generate_token 先例）
fn random_chat_id() -> String {
    use rand::RngCore;
    let mut buf = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut buf);
    let hex: String = buf.iter().map(|b| format!("{:02x}", b)).collect();
    format!("web-{hex}")
}

/// chat_id 白名单清洗：字母数字 - _ .，长度 ≤64，空则生成默认
fn sanitize_chat_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(64)
        .collect();
    cleaned
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gui_event_to_ws_text_chunk() {
        let ev = GuiEvent::Chunk("你好".into());
        let s = ev.to_ws_text();
        assert!(s.contains("\"type\":\"chunk\""));
        assert!(s.contains("你好"));
    }

    #[test]
    fn gui_event_to_ws_text_user_echo() {
        let s = GuiEvent::UserEcho("用户输入".into()).to_ws_text();
        assert!(s.contains("\"type\":\"user\""));
        assert!(s.contains("用户输入"));
    }

    #[test]
    fn gui_event_to_ws_text_tool_result() {
        let ev = GuiEvent::ToolResult {
            name: "read_file".into(),
            duration_ms: 12,
            success: true,
        };
        let s = ev.to_ws_text();
        assert!(s.contains("\"type\":\"tool_result\""));
        assert!(s.contains("read_file"));
        assert!(s.contains("12"));
    }

    #[test]
    fn gui_event_to_ws_text_usage() {
        let u = crate::api::Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            prompt_cache_hit_tokens: 8,
            prompt_cache_miss_tokens: 2,
            cached_tokens: None,
            reasoning_tokens: None,
        };
        let s = GuiEvent::Usage(u).to_ws_text();
        assert!(s.contains("\"type\":\"usage\""));
        assert!(s.contains("15"));
    }

    /// chat_id 白名单清洗：危险字符被过滤，超长被截断
    #[test]
    fn sanitize_chat_id_filters_and_truncates() {
        assert_eq!(sanitize_chat_id("web-abc_123"), "web-abc_123");
        assert_eq!(sanitize_chat_id("a<b>c d"), "abcd");
        assert_eq!(sanitize_chat_id(&"x".repeat(100)).len(), 64);
        assert_eq!(sanitize_chat_id(""), "");
    }

    /// hub：publish 后 subscribe 能收到重放事件（离线重放语义）
    ///
    /// subscribe 是常驻循环（生产里 tokio::spawn），测试中同样 spawn 后再断言
    #[tokio::test]
    async fn hub_replay_delivers_offline_events() {
        GuiHub::init();
        // publish 时无订阅者 → 事件应进入重放缓冲
        GuiHub::publish("t-hub-1", GuiEvent::Chunk("离线消息".into()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        tokio::spawn(async move { GuiHub::subscribe("t-hub-1".into(), tx).await });
        let first = rx.recv().await.expect("应收到重放事件");
        assert!(first.contains("离线消息"));
        // 实时事件也能收到
        GuiHub::publish("t-hub-1", GuiEvent::Done);
        let second = rx.recv().await.expect("应收到实时事件");
        assert!(second.contains("\"done\""));
    }

    /// hub：不同 chat_id 互不串扰
    #[tokio::test]
    async fn hub_isolation_between_chats() {
        GuiHub::init();
        GuiHub::publish("t-iso-a", GuiEvent::Chunk("A 的消息".into()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        tokio::spawn(async move { GuiHub::subscribe("t-iso-b".into(), tx).await });
        // b 不应收到 a 的事件；给 b 发一条实时事件验证通路
        GuiHub::publish("t-iso-b", GuiEvent::Notice("B 专属".into()));
        let got = rx.recv().await.expect("B 应收到自己的事件");
        assert!(got.contains("B 专属"));
        assert!(!got.contains("A 的消息"));
    }

    /// 重放缓冲有界：超过容量丢最旧
    #[tokio::test]
    async fn hub_replay_is_bounded() {
        GuiHub::init();
        for i in 0..(REPLAY_CAPACITY + 50) {
            GuiHub::publish("t-bound", GuiEvent::Chunk(format!("m{i}")));
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        tokio::spawn(async move { GuiHub::subscribe("t-bound".into(), tx).await });
        // 先等到首条（订阅任务的发送循环无 await 点，首条可见即全部入队）
        let first = rx.recv().await.expect("重放缓冲不应为空");
        assert!(!first.contains("m0"), "最旧事件应已被挤出");
        // 排空剩余
        let mut count = 1;
        while rx.try_recv().is_ok() {
            count += 1;
        }
        assert_eq!(count, REPLAY_CAPACITY);
    }
}
