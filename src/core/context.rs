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

/// API 兼容的消息格式
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiMessage {
    pub role: String, // "system" | "user" | "assistant"
    pub content: String,
}

impl From<ApiMessage> for Message {
    fn from(msg: ApiMessage) -> Self {
        Message {
            role: match msg.role.as_str() {
                "system" => Role::System,
                "user" => Role::User,
                "assistant" => Role::Assistant,
                _ => Role::System,
            },
            content: msg.content,
        }
    }
}

impl From<Message> for ApiMessage {
    fn from(msg: Message) -> Self {
        ApiMessage {
            role: match msg.role {
                Role::User => "user".into(),
                Role::Assistant => "assistant".into(),
                Role::System => "system".into(),
            },
            content: msg.content,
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
                    match m.role {
                        crate::tui::Role::User => "用户",
                        crate::tui::Role::Assistant => "AI",
                        crate::tui::Role::System => "系统",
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
    pub fn get_messages(&self) -> Vec<crate::api::ApiMessage> {
        let mut msgs = Vec::new();
        // 从 log bytes 中解析消息
        // 简化：用 all_messages() 遍历
        for msg in &self.all_messages() {
            let role = match msg.role {
                crate::tui::Role::User => "user",
                crate::tui::Role::Assistant => "assistant",
                crate::tui::Role::System => "system",
            };
            msgs.push(crate::api::ApiMessage {
                role: role.to_string(),
                content: msg.content.clone(),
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
    fn serialize_message(msg: &Message) -> Vec<u8> {
        let role_str = match msg.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::System => "system",
        };
        let msg_json = serde_json::json!({
            "role": role_str,
            "content": msg.content,
        });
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
}

impl Message {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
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
}
