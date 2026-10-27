//! GuiSink — Agent 事件 → GUI WebSocket 推送
//!
//! 与 TuiSink 同级：流式 chunk / 工具卡片 / 用量 / 完成事件
//! 经 GuiHub 广播到连接中的 rhermes-gui 客户端。
//!
//! 思考流剥离：session 层把 reasoning 用 format_thinking_block 注入正文流
//! （TuiSink 能特殊渲染，外部通道必须剪掉），逻辑与 ChannelSink::strip_thinking
//! 保持一致 —— 直接复用其实现，回归样例见 event_sink.rs tests。

use async_trait::async_trait;

use crate::agent::{ChannelSink, EventSink};
use crate::api::{ToolCallData, Usage};

use super::{GuiEvent, GuiHub};

/// GUI 会话事件接收器
pub struct GuiSink {
    chat_id: String,
}

impl GuiSink {
    pub fn new(chat_id: impl Into<String>) -> Self {
        Self {
            chat_id: chat_id.into(),
        }
    }
}

#[async_trait]
impl EventSink for GuiSink {
    async fn on_chunk(&self, text: &str) {
        // 与 ChannelSink 同样剥离思考块（session 层注入的 🤔 **思考过程** / <think>）
        let cleaned = ChannelSink::strip_thinking(text);
        if !cleaned.is_empty() {
            GuiHub::publish(&self.chat_id, GuiEvent::Chunk(cleaned));
        }
    }

    async fn on_tool_calls(&self, calls: &[ToolCallData]) {
        GuiHub::publish(&self.chat_id, GuiEvent::ToolCalls(calls.to_vec()));
    }

    async fn on_tool_result(&self, name: &str, _output: &str, duration_ms: u64, success: bool) {
        GuiHub::publish(
            &self.chat_id,
            GuiEvent::ToolResult {
                name: name.to_string(),
                duration_ms,
                success,
            },
        );
    }

    async fn on_done(&self) {
        GuiHub::publish(&self.chat_id, GuiEvent::Done);
    }

    async fn on_error(&self, error: &str) {
        GuiHub::publish(&self.chat_id, GuiEvent::Error(error.to_string()));
    }

    async fn on_usage(&self, usage: &Usage) {
        GuiHub::publish(&self.chat_id, GuiEvent::Usage(usage.clone()));
    }

    async fn on_typing(&self) {
        // GUI 客户端以 chunk 到达为准，无需 typing 指示
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// strip_thinking 复用自 ChannelSink：思考块必须被剥离
    #[tokio::test]
    async fn gui_sink_strips_thinking_block() {
        GuiHub::init();
        let sample = "🤔 **思考过程** (10字)\n> 内部推理\n\n正文回答。";
        // 通过 publish → hub 重放验证最终事件内容
        let sink = GuiSink::new("t-sink-1");
        sink.on_chunk(sample).await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move { GuiHub::subscribe("t-sink-1".into(), tx).await });
        let got = rx.recv().await.expect("应收到 chunk 事件");
        assert!(got.contains("正文回答。"));
        assert!(!got.contains("思考过程"), "思考块不应到达客户端");
    }
}
