# D21: TUI 渲染层升级 — ratatui 0.30 + pulldown-cmark + syntect

> 决策编号: D21
> 日期: 2026-11-20
> 状态: **已实施** —— v0.8.2 之后，`src/tui/` 渲染层重构
> 前置: 无（纯内部渲染层改造，不改协议、不改配置）
> 代码: `src/tui/mod.rs`（渲染主循环 + 滚动）、`src/tui/markdown.rs`（Markdown → ratatui `Line`）、`src/tui/render_cache.rs`（新增，渲染缓存）

## 一、为什么改

### 1.1 改造前的三个实际痛点

| 痛点 | 现象 | 根因 |
|------|------|------|
| 长行被截断 | 长段落/长代码行右侧直接看不到，且无法滚动到 | 内容用 `Paragraph` 渲染但**未设 `wrap`**；同时行数统计用 `content.lines().count()`，与真实折行数完全不符 |
| 滚动位置漂移 | PageUp 连按后「先不动、再突然跳」，滚动提示数字与实际不符 | `scroll_offset` 只在局部变量里被 clamp，**从未写回自身**，内部值可以无限增大 |
| 流式卡顿 | 输出越长越卡，每帧全量重解析所有消息的 Markdown | 每个 chunk 到达都触发整屏 `render_markdown`，且无任何缓存；流式期间还在跑语法高亮 |

### 1.2 为什么选 ratatui 而不是其他库

调研（crates.io 实测 + 参考实现核对）结论：

- **ratatui**：事实标准。总下载 73.4M / 近期 27.9M，0.30.2（2026-06-19）。OpenAI Codex CLI 的 TUI（`codex-rs/tui`）就是 ratatui + crossterm，且同样用 pulldown-cmark + syntect 做 Markdown 与高亮——AI 智能体 TUI 是当前 ratatui 最大的驱动力场景。
- 其他候选（tui-rs 已停更、cursive 偏传统 GUI 式、egui 非终端）在「终端 + 流式文本 + 大量历史消息滚动」这个组合上都不如 ratatui 直接。

本项目原本就用 ratatui 0.29，因此这不是换库，而是**把已有的 ratatui 用对**：升级到 0.30 拿到官方的 `Paragraph::line_count` 精确行数测量，再用官方生态补齐 Markdown 与高亮。

## 二、改了什么

### 2.1 依赖（`Cargo.toml`）

```toml
ratatui = { version = "0.30.2", features = ["unstable-rendered-line-info"] }
crossterm = "0.29"
pulldown-cmark = { version = "0.13", default-features = false }
syntect = { version = "5", default-features = false, features = ["parsing", "plist-load", "dump-load", "regex-fancy"] }
two-face = { version = "0.5", default-features = false, features = ["syntect-fancy"] }
```

**关键取舍**：

- `unstable-rendered-line-info`：为了 `Paragraph::line_count(width)`。名字带 unstable，但它是 0.30 官方 API 且正是解决「行数测量与渲染不一致」的唯一正确方式；比自写折行估算可靠得多（中文双宽、宽字符边界都能对齐）。
- `syntect` 用 **`regex-fancy`（纯 Rust 正则后端）** 而非默认的 `onig`：避免引入 Oniguruma 的 C 依赖，Windows 上免 C 工具链、绿色部署更稳。代价是高亮速度略慢，但有渲染缓存兜底（见 2.3）。
- `two-face` 提供 `bat` 的语法/主题集合（比 syntect 自带默认集丰富得多），并同样选 `syntect-fancy` 保持纯 Rust。
- `pulldown-cmark` 关掉默认 features（`getopts`/`html`），只用解析器。

### 2.2 Markdown 渲染（`src/tui/markdown.rs`）

从**手写逐行解析**（297 行，只认 `#`/`-`/`**`/`` ` `` 等少数模式）换成 **pulldown-cmark 事件驱动**（CommonMark 完整语义）+ syntect 代码高亮。

对外签名保持 `pub fn render_markdown(content: &str) -> Vec<Line<'static>>` 不变，既有测试与调用方零改动。新增 `pub fn render_plain(content: &str) -> Vec<Line<'static>>`——流式输出期间的快路径，按行直出、不经解析器也不跑高亮。

视觉风格沿用旧版（`▌` 引用、` • `/`N. ` 列表、40 宽 `━` 分隔线、代码块头 ` rust ━━━…`、标题 `N. text`），保证观感连续，不是推倒重来。

高亮用 `two_face::syntax::extra_no_newlines()` + `two_face::theme::extra()`，`OnceLock` 缓存（首次加载约几十 ms，只付一次）。主题按 `PREFERRED_THEMES = ["base16-ocean.dark", "Nord", "base16", "Solarized (dark)"]` 顺序挑第一个可用的。

### 2.3 渲染缓存（`src/tui/render_cache.rs`，新增）

每帧都重解析所有历史消息是流式卡顿的主因。缓存键设计：

```rust
struct CacheKey { fp: Fingerprint, width: u16, plain: bool }
struct Fingerprint { len: usize, head_tail_hash: u64 }  // 长度 + 首尾各 64 字节哈希
```

**为什么用「长度 + 首尾哈希」而不是全文哈希**：流式追加时内容每 chunk 都在变，全文哈希要扫全量字节；首尾哈希是 O(1)，且能可靠区分「追加」与「内容替换」（长度变或尾部变）。碰撞概率对渲染缓存而言完全可接受（碰撞最坏结果是短暂显示旧样式，下一帧自愈）。

`width` 进键是必须的：终端 resize 后折行数变化，必须重算。`plain` 区分流式快路径与完整解析。

容量 256 条，超出整体清空（简单，且真实会话里同时可见的消息远少于 256）。

### 2.4 滚动修复（`src/tui/mod.rs`）

三处：

1. **行数测量宽度感知**：`content_rows` 从 `msg.content.lines().count().max(1)` 改为 `render_cache.get(content, content_width, false).rows`，其中 `content_width = inner.width - 8`（前缀 `" ▶ 你 │ "` 约 7 列，取 8 保守）。测量与实际渲染用**同一个** `Paragraph::wrap(Wrap { trim: false })` 配置——这是精确的前提。
2. **`scroll_offset` 写回**：clamp 结果写回 `self.scroll_offset`，消除无限增长导致的跳变。
3. **真滚动条**：原来是叠在内容第一行上的文字 `"↑ 已滚动 N 行 ↑"`（遮挡内容），换成 ratatui `Scrollbar`（右侧内沿，`↑`/`↓`/`▐` 符号，`viewport_content_length` 反映视口占比）。

`render` / `render_main_panel` 因此需要 `&mut self`（缓存要写）。

## 三、验证

| 项 | 结果 |
|----|------|
| `cargo check --offline` | 通过（37 warnings，均为既有 never-read 类，无新增） |
| `cargo test --offline --lib` | **298 passed, 0 failed** |
| TUI 专项测试 | 33 passed（含 markdown 13 个、render_cache 9 个、既有 key handling 等） |
| 新增测试 | `test_rust_code_highlight_colors`（断言代码行产出 `Color::Rgb`）、`test_streaming_plain`、`test_list_bullet_and_ordered`、`test_emphasis_and_strikethrough`、`test_unterminated_code_fence`、render_cache 的 9 个（指纹/折行/中文双宽/宽度重算/溢出清空） |

**注意**：跑测试必须带 `$env:CARGO_INCREMENTAL="0"`。本机曾出现 rustc 1.99.1 在编译 `tests/kb_e2e.rs` 时 ICE，以及 proc-macro 产物损坏导致的 `E0462: found staticlib`——两者都是增量缓存/构建目录脏导致，`CARGO_INCREMENTAL=0` + `cargo clean -p <坏掉的包>` 可解，与代码本身无关。

## 四、代价

| 项 | 变化 |
|----|------|
| release 编译时间 | +1~2 min（syntect + two-face 语法集） |
| 二进制体积 | +2~4 MB |
| 依赖数 | +3（pulldown-cmark / syntect / two-face） |
| 运行时内存 | 渲染缓存 256 条 × 每条约几 KB |

换来的是：完整 CommonMark 语义、代码语法高亮、流式不再随长度线性变卡、滚动精确。

## 五、没做的事（以及为什么）

| 项 | 原因 |
|----|------|
| `tui-textarea` 多行输入框 | 当前单行输入 + 历史足够用，多行输入框会带来键位冲突（Enter 提交 vs 换行）与滚动嵌套复杂度，收益不匹配 |
| `EventStream` 异步事件 | 当前 100ms 轮询 `event::poll` 在本机负载下无感知延迟；改异步要重排整个主循环，风险大于收益 |
| `scrolling-regions` 增量渲染 | ratatui 0.30 的这个能力能进一步降低重绘量，但需要后端 writer 配合且与当前「整屏重算」结构冲突，留待后续 |
| `textwrap` 独立折行 | `Paragraph` 自带 `WordWrapper`（基于 `unicode-width` + `linebreak`），再引入 `textwrap` 是重复依赖 |
