//! AcpSink — RHermes `EventSink` 事件到 ACP `session/update` 通知的映射层 (D26 P0)。
//!
//! 每个 ACP 会话一个实例，作为 `AgentSession` 的 EventSink：
//! - `on_chunk` → `AgentMessageChunk`
//! - `on_tool_calls` → `ToolCall`（InProgress）
//! - `on_tool_result` → `ToolCallUpdate`（Completed/Failed + 截断输出）
//! - `on_error` → `AgentMessageChunk`（⚠ 前缀文本）
//! - `on_compaction` → `CompactionUpdate`（S3：客户端声明 session.compaction
//!   能力才发送，id `c-{计数}` 会话内唯一，Completed + 摘要文本块）
//!
//! 已知取舍（P0）：`on_tool_result` 只有工具名没有 call_id，按「同名 FIFO」
//! 对齐；并发同名工具的结果可能错位（dispatcher 串行/成批语义下罕见）。
//! `on_usage`/`on_typing`/`on_status` P2 再映射。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use agent_client_protocol::v1::schema::{
    CompactionId, CompactionStatus, CompactionUpdate, ContentBlock, ContentChunk,
    SessionNotification, SessionUpdate, TextContent, ToolCall, ToolCallContent, ToolCallStatus,
    ToolCallUpdate, ToolCallUpdateFields, ToolKind,
};
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::Client;
use async_trait::async_trait;

use crate::agent::EventSink;
use crate::api::{ToolCallData, Usage};

/// 工具结果输出透出的最大字符数（超长截头保尾，协议不限制但客户端渲染需要）
const TOOL_OUTPUT_MAX_CHARS: usize = 8000;

/// 事件 → ACP 通知映射层
pub struct AcpSink {
    conn: ConnectionTo<Client>,
    session_id: String,
    /// 工具名 → 未完结的 tool_call_id 队列（FIFO 对齐 on_tool_result）
    pending: Mutex<HashMap<String, VecDeque<String>>>,
    counter: AtomicU64,
    /// 客户端是否声明 `session.compaction` 能力（S3：协议要求客户端声明后
    /// agent 才可发 CompactionUpdate；initialize 时从 ClientCapabilities 捕获）
    compaction_supported: bool,
}

impl AcpSink {
    /// 构造：connection 从请求处理器的参数 clone 而来（ConnectionTo: Clone）；
    /// `compaction_supported` 取 initialize 时客户端声明的 session.compaction 能力
    pub fn new(conn: ConnectionTo<Client>, session_id: String, compaction_supported: bool) -> Self {
        Self {
            conn,
            session_id,
            pending: Mutex::new(HashMap::new()),
            counter: AtomicU64::new(0),
            compaction_supported,
        }
    }

    /// 发送一条 session/update（失败仅记日志——通知是尽力而为语义）
    fn send(&self, update: SessionUpdate) {
        let n = SessionNotification::new(self.session_id.clone(), update);
        if let Err(e) = self.conn.send_notification(n) {
            tracing::warn!("ACP session/update 发送失败: {e}");
        }
    }

    /// 工具名 → ToolKind 分类
    fn kind_for(name: &str) -> ToolKind {
        if name.contains("command") {
            ToolKind::Execute
        } else if name.contains("write") || name.contains("edit") {
            ToolKind::Edit
        } else if name.contains("read") || name.contains("fetch") {
            ToolKind::Read
        } else if name.contains("search") || name.contains("grep") || name.contains("glob") {
            ToolKind::Search
        } else {
            ToolKind::Other
        }
    }
}

#[async_trait]
impl EventSink for AcpSink {
    async fn on_chunk(&self, text: &str) {
        self.send(SessionUpdate::AgentMessageChunk(ContentChunk::new(
            ContentBlock::Text(TextContent::new(text)),
        )));
    }

    async fn on_tool_calls(&self, calls: &[ToolCallData]) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        for call in calls {
            let id = format!("tc-{}", self.counter.fetch_add(1, Ordering::Relaxed));
            pending
                .entry(call.name.clone())
                .or_default()
                .push_back(id.clone());
            // 标题：工具名 + 参数摘要（60 字符）
            let args_head: String = call.arguments.chars().take(60).collect();
            let tc = ToolCall::new(id, format!("{} {}", call.name, args_head))
                .name(call.name.clone())
                .kind(Self::kind_for(&call.name))
                .status(ToolCallStatus::InProgress);
            self.send(SessionUpdate::ToolCall(tc));
        }
    }

    async fn on_tool_result(&self, name: &str, output: &str, _duration_ms: u64, success: bool) {
        // FIFO 取出同名未完结的 call id
        let id = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(name)
            .and_then(|q| q.pop_front());
        let Some(id) = id else {
            tracing::warn!("ACP: on_tool_result 找不到 {name} 的未完结调用，丢弃更新");
            return;
        };
        // 输出截断（头 6000 + 尾 1500）
        let out = if output.chars().count() > TOOL_OUTPUT_MAX_CHARS {
            let head: String = output.chars().take(6000).collect();
            let tail: String = output
                .chars()
                .skip(output.chars().count() - 1500)
                .collect();
            format!("{head}\n…（截断）…\n{tail}")
        } else {
            output.to_string()
        };
        let fields = ToolCallUpdateFields::new()
            .status(if success {
                ToolCallStatus::Completed
            } else {
                ToolCallStatus::Failed
            })
            .content(vec![ToolCallContent::Content(
                agent_client_protocol::v1::schema::Content::new(out),
            )]);
        self.send(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(id, fields)));
    }

    async fn on_done(&self) {}

    async fn on_error(&self, error: &str) {
        self.send(SessionUpdate::AgentMessageChunk(ContentChunk::new(
            ContentBlock::Text(TextContent::new(format!("⚠ {error}\n\n"))),
        )));
    }

    async fn on_usage(&self, _usage: &Usage) {}

    /// S3：上下文折叠完成 → `CompactionUpdate`（Completed + 摘要文本块）。
    /// compaction_id 会话内唯一（`c-{计数}`）；客户端未声明 session.compaction
    /// 能力时不发送（协议 MUST 约束），其余情形尽力而为语义同其他通知
    async fn on_compaction(&self, summary: &str) {
        if !self.compaction_supported {
            tracing::debug!("ACP: 客户端未声明 session.compaction，跳过 CompactionUpdate");
            return;
        }
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let update = CompactionUpdate::new(
            CompactionId::new(format!("c-{n}")),
            CompactionStatus::Completed,
        )
        .summary(vec![ContentBlock::Text(TextContent::new(summary))]);
        self.send(SessionUpdate::CompactionUpdate(update));
    }
}
