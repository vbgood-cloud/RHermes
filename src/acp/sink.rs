//! AcpSink — RHermes `EventSink` 事件到 ACP `session/update` 通知的映射层 (D26 P0)。
//!
//! 每个 ACP 会话一个实例，作为 `AgentSession` 的 EventSink：
//! - `on_chunk` → `AgentMessageChunk`
//! - `on_tool_calls` → `ToolCall`（InProgress）
//! - `on_tool_result` → `ToolCallUpdate`（Completed/Failed + 截断输出）
//! - `on_error` → `AgentMessageChunk`（⚠ 前缀文本）
//! - `on_compaction` → `CompactionUpdate`（S3：客户端声明 session.compaction
//!   能力才发送，id `c-{计数}` 会话内唯一，Completed + 摘要文本块）
//! - `on_usage` → `UsageUpdate`（used=本轮 prompt_tokens，size=会话上下文窗口；
//!   窗口未知或 tokens 全 0 时跳过——协议要求 size 必填，不虚构数值）
//!
//! 已知取舍（P0）：`on_tool_result` 只有工具名没有 call_id，按「同名 FIFO」
//! 对齐；并发同名工具的结果可能错位（dispatcher 串行/成批语义下罕见）。
//! `on_typing`/`on_status` 暂不映射（ACP 无对应通知类型）。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use agent_client_protocol::v1::schema::{
    CompactionId, CompactionStatus, CompactionUpdate, ContentBlock, ContentChunk,
    SessionNotification, SessionUpdate, TextContent, ToolCall, ToolCallContent, ToolCallStatus,
    ToolCallUpdate, ToolCallUpdateFields, ToolKind, UsageUpdate,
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
    /// 会话上下文窗口（tokens，取自 `SessionConfig.window_tokens`）：
    /// `UsageUpdate.size` 必填，0 表示配置缺失（此时跳过用量映射）
    context_window: u64,
}

impl AcpSink {
    /// 构造：connection 从请求处理器的参数 clone 而来（ConnectionTo: Clone）；
    /// `compaction_supported` 取 initialize 时客户端声明的 session.compaction 能力
    pub fn new(
        conn: ConnectionTo<Client>,
        session_id: String,
        compaction_supported: bool,
        context_window: u64,
    ) -> Self {
        Self {
            conn,
            session_id,
            pending: Mutex::new(HashMap::new()),
            counter: AtomicU64::new(0),
            compaction_supported,
            context_window,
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

    /// 用量 → `UsageUpdate`：`used` 取本轮请求的 prompt_tokens（实际送入
    /// 模型的上下文规模），`size` 取会话配置的上下文窗口。
    /// 不填 `cost`——缺少可靠单价数据，虚构成本比不报更糟。
    async fn on_usage(&self, usage: &Usage) {
        let Some(update) = usage_update_for(usage, self.context_window) else {
            tracing::debug!("ACP: usage 无有效窗口/token 数据，跳过 UsageUpdate");
            return;
        };
        self.send(SessionUpdate::UsageUpdate(update));
    }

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

/// 计算 UsageUpdate 载荷（纯函数，便于单测）
///
/// 返回 `None` 的情形：
/// - `context_window == 0`（窗口未知，协议要求 `size` 必填）；
/// - `prompt_tokens` 与 `total_tokens` 均为 0（流式响应未携带 usage）。
fn usage_update_for(usage: &Usage, context_window: u64) -> Option<UsageUpdate> {
    if context_window == 0 {
        return None;
    }
    if usage.prompt_tokens == 0 && usage.total_tokens == 0 {
        return None;
    }
    Some(UsageUpdate::new(usage.prompt_tokens as u64, context_window))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(prompt: u32, completion: u32, total: u32) -> Usage {
        Usage {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: total,
            prompt_cache_hit_tokens: 0,
            prompt_cache_miss_tokens: 0,
            cached_tokens: None,
            reasoning_tokens: None,
        }
    }

    /// prompt_tokens 映射为 used，会话窗口映射为 size
    #[test]
    fn usage_update_maps_prompt_tokens_and_window() {
        let u = usage(1234, 56, 1290);
        let update = usage_update_for(&u, 128_000).expect("应有 UsageUpdate");
        assert_eq!(update.used, 1234);
        assert_eq!(update.size, 128_000);
        assert!(update.cost.is_none(), "无单价数据时不得虚构 cost");
    }

    /// 窗口未知（0）→ 跳过，不发送必填字段为 0 的非法载荷
    #[test]
    fn usage_update_skipped_without_window() {
        assert!(usage_update_for(&usage(1000, 10, 1010), 0).is_none());
    }

    /// 流式响应未携带 usage（tokens 全 0）→ 跳过，避免无意义通知
    #[test]
    fn usage_update_skipped_without_tokens() {
        assert!(usage_update_for(&usage(0, 0, 0), 128_000).is_none());
    }
}
