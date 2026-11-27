# OpenAI Codex CLI Rust TUI 深度调研报告

> 调研对象：GitHub `openai/codex` 仓库 `codex-rs/tui`（crate 名 `codex-tui`，Apache-2.0）。
> 调研方式：raw.githubusercontent.com 直抓源码全文精读（Cargo.toml、约 25 个核心源文件全文/大片段）。
> 所有路径均相对 `codex-rs/tui/`。调研日期：2026-11-27。

---

## ① 布局解剖

### 1.1 核心架构：不是全屏 TUI，而是「inline viewport + 终端原生 scrollback」

Codex TUI **没有**把整个屏幕做成 ratatui 终端。它的默认模式是：

```
┌────────────────────────────────────────────┐
│  （终端原生 scrollback —— 历史，普通终端内容）  │  ← insert_history 直接写入
│  › 你好，帮我重构这段代码                        │     用户消息 "› " 前缀
│  • Ran cargo build --release                 │     工具调用 cell
│    └ compiling...                            │     " └ " 输出前缀
│  已完成重构，主要改动是……                        │     agent markdown
│  ──────────── 以上是终端 scrollback ────────────│
│  ┌─────────── ratatui viewport（屏幕底部）──────┐│
│  │ • Working (2m 05s • esc to interrupt)     ││ ← status_indicator_widget
│  │ ╭─[Pasted Content 1200 chars #1]────────╮ ││ ← 粘贴占位条（可选）
│  │ │ Ask Codex to do anything_              ││ ← textarea（composer）
│  │ ╰────────────────────────────────────────╯ │
│  │ ? for shortcuts          72% context left ││ ← footer（footer.rs）
│  └───────────────────────────────────────────┘│
└────────────────────────────────────────────┘
```

- 历史行通过 `src/insert_history.rs` 的 `insert_history_lines_with_mode_and_wrap_policy()` 用 **ANSI scroll region**（`\x1b[{top};{bottom}r`）写入 viewport 上方的真实 scrollback；ratatui 只负责渲染屏幕底部固定高度的 viewport（composer+状态+footer）。
- viewport 高度是动态的：`desired_height(width)` 自底向上累加（footer 1 行 → composer 行数 → 弹窗 → 状态行），`Tui::draw(height, draw_fn)` 每帧先 flush 排队的历史行、必要时 `scrollback.grow_viewport()` 上滚腾出空间，再渲染 viewport。
- 关键文件：`src/tui.rs`（`Tui` 结构：`pending_history_lines: Vec<PendingHistoryLines>` 批量排队、`draw()` 内 `stdout().sync_update` 原子完成 flush+resize+render）、`src/custom_terminal.rs`（自研 Terminal，跟踪 `last_known_cursor_pos`/`viewport_area`）、`src/insert_history.rs`。

### 1.2 两种屏幕模式（`src/transcript_mode.rs`，全文仅 30 行）

`TranscriptMode::{Owned, Terminal}`：
- **Terminal**（默认）：上述 inline viewport + 原生 scrollback 模式。
- **Owned**（config `tui_fullscreen_transcript` 且启用 alt-screen）：进入 alternate screen，历史不再写 scrollback，由 `src/transcript_view.rs` 的 `TranscriptView` 全权渲染+内滚。
- 另有 `--no-alt-screen` / config `tui.alternate_screen ∈ {always,never,auto}`；弹窗（transcript overlay 等）会临时 `enter_alt_screen()` 把 viewport 扩到全屏，关闭后恢复（`tui.rs::enter_alt_screen/leave_alt_screen`，保存 `alt_saved_viewport`）。

### 1.3 屏幕区域与显示时机

| 区域 | 组件 | 何时显示 |
|---|---|---|
| 历史（scrollback / Owned 时 TranscriptView） | `history_cell/*` 各 cell | 永久；定稿内容 `insert_history_lines` 追加写入 |
| 运行状态行 | `src/status_indicator_widget.rs` | 任务/流式进行中，composer 上方一行 `•Working (2m 05s • esc to interrupt)`；流式提交期间隐藏避免重复 |
| 弹窗层（popup） | composer 上方或 overlay：斜杠命令面板/文件搜索/模型选择/审批 | 输入触发时；渲染在 composer 上方并用 `Clear` 清底层 |
| 输入 composer | `src/bottom_pane/chat_composer.rs` | 永久（最底部） |
| footer 提示行 | `src/bottom_pane/footer.rs` | 永久 1 行（快捷键总览模式多行） |
| 空状态动画 | `src/empty_state_animation.rs` | 首屏且 composer 空、无任何会话 cell 时（braille 花朵动画） |
| transcript 弹窗 | `src/pager_overlay.rs` | Ctrl+T 临时覆盖 viewport |

### 1.4 事件循环（`src/tui.rs` + `src/app.rs`）

`TuiEvent::{Key, Paste(String), Mouse, Resize(Size), Draw, Resume, FocusGained, FocusLost}` 经 `EventBroker`（tokio broadcast）分发；`FrameRequester` 合并重绘请求（`TARGET_FRAME_INTERVAL` 帧率限制，动画 32ms 调度）。绘制统一走 `Tui::draw(height, draw_fn)`：先 `flush_pending_history_lines`（写 scrollback），再 `terminal.draw_with_size` 渲染 viewport。

---

## ② 特性清单表

| # | 特性 | 交互细节 | 实现组件 | 源码位置 |
|---|---|---|---|---|
| 1 | 输入框 composer | 自研多行 textarea（**不用 tui-textarea**）；Enter 立即提交；Tab=任务运行中排队/空闲等同 Enter；shift+Enter（kitty 键盘增强协议）或 ctrl+j 换行；Vim 模式完整支持（insert/replace/`/`搜索）；`placeholder="Ask Codex to do anything"`；vim insert 光标 SteadyBar | `ChatComposer` + 自研 `TextArea` 状态机 | `src/bottom_pane/chat_composer.rs`（511KB 最大文件）、`src/bottom_pane/textarea.rs`（176KB） |
| 2 | 粘贴 | bracketed-paste（crossterm feature）+ **PasteBurst** 兜底：Windows 无 bracketed-paste 时把快速连续按键缓冲识别为粘贴（首字符短暂扣留+tick 刷出，`disable_paste_burst` 可关）；大粘贴→占位符 `[Pasted Content N chars]`（同尺寸 `#2 #3` 后缀），内容存 `pending_pastes`；图片粘贴→`[Image #N]` 占位+缩略图条（Up/Down 选中、Delete 删除） | crossterm `bracketed-paste` + PasteBurst 状态机 | `src/bottom_pane/chat_composer.rs`、`src/bottom_pane/paste_burst.rs`、`src/clipboard_paste.rs` |
| 3 | 输入历史 | ↑/↓ 翻历史；`ChatComposerHistory` 合并**持久跨会话历史**（纯文本）+本地会话历史（含图片附件）；双击 Esc 编辑上一条消息（backtrack，footer 显示 `esc again to edit previous message`） | `ChatComposerHistory` | `src/bottom_pane/chat_composer_history.rs`、backtrack 在 `src/app_backtrack.rs` |
| 4 | 历史搜索 | Ctrl+R 逆向搜索（fish 风格 `reverse-i-search: `），composer 内预览匹配，Enter 接受 Esc 恢复 | footer HistorySearch 模式 | `chat_composer.rs` + `bottom_pane/footer.rs` |
| 5 | 斜杠命令面板 | 输入 `/` 弹出；过滤=首 token 精确匹配优先、前缀匹配次之（**无模糊子串**，`/ac` 不含 compact）；空 filter 全列表且隐藏别名；高亮匹配前缀；行= `› /cmd  description`；↑↓循环跳过 disabled；**枚举顺序=展示顺序**（常用在前，禁止字母排序）；MAX_POPUP_ROWS=8；选中回车把命令插入 composer（Exact 时可直接执行）；同 filter 不重置滚动/选中 | `CommandPopup` + `ScrollState` + `GenericDisplayRow` | `src/bottom_pane/command_popup.rs`、`src/slash_command.rs`（60+ 命令枚举，strum kebab-case）、`src/bottom_pane/slash_commands.rs`、`src/bottom_pane/scroll_state.rs` |
| 6 | 斜杠命令系统 | 每命令 `description()` 静态文案；`supports_inline_args()`（`/review ...`）；`available_during_task()/available_when_disconnected()/is_visible()` 可用性门控；disabled 行显示原因 `requires a server connection` | `SlashCommand` 枚举 | `src/slash_command.rs` |
| 7 | 选择列表弹窗（通用） | /model、主题、审批等全部基于一个通用视图；数字键 1-9 直达（自动编号，disabled 行跳过编号，>9 停止自动编号）；↑↓/PgUp/PgDn/Ctrl+N/P 走可重映射 `ListKeymap`；toggle 行 `[x]/[*]/[ ]/[-]/[!]` 前缀；每行可带 `footer_hint`；tab 分组页签；搜索（Immediate 或 OnDemand 快捷键激活）；侧栏实时预览（主题选择器 side_content，宽屏左右分栏 MIN_LIST_WIDTH_FOR_SIDE=40，窄屏堆叠回退）；`on_selection_changed` 回调（主题实时预览） | `ListSelectionView` + `SelectionItem`(30+ 字段) + `SelectionViewParams` | `src/bottom_pane/list_selection_view.rs`（134KB）、`src/bottom_pane/selection_popup_common.rs`（GenericDisplayRow）、`src/bottom_pane/selection_tabs.rs`、`src/bottom_pane/scroll_state.rs` |
| 8 | 审批弹窗（Yes/No/Always） | Exec/ApplyPatch/Permissions/McpElicitation 四类请求统一转成 ListSelectionView；每选项绑定字母快捷键（y/n/a/r…来自可重映射 `ApprovalKeymap`）；**Esc 永远发送显式决定**（Cancel/Deny，绝不静默吞掉）；Ctrl+Shift+A 全屏审批视图；请求排队（`queue: Vec`）逐个处理；决定后写历史 cell `✔ You approved codex to run … this time`；Ctrl+C=取消当前 | `ApprovalOverlay`（impl `BottomPaneView`） | `src/bottom_pane/approval_overlay.rs`（99KB） |
| 9 | 底部弹窗容器 | `view_stack: Vec<Box<dyn BottomPaneView>>` 弹窗栈：输入只给栈顶，居中视图保留下层为背景；粘贴完成事件清空整个栈；Ctrl+C 分层路由（view 消费→composer→ChatWidget interrupt/双击 1s 退出）；Esc 语义：popup 活跃只关 popup 不 interrupt | `BottomPane` | `src/bottom_pane/mod.rs`（168KB）、`src/bottom_pane/view_stack.rs`、`src/bottom_pane/bottom_pane_view.rs` |
| 10 | transcript 弹窗 | Ctrl+T 打开（F3 查找）；**复用主 viewport**（不重渲染历史，直接滚动已有屏幕内容 `render_offset_content`）；TranscriptOverlay 支持鼠标选择/搜索/换行布局/懒加载更早历史（TranscriptHistoryState={Idle,LoadingOlder,…,Complete}）；工具 cell 有专属 `transcript_lines()`（显示全部输出）；时间动画 cell 提供 `transcript_animation_tick()` 防缓存冻结 | `Overlay::{Transcript,Static,Analytics}` | `src/pager_overlay.rs`、`src/pager_overlay/transcript.rs`+`scrolling.rs`、`src/transcript_view.rs` |
| 11 | 通用分页器 overlay | /model 详情等长内容：标题 `/ TITLE`、内容区（越界画 `~`）、底部 `─` 分隔线+右对齐 ` 42% `、2 行键提示 `↑↓ to scroll · pgup/pgdn to page · g/G to jump`；滚动全部走 keymap（支持 chord）；`CachedRenderable` 按 width 缓存 desired_height | `PagerView`/StaticOverlay | `src/pager_overlay.rs` |
| 12 | 流式渲染 | **双区域模型**：稳定区（已提交行→动画队列逐行进 scrollback）+尾部区（可变行→`StreamingAgentTailCell` 活动槽位）；markdown 换行门控（无 `\n` 不提交，防半行变形）；**表格 holdback**（管道表头+分隔行配对后整表保持可变直到块稳定；裸列表标记/未闭合 `$$` 数学/mermaid 围栏同样保持 tail）；ProsePreview 有界预览未完成半行；提交动画一行/tick（平滑）或批量 drain（追赶，adaptive_chunking）；finalize 时把流式行合并成单个 `AgentMarkdownCell`（源码驱动，resize 全量重渲）；迟到的 `[ref]: url` 触发 scrollback reflow | `StreamController`/`StreamCore` + `MarkdownStreamCollector` + `TableHoldbackScanner` | `src/streaming/controller.rs`、`src/chatwidget/streaming.rs`、`src/markdown_stream.rs` |
| 13 | 工具调用展示 | `• Ran <bash 语法高亮命令>`：bullet 运行中=spinner、成功=绿•、失败=红•；title Running/Ran/You ran；命令续行 `│` 前缀（最多 2 行超出 `… +N lines`）；输出块 `└` 前缀、dim、保留 ANSI、限 5 行 head+tail 截断 `… +N lines (⌃t to view transcript)`；连续 Read 合并 `• Exploring` 组；非零退出 `(exit N)` | `ExecCell` | `src/exec_cell/`（render.rs 等 7 文件） |
| 14 | diff 展示 | unified diff+右对齐行号+`+/-` gutter+语法高亮；**主题感知**：探测终端 bg 亮度选 Dark(#213A2B/#4A221D)/Light(GitHub 风 #dafbe1/#ffebe9) 调色板；256 色 idx22/52 或 194/224；**Ansi16 禁用背景**只留 fg；整个 hunk 拼接喂 syntect 保跨行状态；MAX_HIGHLIGHT_LINES=10000 超限跳过高亮；多文件块头 `• Edited N files (+X -Y)`+每文件 `└ path (+a -r)` 缩进 2 列 | `diff_render.rs` + diffy + syntect | `src/diff_render.rs`、`src/diff_model.rs`、`src/render/highlight` |
| 15 | 状态行 | `•Working (2m 05s • esc to interrupt) · inline_message`：spinner（effects.progress）+header shimmer 微光（effects.shimmer，ReducedMotion 关）；reasoning 摘要每 3500ms 换标题；details 行 `└` 前缀最多 3 行截断加 `…`；Esc 可重映射 | `StatusIndicatorWidget` | `src/status_indicator_widget.rs`（+子模块 header.rs/timer.rs/summary_shimmer.rs） |
| 16 | footer | 单行：左 `? for shortcuts · → for agents`（任务中变 `tab to queue message`）+右对齐 `72% context left`；宽度不够按优先级塌缩；可配 /statusline（model·git branch·context）；`HintLine::wrapped` 完整 hint 不可拆（溢出 ` …`），Button 带鼠标点击区间 | `Footer`+`FooterMode`+`footer_hint.rs` | `src/bottom_pane/footer.rs`、`src/footer_hint.rs`、`src/key_hint.rs` |
| 17 | 空状态 | braille 点阵「blossom」动画（50ms/帧），结束停在静帧；点击 stage 重播；条件：composer 空+全部 cell 是 startup cell+非 ReducedMotion；stage 21 行比例、最少 14 行 | `EmptyStateAnimation` | `src/empty_state_animation.rs`、`src/chatwidget/empty_state_policy.rs` |
| 18 | HistoryCell 抽象 | 所有历史内容的最小单元 trait：`display_lines(width)`/`desired_height(width)`（默认=ratatui Paragraph wrap 计数）/`transcript_lines()`/`scrollback_lines()`/`append_reasoning()`（活动组收留）/`copy_source()`（语义复制原文 md）等；渲染前 `Clear.render(area)` 防残影 | `HistoryCell` trait | `src/history_cell/mod.rs` |
| 19 | 键位系统 | 全部快捷键走 `RuntimeKeymap`（可重映射，支持 chord 如 ctrl-x page-up）；`KeyBinding.is_press` 处理跨终端差异（shift-a 匹配裸 'A'、ctrl-j 匹配 C0 LF）；C0 控制字符映射表；修饰键标签平台化（mac ⌃⇧⌥⌘）；AltGr 排除 | `RuntimeKeymap`+`key_hint.rs` | `src/keymap.rs`（188KB）、`src/key_hint.rs` |
| 20 | Markdown | pulldown-cmark→自渲染 span；syntect+two-face 语法高亮；表格 `─` 分隔线；软 wrap 用 textwrap+unicode-segmentation/width/bidi/linebreak（CJK/emoji 宽度正确、URL 不拆断、续行缩进）；OSC8 超链接（控制字符过滤防注入） | `markdown.rs`+`markdown_render.rs` | `src/markdown*.rs`（render 137KB） |
| 21 | 其他 | ？快捷键总览 overlay；Ctrl+G 外部编辑器；@文件搜索弹窗（异步）/ $技能弹窗/ mentions_v2 统一目录；`!` shell 模式；语音输入；宠物彩蛋（kitty graphics 图片）；桌面通知；OSC 终端 title | 各子系统 | `src/bottom_pane/shortcut_overlay.rs`、`src/file_search.rs`、`src/bottom_pane/skill_popup.rs`、`src/pets/` 等 |

---

## ③ Cargo.toml 依赖全表

来源：`codex-rs/tui/Cargo.toml`（raw 全文）。

| 依赖 | 版本/来源 | features | 用途 |
|---|---|---|---|
| ratatui | workspace | **scrolling-regions, unstable-backend-writer, unstable-rendered-line-info, unstable-widget-ref** | UI 框架（scrolling-regions 用于 scroll region 写历史） |
| ratatui-macros | workspace | — | 样式/布局宏 |
| crossterm | workspace | **bracketed-paste, event-stream** | 终端事件/ANSI |
| pulldown-cmark | — | html | markdown 解析 |
| syntect | 5 | default-features=false, parsing, plist-load, **regex-onig** | 语法高亮 |
| two-face | 0.5 | syntect-onig | 补全 syntect 语法/主题集 |
| textwrap | — | — | 自适应 wrap |
| unicode-width / unicode-segmentation / unicode-bidi / unicode-linebreak | — | — | 宽字符/断行/双向文本 |
| vtparse | — | — | VT 序列解析（测试/能力探测） |
| diffy | — | — | unified diff 生成/解析 |
| arboard | — | 非 android | 跨平台剪贴板 |
| clipboard-win | 5.4.3 | windows only | Windows 剪贴板 |
| winsplit | 0.1 | windows only | 窗口分屏检测 |
| codex-utils-fuzzy-match | 内部 | — | 模糊匹配（文件搜索等） |
| codex-mermaid | 内部 | — | mermaid 图渲染 |
| image | — | jpeg,png,gif,webp（windows 加 bmp） | 图片粘贴/内嵌 |
| color-eyre | — | — | 错误报告 |
| tokio | — | io-std, macros, process, rt-multi-thread, signal, test-util, time | 异步运行时 |
| 内部 workspace crate | — | — | codex-app-server-client/protocol/daemon, codex-core-plugins, codex-history, codex-message-history, codex-model-provider-info, codex-protocol, codex-rollout, codex-sandboxing, codex-terminal-detection, codex-user-input 等 |
| objc2-app-kit / objc2-clipboard | — | macos only | macOS 剪贴板 |
| nix / wl-clipboard-rs / zbus 4.4.0 | — | linux only | Linux 剪贴板(Wayland/DBus) |
| dev-deps: insta（快照测试）, vt100, wiremock, pretty_assertions, serial_test, ts-rs | | | 测试 |

**要点：没有 tui-textarea**——composer 的 textarea 是自研的（176KB，含 vim 状态机）。

---

## ④ src/ 模块清单及职责（改造蓝图）

### 顶层结构（lib.rs 全量 mod 声明，共 211 个顶层条目）

**核心骨架**：
- `src/lib.rs`（99KB）：crate 入口、全量 mod 声明、alt-screen 模式判定（`determine_alt_screen_mode`）、`TerminalRestoreGuard`（Drop 恢复终端）、`App::run` Box::pin 防栈溢出
- `src/tui.rs`：`Tui` 终端编排器——事件枚举/FrameRequester/alt-screen 切换/pending history 批量 flush/draw 主路径；子目录 `src/tui/`（alternate_screen, event_stream, frame_rate_limiter, frame_requester, history_tail, input_boundary, job_control, link_pointer, screen_size, scrollback, selection_clipboard, size_monitor, terminal_stderr, windows_console, windows_key_sequence）
- `src/custom_terminal.rs`（63KB）：自研 `Terminal<B>` 封装——跟踪 viewport_area、last_known_cursor_pos、`note_history_rows_inserted()`、kitty 图片保留、`clear_after_position`
- `src/insert_history.rs`（56KB）：**滚动策略核心**——scroll region 写历史（详见②#1）
- `src/app.rs`（73KB）+`src/app/`：App 顶层状态机、事件路由
- `src/app_event.rs`（71KB）：AppEvent 枚举（InsertHistoryCell/StartCommitAnimation/ConsolidateAgentMessage…）
- `src/chatwidget.rs`（91KB）+`src/chatwidget/`（47 文件）：会话主 widget——连接 bottom_pane 与 agent 事件流
- `src/bottom_pane/`（60+ 文件）：输入区+全部弹窗
- `src/history_cell/`（24 文件）：历史 cell 类型

**渲染管线**：
- `src/render/`：Renderable trait（desired_height+render）、ColumnRenderable/InsetRenderable、highlight（syntect 封装）
- `src/wrapping.rs`/`width.rs`/`line_truncation.rs`/`live_wrap.rs`：wrap/宽度/截断工具
- `src/terminal_hyperlinks.rs`：HyperlinkLine（OSC8 元数据+行 wrap 策略）
- `src/terminal_palette.rs`/`terminal_capabilities.rs`/`terminal_probe.rs`：OSC 10/11 默认色探测、色彩深度、kitty graphics/键盘增强探测
- `src/markdown.rs`+`markdown_render.rs`+`markdown_stream.rs`+`markdown_copy.rs`+`markdown_text_merge.rs`：markdown 渲染+流式+复制
- `src/streaming/`：流式控制器（controller.rs 核心）
- `src/transcript_view.rs`/`transcript_mode.rs`/`transcript_reflow.rs`/`transcript_image.rs`：Owned 全屏 transcript 模式

**功能子系统**：`exec_cell/`（工具调用 cell）、`diff_render.rs`、`status_indicator_widget/`、`statusline_metrics.rs`、`empty_state_animation/`、`onboarding/`、`startup_draft*.rs`（启动草稿）、`resume_picker.rs`（297KB 巨型）、`sidebar_chooser.rs`、`notifications/`、`pets/`、`clipboard_copy.rs`/`clipboard_paste.rs`/`clipboard_html.rs`、`keymap.rs`+`keymap_setup.rs`（键位系统）、`motion.rs`（ReducedMotion）、`shimmer.rs`、`screen_reader.rs`（无障碍）

### bottom_pane/ 子目录（输入+弹窗，60 文件）

| 模块 | 职责 |
|---|---|
| `mod.rs`（168KB） | BottomPane 容器：composer+view_stack+status+banner 装配、高度计算、Ctrl+C/Esc 路由 |
| `chat_composer.rs`（511KB）+`chat_composer/` | 输入框主状态机：键位/粘贴/占位符/弹窗触发/提交路径 |
| `textarea.rs`（176KB）+`textarea/` | 自研多行 textarea（vim 模式/kill buffer/搜索） |
| `chat_composer_history.rs` | 持久+会话输入历史合并 |
| `command_popup.rs`/`slash_commands.rs` | 斜杠命令面板 |
| `list_selection_view.rs`（134KB） | 通用选择列表（/model/审批/主题等全用它） |
| `selection_popup_common.rs` | GenericDisplayRow+列宽对齐模式 |
| `approval_overlay.rs`（99KB） | 审批弹窗（队列+显式取消） |
| `footer.rs`/`footer_hint.rs`* | 底部提示行 |
| `status_line.rs`/`status_line_setup.rs` | 可配置 statusline |
| `paste_burst.rs` | Windows 粘贴突发检测 |
| `scroll_state.rs`/`popup_consts.rs` | 滚动状态（MAX_POPUP_ROWS=8） |
| `skill_popup.rs`/`file_search_popup.rs`/`mentions_v2/` | @文件/$技能/提及弹窗 |
| `shortcut_overlay.rs`/`shortcut_hud.rs` | ? 快捷键总览/键位 HUD |
| `view_stack.rs`/`bottom_pane_view.rs` | 弹窗栈 trait（handle_key_event/is_complete/desired_height） |
| 其余 | mcp_server_elicitation(109KB)/hooks_browser_view/memories_settings_view/questions/request_user_input/warnings* 等 |

### chatwidget/ 子目录（47 文件，会话逻辑）

`streaming.rs`（流式编排）、`input_submission.rs`/`input_flow.rs`/`input_queue.rs`（提交/排队）、`tool_lifecycle.rs`/`tool_requests.rs`、`turn_lifecycle.rs`/`turn_runtime.rs`、`usage.rs`/`thread_usage.rs`（token 计数）、`transcript.rs`、`compaction.rs`、`statusline_reader/`、`user_messages.rs`、`empty_state_policy.rs` 等。

---

## ⑤ 对 RHermes 移植最有价值的 5 个实现要点

**1. 历史写终端原生 scrollback，viewport 只管底部（最大的架构差异）**
RHermes 目前是全屏 ratatui 内滚模式；Codex 的定稿历史用 ANSI scroll region（`\x1b[{top};{bottom}r` + `\r\n`）直接写 viewport 上方终端 scrollback（`insert_history.rs`），好处：终端原生滚动/搜索/回滚全部免费、长会话内存友好。移植最小路径：保留 ratatui 渲染底部 composer 区（viewport 高度=desired_height 累加），新历史行经 `SetScrollRegion`+`Print("\r\n")+行内容`+`ResetScrollRegion` 插入，再 `set_viewport_area` 下移。注意：viewport 未贴屏底时先用 reverse index `\x1bM` 下推；Zellij 等不可靠终端退化为 FullScreen 模式（原位写行+空行自然滚动）。URL-only 行不做 pre-wrap（保终端可点击），混合行 wrap 时不拆断 URL token。

**2. HistoryCell trait + desired_height(width) 契约**
所有历史内容实现 `HistoryCell`（`display_lines(width)` / `desired_height(width)` / `transcript_lines(width)` / `copy_source()`）。desired_height **必须用 ratatui `Paragraph::wrap.line_count(width)`** 计数而非逻辑行数（超宽 URL 会低估）。这个契约让 footer→composer→弹窗→状态行的总高度可以自底向上精确累加，viewport 动态伸缩。RHermes 可把现有 render_cache 升级为 cell+height 缓存（Codex 用 `CachedRenderable` 按 width 键缓存）。渲染前 `Clear.render(area)` 清活动区防流式/resize 残影。

**3. 流式双区域模型 + holdback 门控**
流式输出分「稳定区」（逐行经动画队列写 scrollback，一行/tick 平滑、积压时批量追赶）和「尾部区」（一个可变 cell 槽位反复重渲）。三个门控防止半成品上屏：markdown 只在 `\n` 边界提交（`MarkdownStreamCollector`）；管道表格从表头配对起整表 holdback（列宽随内容变）；未闭合 `$$` 数学/mermaid 围栏保持 tail。finalize 时把已发行的流式行合并回单个源码驱动 cell（resize 全量重渲）。RHermes 的流式 markdown 可直接套用这套三件套（collector/controller/holdback scanner 拆分清晰）。

**4. 自底向上弹窗栈 + 通用 ListSelectionView**
不要为每个弹窗写独立组件：`BottomPaneView` trait（handle_key_event/is_complete/desired_height/render）+ view_stack 栈顶拿输入，`ListSelectionView` 一个组件覆盖模型选择/审批/主题/技能所有场景（数字直达 1-9、ListKeymap 可重映射、toggle/复选/搜索/侧栏预览全是 SelectionItem 字段开关）。审批弹窗的铁律：**Esc 必须产生显式决定事件**（Cancel），绝不静默关闭。MAX_POPUP_ROWS=8 统一，行渲染用 `›  选中 / 数字. 未选` gutter + 描述列自动对齐（AutoAllRows 防滚动时列宽跳动）。

**5. 终端能力探测 + 降级阶梯**
启动时 OSC 探测（默认 fg/bg 色、光标位置、kitty 键盘增强、kitty graphics、bidi），全部有超时兜底（`terminal_probe.rs`/`terminal_capabilities.rs`）。据此分级：shift+Enter（kitty 协议）→无则 ctrl+j；bracketed-paste→无则 PasteBurst 时序检测；truecolor→256→16 色（diff 在 Ansi16 直接禁背景只留 fg）；ReducedMotion 关 shimmer/动画。footer/键名提示按平台渲染（mac ⌃⇧⌥⌘）。RHermes 面向 Windows 为主，最低要做的探测是 VT enable（`ENABLE_VIRTUAL_TERMINAL_PROCESSING`）+ 默认色查询 + legacy console 的粘贴兜底。

---

### 附：未查明项
- `chat_composer.rs` 511KB 未逐行精读（读了全部 doc 注释与关键路径：Enter/Tab/换行键/粘贴/占位符/历史搜索行为均已确认；vim 状态机内部实现细节未展开）。
- `resume_picker.rs`（297KB）、`pets/`、`onboarding/`、`startup_draft*.rs` 为外围功能，未精读。
- `keymap.rs` 188KB 只读了 key_hint 与默认键位表，完整默认键位矩阵未逐项导出。
