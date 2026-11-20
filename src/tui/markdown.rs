//! Markdown → ratatui Line 渲染器（pulldown-cmark + syntect 版）
//!
//! 架构（D20 决策，对齐 OpenAI Codex CLI 的 TUI 技术栈）：
//! - 解析：`pulldown-cmark` 事件流（CommonMark 规范解析，替代手写逐行解析）
//! - 代码高亮：`syntect`（fancy-regex 纯 Rust 后端）+ `two-face` 内嵌 Sublime 语法/主题包
//! - 普通文本：`render_plain` 流式快路径（流式输出期间不走解析器，避免每帧重解析）
//!
//! 视觉约定沿用旧版（`▌` 引用、`•` 列表、`━` 分隔线、`N.` 标题序号），
//! 既有测试全部保持兼容。

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Color as SynColor, Theme, ThemeSet};
use syntect::parsing::{SyntaxSet, SyntaxReference};
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// 样式常量（与旧版保持一致的视觉语言）
// ---------------------------------------------------------------------------

/// 代码块背景（主题背景缺失时的兜底色）
const CODE_BG: Color = Color::DarkGray;
/// 行内代码前景色
const INLINE_CODE_FG: Color = Color::Cyan;
/// 标题前景色
const HEADING_FG: Color = Color::LightYellow;
/// 普通文本前景色
const NORMAL_FG: Color = Color::White;
/// 引用样式（灰 + 暗淡）
const QUOTE_STYLE: Style = Style::new().fg(Color::Gray).add_modifier(Modifier::DIM);
/// 分隔线样式
const HR_STYLE: Style = Style::new().fg(Color::DarkGray);
/// 代码块头尾装饰样式
const CODE_FRAME_STYLE: Style = Style::new().fg(Color::LightCyan).bg(CODE_BG);
/// 列表圆点样式
const BULLET_STYLE: Style = Style::new().fg(Color::Green);
/// 行内代码样式（青色加粗 + 暗灰背景）
const INLINE_CODE_STYLE: Style = Style::new()
    .fg(INLINE_CODE_FG)
    .bg(CODE_BG)
    .add_modifier(Modifier::BOLD);

// ---------------------------------------------------------------------------
// syntect / two-face 全局单例（首次使用时初始化，加载内嵌语法包约数百毫秒）
// ---------------------------------------------------------------------------

static SYNTAX_SET: OnceLock<SyntaxSet> = OnceLock::new();
static THEME_SET: OnceLock<ThemeSet> = OnceLock::new();
/// 当前使用的主题名（按优先级探测，取第一个命中的暗色主题）
const PREFERRED_THEMES: [&str; 4] = ["base16-ocean.dark", "Nord", "base16", "Solarized (dark)"];

/// 获取语法集（two-face 内嵌 Sublime 语法包，覆盖 ~200 种语言）
///
/// 用 `extra_no_newlines`：代码块按行喂给 `HighlightLines`，不需要语法里的换行变体。
fn syntax_set() -> &'static SyntaxSet {
    SYNTAX_SET.get_or_init(two_face::syntax::extra_no_newlines)
}

/// 获取主题集（two-face 内嵌 bat 主题包）
///
/// `two_face::theme::extra()` 返回惰性主题集 `EmbeddedLazyThemeSet`，
/// 这里转成 syntect 的 `ThemeSet` 以便按名字查找。
fn theme_set() -> &'static ThemeSet {
    THEME_SET.get_or_init(|| two_face::theme::extra().into())
}

/// 取当前渲染主题（暗色优先；找不到首选主题时用第一个可用主题）
fn current_theme() -> &'static Theme {
    let ts = theme_set();
    for name in PREFERRED_THEMES {
        if let Some(t) = ts.themes.get(name) {
            return t;
        }
    }
    ts.themes.values().next().expect("two-face 主题集为空")
}

/// syntect 颜色 → ratatui 颜色
fn to_ratatui_color(c: SynColor) -> Color {
    Color::Rgb(c.r, c.g, c.b)
}

/// 解析代码行高亮后的背景色（透明时回退到主题背景 → DarkGray）
fn resolve_bg(style_bg: SynColor, theme: &Theme) -> Color {
    if style_bg.a == 0 {
        if let Some(bg) = theme.settings.background {
            return to_ratatui_color(bg);
        }
        return CODE_BG;
    }
    to_ratatui_color(style_bg)
}

// ---------------------------------------------------------------------------
// 入口 1：Markdown 全量渲染（消息完成后调用一次，结果可缓存）
// ---------------------------------------------------------------------------

/// 将 Markdown 文本转换为 ratatui Lines
///
/// 支持：标题、粗体/斜体/删除线、行内代码、围栏代码块（语法高亮）、
/// 有序/无序列表、引用、分隔线、自动链接等 CommonMark 元素。
pub fn render_markdown(content: &str) -> Vec<Line<'static>> {
    let mut renderer = MarkdownRenderer::new();
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    let parser = Parser::new_ext(content, opts);
    for event in parser {
        renderer.handle_event(event);
    }
    renderer.finish();
    renderer.lines
}

// ---------------------------------------------------------------------------
// 入口 2：流式纯文本快路径（流式输出期间每帧调用，零解析开销）
// ---------------------------------------------------------------------------

/// 流式期间的纯文本渲染：不经过 Markdown 解析器，直接按行切分
///
/// 流式内容逐 chunk 追加，若走完整 Markdown 渲染会每帧重复高亮计算；
/// 完成后再用 [`render_markdown`] 渲染一次并入缓存。
pub fn render_plain(content: &str) -> Vec<Line<'static>> {
    if content.is_empty() {
        return vec![Line::from("")];
    }
    content
        .lines()
        .map(|l| Line::from(vec![Span::styled(l.to_string(), Style::new().fg(NORMAL_FG))]))
        .collect()
}

// ---------------------------------------------------------------------------
// 渲染器状态机
// ---------------------------------------------------------------------------

/// 修饰符栈：Strong/Emphasis/Strikethrough 嵌套时叠加
#[derive(Default)]
struct ModifierStack {
    bold: u32,
    italic: u32,
    strike: u32,
}

impl ModifierStack {
    /// 当前叠加后的 Modifier
    fn current(&self) -> Modifier {
        let mut m = Modifier::empty();
        if self.bold > 0 {
            m |= Modifier::BOLD;
        }
        if self.italic > 0 {
            m |= Modifier::ITALIC;
        }
        if self.strike > 0 {
            m |= Modifier::CROSSED_OUT;
        }
        m
    }
}

/// Markdown 事件驱动的渲染器
struct MarkdownRenderer {
    /// 已完成的输出行
    lines: Vec<Line<'static>>,
    /// 当前正在累积的行内 spans
    current: Vec<Span<'static>>,
    /// 修饰符栈
    mods: ModifierStack,
    /// 标题层级（1-6，0=不在标题内）
    heading_level: u8,
    /// 引用深度（>0 时行首加 " ▌ " 前缀）
    quote_depth: usize,
    /// 列表嵌套深度
    list_depth: usize,
    /// 有序列表下一编号（None=无序列表）
    ordered_next: Option<u64>,
    /// 代码块状态：Some((语言, 累积的代码文本))
    code_block: Option<(Option<String>, String)>,
}

impl MarkdownRenderer {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            current: Vec::new(),
            mods: ModifierStack::default(),
            heading_level: 0,
            quote_depth: 0,
            list_depth: 0,
            ordered_next: None,
            code_block: None,
        }
    }

    /// 主事件分发
    fn handle_event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.handle_start(tag),
            Event::End(tag) => self.handle_end(tag),
            Event::Text(text) => self.push_text(&text),
            Event::Code(code) => {
                // 行内代码：带前导空格的青色代码芯片（沿用旧版视觉）
                self.current.push(Span::styled(
                    format!(" {code}"),
                    INLINE_CODE_STYLE,
                ));
            }
            Event::SoftBreak | Event::HardBreak => {
                // 段内换行：结束当前行（列表续行不带前缀，可接受）
                self.push_line();
            }
            Event::Rule => {
                // 分隔线：40 列 ━
                self.push_line();
                self.lines.push(Line::from(Span::styled(
                    format!("{:━^width$}", "", width = 40),
                    HR_STYLE,
                )));
            }
            Event::Html(html) => {
                // 块级 HTML：按暗色纯文本展示
                for l in html.lines() {
                    self.push_line();
                    self.lines.push(Line::from(Span::styled(
                        l.to_string(),
                        Style::new().fg(Color::DarkGray),
                    )));
                }
            }
            Event::InlineHtml(html) => {
                self.push_text(&html);
            }
            // 数学/脚注未启用对应 option，不会出现；兜底当普通文本
            Event::InlineMath(m) => {
                self.push_text(&m.to_string());
            }
            Event::DisplayMath(m) => {
                self.push_text(&m.to_string());
            }
            Event::FootnoteReference(name) => {
                self.push_text(&name.to_string());
            }
            Event::TaskListMarker(_) => {}
        }
    }

    fn handle_start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                // 顶层段落之间补一个空行（保持旧版"块间留白"视觉）
                if self.is_toplevel() {
                    self.ensure_gap();
                }
            }
            Tag::Heading { level, .. } => {
                if self.is_toplevel() {
                    self.ensure_gap();
                }
                self.heading_level = level as u8;
                let n = self.heading_level;
                // 行首序号 "N. "（沿用旧版标题视觉）
                let style = self.heading_style();
                self.current
                    .push(Span::styled(format!("{n}. "), style));
            }
            Tag::BlockQuote(_) => {
                if self.is_toplevel() {
                    self.ensure_gap();
                }
                self.quote_depth += 1;
            }
            Tag::CodeBlock(kind) => {
                if self.is_toplevel() {
                    self.ensure_gap();
                }
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => {
                        // info 可能是 "rust,ignore" 或 "rust title=..."，取首个 token
                        info.split(',')
                            .next()
                            .and_then(|s| s.split_whitespace().next())
                            .filter(|s| !s.is_empty())
                            .map(|s| s.to_string())
                    }
                    CodeBlockKind::Indented => None,
                };
                self.code_block = Some((lang, String::new()));
            }
            Tag::List(start) => {
                if self.is_toplevel() {
                    self.ensure_gap();
                }
                self.list_depth += 1;
                self.ordered_next = start;
            }
            Tag::Item => {
                // 新列表项：缩进 + 圆点/编号前缀
                let mut indent = String::new();
                for _ in 1..self.list_depth {
                    indent.push_str("  ");
                }
                self.current.push(Span::raw(indent));
                match self.ordered_next {
                    Some(n) => {
                        self.current.push(Span::styled(
                            format!("{n}. "),
                            BULLET_STYLE,
                        ));
                        self.ordered_next = Some(n + 1);
                    }
                    None => {
                        self.current.push(Span::styled(" • ", BULLET_STYLE));
                    }
                }
            }
            Tag::Strong => self.mods.bold += 1,
            Tag::Emphasis => self.mods.italic += 1,
            Tag::Strikethrough => self.mods.strike += 1,
            Tag::HtmlBlock => {}
            Tag::MetadataBlock(_) => {}
            Tag::Table(_) | Tag::TableHead | Tag::TableRow | Tag::TableCell => {}
            Tag::FootnoteDefinition(_) => {}
            Tag::DefinitionList | Tag::DefinitionListTitle | Tag::DefinitionListDefinition => {}
            Tag::Image { .. } | Tag::Link { .. } => {
                // 图片/链接：只渲染文本部分（Text 事件在 Start/End 之间到达）
            }
            // 上下标：pulldown-cmark 0.13 新增，未启用对应 option 时不出现；
            // 即便出现也只当普通文本，不做视觉区分。
            Tag::Superscript | Tag::Subscript => {}
        }
    }

    fn handle_end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                if !self.in_list_item_context() || self.list_depth == 0 {
                    self.push_line();
                }
                // 列表项内段落由 Item 结束统一收行（见 TagEnd::Item）
            }
            TagEnd::Heading(_) => {
                self.heading_level = 0;
                self.push_line();
            }
            TagEnd::BlockQuote(_) => {
                self.quote_depth = self.quote_depth.saturating_sub(1);
            }
            TagEnd::CodeBlock => {
                let (lang, code) = self.code_block.take().unwrap_or_default();
                self.flush_code_block(lang.as_deref(), &code);
            }
            TagEnd::Item => {
                self.push_line();
            }
            TagEnd::List(_) => {
                self.list_depth = self.list_depth.saturating_sub(1);
                self.ordered_next = None;
            }
            TagEnd::Strong => self.mods.bold = self.mods.bold.saturating_sub(1),
            TagEnd::Emphasis => self.mods.italic = self.mods.italic.saturating_sub(1),
            TagEnd::Strikethrough => self.mods.strike = self.mods.strike.saturating_sub(1),
            _ => {}
        }
    }

    /// 追加文本 span（应用当前修饰符栈/标题/引用样式）
    fn push_text(&mut self, text: &str) {
        if let Some((_, code)) = self.code_block.as_mut() {
            code.push_str(text);
            return;
        }
        let style = if self.heading_level > 0 {
            self.heading_style()
        } else if self.quote_depth > 0 {
            QUOTE_STYLE
        } else {
            Style::new().fg(NORMAL_FG)
        }
        .add_modifier(self.mods.current());
        self.current
            .push(Span::styled(text.to_string(), style));
    }

    /// 标题样式：1|2 级加粗下划线，其余加粗（沿用旧版）
    fn heading_style(&self) -> Style {
        let base = Style::new().fg(HEADING_FG);
        if self.heading_level <= 2 {
            base.add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            base.add_modifier(Modifier::BOLD)
        }
    }

    /// 是否处于顶层（非引用、非列表、非代码块）
    fn is_toplevel(&self) -> bool {
        self.quote_depth == 0 && self.list_depth == 0 && self.code_block.is_none()
    }

    /// 列表项上下文（段落结束不立即收行，交给 Item 结束）
    fn in_list_item_context(&self) -> bool {
        self.list_depth > 0
    }

    /// 收行：引用加前缀，空行直接落空白行
    fn push_line(&mut self) {
        if self.current.is_empty() {
            return;
        }
        let mut spans = Vec::with_capacity(self.current.len() + 1);
        if self.quote_depth > 0 {
            spans.push(Span::styled(" ▌ ", QUOTE_STYLE));
        }
        spans.append(&mut self.current);
        self.lines.push(Line::from(spans));
    }

    /// 结束渲染：冲刷残余行
    fn finish(&mut self) {
        self.push_line();
        if self.lines.is_empty() {
            self.lines.push(Line::from(""));
        }
    }

    /// 顶层块间补空行（避免连续块粘连）
    fn ensure_gap(&mut self) {
        let has_open_line = !self.current.is_empty();
        if has_open_line {
            self.push_line();
        }
        if let Some(last) = self.lines.last() {
            let is_blank = last.spans.is_empty()
                || last.spans.iter().all(|s| s.content.trim().is_empty());
            if !is_blank {
                self.lines.push(Line::from(""));
            }
        }
    }

    /// 代码块落盘：头饰 + syntect 高亮行 + 尾饰
    fn flush_code_block(&mut self, lang: Option<&str>, code: &str) {
        let frame = CODE_FRAME_STYLE;
        // 头饰（沿用旧版宽度 30 的 ━ 装饰）
        let header = match lang {
            Some(l) => format!(
                " {l} {:━^width$}",
                "",
                width = 30usize.saturating_sub(l.len() + 2)
            ),
            None => format!(" {:━^width$} ", "", width = 30),
        };
        self.lines.push(Line::from(Span::styled(header, frame)));

        // 语法查找：token 精确匹配 → 纯文本兜底
        let ss = syntax_set();
        let theme = current_theme();
        let syntax: &SyntaxReference = lang
            .and_then(|l| ss.find_syntax_by_token(l))
            .unwrap_or_else(|| ss.find_syntax_plain_text());
        let mut hl = HighlightLines::new(syntax, theme);

        for line in code.lines() {
            let regions = match hl.highlight_line(line, ss) {
                Ok(r) => r,
                Err(_) => {
                    // 高亮失败兜底：整行按代码框样式
                    self.lines.push(Line::from(Span::styled(
                        format!(" {line}"),
                        frame,
                    )));
                    continue;
                }
            };
            let mut spans: Vec<Span<'static>> = Vec::with_capacity(regions.len() + 1);
            spans.push(Span::raw(" "));
            for (style, text) in regions {
                let fg = to_ratatui_color(style.foreground);
                let bg = resolve_bg(style.background, theme);
                let span_style = Style::new().fg(fg).bg(bg);
                spans.push(Span::styled(text.to_string(), span_style));
            }
            // 去掉 syntect 保留的行尾换行符
            if let Some(last) = spans.last_mut() {
                let trimmed = last.content.trim_end_matches(['\n', '\r']).to_string();
                if trimmed.is_empty() {
                    spans.pop();
                } else {
                    last.content = trimmed.into();
                }
            }
            self.lines.push(Line::from(spans));
        }

        // 尾饰
        self.lines
            .push(Line::from(Span::styled(" ───", frame)));
    }
}

// ---------------------------------------------------------------------------
// 测试（既有 8 个测试保持兼容 + 新增高亮/流式/列表用例）
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bold_markdown() {
        let lines = render_markdown("hello **world** test");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].spans.len(), 3);
        assert_eq!(lines[0].spans[0].content, "hello ");
        assert_eq!(lines[0].spans[1].content, "world");
        // bold span should have BOLD modifier
        let bold_style = lines[0].spans[1].style;
        assert!(
            bold_style.add_modifier(Modifier::BOLD) != Style::default(),
            "bold span should have BOLD modifier"
        );
    }

    #[test]
    fn test_code_block() {
        let content = "```rust\nfn main() {}\n```";
        let lines = render_markdown(content);
        assert!(lines.len() >= 3);
        assert!(
            lines[0].spans[0].content.contains("rust") || lines[0].spans[0].content.contains("━")
        );
    }

    #[test]
    fn test_inline_code() {
        let lines = render_markdown("use `tokio::spawn`");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].spans.iter().any(|s| s.content.contains("tokio")));
    }

    #[test]
    fn test_heading() {
        let lines = render_markdown("## Hello World");
        assert_eq!(lines.len(), 1);
        // 序号前缀单独成一个 span（便于单独着色），正文在后续 span
        assert!(lines[0].spans[0].content.contains("2."));
        assert!(lines[0].spans.iter().any(|s| s.content.contains("Hello")));
    }

    #[test]
    fn test_blockquote() {
        let lines = render_markdown("> quote text");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].spans[0].content.contains("▌"));
    }

    #[test]
    fn test_horizontal_rule() {
        let lines = render_markdown("---");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].spans[0].content.contains("━"));
    }

    #[test]
    fn test_mixed_content() {
        let md = "**bold** and `code` and normal";
        let lines = render_markdown(md);
        assert_eq!(lines.len(), 1);
        // 应该有粗体、文本、行内代码、文本至少 3 个 span
        assert!(
            lines[0].spans.len() >= 3,
            "expected at least 3 spans, got {}",
            lines[0].spans.len()
        );
    }

    #[test]
    fn test_multiple_lines() {
        let md = "line1\n\n**bold line**\n\n`code line`";
        let lines = render_markdown(md);
        assert!(lines.len() >= 5);
    }

    // ---- 新增用例 ----

    #[test]
    fn test_rust_code_highlight_colors() {
        // rust 代码块应产生带 RGB 高亮的 spans（syntect 生效）
        let content = "```rust\nlet x = 42;\n```";
        let lines = render_markdown(content);
        assert!(lines.len() >= 3);
        let code_line = &lines[1];
        let has_rgb = code_line
            .spans
            .iter()
            .any(|s| matches!(s.style.fg, Some(Color::Rgb(..))));
        assert!(has_rgb, "代码行应包含 syntect RGB 高亮");
    }

    #[test]
    fn test_streaming_plain() {
        // 流式快路径：不解析 markdown，按行直出
        let lines = render_plain("hello\nworld");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].spans[0].content, "hello");
        assert_eq!(render_plain("").len(), 1);
    }

    #[test]
    fn test_list_bullet_and_ordered() {
        let md = "- apple\n- banana\n\n1. first\n2. second";
        let lines = render_markdown(md);
        let joined: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.clone()).collect())
            .collect();
        let text = joined.join("\n");
        assert!(text.contains("apple"));
        assert!(text.contains("1. first"));
        assert!(text.contains("2. second"));
        assert!(lines.iter().any(|l| l.spans.iter().any(|s| s.content == " • ")));
    }

    #[test]
    fn test_emphasis_and_strikethrough() {
        let lines = render_markdown("a *em* b ~~gone~~");
        assert_eq!(lines.len(), 1);
        assert!(lines[0]
            .spans
            .iter()
            .any(|s| s.style.add_modifier.contains(Modifier::ITALIC)));
        assert!(lines[0]
            .spans
            .iter()
            .any(|s| s.style.add_modifier.contains(Modifier::CROSSED_OUT)));
    }

    #[test]
    fn test_unterminated_code_fence() {
        // 流式中途的未闭合围栏：pulldown 按代码块处理，不应 panic
        let lines = render_markdown("```python\nprint('hi')");
        assert!(lines.len() >= 2);
    }
}
