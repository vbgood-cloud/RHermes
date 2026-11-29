# D24: TUI Codex CLI 化改造（P1-P4：命令注册表 / 多行 composer / 命令面板与选择弹窗 / transcript·footer·活计时）

日期：2026-11-28
状态：已实施（P1 单独提交 59fbd13；P2+P3 合并提交）

## 决策背景

用户要求 TUI 界面向 OpenAI Codex CLI 靠拢。调研（docs/research/codex-tui-report.md，组团两路：Codex 源码精读 + RHermes 现状盘点）得出三档方案：

- A 档（完全对齐架构）：改写为 inline viewport + 终端原生 scrollback，~3000+ 行新基建，推翻 D21 滚动成果，Windows 兼容面大 → 否决。
- B 档（Codex 风格 UX 落在现有全屏架构）：P1-P5 分阶段，每阶段独立交付 → **用户批准 B 档核心（P1-P3）**。
- C 档（轻量外观）→ 未选。

composer 依赖决策：tui-textarea 0.7.0（及其 master）依赖 ratatui ^0.29，与本项目 ratatui 0.30.2 类型不兼容，无法引入（Codex 自身也是 176KB 自研 textarea）→ **自研迷你 composer**。

## 方案与改动

### P1（提交 59fbd13）——命令注册表 + 状态机骨架

- `src/tui/command_registry.rs`（407 行）：23 命令统一注册表（Local 18 / Router 5；`/skills` 为 `/skill` 别名），`CommandEntry{name,aliases,description,source}` + `lookup()` / `filter()`；取代分裂的 ALL_COMMANDS 与 router 白名单。
- `src/tui/mod.rs`：Enter 臂 ~695 行单体拆为 `handle_submit()` / `dispatch_local_command()` / `dispatch_plain_message()`；`InputMode{Normal,Palette,Selection}` 状态机字段；未知斜杠命令改为给相近建议、不外发（旧版会当普通文本发给 LLM）；ApiEvent::Thinking 空实现修复（thinking_buffer 累积 + 💭 尾部 ≤3 行渲染）；/help 按真实键位+注册表重写。

### P2 ——多行 composer

- `src/tui/composer.rs`（561 行）：逻辑行 `Vec<String>` + 字符级 (row,col) 光标；insert/newline/backspace 行首合并/delete 行尾合并/跨行移动；unicode-width 贪心软折行（中文双宽）；`visual_height/cursor_visual/visual_lines`；自渲染（Rounded 边框「 输入 」+ placeholder + >8 可视行内部滚动 + terminal 级光标）。
- mod.rs 集成：`input+cursor_pos` 字段替换为 `composer`；布局输入区 `Length(1)` → `Length(visual_height.clamp(1,8)+2)`；**Shift+Enter / Ctrl+J 换行**（不启用 kitty keyboard protocol，注释与 /help 说明）；Enter 提交取 text() 快照（running 早退/未知命令路径不丢输入）；↑↓ 三级分流（补全选择 → 行间移动 → 首行/末行才历史浏览）；**bracketed paste**：run() 进出对 Enable/DisableBracketedPaste，`Event::Paste` → `handle_paste`（CRLF 归一、100_000 字符截断、多行不误提交）。
- Cargo.toml：crossterm 0.29 加 `features = ["bracketed-paste"]`（Event::Paste/EnableBracketedPaste 均为 feature-gated，实测验证）。

### P3 ——命令面板 Codex 化 + 通用选择弹窗

- `src/tui/selection.rs`（365 行）：`SelectionItem{label,hint}` + `SelectionPopup{title,items,selected}`；↑↓ 循环 / select_index（1-9 直达，越界忽略）/ selected_item / render（Clear + 圆角 Block，锚点上方居中，宽 ≤56，高 ≤8+3，选中反显，底部键位提示行，>8 条滚动）。通用组件，后续 P4+ 可复用。
- mod.rs：App.selection 字段 + `InputMode::Selection` 键位接管（其余键忽略，popup 缺失自愈）；`handle_submit` 在 Router 转发前拦截**无参 `/model use`** → `build_provider_selection()`（Config::load 现读、router 同款过滤：api_key 非空或 ollama/lmstudio、按名排序、★ 标 default_provider）开弹窗；确认后经 `channel_inbound_tx` 发 `"/model use {name}"` 走既有 router 链（切换+熔断重置+粘性+持久化+回复），**弹窗纯 UI 壳，router/api 零改动**；config 失败/空 providers 降级照旧转发；Esc 取消不动 composer。
- `render_suggestion_popup` 重写 Codex 风格：`› 命令 描述` 行式（名 Cyan / 描述 DarkGray / 选中反显）、Router 命令 `→ ` 前缀、宽 min(终端宽-2,64)、高 min(n,8)+2、▲▼ 滚动指示；Enter 在裸 `/` 或尾空格时只补全不提交（让用户补参数）。

## 验证

- `cargo test --offline --lib`：**488 passed / 0 failed**（P1 前 437 基线 → P1 +21 → P2 +27 → P3 +24）；kb_e2e 集成 2 passed。
- 测试要点：composer 编辑/折行/粘贴 20 项；shift+enter/ctrl+j/paste/↑历史 7 项集成；selection 状态+TestBackend 渲染 10 项；/model use 弹窗开启/确认收包（mpsc 通道断言 InboundMessage 格式）/Esc/数字直达/降级 14 项；两次复跑盘上状态稳定。

## 代价

- mod.rs 3420 行（原 2708）；新增 composer.rs 561 + selection.rs 365；依赖零新增（crossterm 加 feature 不加包）。
- release 体积/编译时长预计持平（无新依赖）。

## 已知简化（遗留风险，接受）

- running 时输入区从「等待响应...」固定文案改为灰暗显示实际内容。
- Backspace 无条件清建议弹窗（行首无删除时视觉微差）。
- 软折行无断词（长英文单词硬折）；composer 滚动无指示条。
- system 提示走现有 System 样式（Yellow+DIM），非精确 Gray（Message 无 per-message 颜色字段）。
- kitty keyboard protocol 未启用：拿不到 Shift+Enter 的终端用 Ctrl+J（/help 已注明）。
- InputMode::Palette 保留但行为=Normal（面板由 cmd_suggestions 驱动），为后续预留。

## P4 ——transcript 弹窗、footer、活计时（补做）

- `src/tui/transcript.rs`：完整会话记录弹窗。`Ctrl+T` 打开并持有消息快照，↑↓ 滚动，PageUp/Home 顶部，PageDown/End 底部，Esc / `Ctrl+T` 关闭；按弹窗宽度重排长行并收敛滚动边界。
- `InputMode::Transcript`：弹窗按键接管，popup 缺失时自愈回 Normal；主布局增加 footer 行。
- footer：`? 快捷键 · Ctrl+T 记录 · Shift+Enter 换行 · 折叠预算 {估算 / 窗口} tokens`；估算优先读活跃全局 Context（router/session 模式），分母为 D23 `[context].window_tokens`。
- 活计时：状态行补分钟格式（`1m 05s`），运行中仍按帧刷新。
- 验证：`cargo test --offline --lib tui::tests -q` **53 passed / 0 failed**；新增 transcript 开关、快照渲染、footer 渲染 3 项。P4 原先已落地的智能体运行状态可视化保持不变。

## 未做项（P5）

- P5：工具调用 Codex 式 cell（`• Ran …` + `└` 输出预览 + spinner），需扩 ApiEvent::ToolResult。
- A 档 inline viewport + 原生 scrollback 架构（永久搁置，理由见调研报告）。

## P5 第一批 ——完整输出可诊断（2026-11-29）

- `ApiEvent::ToolResult` 新增 `output` 完整输出字段；TuiSink 不再只发 200 字符预览。
- TUI 结果 cell 改 head+tail 截断：前 6 行 + 末 4 行，中间显示 `… +N lines`，另设 400 字符硬上限。
- `Message` 新增 `tool_output`（serde default，兼容旧会话），TUI 保存完整输出快照；`Ctrl+T` transcript 增加「完整工具输出」分区。
- 覆盖：head/tail 截断、末行保留、完整输出随消息保存、transcript 展示完整尾部输出。

## P5 第二批 ——思考流修复 + 折叠状态直达（2026-11-29）

- 根因修复：`provider/transport.rs` 之前收到 `reasoning_content` 是空实现，导致 TUI 永远看不到思考过程；现在逐 chunk 转发 `ApiEvent::Thinking`。
- TUI 新增 `/acp` 本地命令：优先读活跃全局 Context，回退本地 Context，直接上屏 `fold_status()`（估算 token、折叠块 tier 统计、未折叠条目、可折叠范围、缓存命中率）。
- 命令注册表增加 `/acp`；`/skills` 保持 `/skill` 别名。

## 踩坑记录

- crossterm 0.29 的 `Event::Paste` / `EnableBracketedPaste` / `DisableBracketedPaste` 全部 gated 在 feature `bracketed-paste` 之后（event.rs:419-443/561-562），不开 feature 直接编译失败。
- ratatui 0.30.2 测试提取 Buffer 文本时双宽 CJK 续格被 reset() 成 " "（symbol 非空、cell_width==1），必须复刻 Buffer Debug impl 的 skip 步进（skip=max(skip,cell_width())-1）才能拿到连续中文。
- LNK1104 cannot open ...rhermes-*.exe = 挂死测试进程锁文件：`Get-Process -Name "rhermes*"` + `Stop-Process -Id <pid> -Force`（sandbox tasklist 看不到时用 Get-Process）。
