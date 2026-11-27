//! ACP 上下文折叠工具组（D23 P1）
//!
//! 四个内置工具（均 `parallel_safe = false`，串行执行 —— 全部经全局
//! Context 句柄操作共享状态，即使只读的 acp_status 也统一走串行队列，
//! 避免与折叠写操作在 dispatcher 并行批次里交错）：
//!
//! | 工具 | 参数 | 行为 |
//! |---|---|---|
//! | `compress` | `{from_seq, to_seq, content}` | 模型自写摘要 → `fold_range`，回报节省 token |
//! | `decompress` | `{block_id, full}` | `decompress_block` 恢复原文 |
//! | `search_context` | `{query, limit}` | `search_summaries` 关键词检索 |
//! | `acp_status` | `{}` | `fold_status` 账本状态全文 |
//!
//! 工具经 `crate::core::with_global_context` 全局句柄操作 Context
//! （session 启动时注入，契约见 docs/decisions/D23-context-fold.md 2.2；
//! 符号由 ctx-ledger 落地）。
//! 另提供 `acp_prompt_section()`：拼进系统提示词的「压缩哲学」节
//! （自写文案，不逐字搬运外部项目提示词，规避署名条款）。

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use crate::core::Context;
use crate::tools::{ParamDef, ParamType, Tool, ToolError};

// ---------------------------------------------------------------------------
// 全局句柄桥接
// ---------------------------------------------------------------------------

/// 全局 Context 句柄的统一入口（隔离 `crate::core::with_global_context`
/// 的路径依赖：契约落点如有调整，只需改这一行）
fn with_ctx<R>(f: impl FnOnce(&mut Context) -> R) -> Option<R> {
    crate::core::with_global_context(f)
}

/// 全局句柄未注入时的统一错误文案
const ERR_CTX_UNINIT: &str = "上下文服务未初始化：全局 Context 句柄尚未注入\
（会话启动时由 session 层注入）。本工具暂时不可用，请直接以普通对话继续，\
不要反复重试本工具。";

/// 统一处理 `Option<Result>` 三态（compress/decompress 用）
///
/// - `None` → 句柄未注入（友好错误，不指导重试）
/// - `Some(Err(e))` → Context 层失败，附 `fail_hint` 的重试指引
/// - `Some(Ok(msg))` → 原样透传
fn map_outcome(
    outcome: Option<Result<String, String>>,
    fail_hint: &str,
) -> Result<String, ToolError> {
    match outcome {
        None => Err(ToolError::ExecutionFailed(ERR_CTX_UNINIT.into())),
        Some(Err(e)) => Err(ToolError::ExecutionFailed(format!("{fail_hint}: {e}"))),
        Some(Ok(msg)) => Ok(msg),
    }
}

/// 统一处理 `Option<String>` 两态（search_context/acp_status 用）
fn map_plain(outcome: Option<String>) -> Result<String, ToolError> {
    match outcome {
        None => Err(ToolError::ExecutionFailed(ERR_CTX_UNINIT.into())),
        Some(msg) => Ok(msg),
    }
}

// ---------------------------------------------------------------------------
// 参数定义（serde 手动反序列化到本地 struct）
// ---------------------------------------------------------------------------

/// compress 参数
#[derive(Debug, Deserialize)]
struct CompressArgs {
    /// 折叠起始消息序号（含端点）
    from_seq: u64,
    /// 折叠结束消息序号（含端点）
    to_seq: u64,
    /// 模型自写的摘要正文（须自包含、≥50 字符）
    content: String,
}

/// decompress 参数
#[derive(Debug, Deserialize)]
struct DecompressArgs {
    /// 要恢复的折叠块 id（如 "b1"）
    block_id: String,
    /// true=全量原文；false（缺省）=摘要级上下文
    #[serde(default)]
    full: bool,
}

/// search_context 参数
#[derive(Debug, Deserialize)]
struct SearchContextArgs {
    /// 检索关键词
    query: String,
    /// 返回条数上限（缺省 5）
    #[serde(default = "default_search_limit")]
    limit: u8,
}

/// search_context 的 limit 缺省值
fn default_search_limit() -> u8 {
    5
}

/// 将 JSON 参数手动反序列化为本地 struct
///
/// 错误信息统一带字段名：
/// - 缺字段：serde 报 "missing field `xxx`"，提取字段名 → MissingParam
/// - 类型错：serde 的 invalid type 信息本身不含字段名，
///   故附加 `fields_hint`（字段名+类型清单）保证字段名可见
fn parse_args<T: serde::de::DeserializeOwned>(
    args: Value,
    fields_hint: &str,
) -> Result<T, ToolError> {
    serde_json::from_value(args).map_err(|e| {
        let msg = e.to_string();
        if msg.contains("missing field") {
            // 从 "missing field `from_seq`" 提取字段名
            let field = msg.split('`').nth(1).unwrap_or("未知字段").to_string();
            ToolError::MissingParam(field)
        } else {
            ToolError::InvalidParam(format!("参数解析失败: {msg}。期望字段: {fields_hint}"))
        }
    })
}

/// compress 的字段提示（拼进类型错误信息，保证字段名可见）
const COMPRESS_FIELDS: &str =
    "from_seq: u64(起始序号), to_seq: u64(结束序号), content: string(摘要正文)";
/// decompress 的字段提示
const DECOMPRESS_FIELDS: &str = "block_id: string(块 id), full: boolean(缺省 false)";
/// search_context 的字段提示
const SEARCH_FIELDS: &str = "query: string(关键词), limit: u8(缺省 5)";

/// 摘要最短长度（字符数）—— 防敷衍
const MIN_SUMMARY_CHARS: usize = 50;

// ---------------------------------------------------------------------------
// compress — 折叠一段已消化的历史为摘要块
// ---------------------------------------------------------------------------

/// compress 工具：把 `[from_seq, to_seq]` 的历史折叠为模型自写的摘要
pub struct AcpCompress;

/// compress 核心逻辑（独立于全局句柄，便于直接对本地 Context 单测）
///
/// 折叠前后各取一次 `estimated_tokens()`，差值即本次节省（请求体口径）。
fn compress_core(
    ctx: &mut Context,
    from_seq: u64,
    to_seq: u64,
    content: String,
) -> Result<String, String> {
    let before = ctx.estimated_tokens();
    ctx.fold_range(from_seq, to_seq, content).map(|block_id| {
        let after = ctx.estimated_tokens();
        let saved = before.saturating_sub(after);
        format!(
            "✅ 折叠完成: 块 {block_id}（区间 m{from_seq}–m{to_seq}）\n\
             - 估算 token: {before} → {after}（本次节省约 {saved}）\n\
             - 边界已按 tool_call 配对自动吸附，实际折叠范围可能略大于请求区间\n\
             - 原文已保留在账本: decompress({block_id}) 可恢复; search_context 可检索本块摘要"
        )
    })
}

#[async_trait]
impl Tool for AcpCompress {
    fn name(&self) -> String {
        "compress".into()
    }
    fn description(&self) -> String {
        "上下文折叠（可逆压缩）: 把一段已消化、不再需要逐字细节的对话历史折叠为摘要块，\
         节省上下文 token。参数: from_seq/to_seq(消息序号区间，含端点；先用 acp_status 查\
         可折叠区间，最新保护尾部不可折叠)，content(你自己写的自包含摘要，≥50字符，必须\
         保留路径带行号/函数签名/错误原文/决策理由/开放目标)。需要原文细节时用 decompress 恢复。"
            .into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("from_seq", ParamType::Integer, "折叠起始消息序号（含端点）"),
            ParamDef::required("to_seq", ParamType::Integer, "折叠结束消息序号（含端点）"),
            ParamDef::required("content", ParamType::String, "摘要正文（≥50 字符，自包含）"),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let p: CompressArgs = parse_args(args, COMPRESS_FIELDS)?;
        let CompressArgs {
            from_seq,
            to_seq,
            content,
        } = p;

        // 本地参数校验（先于全局句柄访问，未注入句柄时也能给出清晰反馈）
        let summary_chars = content.trim().chars().count();
        if summary_chars < MIN_SUMMARY_CHARS {
            return Err(ToolError::InvalidParam(format!(
                "content 摘要过短（{summary_chars} 字符 < {MIN_SUMMARY_CHARS}）: \
                 摘要必须自包含覆盖该区间的目标/决策/路径带行号/错误原文/开放事项，请写完整后重试"
            )));
        }
        if from_seq > to_seq {
            return Err(ToolError::InvalidParam(format!(
                "区间无效: from_seq({from_seq}) > to_seq({to_seq})。请调 acp_status 查看可折叠区间后重试"
            )));
        }

        map_outcome(
            with_ctx(|ctx| compress_core(ctx, from_seq, to_seq, content)),
            "折叠失败（请调 acp_status 查看当前可折叠区间——最新保护尾部不可折叠，\
             调整 from_seq/to_seq 后重试）",
        )
    }
}

// ---------------------------------------------------------------------------
// decompress — 恢复折叠块原文
// ---------------------------------------------------------------------------

/// decompress 工具：把折叠块的原文恢复回上下文
pub struct AcpDecompress;

/// decompress 核心逻辑（独立于全局句柄，便于直接对本地 Context 单测）
fn decompress_core(ctx: &mut Context, block_id: &str, full: bool) -> Result<String, String> {
    ctx.decompress_block(block_id, full).map(|n| {
        format!(
            "✅ 块 {block_id} 恢复完成: {n} 条原文消息已回到上下文（full={full}）\n\
             提示: 请基于原文继续工作，不要凭摘要记忆编造细节。"
        )
    })
}

#[async_trait]
impl Tool for AcpDecompress {
    fn name(&self) -> String {
        "decompress".into()
    }
    fn description(&self) -> String {
        "恢复折叠块原文到上下文（compress 的逆操作）。参数: block_id(块 id，如 b1)，\
         full(缺省 false 只回摘要级上下文，true 全量原文)。需要逐字细节（精确代码/错误\
         原文/参数值）而摘要不够用时调用；建议先用 search_context 定位目标块再恢复。"
            .into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("block_id", ParamType::String, "要恢复的折叠块 id（如 b1）"),
            ParamDef::optional(
                "full",
                ParamType::Boolean,
                "true=全量原文；false（缺省）=摘要级上下文",
            ),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let p: DecompressArgs = parse_args(args, DECOMPRESS_FIELDS)?;
        let block_id = p.block_id.trim().to_string();
        if block_id.is_empty() {
            return Err(ToolError::MissingParam("block_id".into()));
        }
        let full = p.full;

        map_outcome(
            with_ctx(|ctx| decompress_core(ctx, &block_id, full)),
            "恢复失败（用 search_context 检索定位块 id——命中行以 [块id] 前缀标注；本错误详情中亦列出现有块）",
        )
    }
}

// ---------------------------------------------------------------------------
// search_context — 检索折叠块摘要与未折叠消息
// ---------------------------------------------------------------------------

/// search_context 工具：关键词定位历史内容所在的折叠块/消息
pub struct AcpSearchContext;

/// search_context 核心逻辑（独立于全局句柄，便于直接对本地 Context 单测）
fn search_core(ctx: &Context, query: &str, limit: usize) -> String {
    let hits = ctx.search_summaries(query, limit);
    if hits.is_empty() {
        format!(
            "🔍 关键词「{query}」无命中。建议: 换个关键词重试，或用更短的关键词、\
             或从对话记忆中回忆可能的原文片段再检索。"
        )
    } else {
        let lines = hits
            .iter()
            .enumerate()
            .map(|(i, h)| format!("{}. {}", i + 1, h))
            .collect::<Vec<_>>()
            .join("\n");
        format!("🔍 关键词「{query}」命中 {} 条:\n{lines}", hits.len())
    }
}

#[async_trait]
impl Tool for AcpSearchContext {
    fn name(&self) -> String {
        "search_context".into()
    }
    fn description(&self) -> String {
        "在折叠块摘要与未折叠消息中做关键词检索，返回命中行（含块 id / 消息序号定位）。\
         参数: query(关键词)，limit(缺省 5)。不确定细节在哪个折叠块时先调本工具定位，\
         再 decompress 对应的块。"
            .into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![
            ParamDef::required("query", ParamType::String, "检索关键词"),
            ParamDef::optional("limit", ParamType::Integer, "返回条数上限（缺省 5）"),
        ]
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let p: SearchContextArgs = parse_args(args, SEARCH_FIELDS)?;
        let query = p.query.trim().to_string();
        if query.is_empty() {
            return Err(ToolError::InvalidParam(
                "query 不能为空: 请提供要检索的关键词".into(),
            ));
        }
        // limit 钳制到 [1, 50]：0 与超大值都不构成有效语义，静默修正比报错更友好
        let limit = p.limit.clamp(1, 50) as usize;

        map_plain(with_ctx(|ctx| search_core(ctx, &query, limit)))
    }
}

// ---------------------------------------------------------------------------
// acp_status — 折叠账本状态
// ---------------------------------------------------------------------------

/// acp_status 工具：查看上下文折叠账本状态
pub struct AcpStatus;

#[async_trait]
impl Tool for AcpStatus {
    fn name(&self) -> String {
        "acp_status".into()
    }
    fn description(&self) -> String {
        "查看上下文折叠账本状态: 估算 token 用量、折叠块统计（数量与层级）、未折叠消息数、可折叠区间\
         （seq 范围与估算 token）。调 compress 前必看；规划长任务上下文预算时也可调用。\
         无参数。"
            .into()
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> Vec<ParamDef> {
        vec![]
    }
    async fn execute(&self, _args: Value) -> Result<String, ToolError> {
        map_plain(with_ctx(|ctx| ctx.fold_status()))
    }
}

// ---------------------------------------------------------------------------
// 压缩哲学（系统提示词节）
// ---------------------------------------------------------------------------

/// 拼进系统提示词的「压缩哲学」节（session 层调用）
///
/// 自写文案（不逐字搬运外部项目提示词，规避其署名条款）。
/// 内容: 何时折叠、摘要保真铁律、逐字/提炼取舍、何时恢复、
/// 先检索后恢复的习惯、用量自查。
pub fn acp_prompt_section() -> &'static str {
    ACP_PROMPT_SECTION
}

/// 提示词正文（const 零开销引用）
const ACP_PROMPT_SECTION: &str = r#"
## 上下文折叠: compress / decompress / search_context / acp_status

上下文容量是稀缺资源。已消化的历史可以折叠成摘要块释放空间，原文保留在
账本中，需要时可逆恢复。折叠由你主动发起，不要被动等待系统兜底。

### 何时 compress
- 某段工作已经完结: 问题已定位、决策已做出、代码已交付，后续只需要结论;
- 大块探索输出（搜索结果、构建日志、失败尝试）已经提炼出结论之后;
- 动手前先调 acp_status 查可折叠区间，不要凭记忆猜序号。
不要折叠: 正在依赖的过程细节、用户最新指令、尚未解决的问题现场。

### 摘要保真铁律（写给没看过原文的自己）
以下内容必须保留，缩写即失职:
- 文件路径带行号（如 src/agent/session.rs:222），禁止缩成裸文件名;
- 函数/类型签名原文（名称、参数、返回值）与承载结论的关键代码行;
- 错误信息原文（至少保留首个错误行），后续排查靠它精确匹配;
- 每个决策连同理由（「选 X 弃 Y，因为 Z」），没有理由的决策等于没记;
- 仍然开放的目标逐字保留、一项一行——这是最后才允许丢弃、最先必须恢复的东西;
- 关键数值: 版号、阈值、配置键、魔法数字。
逐字保留与提炼的取舍: 过程性内容（重复尝试、冗长输出、往返修正）提炼为
结论; 结论性内容（路径、签名、错误原文、决策、开放目标）逐字保留。

### 何时 decompress
- 需要逐字细节（具体代码、错误原文、精确参数值）而摘要不够用的时候;
- 标准动作: 先 search_context 用关键词定位命中块，再只 decompress 那一块;
- 恢复后必须基于原文继续工作，不得凭摘要记忆编造细节。

### 用量自查
acp_status 随时可调: 估算 token、块数统计、可折叠区间。发起折叠前看一眼，
规划长任务前也看一眼。
"#;

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Message;
    use crate::tui::Role;
    use serde_json::json;
    use std::sync::{Arc, Mutex as StdMutex};

    /// 构造带 n 条消息的本地 Context（不经全局句柄，测试互不干扰）
    fn build_ctx(n: usize) -> Context {
        let mut ctx = Context::new("test system prompt");
        for i in 0..n {
            // QUARTZ777: 全局接线测试的探针关键词（判断注入的句柄是否是本测试的 ctx）
            ctx.push_to_log(Message::new(
                Role::User,
                format!("第{i}条 alpha QUARTZ777 记录，内容编号 {i}"),
            ));
        }
        ctx
    }

    /// 生成满足最短长度要求的摘要文本
    fn valid_summary(tag: &str) -> String {
        format!(
            "{tag}: 本区间完成探索与结论提取，关键决策、路径与错误原文已记录，\
             开放事项已逐条登记。{}",
            "占位细节行。".repeat(8)
        )
    }

    /// 全局句柄互斥锁: 本模块内所有触碰全局 Context 的测试必须先持有它。
    /// 模块内其余测试一律走本地 Context / 纯函数，不与全局状态竞争。
    static GLOBAL_TEST_LOCK: StdMutex<()> = StdMutex::new(());

    /// 带重注入的工具执行（唯一全局接线测试专用）
    ///
    /// cargo test 的单 binary 内测试并行执行，core 层的句柄测试
    /// （context_fold::tests::test_global_context_roundtrip）会 set→clear
    /// 全局槽位。本 helper 在每次调用前重注入自己的 ctx，并把「上下文服务
    /// 未初始化」（说明调用瞬间被并发 clear 抢掉）视为可重试信号，
    /// 从根本上消除跨模块的时序抖动。
    async fn exec_guarded<T: Tool>(
        ctx: &Arc<StdMutex<Context>>,
        tool: &T,
        args: Value,
    ) -> Result<String, ToolError> {
        for _ in 0..3 {
            crate::core::set_global_context(Arc::clone(ctx));
            match tool.execute(args.clone()).await {
                Err(ToolError::ExecutionFailed(m)) if m.contains(ERR_CTX_UNINIT) => continue,
                other => return other,
            }
        }
        // 最后一次尝试（不再检查，直接返回结果）
        crate::core::set_global_context(Arc::clone(ctx));
        tool.execute(args).await
    }

    // ---- 参数校验（校验先于句柄访问，不触碰全局状态）----

    #[tokio::test]
    async fn test_compress_missing_from_seq() {
        let err = AcpCompress
            .execute(json!({"to_seq": 5, "content": valid_summary("缺字段")}))
            .await
            .unwrap_err();
        match err {
            ToolError::MissingParam(f) => assert_eq!(f, "from_seq"),
            other => panic!("应为 MissingParam(from_seq)，实际: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_compress_type_error_carries_fields_hint() {
        let err = AcpCompress
            .execute(json!({
                "from_seq": "one",
                "to_seq": 5,
                "content": valid_summary("类型错")
            }))
            .await
            .unwrap_err();
        match err {
            ToolError::InvalidParam(m) => {
                assert!(m.contains("参数解析失败"), "错误应说明解析失败: {m}");
                assert!(m.contains("from_seq"), "错误应带字段名: {m}");
            }
            other => panic!("应为 InvalidParam，实际: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_compress_rejects_short_summary() {
        let err = AcpCompress
            .execute(json!({"from_seq": 1, "to_seq": 2, "content": "太短"}))
            .await
            .unwrap_err();
        match err {
            ToolError::InvalidParam(m) => assert!(m.contains("过短"), "应提示摘要过短: {m}"),
            other => panic!("应为 InvalidParam，实际: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_compress_rejects_reversed_range() {
        let err = AcpCompress
            .execute(json!({
                "from_seq": 9,
                "to_seq": 3,
                "content": valid_summary("区间倒置")
            }))
            .await
            .unwrap_err();
        match err {
            ToolError::InvalidParam(m) => assert!(m.contains("区间无效"), "应提示区间无效: {m}"),
            other => panic!("应为 InvalidParam，实际: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_decompress_missing_block_id() {
        let err = AcpDecompress
            .execute(json!({"full": true}))
            .await
            .unwrap_err();
        match err {
            ToolError::MissingParam(f) => assert_eq!(f, "block_id"),
            other => panic!("应为 MissingParam(block_id)，实际: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_decompress_blank_block_id() {
        let err = AcpDecompress
            .execute(json!({"block_id": "   "}))
            .await
            .unwrap_err();
        match err {
            ToolError::MissingParam(f) => assert_eq!(f, "block_id"),
            other => panic!("应为 MissingParam(block_id)，实际: {other:?}"),
        }
    }

    #[test]
    fn test_decompress_full_defaults_false() {
        let p: DecompressArgs = serde_json::from_value(json!({"block_id": "b1"})).unwrap();
        assert_eq!(p.block_id, "b1");
        assert!(!p.full, "full 缺省必须为 false");
        let p2: DecompressArgs =
            serde_json::from_value(json!({"block_id": "b2", "full": true})).unwrap();
        assert!(p2.full, "full 显式传 true 应生效");
    }

    #[test]
    fn test_search_limit_defaults_five() {
        let p: SearchContextArgs = serde_json::from_value(json!({"query": "kw"})).unwrap();
        assert_eq!(p.limit, 5, "limit 缺省必须为 5");
        let p2: SearchContextArgs =
            serde_json::from_value(json!({"query": "kw", "limit": 9})).unwrap();
        assert_eq!(p2.limit, 9);
    }

    #[tokio::test]
    async fn test_search_rejects_empty_query() {
        let err = AcpSearchContext
            .execute(json!({"query": "   "}))
            .await
            .unwrap_err();
        match err {
            ToolError::InvalidParam(m) => assert!(m.contains("不能为空"), "应提示空关键词: {m}"),
            other => panic!("应为 InvalidParam，实际: {other:?}"),
        }
    }

    // ---- 全局句柄未注入的错误路径（map 层直测，不依赖全局注入顺序）----
    // 说明: cargo test 同一 binary 内并行执行，无法保证「句柄从未被任何模块注入」，
    // 故未注入路径在映射函数层验证（execute 逻辑仅是它的透传）。

    #[test]
    fn test_map_outcome_none_reports_uninit() {
        let err = map_outcome(None, "折叠失败").unwrap_err();
        match err {
            ToolError::ExecutionFailed(m) => {
                assert!(m.contains("上下文服务未初始化"), "应提示未初始化: {m}");
                assert!(
                    !m.contains("重试本工具") || m.contains("不要"),
                    "文案应劝阻重试: {m}"
                );
            }
            other => panic!("应为 ExecutionFailed，实际: {other:?}"),
        }
    }

    #[test]
    fn test_map_plain_none_reports_uninit() {
        let err = map_plain(None).unwrap_err();
        assert!(
            err.to_string().contains("上下文服务未初始化"),
            "应提示未初始化: {err}"
        );
    }

    #[test]
    fn test_map_outcome_err_carries_hint() {
        let err = map_outcome(Some(Err("块不存在".into())), "恢复失败").unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("恢复失败") && msg.contains("块不存在"),
            "错误应带提示语与 Context 层原始信息: {msg}"
        );
    }

    // ---- 提示词节 ----

    #[test]
    fn test_prompt_section_covers_required_topics() {
        let s = acp_prompt_section();
        for tool in ["compress", "decompress", "search_context", "acp_status"] {
            assert!(s.contains(tool), "提示词应提及 {tool}");
        }
        assert!(s.contains("行号"), "铁律应要求路径带行号");
        assert!(s.contains("签名"), "铁律应要求函数签名");
        assert!(
            s.contains("决策连同理由") || s.contains("理由"),
            "铁律应要求决策理由"
        );
        assert!(s.contains("开放的目标"), "铁律应要求开放目标逐字保留");
        assert!(
            s.contains("search_context") && s.contains("定位"),
            "应养成先检索后恢复的习惯"
        );
        assert!(
            s.chars().count() > 500,
            "提示词节应有足够篇幅: {} 字符",
            s.chars().count()
        );
    }

    // ---- 核心逻辑（本地 Context 直测，不经全局句柄）----

    #[test]
    fn test_fold_roundtrip_local_context() {
        let mut ctx = build_ctx(20);
        let ranges = ctx.compressible_ranges();
        assert!(!ranges.is_empty(), "20 条消息应存在可折叠区间");
        let (from, to, _tok) = ranges[0];

        let block_id = ctx
            .fold_range(from, to, valid_summary("roundtrip"))
            .expect("折叠应成功");
        assert!(block_id.starts_with('b'), "块 id 形如 b1/b2: {block_id}");

        let restored = ctx.decompress_block(&block_id, true).expect("恢复应成功");
        assert_eq!(
            restored,
            (to - from + 1) as usize,
            "全量恢复条数应等于区间消息数（无 tool_call 无吸附扩展）"
        );
    }

    #[test]
    fn test_search_hits_summary_and_tail() {
        let mut ctx = build_ctx(20);
        // 折叠前: 未折叠消息应可命中（契约: 检索块摘要 + 尾部消息）
        let tail_hits = ctx.search_summaries("alpha", 5);
        assert!(!tail_hits.is_empty(), "未折叠消息中的关键词应可命中");

        let ranges = ctx.compressible_ranges();
        assert!(!ranges.is_empty());
        let (from, to, _) = ranges[0];
        ctx.fold_range(
            from,
            to,
            format!("关键结论 QUOKKA42 已提炼。{}", "补充说明。".repeat(10)),
        )
        .expect("折叠应成功");

        let hits = ctx.search_summaries("QUOKKA42", 5);
        assert!(!hits.is_empty(), "折叠块摘要中的关键词应可命中");
    }

    #[test]
    fn test_fold_status_reports_block_stats() {
        let mut ctx = build_ctx(20);
        let ranges = ctx.compressible_ranges();
        assert!(!ranges.is_empty());
        let (from, to, _) = ranges[0];
        ctx.fold_range(from, to, valid_summary("状态")).unwrap();

        let status = ctx.fold_status();
        assert!(!status.trim().is_empty(), "状态输出不应为空");
        // D23 2.2: fold_status 是统计口径（估算 token / 块数 / 未折叠 / 可折叠
        // 范围 / 命中率），不含逐块 id —— 块 id 经 search_context 命中行前缀
        // [bN] 与 decompress 错误文本发现，故此处只断言统计字段
        assert!(status.contains("折叠块"), "应报告块数统计: {status}");
        assert!(status.contains("估算 token"), "应报告 token 估算: {status}");
        assert!(
            status.contains("可折叠范围") || status.contains("未折叠"),
            "应报告剩余可折叠信息: {status}"
        );
    }

    #[test]
    fn test_compress_core_reports_savings_and_block() {
        let mut ctx = build_ctx(20);
        let (from, to, _) = ctx.compressible_ranges()[0];
        let out =
            compress_core(&mut ctx, from, to, valid_summary("核心逻辑")).expect("核心逻辑应成功");
        assert!(out.contains("折叠完成"), "输出应含完成标记: {out}");
        assert!(out.contains("估算 token"), "输出应含 token 报告: {out}");
        assert!(out.contains("decompress"), "输出应提示可恢复: {out}");
    }

    #[test]
    fn test_decompress_core_success_format() {
        let mut ctx = build_ctx(20);
        let (from, to, _) = ctx.compressible_ranges()[0];
        let block_id = ctx.fold_range(from, to, valid_summary("恢复格式")).unwrap();
        let out = decompress_core(&mut ctx, &block_id, true).expect("恢复应成功");
        assert!(out.contains(&block_id), "输出应含块 id: {out}");
        assert!(out.contains("原文"), "应提示原文已回到上下文: {out}");
    }

    // ---- 全局句柄接线（本模块唯一触碰全局的测试; 显式覆盖注入）----

    #[tokio::test]
    async fn test_global_wiring_roundtrip() {
        let _guard = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());

        // 注入自己的 ctx；所有调用经 exec_guarded 重注入，
        // 消除与 core 层句柄测试（set→clear）并行时的时序抖动
        let ctx = Arc::new(StdMutex::new(build_ctx(20)));

        // acp_status 触达 Context 层（句柄就绪，非「未初始化」）
        let status = exec_guarded(&ctx, &AcpStatus, json!({}))
            .await
            .expect("acp_status 应成功（句柄已注入）");
        assert!(!status.trim().is_empty(), "状态输出不应为空: {status}");

        // compress 走到 Context 层: 越界区间报「折叠失败」而非「未初始化」
        let err = exec_guarded(
            &ctx,
            &AcpCompress,
            json!({
                "from_seq": 999_999,
                "to_seq": 999_999,
                "content": valid_summary("越界区间")
            }),
        )
        .await
        .expect_err("越界区间应失败");
        let msg = err.to_string();
        assert!(
            msg.contains("折叠失败"),
            "错误应来自 Context 层（区间无效）并带重试指引: {msg}"
        );
        assert!(
            !msg.contains("未初始化"),
            "句柄已注入，不应报未初始化: {msg}"
        );

        // decompress 走到 Context 层: 未知块报「恢复失败」（错误详情列出现有块）
        let err = exec_guarded(&ctx, &AcpDecompress, json!({"block_id": "b404"}))
            .await
            .expect_err("未知块应失败");
        assert!(
            err.to_string().contains("恢复失败"),
            "错误应带重试指引: {err}"
        );

        // ---- compress → decompress 完整 roundtrip（经工具 + 全局句柄）----
        let (from, to, _token) = {
            let guard = ctx.lock().unwrap_or_else(|p| p.into_inner());
            let ranges = guard.compressible_ranges();
            assert!(!ranges.is_empty(), "注入的 ctx 应有可折叠区间");
            ranges[0]
        };

        let out = exec_guarded(
            &ctx,
            &AcpCompress,
            json!({
                "from_seq": from,
                "to_seq": to,
                "content": valid_summary("全局roundtrip")
            }),
        )
        .await
        .expect("compress 应成功");
        assert!(out.contains("折叠完成"), "输出应含完成标记: {out}");

        // 从固定格式的工具输出解析块 id
        let block_id = out
            .split("块 ")
            .nth(1)
            .and_then(|s| s.split('（').next())
            .unwrap_or_default()
            .trim()
            .to_string();
        assert!(block_id.starts_with('b'), "应能从输出解析块 id: {out}");

        // 折叠后（块仍存在时）acp_status 应报告块数统计
        // （D23 2.2: fold_status 是统计口径——块数/层级，无逐块 id；
        //   块 id 经 search_context 命中行前缀 [bN] 与 decompress 错误文本发现）
        let status2 = exec_guarded(&ctx, &AcpStatus, json!({}))
            .await
            .expect("acp_status 应成功");
        assert!(
            status2.contains("折叠块: 1"),
            "折叠后 acp_status 应报告 1 个块: {status2}"
        );

        // decompress full=true 恢复原文
        let out2 = exec_guarded(
            &ctx,
            &AcpDecompress,
            json!({"block_id": block_id, "full": true}),
        )
        .await
        .expect("decompress 应成功");
        assert!(out2.contains("恢复完成"), "输出应含恢复标记: {out2}");
        assert!(out2.contains("原文"), "应提示原文已回到上下文: {out2}");

        // 尾部消息仍可检索
        let out3 = exec_guarded(&ctx, &AcpSearchContext, json!({"query": "alpha"}))
            .await
            .expect("search_context 应成功");
        assert!(out3.contains("命中"), "尾部消息关键词应命中: {out3}");
    }
}
