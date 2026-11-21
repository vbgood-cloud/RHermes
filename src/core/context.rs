//! RHermes 三段式 Context 架构
//!
//! 这是 Reasonix 省 Token 的核心设计 —— 围绕 DeepSeek prefix cache
//! 的 byte 级稳定性需求构建。
//!
//! ## 三区设计
//!
//! ```text
//! ┌─────────────────────────────────────────┐
//! │  IMMUTABLE PREFIX                       │  ← session 内固定不变
//! │  system + tool_specs + few_shots        │  ← 缓存命中候选
//! ├─────────────────────────────────────────┤
//! │  APPEND-ONLY LOG                        │  ← 单调递增
//! │  [assistant][tool][assistant]...        │  ← 保留之前轮次的前缀
//! ├─────────────────────────────────────────┤
//! │  VOLATILE SCRATCH                       │  ← 每轮重置
//! │  思考/计划/临时状态                      │  ← 不发送到上游
//! └─────────────────────────────────────────┘
//! ```
//!
//! ## 三条不变式
//! 1. Prefix 一次计算 —— session 建立时计算、哈希、锁定，不再改动
//! 2. Log 只追加 —— 按顺序序列化，不重写任何已有条目
//! 3. Scratch 蒸馏后才能进入 Log —— 摘要压缩后追加

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::core::PrefixCacheManager;
use crate::tui::Role;

/// Context window 压缩阈值比例（达到 80% 时触发）
const COMPACT_RATIO: f64 = 0.8;
/// 压缩时保留的尾部原始 token 数
const TAIL_BUDGET_TOKENS: usize = 16384;
/// 至少保留的最近消息条数
const MIN_RECENT_KEEP: usize = 2;

// ---------------------------------------------------------------------------
// 消息类型（复用 tui::Message 的序列化版本）
// ---------------------------------------------------------------------------

/// assistant 工具调用轮的 tool_calls 数组元素（context 层存储格式）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContextToolCall {
    /// 工具调用 id（与 role=tool 结果消息的 tool_call_id 对齐）
    pub id: String,
    /// 工具名
    pub name: String,
    /// 参数 JSON 字符串
    pub arguments: String,
}

/// OpenAI 兼容的 tool_calls 数组元素（请求序列化格式）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiToolCall {
    pub id: String,
    /// OpenAI 字段名为 `type`，固定 "function"
    #[serde(rename = "type")]
    pub call_type: String,
    pub function: ApiToolCallFunction,
}

/// OpenAI 兼容的 function 对象
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiToolCallFunction {
    pub name: String,
    pub arguments: String,
}

impl From<ContextToolCall> for ApiToolCall {
    fn from(c: ContextToolCall) -> Self {
        ApiToolCall {
            id: c.id,
            call_type: "function".to_string(),
            function: ApiToolCallFunction {
                name: c.name,
                arguments: c.arguments,
            },
        }
    }
}

/// API 兼容的消息格式
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiMessage {
    pub role: String, // "system" | "user" | "assistant" | "tool"
    pub content: String,
    /// assistant 工具调用轮附带的 tool_calls（OpenAI 标准，None 时不出现在 JSON）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ApiToolCall>>,
    /// role=tool 消息的对齐 id（OpenAI 标准，None 时不出现在 JSON）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl From<ApiMessage> for Message {
    fn from(msg: ApiMessage) -> Self {
        Message {
            role: match msg.role.as_str() {
                "system" => Role::System,
                "user" => Role::User,
                "assistant" => Role::Assistant,
                // role=tool 的结果消息在 context 内部以 User 角色承载（与旧模拟文本一致）
                "tool" => Role::User,
                _ => Role::System,
            },
            content: msg.content,
            tool_calls: msg.tool_calls.map(|calls| {
                calls
                    .into_iter()
                    .map(|c| ContextToolCall {
                        id: c.id,
                        name: c.function.name,
                        arguments: c.function.arguments,
                    })
                    .collect()
            }),
            tool_call_id: msg.tool_call_id,
        }
    }
}

impl From<Message> for ApiMessage {
    fn from(msg: Message) -> Self {
        ApiMessage {
            // 工具结果消息（tool_call_id 有值）→ OpenAI 标准 role=tool
            role: if msg.tool_call_id.is_some() {
                "tool".into()
            } else {
                match msg.role {
                    Role::User => "user".into(),
                    Role::Assistant => "assistant".into(),
                    Role::System => "system".into(),
                }
            },
            content: msg.content,
            tool_calls: msg.tool_calls.map(|calls| {
                calls.into_iter().map(ApiToolCall::from).collect()
            }),
            tool_call_id: msg.tool_call_id,
        }
    }
}

// ---------------------------------------------------------------------------
// 三段式 Context
// ---------------------------------------------------------------------------

/// 三段式 Context 架构
///
/// `Arc<[u8]>` 确保了 prefix 在多处共享时的字节级稳定性 ——
/// 没有 V8 GC 移动内存的干扰，指针固定不变。
#[derive(Debug, Clone)]
pub struct Context {
    /// Prefix Cache 管理器（管理三层前缀）
    prefix_mgr: PrefixCacheManager,

    /// Session 内不可变的 byte 前缀（三层的冻结结果）
    immutable_prefix: Arc<[u8]>,

    /// 只追加的对话日志（序列化后的 bytes）
    append_only_log: Vec<u8>,

    /// 每轮重置的 Scratch 空间
    scratch: Vec<Message>,

    /// 系统提示词（layer1 原始文本，用于 set_system_prompt 热更新）
    system_prompt: String,
}

impl Context {
    /// 创建新的 Context
    ///
    /// `system_prompt` 作为 stable 层，
    /// 之后可以通过 `extend_prefix` 添加 context 层和 volatile 层，
    /// 所有层在 session 启动时一次性注入，后续不再修改 prefix。
    pub fn new(system_prompt: impl Into<String>) -> Self {
        let system_prompt: String = system_prompt.into();
        let mut prefix_mgr = PrefixCacheManager::new(&system_prompt);
        let immutable_prefix = prefix_mgr.freeze();
        Self {
            prefix_mgr,
            immutable_prefix,
            append_only_log: Vec::new(),
            scratch: Vec::new(),
            system_prompt,
        }
    }

    /// 扩展 Immutable Prefix（例如添加 tool specs / few shots / volatile 层）
    /// 必须在任何消息追加之前调用
    ///
    /// 追加的内容并入 layer3（volatile）文本后**重新冻结**，以保证
    /// `immutable_prefix` 始终是合法的 system 消息 JSON —— 早期实现直接往
    /// 冻结 bytes 尾部拼接裸文本，会产出非法 JSON。
    pub fn extend_prefix(&mut self, extra: impl AsRef<[u8]>) {
        let extra_str = String::from_utf8_lossy(extra.as_ref()).to_string();
        if extra_str.is_empty() {
            return;
        }
        let layer3 = format!("{}{}", self.prefix_mgr.layer3(), extra_str);
        self.prefix_mgr.set_layer3(layer3);
        self.immutable_prefix = self.prefix_mgr.freeze();
    }

    /// 追加一条消息到 Log（只追加，不重写）
    pub fn push_to_log(&mut self, msg: Message) {
        let serialized = Self::serialize_message(&msg);
        self.append_only_log.extend_from_slice(&serialized);
        // 同时追加到 scratch 以保持 all_messages() 可用
        self.scratch.push(msg);
    }

    /// 追加消息到 Scratch（每轮重置）
    pub fn push_to_scratch(&mut self, msg: Message) {
        self.scratch.push(msg);
    }

    /// 清空 Scratch
    pub fn clear_scratch(&mut self) {
        self.scratch.clear();
    }

    /// 将 Scratch 中的消息蒸馏后追加到 Log
    pub fn distill_scratch_to_log(&mut self) {
        let scratch_msgs: Vec<Message> = self.scratch.drain(..).collect();
        for msg in &scratch_msgs {
            // 直接追加到 append_only_log，避免 push_to_log 回写 scratch
            let serialized = Self::serialize_message(msg);
            self.append_only_log.extend_from_slice(&serialized);
        }
        // 消息放回 scratch（all_messages() 依赖它）
        self.scratch.extend(scratch_msgs);
    }

    /// 构建发送到 API 的完整请求 body（不含 scratch）
    /// 返回序列化后的 JSON bytes
    pub fn build_request_body(&self) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&self.immutable_prefix);
        body.extend_from_slice(&self.append_only_log);
        body
    }

    /// 估算当前上下文的 token 数（prefix + log，中英文混合按 ~2 bytes/token）
    ///
    /// 实时按真实字节长度计算，**不做缓存** —— 早期实现把结果缓存在
    /// `approx_tokens` 字段里，而唯一写入该字段的 `build_request_body`
    /// 从未在生产路径被调用，导致 `needs_compress` 恒为 false、压缩逻辑
    /// 永不触发。
    pub fn estimated_tokens(&self) -> usize {
        (self.immutable_prefix.len() + self.append_only_log.len()) / 2
    }

    /// 检查是否需要压缩
    /// `ratio` 为 0.0~1.0 的阈值比例（如 0.8 表示 80%）
    pub fn needs_compress(&self, context_window: usize, ratio: f64) -> bool {
        self.estimated_tokens() > (context_window as f64 * ratio) as usize
            && self.scratch.len() > MIN_RECENT_KEEP
    }

    /// 压缩历史消息：将中间消息替换为摘要，保留最近的 tail
    /// `ratio` 为 0.0~1.0 的阈值比例（如 0.8 表示 80%）
    /// `summarizer` 接收历史文本，返回摘要字符串
    pub fn compress<F>(&mut self, context_window: usize, ratio: f64, summarizer: F)
    where
        F: FnOnce(&str) -> String,
    {
        if !self.needs_compress(context_window, ratio) {
            return;
        }
        // 分离消息：scratch 中的消息（system 层由 all_messages() 单独注入，不在此处）
        let all_msgs: Vec<Message> = self.scratch.drain(..).collect();
        let mut keep: Vec<Message> = Vec::new();
        let mut history_msgs: Vec<Message> = Vec::new();
        let mut recent_msgs: Vec<Message> = Vec::new();

        // 从后往前分配：保留足够的尾部消息
        let mut tail_bytes = 0;
        let tail_limit = TAIL_BUDGET_TOKENS * 2; // bytes
        for msg in all_msgs.iter().rev() {
            let msg_bytes = msg.content.len() + 50; // 粗略
            if tail_bytes + msg_bytes <= tail_limit && recent_msgs.len() < 20 {
                recent_msgs.push(msg.clone());
                tail_bytes += msg_bytes;
            } else {
                history_msgs.push(msg.clone());
            }
        }
        recent_msgs.reverse();
        history_msgs.reverse();

        if history_msgs.is_empty() {
            // 不需要压缩
            self.scratch = all_msgs;
            return;
        }

        // 对中间历史消息生成结构化 6 段式摘要
        let history_text: String = history_msgs
            .iter()
            .map(|m| {
                format!(
                    "{}: {}",
                    if m.tool_call_id.is_some() {
                        // 工具结果消息（序列化为 role=tool）
                        "工具结果"
                    } else {
                        match m.role {
                            crate::tui::Role::User => "用户",
                            crate::tui::Role::Assistant => "AI",
                            crate::tui::Role::System => "系统",
                        }
                    },
                    m.content
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let summary = summarizer(&history_text);

        // 重建 scratch：keep + 结构化摘要 + recent
        keep.push(Message::new(
            crate::tui::Role::System,
            format!(
                "【历史摘要】以下为中间 {} 条对话的结构化摘要：

## Goal
{}
## Decisions & rationale
{}
## Files & code
{}
## Commands & outcomes
{}
## Errors & fixes
{}
## Pending & next step
{}",
                history_msgs.len(),
                extract_section(&summary, "Goal"),
                extract_section(&summary, "Decisions"),
                extract_section(&summary, "Files"),
                extract_section(&summary, "Commands"),
                extract_section(&summary, "Errors"),
                extract_section(&summary, "Pending"),
            ),
        ));
        keep.extend(recent_msgs);
        self.scratch = keep;

        // 重建 append_only_log
        self.append_only_log.clear();
        for msg in &self.scratch {
            let serialized = Self::serialize_message(msg);
            self.append_only_log.extend_from_slice(&serialized);
        }
    }

    /// 获取所有消息（用于构建 ChatRequest）
    ///
    /// 发射前做 **tool_calls 配对净化**（防 API 400）：
    /// - assistant 消息的 tool_calls 中任一 id 缺少配对的 tool 结果消息
    ///   → 发射时剥离该 tool_calls（保留 content 原样发射）
    /// - tool 结果消息的 tool_call_id 不存在于任何 assistant tool_calls 声明中
    ///   → 降级为 user 消息原文发射（即旧行为的模拟文本）
    ///
    /// 背景：`compress()` 按内容长度切分保留段，可能把
    /// assistant(tool_calls) 与对应 tool 结果拆进不同段，产生孤儿；
    /// OpenAI 兼容 API 对悬挂的 tool_call_id 会直接返回 400。
    pub fn get_messages(&self) -> Vec<crate::api::ApiMessage> {
        let all = self.all_messages();

        // 第一遍：集合统计 —— 声明过的 tool_call id 与已配对的 id
        let mut declared: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut answered: std::collections::HashSet<String> = std::collections::HashSet::new();
        for msg in &all {
            if let Some(calls) = &msg.tool_calls {
                for c in calls {
                    declared.insert(c.id.clone());
                }
            }
            if let Some(id) = &msg.tool_call_id {
                if declared.contains(id) {
                    answered.insert(id.clone());
                }
            }
        }

        // 第二遍：构建发射消息，按配对情况净化
        let mut msgs = Vec::new();
        for msg in &all {
            let role = if msg.tool_call_id.is_some() {
                "tool"
            } else {
                match msg.role {
                    crate::tui::Role::User => "user",
                    crate::tui::Role::Assistant => "assistant",
                    crate::tui::Role::System => "system",
                }
            };
            // 孤立 tool 结果（无 assistant 声明来源）→ 降级为 user 原文
            let role = if role == "tool"
                && msg
                    .tool_call_id
                    .as_ref()
                    .map(|id| !answered.contains(id))
                    .unwrap_or(false)
            {
                "user"
            } else {
                role
            };
            // assistant 的 tool_calls 任一 id 未被回应 → 剥离 tool_calls
            let tool_calls = msg.tool_calls.as_ref().map(|calls| {
                calls
                    .iter()
                    .filter(|c| answered.contains(&c.id))
                    .cloned()
                    .collect::<Vec<_>>()
            });
            let tool_calls = match tool_calls {
                Some(calls) if calls.is_empty() => None,
                other => other,
            };
            msgs.push(crate::api::ApiMessage {
                role: role.to_string(),
                content: msg.content.clone(),
                tool_calls: tool_calls.map(|calls| {
                    calls.into_iter().map(ApiToolCall::from).collect()
                }),
                tool_call_id: if role == "tool" {
                    msg.tool_call_id.clone()
                } else {
                    // 降级为 user 的消息不能携带 tool_call_id
                    None
                },
            });
        }
        msgs
    }

    /// 获取所有消息的只读引用
    pub fn messages(&self) -> &[Message] {
        &self.scratch
    }

    /// 获取 immutable prefix 的字节长度
    pub fn prefix_len(&self) -> usize {
        self.immutable_prefix.len()
    }

    /// 获取 log 的字节长度
    pub fn log_len(&self) -> usize {
        self.append_only_log.len()
    }

    /// 获取 scratch 中的消息数
    pub fn scratch_count(&self) -> usize {
        self.scratch.len()
    }

    /// 获取系统提示词文本
    pub fn system_prompt(&self) -> &str {
        &self.system_prompt
    }

    /// 热更新系统提示词（如知识库学习模式切换）
    ///
    /// 重建三层 prefix 并重新冻结。已有的对话日志保留。
    /// 注意：这会使 DeepSeek prefix cache 失效，应仅在模式切换时调用。
    pub fn set_system_prompt(&mut self, prompt: impl Into<String>) {
        self.system_prompt = prompt.into();
        // 用新的 system_prompt 重建 layer1，保留原 layer2/layer3
        let layer2 = self.prefix_mgr.layer2().to_string();
        let layer3 = self.prefix_mgr.layer3().to_string();
        self.prefix_mgr = PrefixCacheManager::new(&self.system_prompt);
        self.prefix_mgr.set_layer2(layer2);
        self.prefix_mgr.set_layer3(layer3);
        self.immutable_prefix = self.prefix_mgr.freeze();
    }

    /// 返回完整的消息列表（用于显示与构建请求）
    ///
    /// 首条是完整的 Immutable Prefix（layer1 + layer2 + layer3）作为 system 消息
    /// —— 必须用 `full_system_prompt()` 而非 `system_prompt`，否则通过
    /// `extend_prefix` 注入的 volatile 层（时间/画像/项目上下文）永远不会
    /// 到达模型请求体。
    pub fn all_messages(&self) -> Vec<Message> {
        let mut msgs = Vec::new();
        msgs.push(Message {
            role: Role::System,
            content: self.prefix_mgr.full_system_prompt(),
            tool_calls: None,
            tool_call_id: None,
        });
        // scratch 中的消息
        msgs.extend(self.scratch.clone());
        msgs
    }

    // ---- 序列化辅助 ----

    /// 将系统消息序列化为统一的请求格式
    fn serialize_system(content: &str) -> Vec<u8> {
        let msg = serde_json::json!({
            "role": "system",
            "content": content,
        });
        serde_json::to_vec(&msg).unwrap()
    }

    /// 将消息序列化为统一的请求格式
    ///
    /// 工具轮字段按 OpenAI 标准序列化：
    /// - tool_call_id 有值 → role 固定为 "tool"
    /// - tool_calls → `[{"id","type":"function","function":{"name","arguments"}}]`
    fn serialize_message(msg: &Message) -> Vec<u8> {
        let role_str = if msg.tool_call_id.is_some() {
            "tool"
        } else {
            match msg.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::System => "system",
            }
        };
        let mut msg_json = serde_json::json!({
            "role": role_str,
            "content": msg.content,
        });
        if let Some(calls) = &msg.tool_calls {
            msg_json["tool_calls"] = serde_json::json!(calls
                .iter()
                .map(|c| serde_json::json!({
                    "id": c.id,
                    "type": "function",
                    "function": { "name": c.name, "arguments": c.arguments },
                }))
                .collect::<Vec<_>>());
        }
        if let Some(id) = &msg.tool_call_id {
            msg_json["tool_call_id"] = serde_json::json!(id);
        }
        // 每条消息前加逗号，保持 JSON array 格式
        let mut bytes = b",".to_vec();
        bytes.extend_from_slice(&serde_json::to_vec(&msg_json).unwrap());
        bytes
    }
}

// ---------------------------------------------------------------------------
// Message（复用 tui::Message，避免循环依赖）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    /// assistant 工具调用轮的 tool_calls（OpenAI 标准；serde 缺省 None 保旧文件兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ContextToolCall>>,
    /// tool 结果消息的对齐 id（有值时序列化/发射为 role=tool）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    /// 构造 assistant 工具调用轮消息（OpenAI: role=assistant + tool_calls）
    ///
    /// `content` 通常为空字符串（DeepSeek 工具轮一般不产出正文）
    pub fn assistant_with_tool_calls(
        content: impl Into<String>,
        tool_calls: Vec<ContextToolCall>,
    ) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            tool_calls: Some(tool_calls),
            tool_call_id: None,
        }
    }

    /// 构造工具结果消息（OpenAI: role=tool + tool_call_id）
    ///
    /// context 内部 role 存 User（与旧模拟文本一致，摘要标注时按
    /// tool_call_id 识别为"工具结果"），发射层转为 role=tool
    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            tool_calls: None,
            tool_call_id: Some(call_id.into()),
        }
    }
}

// ---------------------------------------------------------------------------
// 辅助函数
// ---------------------------------------------------------------------------

/// 从结构化摘要中提取指定章节的内容
fn extract_section(summary: &str, section: &str) -> String {
    let prefix = format!("## {section}");
    if let Some(start) = summary.find(&prefix) {
        let from = start + prefix.len();
        let rest = &summary[from..];
        // 找到下一个 ## 或结尾
        if let Some(end) = rest.find("\n## ") {
            rest[..end].trim().to_string()
        } else {
            rest.trim().to_string()
        }
    } else {
        String::new()
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::Role;

    #[test]
    fn test_context_new() {
        let ctx = Context::new("You are a helpful assistant.");
        assert!(ctx.prefix_len() > 0);
        assert_eq!(ctx.log_len(), 0);
        assert_eq!(ctx.scratch_count(), 0);
    }

    #[test]
    fn test_context_push_to_log_increases_size() {
        let mut ctx = Context::new("system prompt");
        let before = ctx.log_len();

        ctx.push_to_log(Message::new(Role::User, "hello"));
        assert!(ctx.log_len() > before);
    }

    #[test]
    fn test_context_prefix_unchanged_after_log_push() {
        let mut ctx = Context::new("system prompt");
        let prefix_before = ctx.prefix_len();

        ctx.push_to_log(Message::new(Role::User, "hello"));
        ctx.push_to_log(Message::new(Role::Assistant, "world"));

        // prefix 在 log 追加后不变
        assert_eq!(ctx.prefix_len(), prefix_before);
    }

    #[test]
    fn test_context_scratch_isolated() {
        let mut ctx = Context::new("prompt");
        ctx.push_to_scratch(Message::new(Role::Assistant, "thinking..."));
        assert_eq!(ctx.scratch_count(), 1);
        assert_eq!(ctx.log_len(), 0); // scratch 不影响 log
    }

    #[test]
    fn test_context_clear_scratch() {
        let mut ctx = Context::new("prompt");
        ctx.push_to_scratch(Message::new(Role::Assistant, "thinking..."));
        ctx.clear_scratch();
        assert_eq!(ctx.scratch_count(), 0);
    }

    #[test]
    fn test_context_distill_scratch_to_log() {
        let mut ctx = Context::new("prompt");
        ctx.push_to_scratch(Message::new(Role::Assistant, "result"));
        assert_eq!(ctx.scratch_count(), 1);

        ctx.distill_scratch_to_log();
        // scratch 保留（all_messages() 依赖它），日志长度增加
        assert_eq!(ctx.scratch_count(), 1);
        assert!(ctx.log_len() > 0);
    }

    #[test]
    fn test_context_extend_prefix() {
        let mut ctx = Context::new("system prompt");
        let len_before = ctx.prefix_len();

        ctx.extend_prefix(b"\n--- tool spec ---");
        assert!(ctx.prefix_len() > len_before);
    }

    #[test]
    fn test_context_build_request_includes_prefix_and_log() {
        let mut ctx = Context::new("system prompt");
        ctx.push_to_log(Message::new(Role::User, "hello"));

        let body = ctx.build_request_body();
        assert!(body.len() >= ctx.prefix_len());
        assert!(body.len() >= ctx.log_len());
        // body = prefix + log
        assert_eq!(body.len(), ctx.prefix_len() + ctx.log_len());
        drop(body); // 释放临时借用
    }

    #[test]
    fn test_context_multiple_rounds_prefix_stable() {
        // 模拟多轮对话，验证 prefix 始终不变
        let mut ctx = Context::new("system prompt");
        let prefix = ctx.prefix_len();

        // round 1
        ctx.push_to_log(Message::new(Role::User, "q1"));
        ctx.push_to_log(Message::new(Role::Assistant, "a1"));
        assert_eq!(ctx.prefix_len(), prefix);

        // round 2
        ctx.push_to_log(Message::new(Role::User, "q2"));
        ctx.push_to_log(Message::new(Role::Assistant, "a2"));
        assert_eq!(ctx.prefix_len(), prefix);
    }

    #[test]
    fn test_api_message_conversion() {
        let msg = Message::new(Role::User, "hello");
        let api_msg: ApiMessage = msg.clone().into();
        assert_eq!(api_msg.role, "user");
        assert_eq!(api_msg.content, "hello");

        let back: Message = api_msg.into();
        assert_eq!(back.role, Role::User);
        assert_eq!(back.content, "hello");
    }

    #[test]
    fn test_serialize_message_format() {
        let msg = Message::new(Role::User, "test");
        let bytes = Context::serialize_message(&msg);
        let json_str = String::from_utf8_lossy(&bytes);
        // 应该以逗号开头，且包含角色和内容
        assert!(json_str.starts_with(','));
        assert!(json_str.contains("\"role\":\"user\""));
        assert!(json_str.contains("\"content\":\"test\""));
    }

    // ---- 压缩触发回归 ----
    //
    // 早期实现把 token 估算缓存在 approx_tokens 字段，唯一写入点
    // build_request_body 从未在生产路径被调用 ⇒ needs_compress 恒 false
    // ⇒ 压缩逻辑永不触发。以下用例锁定修复后行为。

    #[test]
    fn test_estimated_tokens_grows_with_log() {
        let mut ctx = Context::new("system prompt");
        let t0 = ctx.estimated_tokens();
        assert!(t0 > 0, "prefix 本身应贡献 token");

        ctx.push_to_log(Message::new(Role::User, "hello"));
        let t1 = ctx.estimated_tokens();
        assert!(t1 > t0, "追加消息后估算 token 必须增长（原实现恒为 0）");
    }

    #[test]
    fn test_needs_compress_triggers_after_threshold() {
        let mut ctx = Context::new("system prompt");
        for i in 0..50 {
            ctx.push_to_log(Message::new(
                Role::User,
                format!("消息{i} {}", "x".repeat(200)),
            ));
        }
        // 2000 token 窗口 / 50% 阈值 ⇒ 必然触发
        assert!(
            ctx.needs_compress(2000, 0.5),
            "超过阈值后 needs_compress 必须为 true（压缩链路曾是死代码）"
        );
    }

    #[test]
    fn test_needs_compress_respects_min_recent_keep() {
        let mut ctx = Context::new("system prompt");
        ctx.push_to_log(Message::new(Role::User, &"x".repeat(10_000)));
        // scratch 消息数不足 MIN_RECENT_KEEP 时不压缩
        assert!(!ctx.needs_compress(100, 0.5));
    }

    #[test]
    fn test_compress_shrinks_log_and_keeps_summary() {
        let mut ctx = Context::new("system prompt");
        for i in 0..60 {
            ctx.push_to_log(Message::new(
                Role::User,
                format!("第{i}条消息 {}", "内容".repeat(500)),
            ));
        }
        let before = ctx.log_len();
        assert!(ctx.needs_compress(4000, 0.5));

        ctx.compress(4000, 0.5, |_| {
            "## Goal\n测试目标\n## Pending\n下一步".to_string()
        });

        assert!(
            ctx.log_len() < before,
            "压缩后 log 必须变小: {} -> {}",
            before,
            ctx.log_len()
        );
        // 摘要应落在 scratch 中
        assert!(
            ctx.all_messages()
                .iter()
                .any(|m| m.content.contains("历史摘要"))
        );
    }

    #[test]
    fn test_compress_does_not_duplicate_messages() {
        let mut ctx = Context::new("system prompt");
        for i in 0..60 {
            ctx.push_to_log(Message::new(
                Role::User,
                format!("msg{i} {}", "y".repeat(500)),
            ));
        }
        ctx.compress(4000, 0.5, |_| "## Goal\ng".to_string());
        // 压缩后 scratch 中不应出现重复内容（早期 keep.push(first) 会重复一条）
        let msgs = ctx.all_messages();
        let mut seen = std::collections::HashSet::new();
        for m in msgs.iter().skip(1) {
            let key = m.content.clone();
            assert!(seen.insert(key), "压缩后出现重复消息");
        }
    }

    // ---- volatile 层进入请求体回归 ----

    #[test]
    fn test_extend_prefix_text_reaches_messages() {
        let mut ctx = Context::new("system prompt");
        ctx.extend_prefix("\n[VOLATILE] 时间: 2026-10-04".as_bytes());
        let msgs = ctx.get_messages();
        assert_eq!(msgs[0].role, "system");
        assert!(
            msgs[0].content.contains("VOLATILE"),
            "extend_prefix 注入的 volatile 层必须到达请求体（原实现永不发送）"
        );
    }

    #[test]
    fn test_extend_prefix_keeps_prefix_valid_json() {
        let mut ctx = Context::new("system prompt");
        ctx.extend_prefix(b"\nlayer3 text");
        let body = ctx.build_request_body();
        let json_str = String::from_utf8_lossy(&body);
        // prefix 段必须是合法 JSON —— 早期实现直接往冻结 bytes 尾部拼裸文本
        assert!(
            json_str.starts_with('{') && json_str.contains("\"role\":\"system\""),
            "prefix 必须是合法 system 消息 JSON: {json_str}"
        );
        serde_json::from_str::<serde_json::Value>(&json_str)
            .unwrap_or_else(|e| panic!("prefix JSON 非法: {e} / {json_str}"));
    }

    #[test]
    fn test_extend_prefix_empty_is_noop() {
        let mut ctx = Context::new("system prompt");
        let before = ctx.prefix_len();
        ctx.extend_prefix(b"");
        assert_eq!(ctx.prefix_len(), before);
    }

    #[test]
    fn test_set_system_prompt_preserves_volatile_layer() {
        let mut ctx = Context::new("original");
        ctx.extend_prefix(b"\nvolatile-keep-me");
        ctx.set_system_prompt("switched");
        let msgs = ctx.get_messages();
        assert!(msgs[0].content.contains("switched"));
        assert!(
            msgs[0].content.contains("volatile-keep-me"),
            "模式切换时 volatile 层不应丢失"
        );
    }

    #[test]
    fn test_all_messages_has_no_leading_duplicate_system() {
        let mut ctx = Context::new("sys");
        ctx.push_to_log(Message::new(Role::User, "q1"));
        let msgs = ctx.all_messages();
        assert_eq!(msgs.len(), 2, "应为 1 条 system + 1 条用户消息");
        assert_eq!(msgs[0].role, Role::System);
        assert_eq!(msgs[1].role, Role::User);
    }

    // ---- 工具轮进 context（OpenAI assistant+tool_calls / role=tool 标准）----

    /// 校验发射消息集无悬挂工具引用：
    /// - 每条 role=tool 消息的 tool_call_id 必须有 assistant tool_calls 声明来源
    /// - 每个 assistant tool_calls 声明的 id 必须有配对的 tool 结果消息
    fn assert_no_dangling_tool_refs(msgs: &[ApiMessage]) {
        let mut declared: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut answered: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for m in msgs {
            if let Some(calls) = &m.tool_calls {
                for c in calls {
                    declared.insert(c.id.as_str());
                }
            }
            if let Some(id) = &m.tool_call_id {
                assert!(
                    declared.contains(id.as_str()),
                    "孤立 tool 消息（id={id} 无 assistant 声明来源）——会被 API 400"
                );
                answered.insert(id.as_str());
            }
        }
        for m in msgs {
            if let Some(calls) = &m.tool_calls {
                for c in calls {
                    assert!(
                        answered.contains(c.id.as_str()),
                        "assistant tool_calls 的 id={} 缺少配对 tool 结果——会被 API 400",
                        c.id
                    );
                }
            }
        }
    }

    #[test]
    fn test_tool_round_get_messages_openai_format() {
        // 完整工具轮：user → assistant(tool_calls) → tool 结果 → assistant 总结
        let mut ctx = Context::new("sys");
        ctx.push_to_log(Message::new(Role::User, "查一下北京天气"));
        ctx.push_to_log(Message::assistant_with_tool_calls(
            "",
            vec![ContextToolCall {
                id: "call_001".into(),
                name: "get_weather".into(),
                arguments: "{\"city\":\"北京\"}".into(),
            }],
        ));
        ctx.push_to_log(Message::tool_result(
            "call_001",
            "工具「get_weather」执行成功 (120ms):\n晴，25°C",
        ));
        ctx.push_to_log(Message::new(Role::Assistant, "北京今天晴，25 度。"));

        let msgs = ctx.get_messages();
        // 首条 system + 4 条对话
        assert_eq!(msgs.len(), 5);
        assert_eq!(msgs[0].role, "system");
        assert_eq!(msgs[1].role, "user");
        assert_eq!(msgs[2].role, "assistant");
        assert_eq!(msgs[3].role, "tool");
        assert_eq!(msgs[4].role, "assistant");

        // tool_calls 数组（OpenAI 标准嵌套结构）
        let calls = msgs[2].tool_calls.as_ref().expect("assistant 应携带 tool_calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_001");
        assert_eq!(calls[0].call_type, "function");
        assert_eq!(calls[0].function.name, "get_weather");
        assert_eq!(calls[0].function.arguments, "{\"city\":\"北京\"}");

        // tool 消息的 tool_call_id 与声明对齐
        assert_eq!(msgs[3].tool_call_id.as_deref(), Some("call_001"));

        // 序列化为 ChatRequest JSON 时含标准字段
        let json = serde_json::to_string(&msgs).unwrap();
        assert!(json.contains("\"tool_calls\""));
        assert!(json.contains("\"type\":\"function\""));
        assert!(json.contains("\"tool_call_id\":\"call_001\""));
        assert!(json.contains("\"role\":\"tool\""));

        assert_no_dangling_tool_refs(&msgs);
    }

    #[test]
    fn test_serialize_message_tool_fields() {
        // 工具结果消息序列化：role=tool + tool_call_id
        let tr = Message::tool_result("call_9", "结果内容");
        let bytes = Context::serialize_message(&tr);
        let s = String::from_utf8_lossy(&bytes);
        assert!(s.contains("\"role\":\"tool\""));
        assert!(s.contains("\"tool_call_id\":\"call_9\""));
        assert!(s.contains("\"content\":\"结果内容\""));

        // assistant 工具调用轮序列化：tool_calls 数组（OpenAI 格式）
        let at = Message::assistant_with_tool_calls(
            "",
            vec![ContextToolCall {
                id: "call_8".into(),
                name: "read_file".into(),
                arguments: "{\"path\":\"a.txt\"}".into(),
            }],
        );
        let bytes = Context::serialize_message(&at);
        let s = String::from_utf8_lossy(&bytes);
        assert!(s.contains("\"role\":\"assistant\""));
        assert!(s.contains("\"tool_calls\":[{"));
        assert!(s.contains("\"type\":\"function\""));
        assert!(s.contains("\"name\":\"read_file\""));
    }

    #[test]
    fn test_message_old_json_deserialize_compat() {
        // 旧格式会话文件（无 tool_calls/tool_call_id 字段）反序列化不炸
        let old = r#"{"role":"User","content":"旧消息"}"#;
        let msg: Message = serde_json::from_str(old).expect("旧 JSON 必须可反序列化");
        assert_eq!(msg.role, Role::User);
        assert_eq!(msg.content, "旧消息");
        assert!(msg.tool_calls.is_none());
        assert!(msg.tool_call_id.is_none());

        // 序列化回写时新字段为 None 不出现在 JSON（保持旧格式字节稳定，保前缀缓存）
        let back = serde_json::to_string(&msg).unwrap();
        assert_eq!(back, r#"{"role":"User","content":"旧消息"}"#);
    }

    #[test]
    fn test_api_message_old_json_compat() {
        // 旧 ApiMessage JSON（仅 role+content）反序列化 OK
        let old = r#"{"role":"user","content":"hi"}"#;
        let m: ApiMessage = serde_json::from_str(old).expect("旧 ApiMessage JSON 必须兼容");
        assert_eq!(m.role, "user");
        assert_eq!(m.content, "hi");
        assert!(m.tool_calls.is_none());
        assert!(m.tool_call_id.is_none());
        // 序列化不携带新字段（None skip）
        let s = serde_json::to_string(&m).unwrap();
        assert!(!s.contains("tool_calls"));
        assert!(!s.contains("tool_call_id"));
    }

    #[test]
    fn test_get_messages_sanitizes_orphan_tool_round() {
        // 场景一：assistant 带 tool_calls 但无 tool 结果（压缩拆散/中断残留）
        // → 发射时剥离 tool_calls，消息本身保留
        let mut ctx = Context::new("sys");
        ctx.push_to_log(Message::new(Role::User, "q"));
        ctx.push_to_log(Message::assistant_with_tool_calls(
            "",
            vec![ContextToolCall {
                id: "call_orphan".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            }],
        ));
        let msgs = ctx.get_messages();
        assert_eq!(msgs[2].role, "assistant");
        assert!(
            msgs[2].tool_calls.is_none(),
            "孤儿 tool_calls 必须剥离，否则 API 400"
        );
        assert_no_dangling_tool_refs(&msgs);

        // 场景二：孤立 tool 消息（无 assistant 声明来源）→ 降级为 user 原文
        let mut ctx2 = Context::new("sys");
        ctx2.push_to_log(Message::new(Role::User, "q"));
        ctx2.push_to_log(Message::tool_result(
            "call_ghost",
            "工具「web_search」执行成功 (50ms):\n结果",
        ));
        let msgs2 = ctx2.get_messages();
        assert_eq!(msgs2[2].role, "user", "孤立 tool 消息应降级为 user 原文");
        assert!(msgs2[2].tool_call_id.is_none(), "降级后不得携带 tool_call_id");
        assert!(msgs2[2].content.contains("web_search"), "原文保留");
        assert_no_dangling_tool_refs(&msgs2);
    }

    #[test]
    fn test_get_messages_partial_tool_calls_filtered() {
        // assistant 声明两个调用，只有 call_a 有结果：
        // 保留 call_a、剥离未回应的 call_b（OpenAI 要求全部配对，否则 400）
        let mut ctx = Context::new("sys");
        ctx.push_to_log(Message::assistant_with_tool_calls(
            "",
            vec![
                ContextToolCall {
                    id: "call_a".into(),
                    name: "tool_a".into(),
                    arguments: "{}".into(),
                },
                ContextToolCall {
                    id: "call_b".into(),
                    name: "tool_b".into(),
                    arguments: "{}".into(),
                },
            ],
        ));
        ctx.push_to_log(Message::tool_result("call_a", "a 的结果"));
        let msgs = ctx.get_messages();
        let calls = msgs[1].tool_calls.as_ref().expect("call_a 应保留");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_a");
        assert_no_dangling_tool_refs(&msgs);
    }

    #[test]
    fn test_compress_never_produces_dangling_tool_refs() {
        // 压缩按内容长度切分保留段，可能把 assistant(tool_calls) 与超长
        // tool 结果拆进不同段 —— 净化必须保证压缩后请求仍然合法
        let mut ctx = Context::new("sys");
        for i in 0..30 {
            ctx.push_to_log(Message::new(
                Role::User,
                format!("第{i}条 {}", "x".repeat(500)),
            ));
        }
        ctx.push_to_log(Message::assistant_with_tool_calls(
            "",
            vec![ContextToolCall {
                id: "call_big".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            }],
        ));
        // 超过 TAIL_BUDGET_TOKENS*2=64K bytes 的一半仍远超单条预算：
        // 40K 的结果消息会独自吃光 tail 预算被挤进 history 段
        ctx.push_to_log(Message::tool_result("call_big", &"r".repeat(40_000)));

        assert!(ctx.needs_compress(1000, 0.5));
        let mut saw_tool_label = false;
        ctx.compress(1000, 0.5, |history| {
            saw_tool_label = history.contains("工具结果: ");
            "## Goal\ng\n## Pending\np".to_string()
        });
        // 历史文本标注应识别工具结果（而非误标为"用户"）
        assert!(saw_tool_label, "历史摘要标注应含「工具结果: 」");

        // 压缩后发射消息必须满足配对不变式（无悬挂 tool_call_id）
        let msgs = ctx.get_messages();
        assert_no_dangling_tool_refs(&msgs);
        // 摘要确实生成
        assert!(ctx.all_messages().iter().any(|m| m.content.contains("历史摘要")));
    }
}
