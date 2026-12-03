//! RHermes Context —— 前缀缓存 + 折叠账本（D23）
//!
//! 围绕 DeepSeek prefix cache 的 byte 级稳定性需求构建的上下文管理器。
//! D23 之前是三段式（prefix / append_only_log / scratch），D23 起
//! scratch 与 log 的双写语义收敛为单一 `entries` 存储，并引入
//! **可逆折叠账本**：
//!
//! ```text
//! ┌─────────────────────────────────────────┐
//! │  IMMUTABLE PREFIX                       │  ← session 内固定不变（缓存命中候选）
//! │  system + tool_specs + few_shots        │
//! ├─────────────────────────────────────────┤
//! │  FOLD BLOCKS（按 seq 序）               │  ← 已消化的历史：一块一条摘要
//! │  【折叠摘要 b1 m5–m18】…                │
//! ├─────────────────────────────────────────┤
//! │  ENTRIES（未折叠尾部，单调 seq）        │  ← 追加写入；最后 2 条受保护
//! │  [assistant][tool][assistant]...        │
//! └─────────────────────────────────────────┘
//! ```
//!
//! ## 三条不变式
//! 1. Prefix 一次计算 —— session 建立时计算、哈希、锁定，不再改动；
//! 2. seq 单调递增且从不复用 —— 每条消息持有稳定锚点 `m{seq}`（等价 bili 的 mNNNNN）；
//! 3. 折叠可逆 —— `fold_range` 把区间摘要成块、原文留存（内存 + FoldStore），
//!    `decompress_block` 按 seq 逐条还原；折叠边界自动吸附 tool_call 配对，
//!    保证装配后的请求永远没有悬挂 tool_call_id（防 API 400）。
//!
//! ## 兼容性（session.rs 调用点不破坏）
//! - `push_to_log` / `push_to_scratch` / `clear_scratch` / `distill_scratch_to_log`
//!   / `scratch_count` / `get_messages` / `needs_compress` / `compress` /
//!   `prefix_len` / `log_len` / `system_prompt` / `set_system_prompt` 签名不变；
//! - 旧 scratch 与 log 的双写收敛为单一 `entries`，`distill_scratch_to_log`
//!   成为空操作（消息在 push 时已进入请求流）；
//! - 旧一次式 `compress()` 保留为硬兜底，内部改走 `fold_range`。

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::core::context_fold::FoldStore;
use crate::core::PrefixCacheManager;
use crate::tui::Role;

/// 压缩时保留的尾部原始 token 数
const TAIL_BUDGET_TOKENS: usize = 16384;
/// 硬兜底压缩时尾部最多保留的消息条数
const TAIL_MAX_MSGS: usize = 20;
/// 至少保留的最近消息条数（折叠保护尾部，永不进入折叠区间）
const MIN_RECENT_KEEP: usize = 2;
/// usage 滚动窗口大小（最近 N 条请求）
const USAGE_WINDOW: usize = 20;
/// bytes→token 校准初始比率（中英混合近似 2 bytes/token）
const INITIAL_BYTES_PER_TOKEN: f64 = 2.0;
/// 校准比率的合理区间（防离群值把比率打歪）
const RATIO_MIN: f64 = 0.5;
const RATIO_MAX: f64 = 10.0;
/// 校准 EMA 平滑系数（新观测占 0.3）
const RATIO_ALPHA: f64 = 0.3;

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
// 折叠账本数据结构（D23 2.1）
// ---------------------------------------------------------------------------

/// 会话内单调递增的消息序号（稳定锚点，等价 bili 的 mNNNNN）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContextEntry {
    /// 会话内唯一、单调递增、从不复用
    pub seq: u64,
    /// 消息本体（不改 tui::Message）
    pub msg: Message,
}

/// 折叠块：一段已消化的历史 → 一条摘要
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FoldBlock {
    /// 块 id（"b1"、"b2"、…，计数器单调递增从不复用）
    pub id: String,
    /// 覆盖区间起始 seq（含）
    pub seq_start: u64,
    /// 覆盖区间结束 seq（含）
    pub seq_end: u64,
    /// 摘要文本（模型自写或硬兜底摘要器产出）
    pub summary: String,
    /// 1=直接摘要（D23 P3 可选支持 2=摘要的摘要）
    pub tier: u8,
    /// ISO-8601 创建时间
    pub created_at: String,
}

/// 单条 API usage 记录（滚动窗口，用于比率校准与命中率统计）
#[derive(Debug, Clone)]
struct UsageRecord {
    prompt_tokens: u64,
    cache_hit: u64,
    cache_miss: u64,
    completion_tokens: u64,
}

// ---------------------------------------------------------------------------
// Context 本体
// ---------------------------------------------------------------------------

/// 前缀缓存 + 折叠账本式 Context
///
/// `Arc<[u8]>` 确保了 prefix 在多处共享时的字节级稳定性。
/// `append_only_log` 是派生缓存：push 时追加（保 prefix cache 字节稳定），
/// fold/decompress 时整体重建（折叠必然使缓存从折叠点失效，这是 D23 接受的代价）。
#[derive(Debug, Clone)]
pub struct Context {
    /// Prefix Cache 管理器（管理三层前缀）
    prefix_mgr: PrefixCacheManager,

    /// Session 内不可变的 byte 前缀（三层的冻结结果）
    immutable_prefix: Arc<[u8]>,

    /// 只追加的请求体字节缓存（prefix 之后的部分：块摘要 + 未折叠 entries）
    append_only_log: Vec<u8>,

    /// 未折叠消息存储（替代旧 scratch；seq 单调递增）
    entries: Vec<ContextEntry>,

    /// 下一个分配的 seq（从 1 起，单调递增，从不复用）
    next_seq: u64,

    /// 折叠块（按 seq_start 升序维护）
    blocks: Vec<FoldBlock>,

    /// 块原文内存缓存（block id → 原文条目）
    originals: HashMap<String, Arc<Vec<ContextEntry>>>,

    /// 块 id 计数器（decompress 后继续递增，id 从不复用）
    block_counter: u64,

    /// FoldStore 持久化（None 时折叠不落盘，decompress 只能走内存）
    fold_store: Option<FoldStore>,

    /// usage 滚动窗口（最近 USAGE_WINDOW 条）
    usage_records: VecDeque<UsageRecord>,

    /// 校准后的 bytes/token 比率（初始 2.0，按 usage 实测收敛；恒 > 0）
    bytes_per_token: f64,

    /// 最近一次装配请求的账本字节数快照（get_messages 内部更新，供 record_usage 校准）
    last_assembled_bytes: Cell<usize>,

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
            entries: Vec::new(),
            next_seq: 1,
            blocks: Vec::new(),
            originals: HashMap::new(),
            block_counter: 0,
            fold_store: None,
            usage_records: VecDeque::new(),
            bytes_per_token: INITIAL_BYTES_PER_TOKEN,
            last_assembled_bytes: Cell::new(0),
            system_prompt,
        }
    }

    /// 扩展 Immutable Prefix（例如添加 tool specs / few shots / volatile 层）
    /// 必须在任何消息追加之前调用
    ///
    /// 追加的内容并入 layer3（volatile）文本后**重新冻结**，以保证
    /// `immutable_prefix` 始终是合法的 system 消息 JSON。
    pub fn extend_prefix(&mut self, extra: impl AsRef<[u8]>) {
        let extra_str = String::from_utf8_lossy(extra.as_ref()).to_string();
        if extra_str.is_empty() {
            return;
        }
        let layer3 = format!("{}{}", self.prefix_mgr.layer3(), extra_str);
        self.prefix_mgr.set_layer3(layer3);
        self.immutable_prefix = self.prefix_mgr.freeze();
    }

    // ---- 消息追加（兼容旧三段式方法名） ----

    /// 追加一条消息到请求流（旧语义：log + scratch 双写；D23 收敛为单一 entries）
    ///
    /// 消息获得下一个单调 seq，同时把序列化字节追加到 `append_only_log`
    /// 尾部 —— 常规路径不重写已有字节，保 prefix cache 命中。
    pub fn push_to_log(&mut self, msg: Message) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.append_only_log
            .extend_from_slice(&Self::serialize_message(&msg));
        self.entries.push(ContextEntry { seq, msg });
    }

    /// 追加消息（旧 Scratch 入口；D23 后 scratch/log 收敛为同一存储）
    ///
    /// 与 `push_to_log` 完全等价：消息立即进入请求流并计入 seq。
    pub fn push_to_scratch(&mut self, msg: Message) {
        self.push_to_log(msg);
    }

    /// 清空未折叠消息（旧 Scratch 重置入口；现直接清空 entries 并重建 log）
    ///
    /// 注意：折叠块摘要不受影响。破坏性操作，仅供遗留调用/测试使用。
    pub fn clear_scratch(&mut self) {
        self.entries.clear();
        self.rebuild_log();
    }

    /// 将 Scratch 中的消息蒸馏后追加到 Log（D23 收敛后为空操作）
    ///
    /// 旧实现把 scratch 消息序列化进 append_only_log；现在 push 时
    /// 已同时进入 entries 与 log，蒸馏无事可做，保留方法以兼容调用点。
    pub fn distill_scratch_to_log(&mut self) {
        // 空操作：scratch 与 log 已收敛为单一 entries 存储
    }

    // ---- 折叠账本核心 API（D23 2.2） ----

    /// 折叠 `[from_seq, to_seq]` 为块；边界自动吸附 tool_call 配对；返回块 id
    ///
    /// 校验顺序：
    /// 1. 区间合法（from ≤ to）且覆盖至少一条未折叠 entry；
    /// 2. 请求区间不得覆盖保护尾部（最后 `MIN_RECENT_KEEP` 条）；
    /// 3. 吸附 tool_call 配对边界（D23 2.3，可越过保护尾 —— 配对完整性优先）；
    /// 4. 吸附后的实际区间不得与已有块区间重叠。
    ///
    /// 成功后：条目从 entries 摘除、原文进内存缓存、（若启用）FoldStore 落盘、
    /// append_only_log 重建。幂等性：重复折叠同一区间返回清晰错误。
    pub fn fold_range(&mut self, from_seq: u64, to_seq: u64, summary: String) -> Result<String, String> {
        if from_seq > to_seq {
            return Err(format!(
                "非法折叠区间：from_seq(m{from_seq}) > to_seq(m{to_seq})"
            ));
        }
        if self.entries.is_empty() {
            return Err("上下文为空，没有可折叠条目".into());
        }
        // 区间内是否存在未折叠条目
        let covered_any = self
            .entries
            .iter()
            .any(|e| e.seq >= from_seq && e.seq <= to_seq);
        if !covered_any {
            // 附加提示：该区间是否已折叠进某块
            let folded_hint = self
                .blocks
                .iter()
                .find(|b| b.seq_start <= to_seq && b.seq_end >= from_seq)
                .map(|b| {
                    format!(
                        "（该区间已折叠为块 {} m{}–m{}）",
                        b.id, b.seq_start, b.seq_end
                    )
                })
                .unwrap_or_default();
            return Err(format!(
                "区间 m{from_seq}–m{to_seq} 内没有未折叠条目{folded_hint}，可能已折叠或序号不存在"
            ));
        }
        // 保护尾部：最后 MIN_RECENT_KEEP 条不得进入请求的折叠范围
        // （条目数不足保护尾时全部受保护，无任何可折叠区间）
        if self.entries.len() < MIN_RECENT_KEEP {
            return Err(format!(
                "未折叠条目仅 {} 条（≤ 保护尾 {MIN_RECENT_KEEP} 条），无可折叠区间",
                self.entries.len()
            ));
        }
        let protected_from = self.entries[self.entries.len() - MIN_RECENT_KEEP].seq;
        if to_seq >= protected_from {
            return Err(format!(
                "折叠范围 m{from_seq}–m{to_seq} 覆盖保护尾部（最后 {MIN_RECENT_KEEP} 条，自 m{protected_from} 起），请把 to_seq 提前"
            ));
        }
        // 边界吸附：范围内的 tool_call 声明/结果配对不完整 → 扩展区间
        let (from_snapped, to_snapped) = self.snap_tool_call_pairs(from_seq, to_seq);
        // 以实际覆盖的条目边界为准（吸附只会扩大区间）
        let real_from = self
            .entries
            .iter()
            .find(|e| e.seq >= from_snapped)
            .map(|e| e.seq)
            .unwrap_or(from_snapped);
        let real_to = self
            .entries
            .iter()
            .rev()
            .find(|e| e.seq <= to_snapped)
            .map(|e| e.seq)
            .unwrap_or(to_snapped);
        // 与已有块区间重叠校验（块位于 entries 的 seq 缺口中）
        if let Some(b) = self
            .blocks
            .iter()
            .find(|b| b.seq_start <= real_to && b.seq_end >= real_from)
        {
            return Err(format!(
                "折叠范围 m{real_from}–m{real_to} 与已有块 {}（m{}–m{}）区间重叠，请分段折叠",
                b.id, b.seq_start, b.seq_end
            ));
        }
        // 生成块（id 计数器单调递增，decompress 后也不复用）
        self.block_counter += 1;
        let id = format!("b{}", self.block_counter);
        let block = FoldBlock {
            id: id.clone(),
            seq_start: real_from,
            seq_end: real_to,
            summary,
            tier: 1,
            created_at: chrono::Local::now().to_rfc3339(),
        };
        // 摘出被折叠条目（保持剩余 entries 原有顺序）
        let mut folded: Vec<ContextEntry> = Vec::new();
        let mut kept: Vec<ContextEntry> = Vec::with_capacity(self.entries.len());
        for e in self.entries.drain(..) {
            if e.seq >= real_from && e.seq <= real_to {
                folded.push(e);
            } else {
                kept.push(e);
            }
        }
        self.entries = kept;
        // 原文入内存缓存；块按 seq_start 升序插入
        self.originals.insert(id.clone(), Arc::new(folded.clone()));
        let pos = self.blocks.partition_point(|b| b.seq_start < real_from);
        self.blocks.insert(pos, block.clone());
        // FoldStore 落盘（失败不阻断折叠，仅告警 —— 内存缓存仍可 decompress）
        if let Some(store) = &self.fold_store {
            if let Err(e) = store.append(&block, &folded) {
                tracing::warn!("FoldStore 落盘失败（折叠仍在内存生效）: {e}");
            }
        }
        // 重建请求字节流（折叠使 prefix cache 从折叠点失效，属预期代价）
        self.rebuild_log();
        Ok(id)
    }

    /// 回填块原文：从 blocks 移除，originals（内存优先，缺失走 FoldStore）按 seq 插回
    ///
    /// `full=true` 全量原文逐条还原；`full=false` 只回填一条摘要级占位消息。
    /// 返回恢复条数（full=false 恒为 1）。
    pub fn decompress_block(&mut self, block_id: &str, full: bool) -> Result<usize, String> {
        let pos = self
            .blocks
            .iter()
            .position(|b| b.id == block_id)
            .ok_or_else(|| {
                let known = if self.blocks.is_empty() {
                    "当前没有任何块".to_string()
                } else {
                    format!(
                        "现有块: {}",
                        self.blocks.iter().map(|b| b.id.as_str()).collect::<Vec<_>>().join(", ")
                    )
                };
                format!("块 {block_id} 不存在（{known}）")
            })?;
        // 先取原文再摘块，保证失败路径不破坏状态
        let originals: Option<Arc<Vec<ContextEntry>>> = if full {
            self.originals
                .remove(block_id)
                .or_else(|| self.load_originals_from_store(block_id))
        } else {
            None
        };
        if full && originals.is_none() {
            return Err(format!(
                "块 {block_id} 原文不可恢复：内存缓存缺失且 FoldStore 未启用或无记录"
            ));
        }
        let block = self.blocks.remove(pos);
        if full {
            let orig = originals.expect("已校验非空");
            let count = orig.len();
            for e in orig.iter() {
                self.insert_entry_sorted(e.clone());
            }
            self.rebuild_log();
            Ok(count)
        } else {
            // 摘要级占位回填：一条 system 消息承载块摘要 + 说明
            let placeholder = Message::new(
                Role::System,
                format!(
                    "【折叠摘要 {} m{}–m{}（已解压·摘要级）】\n{}\n（占位说明：原文未回填，如需逐条原文请在块存在时使用 full=true）",
                    block.id, block.seq_start, block.seq_end, block.summary
                ),
            );
            self.insert_entry_sorted(ContextEntry {
                seq: block.seq_start,
                msg: placeholder,
            });
            self.originals.remove(block_id);
            self.rebuild_log();
            Ok(1)
        }
    }

    /// 关键词检索块摘要 + 尾部消息（不区分大小写 contains 匹配）
    ///
    /// 返回带块 id / seq 定位的命中行，例如：
    /// - `[b1] m5–m18: …匹配行…`（块摘要命中）
    /// - `m23 [用户]: …匹配行…`（未折叠条目命中）
    pub fn search_summaries(&self, query: &str, limit: usize) -> Vec<String> {
        let mut hits: Vec<String> = Vec::new();
        if limit == 0 {
            return hits;
        }
        let needle = query.to_lowercase();
        if needle.is_empty() {
            return hits;
        }
        // 块摘要（历史更早，优先列出）
        for b in &self.blocks {
            if b.summary.to_lowercase().contains(&needle) {
                hits.push(format!(
                    "[{}] m{}–m{}: {}",
                    b.id,
                    b.seq_start,
                    b.seq_end,
                    first_matching_line(&b.summary, &needle)
                ));
                if hits.len() >= limit {
                    return hits;
                }
            }
        }
        // 未折叠尾部条目
        for e in &self.entries {
            if e.msg.content.to_lowercase().contains(&needle) {
                hits.push(format!(
                    "m{} [{}]: {}",
                    e.seq,
                    role_label(&e.msg),
                    first_matching_line(&e.msg.content, &needle)
                ));
                if hits.len() >= limit {
                    return hits;
                }
            }
        }
        hits
    }

    /// 折叠账本状态（bcp_status 输出用）：
    /// 估算 token、块数（各 tier）、未折叠条数、可折叠范围、缓存命中率
    pub fn fold_status(&self) -> String {
        let tier1 = self.blocks.iter().filter(|b| b.tier == 1).count();
        let tier2 = self.blocks.iter().filter(|b| b.tier >= 2).count();
        let est = self.estimated_tokens();
        let prefix_tokens =
            ((self.immutable_prefix.len() as f64) / self.bytes_per_token).round() as usize;
        let unfolded = self.entries.len();
        let span = match (self.entries.first(), self.entries.last()) {
            (Some(f), Some(l)) => format!("m{}–m{}", f.seq, l.seq),
            _ => "—".to_string(),
        };
        let ranges = self.compressible_ranges();
        let ranges_str = if ranges.is_empty() {
            "无（历史已全部折叠或仅剩保护尾部）".to_string()
        } else {
            ranges
                .iter()
                .map(|(f, t, tok)| format!("m{f}–m{t} (~{tok} token)"))
                .collect::<Vec<_>>()
                .join("；")
        };
        let cache = if self.usage_records.is_empty() {
            "未启用（无 usage 数据）".to_string()
        } else {
            let (hit, miss, _pt, ct) = self.usage_totals();
            let total = hit + miss;
            if total == 0 {
                "未知（最近请求 hit/miss 均为 0）".to_string()
            } else {
                format!(
                    "{:.1}%（hit {hit} / miss {miss}，completion {ct}，最近 {} 条请求）",
                    hit as f64 * 100.0 / total as f64,
                    self.usage_records.len()
                )
            }
        };
        format!(
            "折叠账本状态:\n\
             - 估算 token: {est}（prefix ~{prefix_tokens}，校准比率 {:.2} bytes/token）\n\
             - 折叠块: {}（tier1: {tier1}，tier2+: {tier2}）\n\
             - 未折叠条目: {unfolded}（{span}）\n\
             - 可折叠范围: {ranges_str}\n\
             - 缓存命中率: {cache}",
            self.bytes_per_token,
            self.blocks.len()
        )
    }

    /// 列出最大可折叠范围（不含保护尾部、不与已有块重叠）
    ///
    /// 返回 `(from_seq, to_seq, 估算 token)`；范围按块间隔切分为若干段，
    /// 每段都是可整体折叠的最大区间（供 nudge 引导模型调 compress）。
    pub fn compressible_ranges(&self) -> Vec<(u64, u64, usize)> {
        let n = self.entries.len();
        if n <= MIN_RECENT_KEEP {
            return Vec::new();
        }
        // 候选区：除保护尾部外的全部未折叠条目
        let candidates = &self.entries[..n - MIN_RECENT_KEEP];
        let mut ranges = Vec::new();
        let mut run_start = 0usize;
        for i in 1..candidates.len() {
            // 相邻候选条目之间的 seq 缺口里若躺着一个块 → 在此切段
            let gap_has_block = self.blocks.iter().any(|b| {
                b.seq_start > candidates[i - 1].seq && b.seq_end < candidates[i].seq
            });
            if gap_has_block {
                ranges.push(range_estimate(&candidates[run_start..i], self.bytes_per_token));
                run_start = i;
            }
        }
        if run_start < candidates.len() {
            ranges.push(range_estimate(
                &candidates[run_start..],
                self.bytes_per_token,
            ));
        }
        ranges
    }

    /// API usage 回填：滚动窗口（最近 20 条）记账 + bytes→token 比率校准
    ///
    /// 校准用 `get_messages()` 装配时的字节快照（`last_assembled_bytes`）与
    /// prompt_tokens 实测值做 EMA；prompt_tokens 为 0 或无快照时跳过（不除零），
    /// 离群比率（超出 [0.5, 10.0]）直接丢弃。
    pub fn record_usage(
        &mut self,
        prompt_tokens: u64,
        cache_hit: u64,
        cache_miss: u64,
        completion_tokens: u64,
    ) {
        self.usage_records.push_back(UsageRecord {
            prompt_tokens,
            cache_hit,
            cache_miss,
            completion_tokens,
        });
        while self.usage_records.len() > USAGE_WINDOW {
            self.usage_records.pop_front();
        }
        if prompt_tokens > 0 {
            let bytes = self.last_assembled_bytes.get();
            if bytes > 0 {
                let observed = bytes as f64 / prompt_tokens as f64;
                if (RATIO_MIN..=RATIO_MAX).contains(&observed) {
                    self.bytes_per_token = (1.0 - RATIO_ALPHA) * self.bytes_per_token
                        + RATIO_ALPHA * observed;
                }
            }
        }
    }

    // ---- FoldStore 注入 ----

    /// 绑定 FoldStore（生产路径：PathManager 解析 `home/sessions/<id>/blocks.jsonl`）
    ///
    /// D22 铁律：路径由 PathManager::detect() 运行时解析，绝不烙绝对路径。
    pub fn set_fold_store(&mut self, session_id: &str) {
        match FoldStore::for_session(session_id) {
            Ok(store) => self.fold_store = Some(store),
            Err(e) => tracing::warn!("FoldStore 初始化失败（折叠将不落盘）: {e}"),
        }
    }

    /// 直接注入 FoldStore 路径（测试 / 特殊部署用，绕过 PathManager）
    pub fn set_fold_store_path(&mut self, path: impl Into<PathBuf>) {
        self.fold_store = Some(FoldStore::new(path.into()));
    }

    // ---- 请求装配 ----

    /// 构建发送到 API 的完整请求 body
    /// 返回序列化后的 JSON bytes（prefix + 账本：块摘要 + 未折叠 entries）
    pub fn build_request_body(&self) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&self.immutable_prefix);
        body.extend_from_slice(&self.append_only_log);
        body
    }

    /// 估算当前上下文的 token 数（prefix + 账本，按校准比率折算）
    ///
    /// 初始比率 2.0 bytes/token；`record_usage` 回填后自动收敛。
    /// `bytes_per_token` 恒 ≥ RATIO_MIN > 0，无除零风险。
    pub fn estimated_tokens(&self) -> usize {
        let total = self.immutable_prefix.len() + self.append_only_log.len();
        ((total as f64) / self.bytes_per_token).round() as usize
    }

    /// 检查是否需要压缩
    /// `ratio` 为 0.0~1.0 的阈值比例（如 0.8 表示 80%）
    pub fn needs_compress(&self, context_window: usize, ratio: f64) -> bool {
        self.estimated_tokens() > (context_window as f64 * ratio) as usize
            && self.entries.len() > MIN_RECENT_KEEP
    }

    /// 一次式压缩硬兜底（D23 2.6：> 90% 时自动折叠最老可折叠范围）
    ///
    /// 兼容旧调用点签名；内部改为基于 `fold_range`：把最老可折叠段
    /// （不跨越已有块、不含尾部预算）折成一个块，摘要文本由调用方
    /// 通过 `summarizer` 传入（闭包收到的是该段全文，无截断）。
    /// 单次只折一段；持续超阈值时逐轮继续收敛。
    pub fn compress<F>(&mut self, context_window: usize, ratio: f64, summarizer: F)
    where
        F: FnOnce(&str) -> String,
    {
        if !self.needs_compress(context_window, ratio) {
            return;
        }
        if self.entries.is_empty() {
            return;
        }
        // 尾部保护预算：至少 MIN_RECENT_KEEP 条，至多 TAIL_MAX_MSGS 条 / 预算字节
        let tail_limit = TAIL_BUDGET_TOKENS * 2; // bytes
        let mut tail_count = 0usize;
        let mut tail_bytes = 0usize;
        for e in self.entries.iter().rev() {
            let b = e.msg.content.len() + 50; // 粗略（与旧实现一致）
            if tail_count >= MIN_RECENT_KEEP
                && (tail_count >= TAIL_MAX_MSGS || tail_bytes + b > tail_limit)
            {
                break;
            }
            tail_count += 1;
            tail_bytes += b;
        }
        let hist_end = self.entries.len() - tail_count;
        if hist_end == 0 {
            return; // 全部条目都在保护尾内，无从折叠
        }
        // 最老可折叠段：从最老条目起，不跨越块间隔
        let mut run_end = hist_end;
        for i in 1..hist_end {
            let gap_has_block = self.blocks.iter().any(|b| {
                b.seq_start > self.entries[i - 1].seq && b.seq_end < self.entries[i].seq
            });
            if gap_has_block {
                run_end = i;
                break;
            }
        }
        if run_end == 0 {
            return;
        }
        let history = &self.entries[..run_end];
        // 历史文本：全文无截断（D23 修复旧 500 字符截断硬伤）
        let history_text = history
            .iter()
            .map(|e| format!("{}: {}", role_label(&e.msg), e.msg.content))
            .collect::<Vec<_>>()
            .join("\n");
        let summary = summarizer(&history_text);
        let from_seq = history.first().map(|e| e.seq).unwrap_or(1);
        let to_seq = history.last().map(|e| e.seq).unwrap_or(0);
        if let Err(e) = self.fold_range(from_seq, to_seq, summary) {
            // 失败时保留原状：装配层的孤儿净化仍是最后安全网，不影响本轮请求合法性
            tracing::warn!("硬兜底折叠失败（保留原状）: {e}");
        }
    }

    /// 获取所有消息（用于构建 ChatRequest）
    ///
    /// 装配顺序（D23 2.4）：prefix system → 各块摘要 system 消息 →
    /// 未折叠 entries 按 seq 序。发射前做 **tool_calls 配对净化**（防 API 400）：
    /// - assistant 消息的 tool_calls 中任一 id 缺少配对的 tool 结果消息
    ///   → 发射时剥离该 tool_calls（保留 content 原样发射）
    /// - tool 结果消息的 tool_call_id 不存在于任何 assistant tool_calls 声明中
    ///   → 降级为 user 消息原文发射（即旧行为的模拟文本）
    pub fn get_messages(&self) -> Vec<crate::api::ApiMessage> {
        // 快照本次装配的账本字节数（record_usage 校准用）
        self.last_assembled_bytes
            .set(self.immutable_prefix.len() + self.append_only_log.len());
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

    /// 获取未折叠消息（克隆；旧签名返回 `&[Message]`，D23 收敛后 entries
    /// 是唯一存储无法再借出连续切片，改为返回 Vec —— 当前无外部 slice 绑定调用方）
    pub fn messages(&self) -> Vec<Message> {
        self.entries.iter().map(|e| e.msg.clone()).collect()
    }

    /// 返回完整的消息列表（用于显示与构建请求）
    ///
    /// 首条是完整的 Immutable Prefix（layer1 + layer2 + layer3）作为 system 消息，
    /// 之后按 seq 序合并：各折叠块的摘要 system 消息 + 未折叠 entries。
    pub fn all_messages(&self) -> Vec<Message> {
        let mut msgs = Vec::with_capacity(1 + self.blocks.len() + self.entries.len());
        msgs.push(Message {
            role: Role::System,
            content: self.prefix_mgr.full_system_prompt(),
            tool_calls: None,
            tool_call_id: None,
        });
        msgs.extend(self.ledger_messages());
        msgs
    }

    // ---- 访问器 ----

    /// 获取 immutable prefix 的字节长度
    pub fn prefix_len(&self) -> usize {
        self.immutable_prefix.len()
    }

    /// 获取 log（prefix 之后的请求字节流）的长度
    pub fn log_len(&self) -> usize {
        self.append_only_log.len()
    }

    /// 获取未折叠条目数（兼容旧 scratch_count 名）
    pub fn scratch_count(&self) -> usize {
        self.entries.len()
    }

    /// 获取系统提示词文本
    pub fn system_prompt(&self) -> &str {
        &self.system_prompt
    }

    /// 热更新系统提示词（如知识库学习模式切换）
    ///
    /// 重建三层 prefix 并重新冻结。已有的折叠块与未折叠日志保留。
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

    // ---- 内部辅助 ----

    /// 账本体消息流（prefix 之后的部分）：块摘要 + 未折叠 entries，按 seq 序合并
    fn ledger_messages(&self) -> Vec<Message> {
        let mut msgs = Vec::with_capacity(self.blocks.len() + self.entries.len());
        let mut bi = 0usize;
        for e in &self.entries {
            // 块的 seq 区间与 entries 的 seq 互斥，seq_start < e.seq 即整块在前
            while bi < self.blocks.len() && self.blocks[bi].seq_start < e.seq {
                msgs.push(Self::block_summary_message(&self.blocks[bi]));
                bi += 1;
            }
            msgs.push(e.msg.clone());
        }
        while bi < self.blocks.len() {
            msgs.push(Self::block_summary_message(&self.blocks[bi]));
            bi += 1;
        }
        msgs
    }

    /// 重建 append_only_log（fold/decompress/clear 后调用）
    ///
    /// 序列化顺序与 ledger_messages 一致，保证 build_request_body
    /// 与 get_messages 的装配内容一致。
    fn rebuild_log(&mut self) {
        let mut bytes = Vec::new();
        for msg in self.ledger_messages() {
            bytes.extend_from_slice(&Self::serialize_message(&msg));
        }
        self.append_only_log = bytes;
    }

    /// 折叠块 → 装配用的摘要 system 消息（D23 2.4 格式）
    fn block_summary_message(b: &FoldBlock) -> Message {
        Message::new(
            Role::System,
            format!(
                "【折叠摘要 {} m{}–m{}】\n{}",
                b.id, b.seq_start, b.seq_end, b.summary
            ),
        )
    }

    /// 按 seq 有序插入一条 entry（decompress 回填用）
    fn insert_entry_sorted(&mut self, entry: ContextEntry) {
        let pos = self.entries.partition_point(|e| e.seq < entry.seq);
        self.entries.insert(pos, entry);
    }

    /// 边界吸附 tool_call 配对（D23 2.3）：返回扩展后的 (from, to)
    ///
    /// - 范围内 assistant.tool_calls 声明的 id，其配对 tool 结果在范围外 → 扩到包含之；
    /// - 范围内 tool 结果的声明 assistant 在范围外 → 同理向前扩展；
    /// - 循环至不动点（一次扩展可能引入新的跨界配对）。
    /// 只吸附**实际存在**的配对（中断轮次的无主孤儿不动，交给装配层净化）。
    fn snap_tool_call_pairs(&self, from_seq: u64, to_seq: u64) -> (u64, u64) {
        // 预计算：声明位置（id → assistant seq）与结果位置（id → 结果 seq 列表）
        let mut declared: HashMap<&str, u64> = HashMap::new();
        let mut results: HashMap<&str, Vec<u64>> = HashMap::new();
        for e in &self.entries {
            if let Some(calls) = &e.msg.tool_calls {
                for c in calls {
                    declared.entry(c.id.as_str()).or_insert(e.seq);
                }
            }
            if let Some(id) = &e.msg.tool_call_id {
                results.entry(id.as_str()).or_default().push(e.seq);
            }
        }
        let mut from = from_seq;
        let mut to = to_seq;
        loop {
            let mut changed = false;
            for e in &self.entries {
                if e.seq < from || e.seq > to {
                    continue;
                }
                if let Some(calls) = &e.msg.tool_calls {
                    for c in calls {
                        if let Some(rs) = results.get(c.id.as_str()) {
                            for &r in rs {
                                if r > to {
                                    to = r;
                                    changed = true;
                                }
                            }
                        }
                    }
                }
                if let Some(id) = &e.msg.tool_call_id {
                    if let Some(&d) = declared.get(id.as_str()) {
                        if d < from {
                            from = d;
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
        (from, to)
    }

    /// 从 FoldStore 加载块原文（内存缓存缺失时的兜底）
    fn load_originals_from_store(&self, block_id: &str) -> Option<Arc<Vec<ContextEntry>>> {
        let store = self.fold_store.as_ref()?;
        match store.load_originals(block_id) {
            Ok(entries) if !entries.is_empty() => Some(Arc::new(entries)),
            Ok(_) => None,
            Err(e) => {
                tracing::warn!("FoldStore 加载块 {block_id} 原文失败: {e}");
                None
            }
        }
    }

    /// usage 窗口累计值 (cache_hit, cache_miss, prompt_tokens, completion_tokens)
    fn usage_totals(&self) -> (u64, u64, u64, u64) {
        let mut hit = 0;
        let mut miss = 0;
        let mut pt = 0;
        let mut ct = 0;
        for r in &self.usage_records {
            hit += r.cache_hit;
            miss += r.cache_miss;
            pt += r.prompt_tokens;
            ct += r.completion_tokens;
        }
        (hit, miss, pt, ct)
    }

    // ---- 序列化辅助 ----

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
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

/// 消息角色标签（历史文本 / 检索定位行共用）
fn role_label(msg: &Message) -> &'static str {
    if msg.tool_call_id.is_some() {
        "工具"
    } else {
        match msg.role {
            Role::User => "用户",
            Role::Assistant => "AI",
            Role::System => "系统",
        }
    }
}

/// 取内容中第一条命中（小写 contains）的行，超长截断到 160 字符
fn first_matching_line(content: &str, needle_lower: &str) -> String {
    for line in content.lines() {
        if line.to_lowercase().contains(needle_lower) {
            let trimmed = line.trim();
            if trimmed.chars().count() > 160 {
                let head: String = trimmed.chars().take(160).collect();
                return format!("{head}…");
            }
            return trimmed.to_string();
        }
    }
    // 整体命中但单行未命中（如查询词含换行）→ 截前 160 字符
    let head: String = content.trim().chars().take(160).collect();
    if content.trim().chars().count() > 160 {
        format!("{head}…")
    } else {
        head
    }
}

/// 估算一段 entries 的 (from_seq, to_seq, token)
fn range_estimate(run: &[ContextEntry], bytes_per_token: f64) -> (u64, u64, usize) {
    let bytes: usize = run.iter().map(|e| e.msg.content.len() + 50).sum();
    let tokens = ((bytes as f64) / bytes_per_token).round() as usize;
    (
        run.first().map(|e| e.seq).unwrap_or(0),
        run.last().map(|e| e.seq).unwrap_or(0),
        tokens,
    )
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
        assert_eq!(ctx.next_seq, 1, "seq 从 1 起");
        assert!(ctx.blocks.is_empty());
        assert_eq!(ctx.bytes_per_token, INITIAL_BYTES_PER_TOKEN);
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
    fn test_entry_seq_monotonic() {
        // push_to_log / push_to_scratch 收敛为同一存储：seq 连续单调
        let mut ctx = Context::new("sys");
        for i in 0..5 {
            if i % 2 == 0 {
                ctx.push_to_log(Message::new(Role::User, format!("log{i}")));
            } else {
                ctx.push_to_scratch(Message::new(Role::Assistant, format!("scratch{i}")));
            }
        }
        let seqs: Vec<u64> = ctx.entries.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4, 5], "seq 必须从 1 起连续单调递增");
        assert_eq!(ctx.scratch_count(), 5);
    }

    #[test]
    fn test_context_scratch_converged_into_entries() {
        // D23 收敛语义：push_to_scratch == push_to_log，消息进入请求流
        let mut ctx = Context::new("prompt");
        ctx.push_to_scratch(Message::new(Role::Assistant, "thinking..."));
        assert_eq!(ctx.scratch_count(), 1);
        assert!(ctx.log_len() > 0, "scratch/log 收敛后应进入请求字节流");
    }

    #[test]
    fn test_context_clear_scratch() {
        let mut ctx = Context::new("prompt");
        ctx.push_to_scratch(Message::new(Role::Assistant, "thinking..."));
        ctx.clear_scratch();
        assert_eq!(ctx.scratch_count(), 0);
        // 无折叠块时 log 应被清空
        assert_eq!(ctx.log_len(), 0);
    }

    #[test]
    fn test_context_distill_scratch_to_log_noop() {
        // D23 收敛语义：distill 为空操作（push 时已进入 log）
        let mut ctx = Context::new("prompt");
        ctx.push_to_scratch(Message::new(Role::Assistant, "result"));
        let before = (ctx.scratch_count(), ctx.log_len());

        ctx.distill_scratch_to_log();

        assert_eq!(
            (ctx.scratch_count(), ctx.log_len()),
            before,
            "distill 应为空操作"
        );
        assert!(ctx.log_len() > 0);
    }

    #[test]
    fn test_messages_returns_unfolded_entries() {
        let mut ctx = Context::new("sys");
        ctx.push_to_log(Message::new(Role::User, "q1"));
        ctx.push_to_log(Message::new(Role::Assistant, "a1"));
        let msgs = ctx.messages();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, Role::User);
        assert_eq!(msgs[1].content, "a1");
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

    // ---- 压缩触发回归（阈值语义保留） ----

    #[test]
    fn test_estimated_tokens_grows_with_log() {
        let mut ctx = Context::new("system prompt");
        let t0 = ctx.estimated_tokens();
        assert!(t0 > 0, "prefix 本身应贡献 token");

        ctx.push_to_log(Message::new(Role::User, "hello"));
        let t1 = ctx.estimated_tokens();
        assert!(t1 > t0, "追加消息后估算 token 必须增长");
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
            "超过阈值后 needs_compress 必须为 true"
        );
    }

    #[test]
    fn test_needs_compress_respects_min_recent_keep() {
        let mut ctx = Context::new("system prompt");
        ctx.push_to_log(Message::new(Role::User, &"x".repeat(10_000)));
        // 条目数不足 MIN_RECENT_KEEP 时不压缩
        assert!(!ctx.needs_compress(100, 0.5));
    }

    // ---- 折叠 / 解压核心 ----

    /// 校验发射消息集无悬挂工具引用（防 API 400 不变式）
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

    /// 构造 N 条普通消息（seq 1..N）
    fn push_plain(ctx: &mut Context, n: usize) {
        for i in 1..=n {
            ctx.push_to_log(Message::new(Role::User, format!("消息{i}")));
        }
    }

    #[test]
    fn test_fold_range_and_decompress_full_roundtrip() {
        // 8 条消息 → 折中间 [m2, m6] → 解压 full → 逐条还原且请求字节流逐字节相等
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 8);
        let log_before = ctx.append_only_log.clone();
        let entries_before: Vec<ContextEntry> = ctx.entries.clone();

        let id = ctx.fold_range(2, 6, "中间 5 条的摘要".into()).expect("折叠应成功");
        assert_eq!(id, "b1");
        assert_eq!(ctx.blocks.len(), 1);
        assert_eq!(ctx.blocks[0].seq_start, 2);
        assert_eq!(ctx.blocks[0].seq_end, 6);
        assert_eq!(ctx.scratch_count(), 3, "未折叠尾部应剩 m1/m7/m8");
        assert!(
            String::from_utf8_lossy(&ctx.build_request_body()).contains("折叠摘要 b1 m2–m6"),
            "请求体应包含 D23 2.4 格式的块摘要消息"
        );

        let restored = ctx
            .decompress_block("b1", true)
            .expect("解压应成功");
        assert_eq!(restored, 5, "应逐条恢复 5 条原文");
        assert!(ctx.blocks.is_empty());
        // 逐条相等（seq + 消息本体）
        assert_eq!(ctx.entries, entries_before);
        // 请求字节流应恢复到折叠前（序列化确定性）
        assert_eq!(ctx.append_only_log, log_before);
    }

    #[test]
    fn test_fold_range_snaps_forward_to_tool_result() {
        // 范围内 assistant.tool_calls 的结果在范围外 → 扩展 to_seq 包含之
        let mut ctx = Context::new("sys");
        ctx.push_to_log(Message::new(Role::User, "q"));
        ctx.push_to_log(Message::assistant_with_tool_calls(
            "",
            vec![ContextToolCall {
                id: "call_f".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            }],
        ));
        ctx.push_to_log(Message::tool_result("call_f", "结果"));
        ctx.push_to_log(Message::new(Role::User, "q2"));
        ctx.push_to_log(Message::new(Role::User, "q3"));
        // 请求折叠 [m1, m2]（保护尾部 m4/m5）
        let id = ctx.fold_range(1, 2, "摘要".into()).expect("吸附后应成功");
        assert_eq!(id, "b1");
        assert_eq!(
            (ctx.blocks[0].seq_start, ctx.blocks[0].seq_end),
            (1, 3),
            "边界应吸附到包含 m3 的 tool 结果"
        );
        let msgs = ctx.get_messages();
        assert_no_dangling_tool_refs(&msgs);
        assert!(msgs.iter().any(|m| m.content.contains("折叠摘要")));
    }

    #[test]
    fn test_fold_range_snaps_backward_to_declaration() {
        // 范围内 tool 结果的声明 assistant 在范围外（更早）→ 扩展 from_seq
        let mut ctx = Context::new("sys");
        ctx.push_to_log(Message::assistant_with_tool_calls(
            "",
            vec![ContextToolCall {
                id: "call_b".into(),
                name: "run_cmd".into(),
                arguments: "{}".into(),
            }],
        ));
        ctx.push_to_log(Message::tool_result("call_b", "结果"));
        ctx.push_to_log(Message::new(Role::Assistant, "总结"));
        ctx.push_to_log(Message::new(Role::User, "q2"));
        ctx.push_to_log(Message::new(Role::User, "q3"));
        // 请求折叠 [m2, m3]（保护尾部 m4/m5）
        let id = ctx.fold_range(2, 3, "摘要".into()).expect("吸附后应成功");
        assert_eq!(
            (ctx.blocks[0].seq_start, ctx.blocks[0].seq_end),
            (1, 3),
            "边界应向前吸附到包含 m1 的声明"
        );
        assert_no_dangling_tool_refs(&ctx.get_messages());
        assert_eq!(id, "b1");
    }

    #[test]
    fn test_fold_range_snap_covers_parallel_calls() {
        // 一次声明两个并行调用：范围只含声明时吸附必须把全部结果拉进来
        let mut ctx = Context::new("sys");
        ctx.push_to_log(Message::new(Role::User, "q"));
        ctx.push_to_log(Message::assistant_with_tool_calls(
            "",
            vec![
                ContextToolCall {
                    id: "call_a".into(),
                    name: "tool_a".into(),
                    arguments: "{}".into(),
                },
                ContextToolCall {
                    id: "call_c".into(),
                    name: "tool_c".into(),
                    arguments: "{}".into(),
                },
            ],
        ));
        ctx.push_to_log(Message::tool_result("call_a", "a 结果"));
        ctx.push_to_log(Message::tool_result("call_c", "c 结果"));
        ctx.push_to_log(Message::new(Role::Assistant, "总结"));
        ctx.push_to_log(Message::new(Role::User, "q2"));
        // 请求折叠 [m1, m2]（保护尾部 m5/m6）
        ctx.fold_range(1, 2, "摘要".into()).expect("应成功");
        assert_eq!(
            (ctx.blocks[0].seq_start, ctx.blocks[0].seq_end),
            (1, 4),
            "吸附应覆盖两个并行调用的全部结果"
        );
        assert_no_dangling_tool_refs(&ctx.get_messages());
    }

    #[test]
    fn test_fold_range_rejects_protected_tail() {
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 5);
        // 保护尾部 = m4/m5
        let err = ctx
            .fold_range(1, 5, "s".into())
            .expect_err("覆盖保护尾部必须报错");
        assert!(err.contains("保护尾部"), "报错应说明保护尾部: {err}");
        let err2 = ctx
            .fold_range(3, 4, "s".into())
            .expect_err("to_seq 落在保护尾部内必须报错");
        assert!(err2.contains("保护尾部"));
        assert!(ctx.blocks.is_empty(), "失败的折叠不得改变状态");
        assert_eq!(ctx.scratch_count(), 5);
    }

    #[test]
    fn test_fold_range_rejects_empty_and_refolded() {
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 6); // 保护尾部 m5/m6
        ctx.fold_range(1, 3, "第一段".into()).expect("首次折叠成功");

        // 重复折叠同一区间：条目已摘除 → 清晰报错并指向已有块
        let err = ctx
            .fold_range(1, 3, "再来".into())
            .expect_err("重复折叠必须报错");
        assert!(err.contains("已折叠为块 b1"), "报错应指向已折叠的块: {err}");

        // 完全不存在的序号
        let err2 = ctx
            .fold_range(100, 200, "s".into())
            .expect_err("空区间必须报错");
        assert!(err2.contains("没有未折叠条目"));

        // from > to
        let err3 = ctx
            .fold_range(4, 2, "s".into())
            .expect_err("倒置区间必须报错");
        assert!(err3.contains("非法折叠区间"));
    }

    #[test]
    fn test_fold_range_rejects_overlap_with_existing_block() {
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 8); // 保护尾部 m7/m8
        ctx.fold_range(2, 4, "b1 摘要".into()).expect("折叠 b1");
        // 折叠 [m1, m6]：实际覆盖 m1/m5/m6，区间与 b1 [2,4] 重叠
        let err = ctx
            .fold_range(1, 6, "跨块".into())
            .expect_err("与已有块重叠必须报错");
        assert!(err.contains("重叠"), "报错应说明区间重叠: {err}");
        assert_eq!(ctx.blocks.len(), 1);
        // 分段折叠不重叠的部分应成功
        ctx.fold_range(1, 1, "m1 摘要".into()).expect("不重叠区间应可折叠");
        assert_eq!(ctx.blocks.len(), 2);
        assert_eq!(ctx.blocks[0].seq_end, 1, "块按 seq_start 升序排列");
    }

    #[test]
    fn test_decompress_unknown_block() {
        let mut ctx = Context::new("sys");
        let err = ctx
            .decompress_block("b404", true)
            .expect_err("不存在的块必须报错");
        assert!(err.contains("不存在"), "报错应说明块不存在: {err}");
    }

    #[test]
    fn test_decompress_full_true_missing_originals() {
        // 内存缓存被清且未启用 FoldStore → full=true 应报错且不摘块
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 6);
        ctx.fold_range(1, 3, "s".into()).expect("折叠成功");
        ctx.originals.remove("b1"); // 模拟内存丢失（私有字段，测试内可及）
        let err = ctx
            .decompress_block("b1", true)
            .expect_err("原文不可得时 full=true 必须报错");
        assert!(err.contains("不可恢复"), "报错应说明原文不可恢复: {err}");
        // 失败路径不得摘块
        assert_eq!(ctx.blocks.len(), 1);
    }

    #[test]
    fn test_decompress_full_false_placeholder() {
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 6);
        let id = ctx.fold_range(1, 3, "摘要内容 XYZ".into()).expect("折叠成功");

        let restored = ctx.decompress_block(&id, false).expect("摘要级解压应成功");
        assert_eq!(restored, 1, "摘要级回填恒为 1 条");
        assert!(ctx.blocks.is_empty(), "块应被消费");
        // 占位消息落在原块 seq_start 位置
        assert_eq!(ctx.entries[0].seq, 1);
        assert_eq!(ctx.entries[0].msg.role, Role::System);
        assert!(
            ctx.entries[0].msg.content.contains("摘要内容 XYZ"),
            "占位消息应携带摘要原文"
        );
        assert!(
            ctx.entries[0].msg.content.contains("摘要级"),
            "占位消息应说明这是摘要级回填"
        );
        // 消息序列仍单调
        let seqs: Vec<u64> = ctx.entries.iter().map(|e| e.seq).collect();
        assert!(seqs.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn test_fold_id_never_reused_after_decompress() {
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 6);
        let b1 = ctx.fold_range(1, 3, "s1".into()).unwrap();
        ctx.decompress_block(&b1, true).unwrap();
        // 重新折叠（entries 已恢复，需要避免保护尾部 m5/m6）
        let b2 = ctx.fold_range(1, 3, "s2".into()).expect("复折应成功");
        assert_eq!(b1, "b1");
        assert_eq!(b2, "b2", "块 id 从不复用（计数器单调）");
    }

    #[test]
    fn test_decompress_restores_seq_sorted_order() {
        // 折两块后交错解压，entries 的 seq 必须始终严格递增
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 10); // 保护尾部 m9/m10
        let b2 = ctx.fold_range(5, 6, "第二段".into()).unwrap();
        let b1 = ctx.fold_range(1, 3, "第一段".into()).unwrap();
        // 先解压靠后的块：entries 应为 m4..m8 + 恢复的 m5/m6 + m7/m8
        ctx.decompress_block(&b2, true).unwrap();
        let seqs: Vec<u64> = ctx.entries.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![4, 5, 6, 7, 8, 9, 10]);
        // 再解压靠前的块：恢复完整 m1..m10
        ctx.decompress_block(&b1, true).unwrap();
        let seqs: Vec<u64> = ctx.entries.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, (1..=10).collect::<Vec<u64>>(), "解压后应恢复完整 seq 序列");
    }

    // ---- 检索 ----

    #[test]
    fn test_search_summaries_hits_blocks_and_entries_ci() {
        let mut ctx = Context::new("sys");
        ctx.push_to_log(Message::new(Role::User, "讨论 Auth 模块的设计"));
        ctx.push_to_log(Message::new(Role::Assistant, "决定用 JWT"));
        ctx.push_to_log(Message::new(Role::User, "后续话题"));
        ctx.push_to_log(Message::new(Role::User, "auth 失败重试"));
        ctx.push_to_log(Message::new(Role::User, "tail2"));
        ctx.fold_range(1, 2, "Auth 模块决策：JWT".into()).unwrap();

        // 小写查询应同时命中块摘要（大写 Auth）与尾部条目（小写 auth）
        let hits = ctx.search_summaries("AUTH", 10);
        assert_eq!(hits.len(), 2, "大小写不敏感应命中块+条目: {hits:?}");
        assert!(hits[0].starts_with("[b1] m1–m2:"), "块命中应带块 id 与 seq 区间: {}", hits[0]);
        assert!(hits[1].starts_with("m4 [用户]:"), "条目命中应带 seq 与角色: {}", hits[1]);

        // limit 生效
        let limited = ctx.search_summaries("auth", 1);
        assert_eq!(limited.len(), 1);
        // 未命中返回空
        assert!(ctx.search_summaries("不存在的话题xyz", 5).is_empty());
    }

    // ---- 状态与 usage 校准 ----

    #[test]
    fn test_fold_status_reports() {
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 8);
        ctx.fold_range(1, 3, "s".into()).unwrap();

        let status = ctx.fold_status();
        assert!(status.contains("估算 token"));
        assert!(status.contains("折叠块: 1"));
        assert!(status.contains("未折叠条目: 5"));
        assert!(status.contains("未启用"), "无 usage 数据时应标注未启用: {status}");
        assert!(status.contains("可折叠范围"));

        // 回填 usage 后应出现命中率
        ctx.record_usage(1000, 600, 400, 200);
        let status2 = ctx.fold_status();
        assert!(status2.contains("60.0%"), "命中率应为 60%: {status2}");
        assert!(status2.contains("hit 600"));
    }

    #[test]
    fn test_record_usage_calibration_no_divzero() {
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 5);
        // 无快照 / prompt_tokens=0：不校准也不 panic
        ctx.record_usage(0, 0, 0, 0);
        assert_eq!(ctx.bytes_per_token, INITIAL_BYTES_PER_TOKEN);
        ctx.record_usage(0, 10, 10, 5);
        assert_eq!(ctx.bytes_per_token, INITIAL_BYTES_PER_TOKEN, "prompt_tokens=0 必须跳过校准");

        // 正常校准：先装配（快照字节），再回填 prompt_tokens=快照字节/1.0
        let _ = ctx.get_messages();
        let bytes = ctx.prefix_len() + ctx.log_len();
        assert!(bytes > 0);
        ctx.record_usage(bytes as u64, 0, bytes as u64, 0);
        // observed = bytes / bytes = 1.0 → EMA: 0.7*2.0 + 0.3*1.0 = 1.7
        assert!(
            (ctx.bytes_per_token - 1.7).abs() < 1e-9,
            "EMA 校准结果应为 1.7，实际 {}",
            ctx.bytes_per_token
        );
        // estimated_tokens 改用校准比率
        let total = ctx.prefix_len() + ctx.log_len();
        assert_eq!(ctx.estimated_tokens(), (total as f64 / 1.7).round() as usize);

        // 离群值（比率 100）应被丢弃
        ctx.record_usage(1, 0, 1, 0);
        assert!(
            (ctx.bytes_per_token - 1.7).abs() < 1e-9,
            "离群比率不得打歪校准"
        );

        // 滚动窗口：超过 20 条后最老的被挤掉
        for _ in 0..25 {
            ctx.record_usage(bytes as u64, 1, 1, 1);
        }
        assert_eq!(ctx.usage_records.len(), USAGE_WINDOW);
    }

    // ---- 可折叠范围 ----

    #[test]
    fn test_compressible_ranges_excludes_tail_and_blocks() {
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 8); // entries m1..m8，保护尾部 m7/m8
        ctx.fold_range(2, 4, "b1".into()).unwrap();
        // entries: m1,m5,m6,m7,m8；候选 m1,m5,m6；m1→m5 缺口里有 b1 → 切两段
        let ranges = ctx.compressible_ranges();
        assert_eq!(ranges.len(), 2, "应按块间隔切成两段: {ranges:?}");
        assert_eq!(ranges[0].0, 1);
        assert_eq!(ranges[0].1, 1);
        assert_eq!(ranges[1].0, 5);
        assert_eq!(ranges[1].1, 6, "保护尾部 m7/m8 不得进入范围");
        assert!(ranges.iter().all(|r| r.2 > 0), "每段应带正的 token 估算");

        // 条目不足保护尾时无范围
        let mut small = Context::new("sys");
        push_plain(&mut small, 2);
        assert!(small.compressible_ranges().is_empty());
    }

    // ---- 装配合法性与孤儿净化回归 ----

    #[test]
    fn test_get_messages_after_fold_openai_valid() {
        // 完整工具轮 + 普通轮折叠后：块摘要消息为 system、配对完整无 400 风险
        let mut ctx = Context::new("sys");
        ctx.push_to_log(Message::new(Role::User, "查天气"));
        ctx.push_to_log(Message::assistant_with_tool_calls(
            "",
            vec![ContextToolCall {
                id: "call_w".into(),
                name: "get_weather".into(),
                arguments: "{}".into(),
            }],
        ));
        ctx.push_to_log(Message::tool_result("call_w", "晴"));
        ctx.push_to_log(Message::new(Role::Assistant, "今天晴"));
        ctx.push_to_log(Message::new(Role::User, "q2"));
        ctx.push_to_log(Message::new(Role::User, "q3"));
        ctx.fold_range(1, 4, "天气查询一轮".into()).unwrap();

        let msgs = ctx.get_messages();
        // prefix system + 块摘要 system + q2 + q3
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0].role, "system");
        assert_eq!(msgs[1].role, "system", "块摘要装配为 system 消息");
        assert!(msgs[1].content.contains("折叠摘要 b1 m1–m4"));
        assert!(msgs[1].content.contains("天气查询一轮"));
        assert_no_dangling_tool_refs(&msgs);
        // 折叠后工具字段不进入请求体
        assert!(msgs.iter().all(|m| m.tool_calls.is_none() && m.tool_call_id.is_none()));
    }

    #[test]
    fn test_build_request_body_after_fold() {
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 6);
        ctx.fold_range(1, 3, "摘要 ABC".into()).unwrap();
        let body_bytes = ctx.build_request_body();
        let body = String::from_utf8_lossy(&body_bytes);
        assert!(body.contains("折叠摘要 b1 m1–m3"));
        assert!(body.contains("摘要 ABC"));
        assert!(body.contains("消息4"), "未折叠条目仍应出现在请求体");
        assert_eq!(body.len(), ctx.prefix_len() + ctx.log_len());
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
            "extend_prefix 注入的 volatile 层必须到达请求体"
        );
    }

    #[test]
    fn test_extend_prefix_keeps_prefix_valid_json() {
        let mut ctx = Context::new("system prompt");
        ctx.extend_prefix(b"\nlayer3 text");
        let body = ctx.build_request_body();
        // prefix 段必须是完整的 system 消息 JSON 对象 —— 早期实现直接往
        // 冻结 bytes 尾部拼裸文本，导致 prefix 非法
        let prefix_json = String::from_utf8_lossy(&body[..ctx.prefix_len()]).to_string();
        assert!(
            prefix_json.starts_with('{') && prefix_json.ends_with('}'),
            "prefix 必须是完整 JSON 对象: {prefix_json}"
        );
        let v: serde_json::Value =
            serde_json::from_str(&prefix_json).expect("prefix JSON 必须可解析");
        assert_eq!(v["role"], "system");
        assert!(v["content"].as_str().unwrap().contains("layer3 text"));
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

    // ---- 硬兜底 compress（一次式保留，内部走 fold_range） ----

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
        // 摘要应落在折叠块中（D23 后为块摘要消息）
        assert_eq!(ctx.blocks.len(), 1, "硬兜底应折出一个块");
        assert!(
            ctx.blocks[0].summary.contains("测试目标"),
            "调用方摘要文本应原样进入块"
        );
        assert!(
            ctx.all_messages()
                .iter()
                .any(|m| m.content.contains("折叠摘要") && m.content.contains("测试目标"))
        );
        // 未折叠尾部按预算保留
        assert!(ctx.scratch_count() > 0 && ctx.scratch_count() <= 20);
        assert_no_dangling_tool_refs(&ctx.get_messages());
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
        // 压缩后消息流中不应出现重复内容
        let msgs = ctx.all_messages();
        let mut seen = std::collections::HashSet::new();
        for m in msgs.iter().skip(1) {
            let key = m.content.clone();
            assert!(seen.insert(key), "压缩后出现重复消息");
        }
    }

    #[test]
    fn test_compress_receives_full_history_without_truncation() {
        // D23 修复：摘要器输入不再截前 500 字符
        let mut ctx = Context::new("sys");
        for i in 0..30 {
            ctx.push_to_log(Message::new(
                Role::User,
                format!("第{i}条 {}", "z".repeat(600)),
            ));
        }
        ctx.push_to_log(Message::new(Role::User, "tail1"));
        ctx.push_to_log(Message::new(Role::User, "tail2"));
        let captured = std::cell::RefCell::new(String::new());
        let captured = &captured;
        ctx.compress(1000, 0.5, |history| {
            *captured.borrow_mut() = history.to_string();
            "摘要".to_string()
        });
        let hist = captured.borrow();
        assert!(
            hist.len() > 10 * 600,
            "历史文本必须包含全部被折叠条目的全文（无 500 字符截断）: {}",
            hist.len()
        );
        assert!(hist.contains(&"z".repeat(600)));
        assert!(!hist.contains("tail1"), "保护尾部不得进入历史文本");
    }

    #[test]
    fn test_compress_never_produces_dangling_tool_refs() {
        // 超长 tool 结果会独自吃光 tail 预算 → 必须被折进历史段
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
        ctx.push_to_log(Message::tool_result("call_big", &"r".repeat(40_000)));
        ctx.push_to_log(Message::new(Role::User, "q2"));
        ctx.push_to_log(Message::new(Role::Assistant, "done"));

        assert!(ctx.needs_compress(1000, 0.5));
        let mut saw_tool_label = false;
        ctx.compress(1000, 0.5, |history| {
            saw_tool_label = history.contains("工具: ");
            "## Goal\ng\n## Pending\np".to_string()
        });
        // 历史文本标注应识别工具结果（而非误标为"用户"）
        assert!(saw_tool_label, "历史摘要标注应含「工具: 」");

        // 压缩后发射消息必须满足配对不变式（无悬挂 tool_call_id）
        let msgs = ctx.get_messages();
        assert_no_dangling_tool_refs(&msgs);
        // 摘要确实生成
        assert!(
            ctx.all_messages()
                .iter()
                .any(|m| m.content.contains("折叠摘要"))
        );
    }

    #[test]
    fn test_compress_progressive_folds_per_run() {
        // 持续超阈值时，每轮 compress 折掉最老可折叠段，块 id 递增
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 10); // m1..m10，尾部 m9/m10 受保护
        ctx.fold_range(1, 3, "b1 人工折叠".into()).unwrap();

        for i in 0..60 {
            ctx.push_to_log(Message::new(
                Role::User,
                format!("后{i} {}", "y".repeat(500)),
            ));
        }
        assert!(ctx.needs_compress(2000, 0.5));
        ctx.compress(2000, 0.5, |_| "第一段摘要".into());
        assert_eq!(ctx.blocks.len(), 2, "第二轮应折出 b2");
        assert_eq!(ctx.blocks[1].id, "b2");
        assert!(ctx.blocks[1].seq_start > ctx.blocks[0].seq_end);
        assert_no_dangling_tool_refs(&ctx.get_messages());
    }

    #[test]
    fn test_compress_noop_when_below_threshold() {
        let mut ctx = Context::new("sys");
        push_plain(&mut ctx, 6);
        ctx.compress(1_000_000, 0.5, |_| "不应被调用".into());
        assert!(ctx.blocks.is_empty(), "低于阈值时不得折叠");
        assert_eq!(ctx.scratch_count(), 6);
    }
}
