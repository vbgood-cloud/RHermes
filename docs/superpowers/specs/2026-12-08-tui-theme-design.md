# TUI 主题系统设计（内置预设 + 自编主题）

日期：2026-12-08
状态：**待批准**（批准后进入 writing-plans）
方案：A（语义 token 表 + 内置预设 + `home/themes/*.toml` 覆盖）

---

## 1. 背景与目标

RHermes 的 TUI 配色是硬编码在渲染代码里的（78 处 `Color::`），用户无法调整，也无法适配
浅色终端。目标有两条：

1. **切换主题**：内置若干配色，`/theme` 一键切换，立即生效、重启保留。
2. **自编主题**：用户能写自己的主题文件——只写想改的几个颜色就能成立，不需要抄一整份。

为什么值得做：TUI 是主力入口，配色直接决定长时间阅读的舒适度；浅色终端用户目前基本不可用
（正文白字、代码块暗底）。同时把散落的 78 处颜色收敛成语义 token，也为后续 UI 迭代降成本。

## 2. 现状（代码事实）

| 事实 | 位置 |
|------|------|
| 颜色调用 78 处：`tui/mod.rs` 39、`markdown.rs` 11、`selection.rs` 7、`transcript.rs` 6、`qrcode.rs` 5、`composer.rs` 4；其中 `qrcode.rs` 的 5 处**不在本次范围**（见下条），实际改造 **73 处** | `rg -c "Color::" src/tui` |
| `markdown.rs` 已有 9 个颜色/样式常量（`CODE_BG`、`HEADING_FG`、`QUOTE_STYLE`…），是一个未抽出的 8 色迷你主题 | `src/tui/markdown.rs:24-43` |
| 语法高亮主题硬编码：`PREFERRED_THEMES = ["base16-ocean.dark","Nord","base16","Solarized (dark)"]`，读不到配置 | `src/tui/markdown.rs:52`，`current_theme()` 在 `:70` |
| 渲染有缓存，key = 内容指纹 + 宽度 + plain 标志；换主题不清缓存会残留旧色 | `src/tui/render_cache.rs` `RenderCache::get` |
| **只有 3 处画了背景**（footer `:2407`、状态栏 `:2818`、弹窗 `:2909`），主面板/composer/selection/transcript 不画底 → 主区域一直透出终端背景 | `src/tui/mod.rs`、`selection.rs:139`（`Clear`） |
| `SelectionPopup` 已有实现并被 `/model use` 使用，可直接复用做主题选择器 | `src/tui/selection.rs`，`App::build_provider_selection` `mod.rs:2240` |
| `/config set` 是硬编码 match，需要新增一条臂 | `src/tui/mod.rs:3052` `set_config_value` |
| `Config::save()` 是整份 `toml::to_string_pretty`（**丢掉全部注释**）；`save_annotated()` 走模板合并、保留注释 | `src/core/config.rs:1236` / `:1242` |
| 配置无 `deny_unknown_fields`，也没有 `[ui]` 段 → 新增 `[ui]` 对旧配置、旧二进制双向兼容 | `src/core/config.rs:29` |
| `PathManager` 已有一组 `*_dir()`，新增 `themes_dir()` 是常规操作 | `src/core/path.rs:127-158` |
| `qrcode.rs` 的样式对用户不可见：三个调用方都把 `Line` 拍平成纯文本再显示（含 TUI 自己） | `src/lib.rs:729`、`src/gateway/mod.rs:211`、`src/channel/wechat/mod.rs:641` |
| `App` 的渲染函数全是 `&self` 方法，主题放 `App` 字段即可直接读，无须改调用链 | `src/tui/mod.rs:2377+` |

## 3. 目标 / 非目标 / 反目标

**目标**

- 26 个语义 token 覆盖本次范围内的全部颜色用途（73 处）；`default` 预设与当前视觉**像素级一致**。
- `/theme` 弹窗实时预览、Enter 落盘、Esc 回滚；`/theme set|list|path|reload|new|syntax` 子命令。
- `home/themes/<name>.toml` 自定义主题，字段可部分覆盖（`extends` 继承）。
- 语法高亮主题随 UI 主题联动，浅色主题不再出现暗底代码块。
- 主题切换无需重启；重启后保持。

**非目标（本期不做）**

- 逐控件/逐消息着色（粒度过细，维护成本不成比例）。
- 渐变、背景图、透明度。
- 主题文件热重载（文件监听）、`export/import`、按终端背景自动判明暗 —— 列入 P2 备选。
- 改动 ACP / Gateway / 微信等通道的输出；`/theme` 不进 ACP 命令面板（保持 13 条）。
- `src/tui/qrcode.rs` 整体不在范围内：它的 5 处颜色在三个调用方都会被拍平成纯文本，
  用户永远看不到；且 `render_ascii_qr` 被 gateway / wechat 复用，改签名会波及本不该动的模块。
  黑白模块反相同样不做（可读性优先）。

**反目标（做了就算失败）**

- 不配主题的现有用户升级后观感有任何变化。
- 主题文件写错导致 TUI 起不来或崩溃。
- 切换主题后部分消息仍是旧配色（缓存残留）。

## 4. 约束

- 仅改 `src/tui/` + `src/core/{config,path}.rs` + 文档；不新增外部依赖。
- 颜色必须落到 `ratatui::style::Color`；24 位色已有先例（syntect → `Color::Rgb`）。
- 可移动模式：主题目录跟随 `home/`（受 `RHERMES_DATA_ROOT` 影响），不放仓库。
- 遵循仓库约定：中文注释、`#[cfg(test)] mod tests` 内联、`apply_patch` 改文件。

## 5. 方案比较（已选 A）

| 方案 | 做法 | 结论 |
|------|------|------|
| **A（选定）** | 语义 token 表 + 4 个内置预设 + `home/themes/*.toml` 部分覆盖 + `/theme` 弹窗预览 | 同时满足"切换"与"自编"，且 `SelectionPopup`/配置加载/缓存失效路径都已存在 |
| B | 仅 `[ui.colors]` 若干键 + `/config set` | 无预览、无配色方案概念、语法高亮仍要另配；达不到"自编主题" |
| C | A + 文件监听热重载 + 导入导出 + 终端背景自动判定 | 收益真实但边界多（监听依赖、跨平台差异），降级为 P2 |

选择理由：73 处在范围内的调用点能干净收敛到 26 个语义角色（另 5 处在 `qrcode.rs`，样式不可见、
不改造）；`markdown.rs` 的 9 个常量证明这条路在本库是
现成的；用户侧"写 3 行就算一套主题"依赖 `extends` 继承，而继承实现成本很低。

## 6. 设计

### 6.1 数据模型

新模块 `src/tui/theme.rs`：

```rust
pub struct Theme {
    pub name: String,
    pub mode: ThemeMode,          // Dark | Light
    pub syntax: String,           // syntect 主题名（如 "base16-ocean.dark"）
    pub c: Palette,               // 26 个 token
}

pub struct Palette {
    pub bg: Color,                 // 全屏画布（默认 reset = 不铺底，与现状一致）
    pub panel_bg: Color,           // 需要实底的条/弹窗（默认 black = 现状）
    pub fg: Color,
    pub dim: Color, pub muted: Color,
    pub accent: Color, pub accent_frame: Color, pub heading: Color,
    pub user: Color, pub assistant: Color, pub system: Color,
    pub success: Color, pub warning: Color, pub error: Color,
    pub border: Color, pub border_focus: Color,
    pub surface_bg: Color, pub surface_fg: Color,
    pub selection_bg: Color, pub selection_fg: Color,
    pub code_bg: Color, pub code_fg: Color,
    pub quote_fg: Color, pub bullet_fg: Color, pub hr_fg: Color,
    pub thinking_fg: Color,
}
```

`Theme` 与 `Palette` 均 `Clone`；`App` 持有一份，切换时整体替换。

**背景语义（评审回填，关键）**：`bg` 是**全屏画布**，默认 `reset` —— 即不铺任何底色，
与今天的"主区域透出终端背景"完全一致；`panel_bg` 是那些本来就实心填充的条与弹窗
（footer、状态栏、命令弹窗、selection/transcript 弹窗内区），默认 `black`，与今天一致。
两者分离的原因：若把 `bg` 默认设成 `black` 并铺满全屏，非黑底终端的老用户会看到观感变化，
违反反目标；而若不做画布，`light` 主题就无法让"整屏变浅"（终端底色仍是深的）。
`default` 与 `light` 的取值见 6.5，等价性由测试 #1 锁死。

### 6.2 Token 表（含默认值与消费点）

默认值 = 当前硬编码值，保证 `default` 预设零视觉变化。

| token | 默认（ANSI） | 语义 | 主要消费点 |
|------|------|------|------|
| `bg` | reset | 全屏画布：每帧先铺一层底色（`reset` = 不铺，透出终端背景） | 新增的全屏 `Block` 填充（`render` 入口） |
| `panel_bg` | black | 实心条/弹窗底色 | footer `mod.rs:2407`、状态栏 `:2818`、命令弹窗 `:2909`、selection（`selection.rs:139` Clear 之后重铺）、transcript 内区 |
| `fg` | white | 正文 | `markdown.rs:30` NORMAL_FG、`mod.rs:2652`、`selection.rs:172`、`composer.rs:304` |
| `dim` | dark_gray | 最弱文本：提示、滚动条、次要说明、思考流前缀 | footer `:2399-2405`、思考前缀 `:2501`、滚动条 `:2698`、余额占位 `:2804`、弹窗描述 `:2883`、`selection.rs:177,202`、`transcript.rs:47,133`、`composer.rs:310`、`markdown.rs:228`（未知块的兜底样式） |
| `muted` | gray | 次级文本：引用、选中行副文本 | `markdown.rs:32` QUOTE、`selection.rs:175`、`composer.rs:301` |
| `accent` | cyan | 主强调（非角色色的强调） | `markdown.rs:26` 行内代码字、标题栏 `mod.rs:2437`、流式光标 `:2673`、计时 `:2755`、token 数 `:2782`、弹窗选中 `:2874,2878`、`selection.rs:168`、`transcript.rs:116` |
| `accent_frame` | light_cyan | 代码块边框 | `markdown.rs:36` CODE_FRAME_STYLE |
| `heading` | light_yellow | Markdown 标题 | `markdown.rs:28,388` |
| `user` | green | 用户消息 | `mod.rs:2475`、`transcript.rs:32` |
| `assistant` | cyan | 助手消息（含流式前缀） | `mod.rs:2476`、流式前缀 `:2518`、`transcript.rs:36` |
| `system` | yellow | 系统消息（自带 DIM） | `mod.rs:2477`、`transcript.rs:40` |
| `success` | green | 成功态：余额、学习主题、完成态、成本低档 | `mod.rs:2716,2721,2763,2800,2812` |
| `warning` | yellow | 警告态：运行中、累计成本、缓存率中档 | `mod.rs:2714,2723,2761,2776` |
| `error` | red | 失败态 | `mod.rs:2712,2725` |
| `border` | dark_gray | 普通边框/非焦点 | `mod.rs:2448,2894`、`selection.rs:144`、`composer.rs:286` |
| `border_focus` | cyan | 焦点边框（transcript） | `transcript.rs:116` |
| `surface_bg` | dark_gray | 标题栏底色 | `mod.rs:2440` |
| `surface_fg` | white | 标题栏前景 | `mod.rs:2440` |
| `selection_bg` | dark_gray | 选中行底 | `mod.rs:2875,2881`、`selection.rs:169,175` |
| `selection_fg` | cyan | 选中行主文本 | `mod.rs:2874,2878`、`selection.rs:168` |
| `code_bg` | dark_gray | 行内代码底 + 代码块兜底背景 | `markdown.rs:24,41,91` |
| `code_fg` | cyan | 行内代码字 | `markdown.rs:26,41` |
| `quote_fg` | gray | 引用（叠加 DIM） | `markdown.rs:32,377,413` |
| `bullet_fg` | green | 列表圆点 | `markdown.rs:38,309,314` |
| `hr_fg` | dark_gray | 分隔线 | `markdown.rs:34,219` |
| `thinking_fg` | dark_gray | 思考流预览（叠加 DIM） | `mod.rs:2649` |

共 **26 个 token**（评审回填：补了 `assistant` 与 `panel_bg`，并把此前漏记的 4 处
（`mod.rs:2476/2501/2716`、`markdown.rs:228`）归位）。默认值相同的各组——
`user`/`success`（green）、`assistant`/`accent`/`selection_fg`（cyan）、`system`/`warning`
（yellow）、`code_bg`/`selection_bg`/`surface_bg`（dark_gray）——语义各自独立，浅色与高对比
主题里通常会拉开差异，故不合并；`default` 预设把这些默认值原样保留，从而与现状逐像素一致。

### 6.3 颜色字面量语法

| 写法 | 例 | 说明 |
|------|------|------|
| 十六进制 | `"#7aa2f7"` / `"#fb3"` | 3 或 6 位，24 位色 |
| ANSI 名 | `"dark_gray"`、`"light_cyan"`、`"red"` | 覆盖 16 色；大小写不敏感 |
| 保留字 | `"reset"` | `Color::Reset`，让终端决定（配合 `bg` 可实现透明背景） |
| 索引色 | `"idx:240"` | `Color::Indexed(n)`，给 256 色终端用 |

解析失败 → 该字段报错（带 token 名与接受的写法），整份主题回退 `default` 并在 TUI 里给一条系统提示。

### 6.4 主题文件格式

`home/themes/<name>.toml`：

```toml
# ~/home/themes/solarized-ish.toml
name = "solarized-ish"        # 可省略，缺省取文件名
mode = "dark"                 # dark | light；影响默认语法主题与缺省值基底
extends = "default"           # 基座：内置预设名或另一个主题名（缺省 "default"）
syntax = "base16-ocean.dark"  # 可选；覆盖基座的语法主题

[colors]
bg      = "reset"
fg      = "#d8dee9"
accent  = "#88c0d0"
heading = "#ebcb8b"
```

规则：

- `[colors]` 内所有键可选，未写的继承 `extends`；`extends` 也可指向用户主题（递归深度上限 8，超限报错）。
- `[colors]` 使用 `deny_unknown_fields`：写错 token 名直接报错并列出合法键，避免"改了没生效"的静默失败。
- 文件不存在不是错误（内置预设即可满足）；`[ui].theme` 指向不存在的名字 → 回退 `default` + 警告。
- `name` 字段与文件名不一致时以文件名为准（避免两处真相）。

**主题名规则（评审回填）**：名字须匹配 `^[A-Za-z0-9][A-Za-z0-9_-]{0,47}$`，
解析路径时统一 `themes_dir.join(format!("{name}.toml"))` 且**拒绝含路径分隔符、`..`、
前导点或空名**的输入 —— 否则 `/theme set ../../config` 会把任意 TOML 当主题解析、
`/theme new ../x` 会写到主题目录之外。校验失败统一返回「非法主题名」错误，
`/theme set` 与 `/theme new` 均不触盘。

**内置名保留**：`default` / `light` / `nord` / `gruvbox-dark` 为保留名。
`home/themes/light.toml` 这类同名文件在加载时被**忽略并记一条警告**（`/theme list` 标注
「被忽略：与内置名冲突」），`/theme new light` 直接报错并建议换名。理由：内置名是
`extends` 的公共基座，允许影子会让同一份主题文件在不同机器上解析出不同结果。

**`mode` 与基座（评审回填）**：`extends` 缺省时，基座取与 `mode` 同名的内置预设
（`mode="dark"` → `default`，`mode="light"` → `light`）；这样"只写 `mode="light"` + 三行
颜色"就能得到可读的浅色主题，而不会继承深色的 `fg=white` 导致白底白字。
`extends` 显式给出时以它为准，文件自身的 `mode` 仅用于语法主题回退方向，可覆盖基座的 mode。

### 6.5 内置预设

| 预设 | mode | 定位 | syntax（校验后生效） |
|------|:---:|------|------|
| `default` | dark | 与当前视觉完全一致（`bg=reset`、`panel_bg=black`） | `base16-ocean.dark` |
| `light` | light | 浅色终端/白天 | `InspiredGitHub` → 回退 `base16-ocean.light` → `Solarized (light)` |
| `nord` | dark | 冷调低饱和 | `Nord` → 回退 `base16-ocean.dark` |
| `gruvbox-dark` | dark | 暖调高对比 | `gruvbox-dark` → 回退 `base16-ocean.dark` |

`light` 起始色值（实现时可微调，但需过 9.1 的对比度检查）：

```
bg #ffffff  panel_bg #f6f8fa  fg #1f2328  dim #8c959f  muted #57606a
accent #0969da  accent_frame #0550ae  heading #6639ba
user #1a7f37  assistant #0969da  system #9a6700  success #1a7f37  warning #9a6700  error #cf222e
border #d0d7de  border_focus #0969da  surface_bg #f6f8fa  surface_fg #1f2328
selection_bg #ddf4ff  selection_fg #0550ae
code_bg #eff1f3  code_fg #0550ae  quote_fg #57606a  bullet_fg #1a7f37
hr_fg #d8dee4  thinking_fg #8c959f
```

`nord` / `gruvbox-dark` 采用各自官方调色板（Nord: `#2e3440/#d8dee9/#88c0d0/#a3be8c/#bf616a`…；
gruvbox: `#282828/#ebdbb2/#83a598/#b8bb26/#fb4934`…），实现时以可读性为准微调。

### 6.6 加载、优先级与降级

优先级：`RHERMES_THEME` 环境变量 > `[ui].theme` > `"default"`。

```
Theme::load(name)                       // 目录 = PathManager::detect().themes_dir()
  ├─ 名字不合法                       → 错误（不触盘）
  ├─ 内置预设立名                      → 直接返回
  ├─ <themes_dir>/<name>.toml 存在     → 解析（含 extends 链、mode 基底规则）
  └─ 都没有                            → 回退 default + Warning(原因)

Theme::load_in(name, dir)               // 同上，但目录由调用方给定（测试/工具用）
```

**目录来源（评审回填）**：`themes_dir` 取自 `PathManager::detect().themes_dir()`，
它已内置 `RHERMES_DATA_ROOT` 覆盖逻辑（`path.rs:43-55`）。放在 `Theme::load` 内部而不是
`App::new` 的参数上，是为了不动 `App::new` 现有 8 处调用点（含测试）；单元测试一律用
`load_in` 指向 `tempfile` 目录，不碰真实 `home/`。

失败路径一律不 panic：`theme.rs` 返回 `(Theme, Option<String>)`，`App::new` 把 `Option<String>`
push 成一条 system 消息（如「⚠ 主题 solarized-ish 解析失败：未知 token `acccent`，已回退 default」）。

### 6.7 语法高亮联动

- `markdown.rs` 的 `current_theme()` 改为 `syntect_theme(name: &str) -> &'static Theme`，
  `ThemeSet` 仍用 `OnceLock` 缓存。
- 解析顺序：`Theme.syntax` → `mode` 对应的回退列表 → `PREFERRED_THEMES` → 主题集第一个。
  首次解析结果记到日志（`tracing::info!`），避免"配了没生效"难查。
- 代码块背景仍优先取 syntect 主题的 `settings.background`；缺失时用 `code_bg`。
- `/theme syntax` 列出当前可用的 syntect 主题名（从 `ThemeSet` 实时枚举），供用户填写。

### 6.8 渲染层改造

| 项 | 改法 |
|----|------|
| `markdown::render_markdown` / `render_plain` | 增加 `theme: &Theme` 参数；9 个常量改为从 `theme.c` 取值（`Style` 用函数构造） |
| `RenderCache::get` | 增加 `theme_gen: u64` 参数；`CacheKey` 增字段 `theme_gen` |
| `App` 新增字段 | `theme: Theme`、`theme_gen: u64`、`theme_dir: PathBuf` |
| `App::apply_theme(theme, persist)` | 赋值 + `theme_gen += 1` + `render_cache.clear()`；`persist=true` 时用 `save_annotated` 写 `config.toml` |
| 6 个 `render_*` 方法 | 39 处 `Color::X` → `self.theme.c.*`（逐行按 6.2 表替换） |
| 渲染入口（`draw` 循环） | 每帧先铺画布：`frame.render_widget(Block::default().style(Style::default().bg(theme.c.bg)), frame.area())`；`bg = reset` 时不产生任何像素，与现状一致 |
| 弹窗内区 | `selection.rs:139` / `transcript.rs:88` 的 `Clear` 之后用 `panel_bg` 重铺内区，避免在浅色主题上"挖洞"露出终端底色 |
| `selection.rs` / `composer.rs` / `transcript.rs` | 渲染函数加 `theme: &Theme` 参数（调用方是 `App`，直接传 `&self.theme`） |

`qrcode.rs` **不改造**（见 §3 非目标与 §2 的事实）：它的样式在三个调用方都被拍平成纯文本，
即便换成主题色也永远不可见，而改 `pub` 签名会波及 gateway / wechat。剩余 5 处 `Color::`
在本文档中明确记为**可接受残留**，实现后复查时不应把它们当作漏改。

### 6.9 命令面

注册表新增 1 条 `Local` 命令（`/theme`），`/help` 自动收录。

| 命令 | 行为 |
|------|------|
| `/theme` | 打开选择弹窗：内置 4 个（标「内置」）+ `home/themes/*.toml`（标文件名），当前项标「当前」 |
| `/theme set <name>` | 校验名字（见 6.4）→ 加载 → 应用并落盘；名字非法或不存在时给相近名建议 |
| `/theme list` | 文本列表：名称 / 来源（内置或路径）/ mode / syntax；被忽略的同名文件单列标注 |
| `/theme path` | 打印主题目录并确保存在 |
| `/theme reload` | 重新读取当前主题文件（编辑后不重启即可生效） |
| `/theme new <name>` | 以当前主题的解析结果生成一份带全部 26 个 token 注释的骨架；名字非法、与内置名冲突、或文件已存在则拒绝 |
| `/theme syntax` | 列出可用 syntect 主题名 |

弹窗交互（复用 `SelectionPopup`）：

- `↑/↓`、`j/k`、数字键直选：**即时预览**（只改内存，不落盘）
- `Enter`：确认并写入 `[ui].theme`
- `Esc`：回滚到打开弹窗前的主题（不落盘）
- 预览实现：`apply_theme(candidate, false)`，每次切换都清缓存

实现注意：`App` 现有字段 `selection: Option<SelectionPopup>` 被 `/model use` 使用，新增
`selection_kind: SelectionKind`（`Provider | Theme`）判别，避免两处逻辑互相误判；现有 6 个
`/model use` 弹窗测试必须保持绿。

### 6.10 配置面与启动接线

`src/core/config.rs`：

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiConfig {
    #[serde(default = "default_ui_theme")]
    pub theme: String,     // 默认 "default"
}
```

`Config` 增加 `#[serde(default)] pub ui: UiConfig`；`generate_template` 在 `[display]` 之后追加：

```toml
# ── TUI 主题 ──
# 内置：default / light / nord / gruvbox-dark
# 自定义：放到 home/themes/<name>.toml，此处填文件名
[ui]
theme = "default"
```

`set_config_value` 增加臂：`"ui.theme" => cfg.ui.theme = value`，调用方在成功后立刻
`self.apply_theme(Theme::load(...), false)`（`set_config_value` 是 `&self`，应用动作放在
`local_config_command` 的调用点做）。

**持久化方式（评审回填 + 实施修正，重要）**：`/theme set`、弹窗 Enter 与
`/config set ui.theme` 一律走 `theme::persist_selection(path, name)`——只定位并改写
`[ui]` 段内的 `theme` 键（没有 `[ui]` 就追加，顶层 `ui.theme = ...` 点号键也识别），
文件其余字节**逐字节保留**，包括用户手写注释与分区排版。

> 实施时发现：`Config::save_annotated()` 是用**模板重新生成**整份文件（只保留模板自带
> 注释，用户后加的注释仍会丢），达不到验收 #8 的意图；`Config::save()` 更会整份压成
> `toml::to_string_pretty`。因此改为单键定向改写，两者都不使用。

`App::new`：在结构体初始化后加载一次主题（`Theme::load`，失败降级 + 警告消息），
并缓存 `theme_dir` 供 `/theme path|new|reload` 使用；`themes_dir` 由 `PathManager::detect()`
解析（含 `RHERMES_DATA_ROOT`），不新增 `App::new` 参数。

`src/core/path.rs`：新增 `themes_dir()`（`home/themes`）并纳入 `ensure_dirs()`。

## 7. 逐文件改动清单

| 文件 | 改动 | 预估 |
|------|------|------|
| `src/tui/theme.rs` | 新增：Palette/Theme/mode/颜色解析/预设/加载与 extends/校验/scaffold | ~420 行（含 ~150 行测试） |
| `src/tui/mod.rs` | 3 个字段 + `apply_theme` + `App::new` 接线 + 画布填充 + 6 个渲染函数 39 处换色 + `/theme` 分发与名字校验 + `selection_kind` + `set_config_value` 新臂 | ~160 行 |
| `src/tui/markdown.rs` | 9 常量 → 参数化（含 `:228` 兜底样式）；`syntect_theme(name)`；`resolve_bg` 兜底接 token | ~90 行 |
| `src/tui/render_cache.rs` | key 增 `theme_gen`，`get` 增参 | ~15 行 |
| `src/tui/selection.rs` | 7 处换色 + 渲染签名加 `&Theme` + `Clear` 后重铺 `panel_bg` | ~20 行 |
| `src/tui/composer.rs` | 4 处换色 + 签名 | ~10 行 |
| `src/tui/transcript.rs` | 6 处换色 + 签名 | ~12 行 |
| ~~`src/tui/qrcode.rs`~~ | **不改**（样式不可见且被 gateway/wechat 复用，见 §3） | 0 |
| `src/tui/command_registry.rs` | 新增 `/theme` 条目 | ~8 行 |
| `src/core/config.rs` | `UiConfig` + 字段 + 模板 | ~40 行 |
| `src/core/path.rs` | `themes_dir()` | ~8 行 |
| `docs/tui-themes.md` | 新增用户指南（预设、自定义格式、token 表、常见错误） | ~130 行 |
| `README.md` / `docs/modules/README.md` / `AGENTS.md` / `CHANGELOG.md` | 导航链接、模块树补 `theme.rs`、条目 | ~12 行 |

合计约 950 行（含测试），预估 1.5–2 个工作日。改造覆盖 **73 处**颜色调用；
`qrcode.rs` 的 5 处为已知可接受残留。

## 8. 测试计划

| # | 测试 | 断言要点 |
|:--:|------|------|
| 1 | `default_preset_matches_legacy_colors` | 26 个 token 逐一等于旧值（`bg == Reset`、`panel_bg == Black`，其余同旧常量），锁死零视觉变化 |
| 2 | `parse_color_accepts_hex_ansi_reset_indexed` | `#fff`/`#7AA2F7`/`dark_gray`/`RESET`/`idx:240` 均通过，`#GGG`/`nope` 报错 |
| 3 | `partial_theme_inherits_from_extends` | 只写 `accent` 的文件，其余 25 项等于 base |
| 4 | `extends_chain_depth_limited` | 自引用/超深链返回错误而非栈溢出 |
| 5 | `unknown_color_key_is_rejected` | 拼错 `acccent` → 解析错误信息含合法键列表 |
| 6 | `missing_theme_file_falls_back_to_default` | 返回 default + 非空警告 |
| 7 | `syntax_name_falls_back_by_mode` | 不存在的 syntax 名 → 按 mode 回退链命中 |
| 8 | `cache_key_includes_theme_gen` | 同内容同宽度、换主题后重新渲染，前景色不同 |
| 9 | `apply_theme_persists_to_config` | `[ui].theme` 被写入且可重新加载 |
| 10 | `theme_popup_enter_applies_esc_reverts` | Enter 后 `theme.name` 变、Esc 后回到原值且配置未改 |
| 11 | `theme_new_scaffold_roundtrips` | 生成的骨架解析后与当前主题逐 token 相等 |
| 12 | `theme_name_validation_rejects_traversal` | `../x`、`a/b`、`.hidden`、空名被拒；`load_in` 不会读到目录外文件 |
| 13 | `builtin_names_are_reserved` | `home/themes/light.toml` 被忽略且 `list` 标注；`/theme new light` 报错 |
| 14 | `mode_selects_base_when_extends_absent` | 只有 `mode="light"` 的文件 → `fg` 为深色（继承 `light` 预设，而非 `default` 的 white） |
| 15 | `theme_persist_preserves_config_comments` | 用 `save_annotated` 后，原 `config.toml` 的注释行仍在；对照 `save()` 会丢 |

回归要求：现有 552 单测 + 2 集成全绿；`cargo build` 告警保持 0；6 个 `/model use` 弹窗测试不受影响。

## 9. 验收标准

1. 未配置 `[ui]` 时，升级前后同一会话截图无可见差异（含 #1 测试背书）。
2. `/theme` → 选 `light` → 整屏（正文/边框/状态栏/代码块/弹窗）立即变浅，无需重启。
3. 退出重进，仍是 `light`。
4. 手写 5 行 `home/themes/mine.toml`（只改 `accent`），`/theme set mine` 生效且其余颜色随 `extends` 继承。
5. 故意写错 token 名 → 启动仍可用（回退 default），提示里指出错处。
6. `/theme reload` 能在不重启的情况下反映文件改动。
7. `cargo test` 全绿、告警 0、`/help` 与补全里出现 `/theme`。
8. 连续切换 3 次主题后打开 `config.toml`，原有注释与分区排版都还在。
9. `/theme set ../../config` 被拒绝并提示「非法主题名」，磁盘上无新文件。

## 10. 风险与缓解

| 风险 | 缓解 |
|------|------|
| 73 处替换漏改或改错 | 6.2 表逐行对应 + #1 等价测试 + 实现后 `rg "Color::(White|Cyan|DarkGray…)" src/tui` 复查；`qrcode.rs` 其余 5 处为已知例外 |
| 切主题把用户 `config.toml` 注释清空 | 单键定向改写（`theme::persist_selection`）+ 5 项持久化测试 + 验收 #8 |
| 主题名越界（`../`）读写目录外文件 | 名字白名单正则 + 拒绝分隔符/`..` + #12 测试 + 验收 #9 |
| 全屏画布让老用户观感变化 | `default` 的 `bg = reset`（不铺底），#1 测试 + 验收 #1 |
| two-face 版本升级导致语法主题名消失 | 运行时校验 + 按 mode 回退链 + `/theme syntax` 可查 + 日志记录实际生效名 |
| 浅色主题配暗色语法主题 | `mode` 驱动默认 syntax；预设表列明回退链 |
| 换主题后旧消息仍是旧色 | `theme_gen` 进缓存 key + `apply_theme` 清缓存 + #8 测试 |
| 弹窗逻辑与 `/model use` 冲突 | 新增 `selection_kind` 判别 + 现有 6 个测试回归 |
| 16 色终端下 24 位色显示失真 | 文档说明可用 ANSI 名/`idx:` 写法；`default` 预设全用 ANSI 名 |
| 用户把主题文件写坏 | 全链路降级 default + 明确提示，不阻塞启动 |

## 11. 文档与发版

- 新增 `docs/tui-themes.md`：预设介绍、自定义格式、完整 token 表（含截图式色块示意）、常见错误、`/theme` 速查。
- 入口：`README.md` 文档导航加一行；`docs/modules/README.md`「其他已存在文档」加一行；`AGENTS.md` 的 `tui/` 树补 `theme.rs`；`CHANGELOG.md` Unreleased 记「新增」。
- 版本：属于功能新增 + 新配置段，建议 `v0.9.0`（不随本次文档提交定版）。
- 无需改 ACP/TCK 相关内容。

## 12. 后续（P2 备选，不在本期）

- 主题文件监听热重载（保存即生效）。
- `/theme export <name>` / `/theme import <path>`（自包含单文件，便于分享）。
- 启动时按 `COLORFGBG` 自动选 dark/light。
- 内置主题画廊（更多配色）。

## 13. 留给实现者的决定

以下不影响"做成什么样"，实现时自行决定并在 PR 描述里说明：

1. 预设具体色值微调（以可读性为准，`light` 起始值见 6.5）。
2. `/theme list` 排序与对齐细节（建议内置在前、按名排序）。
3. `scaffold` 文件的注释文案与分组顺序。
4. `ThemeMode` 是否对外暴露更多派生行为（如自动调 `dim` 亮度）。
5. `RHERMES_THEME` 是否也接受 `home/themes/` 相对名（建议接受，与 `[ui].theme` 一致）。
