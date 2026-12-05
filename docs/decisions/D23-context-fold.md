# D23: Context 折叠账本 — 内置 billion-context 式可逆压缩

> 状态：已实施（2026-11-27 立项，2026-11-28 三路完工+收口）。测试 438 通过（436 单测 + 2 集成，3 个 jev 凭证测试默认忽略），实现偏差见 §6。
> 背景讨论：与 billion-context（github.com/ranxianglei/billion-context，MIT+署名条款）对比后决定**仅借鉴机制、自写实现与提示词**（不逐字搬运其代码/提示词，规避署名义务）。
> 更名（2026-12-03）：四工具原以「ACP」命名，现更名 **BCP**（Billion-Context Protocol），把 "ACP" 之名让位给 Agent Client Protocol（编辑器↔Agent 协议）；本文其余历史表述同步更新。

## 1. 动机

现有三段式 Context 的压缩（`src/core/context.rs` `compress()`）有四个硬伤：

1. **一次式**：中间历史整体替换为单条摘要，老的摘要消息会被再次摘要，逐代失真；
2. **不可逆**：原文不落盘（`archive.rs` 只存 500 字符摘要，注释与行为不符），无法 decompress；
3. **保真差**：摘要器输入每条消息截前 500 字符（`session.rs:222`），模型根本看不到全文；
4. **哑触发**：固定 80% 阈值 + 窗口硬编码 128000（`session.rs:205`），模型无感知、不可参与。

目标：进程内实现 billion-context 的核心机制——**分块可逆折叠 + 模型驱动 + 检索 + 缓存经济性**。RHermes 自有请求路径（`build_request_body()`），不需要其代理/MITM 层。

## 2. 核心契约（三路工作流共用，签名以此为准）

### 2.1 数据结构（ctx-ledger 落地）

```rust
// src/core/context.rs
/// 会话内单调递增的消息序号（稳定锚点，等价 bili 的 mNNNNN）
pub struct ContextEntry { pub seq: u64, pub msg: Message }

/// 折叠块：一段已消化的历史 → 一条摘要
pub struct FoldBlock {
    pub id: String,        // "b1", "b2", ...
    pub seq_start: u64,    // 含
    pub seq_end: u64,      // 含
    pub summary: String,
    pub tier: u8,          // 1=直接摘要（P3 可选支持 2=摘要的摘要）
    pub created_at: String,// ISO-8601
}
```

Context 内部：`entries: Vec<ContextEntry>`（未折叠尾部，替代原 `scratch` 存储）+ `blocks: Vec<FoldBlock>`（按 seq 序）+ `originals: HashMap<String, Arc<Vec<ContextEntry>>>`（块原文，内存缓存）。**不改 `tui::Message` 本体**。

### 2.2 Context 新 API

```rust
impl Context {
    /// 折叠 [from_seq, to_seq] 为块；边界自动吸附 tool_call 配对；返回 block id
    pub fn fold_range(&mut self, from_seq: u64, to_seq: u64, summary: String) -> Result<String, String>;
    /// 回填原文（full=false 只回摘要级上下文占位，full=true 全量原文），返回恢复条数
    pub fn decompress_block(&mut self, block_id: &str, full: bool) -> Result<usize, String>;
    /// 关键词检索块摘要 + 尾部消息（P1 先 contains 匹配，FTS5 为进阶可选项）
    pub fn search_summaries(&self, query: &str, limit: usize) -> Vec<String>;
    /// bcp_status 输出：估算 token、块数、未折叠条数、可折叠范围（seq 区间+估算 token）、命中率
    pub fn fold_status(&self) -> String;
    /// 供 nudge：列出最大可折叠范围（不含保护尾部）
    pub fn compressible_ranges(&self) -> Vec<(u64, u64, usize)>;
    /// P2：API usage 回填，滚动校准 bytes→token 比率并记账
    pub fn record_usage(&mut self, prompt_tokens: u64, cache_hit: u64, cache_miss: u64, completion_tokens: u64);
}
/// 工具层全局句柄（session 启动时注入）
pub fn set_global_context(ctx: Arc<Mutex<Context>>);
pub fn with_global_context<R>(f: impl FnOnce(&mut Context) -> R) -> Option<R>;
```

### 2.3 折叠边界规则（防 API 400）

`fold_range` 的 `[from_seq, to_seq]` **吸附到 tool_call 配对完整边界**：范围内的 `assistant.tool_calls` 声明的 id，其配对 tool 结果在范围外 → 扩展范围包含之；范围内的 tool 结果其声明在范围外 → 同理。`get_messages()` 现有孤儿净化（context.rs:362–443）保留为最后安全网。

### 2.4 请求装配

`build_request_body()` / `get_messages()`：immutable_prefix → 按块（每块一条 system 消息 `【折叠摘要 {id} m{seq_start}–m{seq_end}】\n{summary}`）→ 未折叠 entries 按 seq 序。**prefix 冻结逻辑不动**。

### 2.5 四个内置工具（bcp-tools 落地，均 parallel_safe=false）

| 工具 | 参数 | 行为 |
|---|---|---|
| `compress` | `{from_seq: u64, to_seq: u64, content: string}` | 模型自写摘要 → `fold_range`；结果回报省了多少 token |
| `decompress` | `{block_id: string, full: bool}` | `decompress_block` |
| `search_context` | `{query: string, limit: number=5}` | `search_summaries` |
| `bcp_status` | `{}` | `fold_status` |

工具经 `with_global_context` 操作 Context。系统提示词新增「压缩哲学」一节（bcp-tools 提供 `pub fn bcp_prompt_section() -> &'static str` 常量，session 层拼装）：何时压、保真铁律（路径带行号、函数签名、错误原文、决策 rationale、开放目标必须逐字保留）。

### 2.6 触发（P2，session-integration）

- **软 nudge**：估算 token > 60% 窗口 → 注入 system 消息列出可折叠范围，引导模型调 `compress`（节流：每 3 轮最多一次）；
- **硬兜底**：> 90% → 自动折叠最老可折叠范围，复用现有子请求摘要路径（**去掉 500 字符截断**）；
- 窗口入 config：`[context] window_tokens`（默认 128000），移除 session.rs:205 硬编码；
- 现有 `needs_compress`/`compress` 保留为硬兜底实现。

### 2.7 计量与台账（P2/P3）

- api 层解析 DeepSeek usage 扩展字段 `prompt_cache_hit_tokens` / `prompt_cache_miss_tokens`（serde default，缺省 0）；
- `record_usage` 滚动校准 bytes→token 比率（初始 2 bytes/token，中英混合自动收敛）；
- bcp_status 报告最近 20 请求命中率 + 每折经济学（折叠省的 token vs 缓存从折叠点失效的代价估算）。

### 2.8 持久化（FoldStore）

`home/sessions/<session_id>/blocks.jsonl`：每行 `{block, original_entries}`（原文序列化）。decompress 内存缺失时从盘加载。`archive.rs` 审计流保留。路径经 `PathManager::detect()` 解析（遵守 D22 相对路径铁律）。

## 3. 分工与写域

| 队友 | 写域 | 职责 |
|---|---|---|
| ctx-ledger | `src/core/context.rs`、`src/core/context_fold.rs`(新)、`src/core/archive.rs`、`src/core/mod.rs` | P0 全部 + 契约 API + 测试 |
| bcp-tools | `src/tools/bcp_tools.rs`(新)、`src/tools/builtin.rs`(仅注册行)、`src/tools/mod.rs` | P1 四工具 + 提示词节 + 测试 |
| session-integration | `src/agent/session.rs`、`src/core/config.rs`、`src/core/prefix_cache.rs`、`src/api/`(usage 字段) | P2 触发/校准 + P3 台账 + 全局句柄接线 + 测试 |
| Lead | `docs/decisions/D23-*.md`、集成缝合、全量测试、release 构建部署（e:\ai\new）、git 统一提交 | 审查与收口 |

约定：中文注释（`//!`/`//`）、测试内联 `#[cfg(test)] mod tests`、不动 `tui::Message`、不引入新依赖（serde_json/chrono 现有）。

## 4. 验收

1. `cargo test` 全绿（存量 325 不回归 + 新增折叠/边界吸附/持久化/工具/触发测试）；
2. 集成测试模拟长会话：软 nudge 出现、compress 可调、decompress 逐条还原、硬兜底生效、窗口不爆；
3. `cargo build --release` 后按 AGENTS.md 部署铁律拷贝 `target/release/rhermes.exe` → `e:\ai\new\`（被占用先 taskkill）；
4. D23 文档、代码统一提交 master。

## 5. 明确不做

代理/MITM 层、多客户端矩阵、advisory 自更新、T2 梯次折叠（列为后续可选）、逐字搬运 bili 提示词。

## 6. 实施结果与契约偏差（2026-11-28 收口记录）

按 §4 验收执行：全量 `cargo test` 438 通过（436 lib + 2 kb_e2e 集成；3 个 jev 测试需凭证默认忽略）；release 构建部署按 AGENTS.md 铁律执行；分两个 commit 提交 master（D23 本体 + 并行的 tui 改造——后者是用户另一会话的工作，不属 D23 范围）。

与 §2 契约的偏差（均已 Lead 审查接受）：

1. **`get_messages()` → `messages()`** 返回 `Vec<Message>`（原 `&[Message]`）——entries 成为唯一存储后按值装配，兼容层 `get_messages` 保留转发；
2. **`fold_status()` 为统计口径**（token 估算/块数/未折叠条数/可折叠范围），不含逐块 id 清单——块 id 经 `search_context` 命中行 `[bN]` 前缀与 `decompress` 错误文本暴露，足够模型发现与引用；
3. **全局句柄为单例**（`OnceLock`），多会话并存时 `handle_message` 开头按当前会话 `set_global_context` 回合刷新覆盖（§2.2 缓解）；按 session 路由句柄表列为后续项；
4. **旧配置迁移**：`migrate_legacy_compression_ratio()`——`[agent].compression_ratio` 显式而 `[context]` 缺省时迁移并 warn；两者都显式时新键优先并 warn；
5. **`decompress` full=true 且原文不在内存账本时**（进程重启后未加载、blocks.jsonl 缺行）：报错并保留块不摘（安全失败——宁可失败也不静默丢摘要）；
6. 兼容层：`push_to_log`/`push_to_scratch`/`clear_scratch`/`scratch_count`/`needs_compress`/`compress` 保留旧签名转发，存量调用零改动（`distill_scratch_to_log` 为空操作）；孤儿净化（原 context.rs:362–443 的工具配对安全网）保留在装配路径。

> **后续更新（D26 P2，2026-12-04）**：第 3 条的「按 session 路由」已落地——新增 `core/session_scope.rs`，工具经 task-local 作用域访问所属会话的 Context/工作区，全局句柄降级为无作用域旧路径的回退；`ToolDispatcher` 为并行子任务显式复制作用域。

附带修复（立项时发现的三个存量 bug，契约动机 §1 第 2/3/4 条）：摘要输入 500 字符截断已去除（硬兜底走完整历史分段摘要）；`CONTEXT_WINDOW=128000` 硬编码已删除（入 `[context] window_tokens`）；`archive.rs` 归档保留为审计流（原文进 FoldStore blocks.jsonl，不再名不副实）。
