//! TUI 主题系统（语义 token + 内置预设 + 用户主题文件）
//!
//! 设计见 `docs/superpowers/specs/2026-12-08-tui-theme-design.md`。
//! 要点：
//! - 26 个语义 token 覆盖 TUI 的全部颜色用途；`default` 预设与旧硬编码逐像素一致
//!   （`bg = Reset` 表示不铺画布，`panel_bg = Black` 与旧实心条一致）。
//! - 用户主题放 `<data_root>/themes/<name>.toml`，字段可部分覆盖，缺省按 `extends` 继承；
//!   `extends` 缺省时按 `mode` 选同名内置预设作基座（避免 `mode="light"` 继承白字）。
//! - 内置名保留，同名用户文件忽略并告警；主题名做白名单校验，杜绝 `../` 越界读写。

use ratatui::style::Color;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// 内置预设名（顺序即 `/theme` 弹窗顺序）
pub const BUILTIN_NAMES: [&str; 4] = ["default", "light", "nord", "gruvbox-dark"];
/// 默认主题名（也是最终兜底）
pub const DEFAULT_NAME: &str = "default";
/// `extends` 链深度上限
pub const MAX_EXTENDS_DEPTH: usize = 8;
/// 主题名长度上限
const MAX_NAME_LEN: usize = 48;

/// 全部颜色 token 名（报错提示与 scaffold 共用）
pub const ALL_TOKENS: [&str; 26] = [
    "bg",
    "panel_bg",
    "fg",
    "dim",
    "muted",
    "accent",
    "accent_frame",
    "heading",
    "user",
    "assistant",
    "system",
    "success",
    "warning",
    "error",
    "border",
    "border_focus",
    "surface_bg",
    "surface_fg",
    "selection_bg",
    "selection_fg",
    "code_bg",
    "code_fg",
    "quote_fg",
    "bullet_fg",
    "hr_fg",
    "thinking_fg",
];

// ---------------------------------------------------------------------------
// 类型
// ---------------------------------------------------------------------------

/// 主题明暗：决定 `extends` 缺省时的基座与语法高亮回退方向
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    /// 字符串 → 模式（仅接受 `dark` / `light`，大小写不敏感）
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" => Ok(ThemeMode::Dark),
            "light" => Ok(ThemeMode::Light),
            other => Err(format!("mode 只能是 dark 或 light，收到 `{other}`")),
        }
    }

    /// 模式名（写回 scaffold/lint 用）
    pub fn as_str(&self) -> &'static str {
        match self {
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
        }
    }
}

/// 26 个语义颜色 token（全部 `Copy`，切换主题时整体替换）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// 全屏画布（`Reset` = 不铺底，透出终端背景）
    pub bg: Color,
    /// 实心条/弹窗底色
    pub panel_bg: Color,
    /// 正文
    pub fg: Color,
    /// 最弱文本：提示、滚动条、次要说明
    pub dim: Color,
    /// 次级文本：引用、选中行副文本
    pub muted: Color,
    /// 主强调（非角色色）
    pub accent: Color,
    /// 代码块边框
    pub accent_frame: Color,
    /// Markdown 标题
    pub heading: Color,
    /// 用户消息
    pub user: Color,
    /// 助手消息
    pub assistant: Color,
    /// 系统消息
    pub system: Color,
    /// 成功态
    pub success: Color,
    /// 警告态
    pub warning: Color,
    /// 失败态
    pub error: Color,
    /// 普通边框
    pub border: Color,
    /// 焦点边框
    pub border_focus: Color,
    /// 标题栏底色
    pub surface_bg: Color,
    /// 标题栏前景
    pub surface_fg: Color,
    /// 选中行底色
    pub selection_bg: Color,
    /// 选中行主文本
    pub selection_fg: Color,
    /// 行内代码底 / 代码块兜底背景
    pub code_bg: Color,
    /// 行内代码字
    pub code_fg: Color,
    /// 引用
    pub quote_fg: Color,
    /// 列表圆点
    pub bullet_fg: Color,
    /// 分隔线
    pub hr_fg: Color,
    /// 思考流预览
    pub thinking_fg: Color,
}

impl Default for Palette {
    /// 与改造前的硬编码颜色逐项一致（见 spec §6.2）
    fn default() -> Self {
        Self {
            bg: Color::Reset,
            panel_bg: Color::Black,
            fg: Color::White,
            dim: Color::DarkGray,
            muted: Color::Gray,
            accent: Color::Cyan,
            accent_frame: Color::LightCyan,
            heading: Color::LightYellow,
            user: Color::Green,
            assistant: Color::Cyan,
            system: Color::Yellow,
            success: Color::Green,
            warning: Color::Yellow,
            error: Color::Red,
            border: Color::DarkGray,
            border_focus: Color::Cyan,
            surface_bg: Color::DarkGray,
            surface_fg: Color::White,
            selection_bg: Color::DarkGray,
            selection_fg: Color::Cyan,
            code_bg: Color::DarkGray,
            code_fg: Color::Cyan,
            quote_fg: Color::Gray,
            bullet_fg: Color::Green,
            hr_fg: Color::DarkGray,
            thinking_fg: Color::DarkGray,
        }
    }
}

/// 一套主题：名字 + 明暗 + 语法高亮主题名 + 色板
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub name: String,
    pub mode: ThemeMode,
    /// syntect 主题名（由 `markdown::syntect_theme` 校验并回退）
    pub syntax: String,
    pub c: Palette,
}

impl Default for Theme {
    fn default() -> Self {
        preset(DEFAULT_NAME).expect("内置 default 预设必须存在")
    }
}

/// 加载结果：主题 + 可选警告（失败降级时非空，供 TUI 提示）
#[derive(Debug, Clone)]
pub struct LoadOutcome {
    pub theme: Theme,
    pub warning: Option<String>,
}

// ---------------------------------------------------------------------------
// 颜色解析
// ---------------------------------------------------------------------------

/// `#rrggbb` / `#rgb` 常量构造（内置预设用）
const fn rgb(v: u32) -> Color {
    Color::Rgb((v >> 16) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8)
}

/// 解析颜色字面量：`#rgb` / `#rrggbb` / 16 色名（大小写、下划线不敏感）/ `reset` / `idx:N`
pub fn parse_color(s: &str) -> Result<Color, String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err("颜色值为空".into());
    }
    let lower = trimmed.to_ascii_lowercase();

    if let Some(hex) = lower.strip_prefix('#') {
        let expanded = match hex.len() {
            3 => hex.chars().flat_map(|c| [c, c]).collect::<String>(),
            6 => hex.to_string(),
            n => return Err(format!("十六进制颜色应为 3 或 6 位，收到 {n} 位: `{trimmed}`")),
        };
        let value = u32::from_str_radix(&expanded, 16)
            .map_err(|_| format!("非法十六进制颜色: `{trimmed}`"))?;
        return Ok(rgb(value));
    }

    if let Some(idx) = lower.strip_prefix("idx:") {
        let n: u8 = idx
            .parse()
            .map_err(|_| format!("索引色应为 0..=255 的数字: `{trimmed}`"))?;
        return Ok(Color::Indexed(n));
    }

    let key = lower.replace('_', "");
    Ok(match key.as_str() {
        "reset" => Color::Reset,
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "gray" | "grey" => Color::Gray,
        "darkgray" | "darkgrey" => Color::DarkGray,
        "lightred" => Color::LightRed,
        "lightgreen" => Color::LightGreen,
        "lightyellow" => Color::LightYellow,
        "lightblue" => Color::LightBlue,
        "lightmagenta" => Color::LightMagenta,
        "lightcyan" => Color::LightCyan,
        "white" => Color::White,
        _ => {
            return Err(format!(
                "无法识别的颜色 `{trimmed}`（可用：`#rrggbb`、`#rgb`、16 色名、`reset`、`idx:N`）"
            ))
        }
    })
}

/// 颜色 → 字面量（scaffold 与测试用）
pub fn color_to_string(c: Color) -> String {
    match c {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Reset => "reset".to_string(),
        Color::Indexed(n) => format!("idx:{n}"),
        Color::Black => "black".to_string(),
        Color::Red => "red".to_string(),
        Color::Green => "green".to_string(),
        Color::Yellow => "yellow".to_string(),
        Color::Blue => "blue".to_string(),
        Color::Magenta => "magenta".to_string(),
        Color::Cyan => "cyan".to_string(),
        Color::Gray => "gray".to_string(),
        Color::DarkGray => "dark_gray".to_string(),
        Color::LightRed => "light_red".to_string(),
        Color::LightGreen => "light_green".to_string(),
        Color::LightYellow => "light_yellow".to_string(),
        Color::LightBlue => "light_blue".to_string(),
        Color::LightMagenta => "light_magenta".to_string(),
        Color::LightCyan => "light_cyan".to_string(),
        Color::White => "white".to_string(),
    }
}

// ---------------------------------------------------------------------------
// 名字校验
// ---------------------------------------------------------------------------

/// 校验主题名：`^[A-Za-z0-9][A-Za-z0-9_-]{0,47}$`
///
/// 拒绝路径分隔符、`..`、前导点与空白——主题名会拼进文件路径，必须防止越界读写。
pub fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("主题名不能为空".into());
    }
    if name.len() > MAX_NAME_LEN {
        return Err(format!("主题名过长（上限 {MAX_NAME_LEN} 字节）"));
    }
    let mut chars = name.chars();
    let first = chars.next().expect("已判空");
    if !first.is_ascii_alphanumeric() {
        return Err(format!(
            "非法主题名 `{name}`：必须以字母或数字开头（允许字母、数字、`_`、`-`）"
        ));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(format!(
            "非法主题名 `{name}`：只允许字母、数字、`_`、`-`（不允许路径分隔符或 `..`）"
        ));
    }
    Ok(())
}

/// 是否内置保留名
pub fn is_builtin(name: &str) -> bool {
    BUILTIN_NAMES.contains(&name)
}

// ---------------------------------------------------------------------------
// 内置预设
// ---------------------------------------------------------------------------

/// 取内置预设（名字不存在返回 `None`）
pub fn preset(name: &str) -> Option<Theme> {
    match name {
        "default" => Some(Theme {
            name: "default".to_string(),
            mode: ThemeMode::Dark,
            syntax: "base16-ocean.dark".to_string(),
            c: Palette::default(),
        }),
        "light" => Some(Theme {
            name: "light".to_string(),
            mode: ThemeMode::Light,
            syntax: "InspiredGitHub".to_string(),
            c: Palette {
                bg: rgb(0xffffff),
                panel_bg: rgb(0xf6f8fa),
                fg: rgb(0x1f2328),
                dim: rgb(0x8c959f),
                muted: rgb(0x57606a),
                accent: rgb(0x0969da),
                accent_frame: rgb(0x0550ae),
                heading: rgb(0x6639ba),
                user: rgb(0x1a7f37),
                assistant: rgb(0x0969da),
                system: rgb(0x9a6700),
                success: rgb(0x1a7f37),
                warning: rgb(0x9a6700),
                error: rgb(0xcf222e),
                border: rgb(0xd0d7de),
                border_focus: rgb(0x0969da),
                surface_bg: rgb(0xf6f8fa),
                surface_fg: rgb(0x1f2328),
                selection_bg: rgb(0xddf4ff),
                selection_fg: rgb(0x0550ae),
                code_bg: rgb(0xeff1f3),
                code_fg: rgb(0x0550ae),
                quote_fg: rgb(0x57606a),
                bullet_fg: rgb(0x1a7f37),
                hr_fg: rgb(0xd8dee4),
                thinking_fg: rgb(0x8c959f),
            },
        }),
        "nord" => Some(Theme {
            name: "nord".to_string(),
            mode: ThemeMode::Dark,
            syntax: "Nord".to_string(),
            c: Palette {
                bg: rgb(0x2e3440),
                panel_bg: rgb(0x3b4252),
                fg: rgb(0xd8dee9),
                dim: rgb(0x4c566a),
                muted: rgb(0x616e88),
                accent: rgb(0x88c0d0),
                accent_frame: rgb(0x8fbcbb),
                heading: rgb(0xebcb8b),
                user: rgb(0xa3be8c),
                assistant: rgb(0x88c0d0),
                system: rgb(0xebcb8b),
                success: rgb(0xa3be8c),
                warning: rgb(0xebcb8b),
                error: rgb(0xbf616a),
                border: rgb(0x4c566a),
                border_focus: rgb(0x88c0d0),
                surface_bg: rgb(0x3b4252),
                surface_fg: rgb(0xeceff4),
                selection_bg: rgb(0x434c5e),
                selection_fg: rgb(0x88c0d0),
                code_bg: rgb(0x3b4252),
                code_fg: rgb(0x8fbcbb),
                quote_fg: rgb(0x616e88),
                bullet_fg: rgb(0xa3be8c),
                hr_fg: rgb(0x4c566a),
                thinking_fg: rgb(0x4c566a),
            },
        }),
        "gruvbox-dark" => Some(Theme {
            name: "gruvbox-dark".to_string(),
            mode: ThemeMode::Dark,
            syntax: "gruvbox-dark".to_string(),
            c: Palette {
                bg: rgb(0x282828),
                panel_bg: rgb(0x3c3836),
                fg: rgb(0xebdbb2),
                dim: rgb(0x7c6f64),
                muted: rgb(0x928374),
                accent: rgb(0x83a598),
                accent_frame: rgb(0x8ec07c),
                heading: rgb(0xfabd2f),
                user: rgb(0xb8bb26),
                assistant: rgb(0x83a598),
                system: rgb(0xfabd2f),
                success: rgb(0xb8bb26),
                warning: rgb(0xfabd2f),
                error: rgb(0xfb4934),
                border: rgb(0x504945),
                border_focus: rgb(0x83a598),
                surface_bg: rgb(0x3c3836),
                surface_fg: rgb(0xebdbb2),
                selection_bg: rgb(0x504945),
                selection_fg: rgb(0x83a598),
                code_bg: rgb(0x3c3836),
                code_fg: rgb(0x8ec07c),
                quote_fg: rgb(0x928374),
                bullet_fg: rgb(0xb8bb26),
                hr_fg: rgb(0x504945),
                thinking_fg: rgb(0x7c6f64),
            },
        }),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 主题文件加载
// ---------------------------------------------------------------------------

/// 主题文件结构（`[colors]` 用 map 承接，方便给未知名报错时列出合法键）
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeFile {
    /// 仅兼容写法；文件名才是权威（设计 §6.4）
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    extends: Option<String>,
    #[serde(default)]
    syntax: Option<String>,
    #[serde(default)]
    colors: BTreeMap<String, String>,
}

/// 把 `[colors]` 逐项写入色板；未知 token 直接报错并列出合法键
fn apply_colors(p: &mut Palette, colors: &BTreeMap<String, String>) -> Result<(), String> {
    for (key, value) in colors {
        let color = parse_color(value).map_err(|e| format!("colors.{key}: {e}"))?;
        match key.as_str() {
            "bg" => p.bg = color,
            "panel_bg" => p.panel_bg = color,
            "fg" => p.fg = color,
            "dim" => p.dim = color,
            "muted" => p.muted = color,
            "accent" => p.accent = color,
            "accent_frame" => p.accent_frame = color,
            "heading" => p.heading = color,
            "user" => p.user = color,
            "assistant" => p.assistant = color,
            "system" => p.system = color,
            "success" => p.success = color,
            "warning" => p.warning = color,
            "error" => p.error = color,
            "border" => p.border = color,
            "border_focus" => p.border_focus = color,
            "surface_bg" => p.surface_bg = color,
            "surface_fg" => p.surface_fg = color,
            "selection_bg" => p.selection_bg = color,
            "selection_fg" => p.selection_fg = color,
            "code_bg" => p.code_bg = color,
            "code_fg" => p.code_fg = color,
            "quote_fg" => p.quote_fg = color,
            "bullet_fg" => p.bullet_fg = color,
            "hr_fg" => p.hr_fg = color,
            "thinking_fg" => p.thinking_fg = color,
            other => {
                return Err(format!(
                    "未知颜色 token `{other}`；可用：{}",
                    ALL_TOKENS.join(", ")
                ))
            }
        }
    }
    Ok(())
}

/// 解析一个主题（含 `extends` 链）：内置名直接返回，否则读文件并按继承链合并
fn resolve(name: &str, dir: &Path, depth: usize, stack: &mut Vec<String>) -> Result<Theme, String> {
    if let Some(theme) = preset(name) {
        return Ok(theme);
    }
    validate_name(name)?;
    if stack.iter().any(|seen| seen == name) {
        return Err(format!("主题 `{name}` 的 extends 链出现循环"));
    }
    if depth > MAX_EXTENDS_DEPTH {
        return Err(format!("extends 链超过 {MAX_EXTENDS_DEPTH} 层"));
    }

    let path = dir.join(format!("{name}.toml"));
    if !path.exists() {
        return Err(format!("找不到主题 `{name}`（{}）", path.display()));
    }
    let raw = std::fs::read_to_string(&path).map_err(|e| format!("读取失败: {e}"))?;
    let file: ThemeFile = toml::from_str(&raw).map_err(|e| format!("解析失败: {e}"))?;

    stack.push(name.to_string());
    let mut theme = match &file.extends {
        Some(base) => resolve(base, dir, depth + 1, stack)?,
        None => {
            let mode = match &file.mode {
                Some(m) => ThemeMode::parse(m)?,
                None => ThemeMode::Dark,
            };
            preset(match mode {
                ThemeMode::Light => "light",
                ThemeMode::Dark => "default",
            })
            .expect("内置基座必须存在")
        }
    };
    stack.pop();

    if let Some(declared) = &file.name {
        if declared != name {
            tracing::debug!(
                declared = %declared,
                actual = %name,
                "主题文件的 name 字段与文件名不一致，以文件名为准"
            );
        }
    }
    theme.name = name.to_string();
    if let Some(mode) = &file.mode {
        theme.mode = ThemeMode::parse(mode)?;
    }
    if let Some(syntax) = &file.syntax {
        theme.syntax = syntax.clone();
    }
    apply_colors(&mut theme.c, &file.colors)?;
    Ok(theme)
}

/// 在指定目录加载主题（测试与工具用，不读全局路径）
pub fn load_in(name: &str, dir: &Path) -> LoadOutcome {
    match resolve(name, dir, 0, &mut Vec::new()) {
        Ok(theme) => LoadOutcome {
            theme,
            warning: None,
        },
        Err(err) => LoadOutcome {
            theme: Theme::default(),
            warning: Some(format!("主题 `{name}` 加载失败：{err}；已回退 default")),
        },
    }
}

/// 从可移动模式的 `home/themes/` 加载主题
pub fn load(name: &str) -> LoadOutcome {
    let dir = crate::core::PathManager::detect().themes_dir();
    load_in(name, &dir)
}

/// 枚举目录下可用的用户主题名（排序；内置保留名与非法文件名排除）
pub fn list_user_themes(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                return None;
            }
            let stem = path.file_stem()?.to_str()?.to_string();
            if is_builtin(&stem) || validate_name(&stem).is_err() {
                return None;
            }
            Some(stem)
        })
        .collect();
    names.sort();
    names
}

/// 生成主题文件骨架：全部 26 个 token 写成当前主题的实际值，便于"改几行就算一套"
pub fn scaffold(theme: &Theme) -> String {
    let mut out = String::new();
    out.push_str(&format!("# RHermes TUI 主题骨架（基于 {}）\n", theme.name));
    out.push_str("# 保存到 <数据目录>/themes/<名字>.toml，然后 /theme set <名字>\n");
    out.push_str("# 只改想改的 token 即可，其余继承 extends 指定的基座\n\n");
    out.push_str(&format!(
        "mode = \"{}\"\n",
        match theme.mode {
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
        }
    ));
    out.push_str("extends = \"default\"\n");
    out.push_str(&format!("syntax = \"{}\"\n\n", theme.syntax));
    out.push_str("[colors]\n");
    let p = &theme.c;
    let entries: [(&str, Color); 26] = [
        ("bg", p.bg),
        ("panel_bg", p.panel_bg),
        ("fg", p.fg),
        ("dim", p.dim),
        ("muted", p.muted),
        ("accent", p.accent),
        ("accent_frame", p.accent_frame),
        ("heading", p.heading),
        ("user", p.user),
        ("assistant", p.assistant),
        ("system", p.system),
        ("success", p.success),
        ("warning", p.warning),
        ("error", p.error),
        ("border", p.border),
        ("border_focus", p.border_focus),
        ("surface_bg", p.surface_bg),
        ("surface_fg", p.surface_fg),
        ("selection_bg", p.selection_bg),
        ("selection_fg", p.selection_fg),
        ("code_bg", p.code_bg),
        ("code_fg", p.code_fg),
        ("quote_fg", p.quote_fg),
        ("bullet_fg", p.bullet_fg),
        ("hr_fg", p.hr_fg),
        ("thinking_fg", p.thinking_fg),
    ];
    for (key, color) in entries {
        out.push_str(&format!("{key} = \"{}\"\n", color_to_string(color)));
    }
    out
}

/// 把主题名写回 `config.toml`，逐字节保留文件其余内容（含用户手写注释）。
///
/// `Config::save_annotated` 会按模板重新生成整份文件，用户自己加的注释会被
/// 抹掉；主题切换只改一个键，没必要整份重写。这里只做三件事：
/// - 顶层有 `ui.theme = ...` → 就地改值；
/// - 有 `[ui]` 段 → 段内改写/插入 `theme = "..."`；
/// - 都没有 → 文件末尾追加 `[ui]` 段。
///
/// 文件不存在时按最小配置创建（首次切换主题）。
pub fn persist_selection(path: &Path, name: &str) -> Result<(), String> {
    validate_name(name)?;
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("读取配置失败: {err}")),
    };
    let updated = upsert_ui_theme(&text, name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
    }
    std::fs::write(path, updated).map_err(|e| format!("写入配置失败: {e}"))
}

/// `persist_selection` 的纯文本部分（便于单测）：返回改写后的完整文件内容。
fn upsert_ui_theme(text: &str, name: &str) -> String {
    // 保留原文件的换行风格（Windows 上手改的配置常见 CRLF）
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = if text.trim().is_empty() {
        Vec::new()
    } else {
        text.lines().map(str::to_string).collect()
    };
    let new_line = format!("theme = \"{name}\"");

    // ① 顶层点号键 `ui.theme = ...`（非注释行）
    if let Some(idx) = lines.iter().position(|line| {
        let trimmed = line.trim();
        !trimmed.starts_with('#')
            && trimmed
                .split_once('=')
                .map(|(key, _)| key.trim() == "ui.theme")
                .unwrap_or(false)
    }) {
        let leading = &lines[idx][..lines[idx].len() - lines[idx].trim_start().len()];
        let suffix = trailing_comment(&lines[idx]);
        lines[idx] = format!("{leading}ui.theme = \"{name}\"{suffix}");
        return finish_lines(lines, nl);
    }

    // ② `[ui]` 段：定位段尾，改写或插入 theme 行
    if let Some(start) = lines.iter().position(|line| line.trim() == "[ui]") {
        let end = lines[start + 1..]
            .iter()
            .position(|line| {
                let trimmed = line.trim();
                trimmed.starts_with('[') && trimmed.ends_with(']')
            })
            .map(|offset| start + 1 + offset)
            .unwrap_or(lines.len());
        let key_idx = lines[start + 1..end]
            .iter()
            .position(|line| {
                let trimmed = line.trim();
                !trimmed.starts_with('#')
                    && trimmed
                        .split_once('=')
                        .map(|(key, _)| key.trim() == "theme")
                        .unwrap_or(false)
            })
            .map(|offset| start + 1 + offset);
        match key_idx {
            Some(idx) => {
                let leading = &lines[idx][..lines[idx].len() - lines[idx].trim_start().len()];
                let suffix = trailing_comment(&lines[idx]);
                lines[idx] = format!("{leading}{new_line}{suffix}");
            }
            None => lines.insert(start + 1, new_line),
        }
        return finish_lines(lines, nl);
    }

    // ③ 没有 ui 配置：末尾追加（空文件不留前导空行）
    if !lines.is_empty() {
        lines.push(String::new());
    }
    lines.push("[ui]".to_string());
    lines.push(new_line);
    finish_lines(lines, nl)
}

/// 统一以单个换行结尾（`lines()` 会吃掉末尾空行）
fn finish_lines(lines: Vec<String>, nl: &str) -> String {
    let mut out = lines.join(nl);
    if !out.is_empty() {
        out.push_str(nl);
    }
    out
}

/// 取行尾注释（`# ...`），含前导空格；值里的 `#` 不会被当成注释。
fn trailing_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut quote = '\0';
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' | '\'' if !in_quotes => {
                in_quotes = true;
                quote = ch;
            }
            c if in_quotes && c == quote => in_quotes = false,
            '#' if !in_quotes => {
                let start = line[..idx].trim_end().len();
                return &line[start..];
            }
            _ => {}
        }
    }
    ""
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_preset_matches_legacy_colors() {
        let p = Palette::default();
        assert_eq!(p.bg, Color::Reset);
        assert_eq!(p.panel_bg, Color::Black);
        assert_eq!(p.fg, Color::White);
        assert_eq!(p.dim, Color::DarkGray);
        assert_eq!(p.muted, Color::Gray);
        assert_eq!(p.accent, Color::Cyan);
        assert_eq!(p.accent_frame, Color::LightCyan);
        assert_eq!(p.heading, Color::LightYellow);
        assert_eq!(p.user, Color::Green);
        assert_eq!(p.assistant, Color::Cyan);
        assert_eq!(p.system, Color::Yellow);
        assert_eq!(p.success, Color::Green);
        assert_eq!(p.warning, Color::Yellow);
        assert_eq!(p.error, Color::Red);
        assert_eq!(p.border, Color::DarkGray);
        assert_eq!(p.border_focus, Color::Cyan);
        assert_eq!(p.surface_bg, Color::DarkGray);
        assert_eq!(p.surface_fg, Color::White);
        assert_eq!(p.selection_bg, Color::DarkGray);
        assert_eq!(p.selection_fg, Color::Cyan);
        assert_eq!(p.code_bg, Color::DarkGray);
        assert_eq!(p.code_fg, Color::Cyan);
        assert_eq!(p.quote_fg, Color::Gray);
        assert_eq!(p.bullet_fg, Color::Green);
        assert_eq!(p.hr_fg, Color::DarkGray);
        assert_eq!(p.thinking_fg, Color::DarkGray);
        // 26 个 token 必须一个不少
        assert_eq!(ALL_TOKENS.len(), 26);
    }

    #[test]
    fn parse_color_accepts_hex_ansi_reset_indexed() {
        assert_eq!(parse_color("#fff").unwrap(), Color::Rgb(255, 255, 255));
        assert_eq!(
            parse_color("#7AA2F7").unwrap(),
            Color::Rgb(0x7a, 0xa2, 0xf7)
        );
        assert_eq!(parse_color("dark_gray").unwrap(), Color::DarkGray);
        assert_eq!(parse_color("DARK_GRAY").unwrap(), Color::DarkGray);
        assert_eq!(parse_color("Reset").unwrap(), Color::Reset);
        assert_eq!(parse_color("idx:240").unwrap(), Color::Indexed(240));
        assert_eq!(parse_color(" light_cyan ").unwrap(), Color::LightCyan);
    }

    #[test]
    fn parse_color_rejects_garbage() {
        for bad in ["#GGG", "#12345", "nope", "", "idx:999", "#"] {
            assert!(parse_color(bad).is_err(), "应拒绝: {bad:?}");
        }
    }

    #[test]
    fn color_to_string_roundtrips() {
        for c in [
            Color::Reset,
            Color::Black,
            Color::DarkGray,
            Color::LightCyan,
            Color::White,
            Color::Rgb(1, 2, 3),
            Color::Indexed(240),
        ] {
            assert_eq!(parse_color(&color_to_string(c)).unwrap(), c);
        }
    }

    #[test]
    fn validate_name_rejects_traversal() {
        for bad in ["../x", "a/b", "a\\b", ".hidden", "", "-lead", "a b"] {
            assert!(validate_name(bad).is_err(), "应拒绝: {bad:?}");
        }
        assert!(validate_name(&"a".repeat(49)).is_err());
        assert!(validate_name("solarized-ish").is_ok());
        assert!(validate_name("My_Theme2").is_ok());
        assert!(validate_name(&"a".repeat(48)).is_ok());
    }

    #[test]
    fn preset_lookup() {
        for name in BUILTIN_NAMES {
            assert!(preset(name).is_some(), "缺少内置预设 {name}");
        }
        assert_eq!(preset("light").unwrap().mode, ThemeMode::Light);
        assert_eq!(preset("nord").unwrap().mode, ThemeMode::Dark);
        assert!(preset("nope").is_none());
        assert_eq!(Theme::default().name, DEFAULT_NAME);
    }

    // ---- 主题文件加载 ----

    fn tmp_dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn write_theme(dir: &Path, name: &str, body: &str) {
        std::fs::write(dir.join(format!("{name}.toml")), body).unwrap();
    }

    #[test]
    fn partial_theme_inherits_from_extends() {
        let dir = tmp_dir();
        write_theme(dir.path(), "a", "[colors]\naccent = \"#010203\"\n");
        let out = load_in("a", dir.path());
        assert!(out.warning.is_none(), "{:?}", out.warning);
        assert_eq!(out.theme.name, "a");
        assert_eq!(out.theme.c.accent, Color::Rgb(1, 2, 3));
        let base = preset("default").unwrap();
        assert_eq!(out.theme.c.fg, base.c.fg);
        assert_eq!(out.theme.c.panel_bg, base.c.panel_bg);
        assert_eq!(out.theme.syntax, base.syntax);
    }

    #[test]
    fn mode_selects_base_when_extends_absent() {
        let dir = tmp_dir();
        write_theme(dir.path(), "b", "mode = \"light\"\n");
        let out = load_in("b", dir.path());
        assert!(out.warning.is_none(), "{:?}", out.warning);
        let light = preset("light").unwrap();
        assert_eq!(out.theme.mode, ThemeMode::Light);
        assert_eq!(out.theme.c.fg, light.c.fg);
        assert_ne!(out.theme.c.fg, Color::White, "浅色基座不应继承白字");
    }

    #[test]
    fn extends_chain_depth_limited() {
        let dir = tmp_dir();
        // 自引用循环
        write_theme(dir.path(), "loop", "extends = \"loop\"\n");
        let out = load_in("loop", dir.path());
        assert!(out.warning.unwrap().contains("循环"));

        // 10 层链 → 超过上限 8
        for i in 1..=9 {
            write_theme(dir.path(), &format!("t{i}"), &format!("extends = \"t{}\"\n", i + 1));
        }
        write_theme(dir.path(), "t10", "extends = \"default\"\n");
        let out = load_in("t1", dir.path());
        assert!(out.warning.unwrap().contains("超过"));
    }

    #[test]
    fn unknown_color_key_is_rejected() {
        let dir = tmp_dir();
        write_theme(dir.path(), "typo", "[colors]\nacccent = \"red\"\n");
        let warning = load_in("typo", dir.path()).warning.unwrap();
        assert!(warning.contains("acccent"), "{warning}");
        assert!(warning.contains("accent"), "{warning}");
    }

    #[test]
    fn missing_theme_file_falls_back_to_default() {
        let dir = tmp_dir();
        let out = load_in("nope", dir.path());
        assert_eq!(out.theme.name, DEFAULT_NAME);
        assert!(out.warning.is_some());
    }

    #[test]
    fn builtin_names_are_reserved() {
        let dir = tmp_dir();
        write_theme(dir.path(), "light", "[colors]\nfg = \"red\"\n");
        let out = load_in("light", dir.path());
        assert_eq!(out.theme.c.fg, preset("light").unwrap().c.fg);
        assert!(out.warning.is_none());
        assert!(!list_user_themes(dir.path()).contains(&"light".to_string()));
    }

    #[test]
    fn name_validation_blocks_traversal() {
        let dir = tmp_dir();
        let out = load_in("../evil", dir.path());
        assert!(out.warning.unwrap().contains("非法主题名"));
        assert_eq!(out.theme.name, DEFAULT_NAME);
    }

    #[test]
    fn scaffold_roundtrips() {
        let dir = tmp_dir();
        let nord = preset("nord").unwrap();
        std::fs::write(dir.path().join("c.toml"), scaffold(&nord)).unwrap();
        let out = load_in("c", dir.path());
        assert!(out.warning.is_none(), "{:?}", out.warning);
        assert_eq!(out.theme.c, nord.c);
        assert_eq!(out.theme.syntax, nord.syntax);
        assert_eq!(out.theme.mode, nord.mode);
    }

    #[test]
    fn list_user_themes_sorted_and_filtered() {
        let dir = tmp_dir();
        write_theme(dir.path(), "zeta", "[colors]\nfg = \"red\"\n");
        write_theme(dir.path(), "alpha", "[colors]\nfg = \"red\"\n");
        std::fs::write(dir.path().join("notes.txt"), "x").unwrap();
        write_theme(dir.path(), "bad name", "[colors]\nfg = \"red\"\n");
        assert_eq!(
            list_user_themes(dir.path()),
            vec!["alpha".to_string(), "zeta".to_string()]
        );
    }

    // ---- 配置持久化：只改一个键，其余字节原样保留 ----

    #[test]
    fn persist_replaces_theme_inside_ui_section() {
        let text = "# 顶部注释\n[api]\nmodel = \"deepseek-v4-flash\" # 行尾注释\n\n[ui]\n# 主题注释\ntheme = \"default\"\nother = 1\n\n[display]\nx = 2\n";
        let out = upsert_ui_theme(text, "nord");
        assert!(out.contains("# 顶部注释"));
        assert!(out.contains("model = \"deepseek-v4-flash\" # 行尾注释"));
        assert!(out.contains("# 主题注释"));
        assert!(out.contains("theme = \"nord\""));
        assert!(!out.contains("theme = \"default\""));
        // 段内其它键与后续段不受影响
        assert!(out.contains("other = 1"));
        assert!(out.contains("[display]\nx = 2"));
    }

    #[test]
    fn persist_inserts_theme_when_ui_section_lacks_key() {
        let text = "# 注释\n[ui]\nfont = \"mono\"\n";
        let out = upsert_ui_theme(text, "light");
        assert_eq!(out, "# 注释\n[ui]\ntheme = \"light\"\nfont = \"mono\"\n");
    }

    #[test]
    fn persist_appends_ui_section_when_missing() {
        let text = "[api]\nmodel = \"x\"\n";
        let out = upsert_ui_theme(text, "gruvbox-dark");
        assert!(out.starts_with("[api]\nmodel = \"x\"\n"));
        assert!(out.ends_with("\n[ui]\ntheme = \"gruvbox-dark\"\n"));
        // 空文件不产生前导空行
        assert_eq!(upsert_ui_theme("", "default"), "[ui]\ntheme = \"default\"\n");
    }

    #[test]
    fn persist_handles_dotted_ui_theme_key() {
        let text = "ui.theme = \"default\" # 手写\n[api]\nmodel = \"x\"\n";
        let out = upsert_ui_theme(text, "nord");
        assert!(out.contains("ui.theme = \"nord\" # 手写"));
        assert!(!out.contains("[ui]"), "点号键已存在时不应再追加段");
    }

    #[test]
    fn persist_selection_writes_file_and_validates_name() {
        let dir = tmp_dir();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "# keep me\n[ui]\ntheme = \"default\"\n").unwrap();
        persist_selection(&path, "light").unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert_eq!(saved, "# keep me\n[ui]\ntheme = \"light\"\n");
        assert!(persist_selection(&path, "../evil").is_err());
        // 非法名字不得动文件
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    }

    #[test]
    fn persist_keeps_crlf_line_endings() {
        let out = upsert_ui_theme("[ui]\r\ntheme = \"default\"\r\n", "nord");
        assert_eq!(out, "[ui]\r\ntheme = \"nord\"\r\n");
    }
}
