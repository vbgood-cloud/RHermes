# TUI 主题系统（D27）

RHermes 的终端界面支持主题切换与自定义：4 套内置配色开箱即用，也可以只改
几个颜色 token 就得到一套自己的主题。主题同时决定 TUI 各处语义色（消息角色、
边框、标题、选中行、Markdown）与代码块的语法高亮配色。

设计文档见 [`superpowers/specs/2026-12-08-tui-theme-design.md`](superpowers/specs/2026-12-08-tui-theme-design.md)。

## 内置预设

| 名称 | 明暗 | 语法高亮 | 说明 |
|------|------|----------|------|
| `default` | dark | `base16-ocean.dark` | 与历史版本逐像素一致（`bg=reset`，不铺底色） |
| `light` | light | `InspiredGitHub` | 白底浅色，整屏画布铺白 |
| `nord` | dark | `base16-ocean.dark` | Nord 冷色系 |
| `gruvbox-dark` | dark | `base16-eighties.dark` | Gruvbox 暖色系 |

## 快速上手

在 TUI 输入框执行：

| 命令 | 作用 |
|------|------|
| `/theme` | 打开主题选择弹窗：`↑↓` 实时预览、`Enter` 应用并保存、`Esc` 回滚 |
| `/theme list` | 列出内置与自定义主题（标注当前项） |
| `/theme set <名字>` | 直接切换并写入 `config.toml` |
| `/theme new <名字>` | 以当前主题为基座生成骨架文件，改几行即可用 |
| `/theme reload` | 重新读取当前主题文件（不重启进程） |
| `/theme path` | 打印主题目录 |
| `/theme syntax` | 列出可用的语法高亮主题名（写进主题文件的 `syntax`） |

等价的配置写法：`/config set ui.theme nord`（立即生效并保存）。

启动时主题的解析顺序是：环境变量 `RHERMES_THEME` → `config.toml` 的
`[ui].theme` → `default`。加载失败会回退 `default` 并在会话里给出警告，
不会阻塞启动。

## 主题目录

主题文件放在数据目录的 `themes/` 下（便携模式即 exe 旁的 `home/themes/`）：

```
home/
└── themes/
    ├── mine.toml
    └── work.toml
```

文件名即主题名。内置名 `default` / `light` / `nord` / `gruvbox-dark` 是保留名，
同名的用户文件会被忽略，`/theme new` 也会拒绝。

## 主题文件格式

最小可用主题只需要一个颜色：

```toml
# home/themes/mine.toml
mode = "dark"            # 可选：dark / light，决定未写 extends 时的基座
extends = "default"      # 可选：继承哪套主题（内置名或其它文件名）
syntax = "base16-ocean.dark"  # 可选：syntax 高亮主题

[colors]
accent = "#7aa2f7"
```

`[colors]` 里没写的 token 全部继承 `extends` 基座；`mode` 只影响
「没有 `extends` 时往哪套基座上盖」以及语法高亮的默认回退方向。

`extends` 可以链式引用其它用户主题，最多 8 层；出现循环会报错并回退 `default`。

### 颜色写法

| 写法 | 示例 | 说明 |
|------|------|------|
| 十六进制 | `#7aa2f7` / `#fff` | 24 位真彩色 |
| ANSI 名 | `red` / `darkgray` / `light_cyan` | 16 色，大小写与下划线不敏感 |
| 终端默认 | `reset` | 交给终端决定（`bg` 用它可以不铺画布） |
| 256 色索引 | `idx:236` | 兼容只支持 256 色的终端 |

示例：`bg = "reset"`、`panel_bg = "#1e1e2e"`、`error = "idx:196"`。

## 26 个颜色 token

| token | 用途 |
|-------|------|
| `bg` | 全屏画布底色（`reset` = 不铺底，透出终端背景） |
| `panel_bg` | 实心条 / 弹窗底色 |
| `fg` | 正文 |
| `dim` | 最弱文本：提示、滚动条、次要说明 |
| `muted` | 次级文本：引用、选中行副文本 |
| `accent` | 主强调色（非角色色） |
| `accent_frame` | 代码块边框 |
| `heading` | Markdown 标题 |
| `user` | 用户消息 |
| `assistant` | 助手消息 |
| `system` | 系统消息 |
| `success` | 成功态 |
| `warning` | 警告态 |
| `error` | 失败态 |
| `border` | 普通边框 |
| `border_focus` | 焦点边框 |
| `surface_bg` | 标题栏底色 |
| `surface_fg` | 标题栏前景 |
| `selection_bg` | 选中行底色 |
| `selection_fg` | 选中行主文本 |
| `code_bg` | 行内代码底 / 代码块兜底背景 |
| `code_fg` | 行内代码字 |
| `quote_fg` | 引用 |
| `bullet_fg` | 列表圆点 |
| `hr_fg` | 分隔线 |
| `thinking_fg` | 思考流预览 |

## 行为约定

- **切换即时生效**：主题代次 `theme_gen` 计入渲染缓存 key，切换后旧消息会
  按新配色重绘，不需要 `/clear`。
- **不弄丢注释**：`/theme set`、弹窗 `Enter`、`/config set ui.theme` 都只改写
  `[ui].theme` 一个键，`config.toml` 的其余内容（包括手写注释与排版）原样保留。
- **写坏不阻塞**：主题文件解析失败、颜色写错、`extends` 成环都会回退
  `default` 并提示具体错误；修好后 `/theme reload` 即可。
- **语法高亮独立**：`syntax` 名不存在时按 `mode` 回退（dark → 首选暗色主题，
  light → 首选亮色主题），不会影响界面语义色。

## 常见错误

| 现象 | 原因 | 处理 |
|------|------|------|
| 提示「未知颜色 token `acccent`」 | token 名拼错 | 对照上面的 26 token 表；错误信息会列全合法键 |
| 提示「找不到主题 `xxx`」 | 文件不在 `themes/` 或后缀不是 `.toml` | `/theme path` 看目录，`/theme list` 看可识别名字 |
| 提示「`light` 是内置主题保留名」 | 用了内置名建自定义主题 | 换名，如 `light-custom` |
| 提示「extends 链出现循环 / 超过 8 层」 | 继承链成环或太深 | 收敛继承层级 |
| 颜色没变化 | 写进了 `[ui]` 而不是 `[colors]`，或改的是别的同名文件 | 改完执行 `/theme reload`；`/theme list` 确认当前主题 |
| 浅色主题仍是黑底 | 只改了 `fg`，没改 `bg` / `panel_bg` / `surface_bg` | 浅色主题建议 `mode = "light"` + 同时设这三项 |
| 16 色终端下颜色发灰 | 真彩色被终端降级 | 改用 ANSI 名或 `idx:` 写法 |

## 验收自查

1. `/theme` 弹窗能预览，`Esc` 回到原主题，`Enter` 后重启仍是新主题。
2. `/theme list` / `path` / `syntax` / `reload` 均有输出且不 panic。
3. 手写 3 行主题（只改 `accent`），`/theme set` 后其余颜色保持基座值。
4. 连续切换 3 次后 `config.toml` 的注释与排版仍在。
5. `/theme set ../../config` 被拒绝，磁盘上没有新文件。
