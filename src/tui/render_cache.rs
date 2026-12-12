//! 渲染缓存：避免每帧重复解析 Markdown 与重复计算折行高度。
//!
//! TUI 每 100ms 重绘一次（`event::poll` 超时），而消息内容通常不变。
//! 若每帧都对全部消息跑 `render_markdown` + 行数测量，长会话会明显掉帧。
//!
//! 本模块以「内容指纹 + 渲染宽度」为键缓存两样东西：
//! 1. `Vec<Line<'static>>` —— Markdown 解析结果（含 syntect 高亮，开销最大）
//! 2. `usize` —— 该内容在给定宽度下折行后的视觉行数（滚动计算用）
//!
//! 指纹用 `(字节长度, 首尾各 64 字节的哈希)` 组合，既能廉价区分流式增量，
//! 又不需要对整段内容做哈希。

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use ratatui::text::{Line, Text};
use ratatui::widgets::{Paragraph, Wrap};

use crate::tui::markdown;
use crate::tui::theme::Theme;

// ---- 缓存键 ----

/// 内容指纹：长度 + 首尾字节哈希。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Fingerprint {
    len: usize,
    head_tail_hash: u64,
}

impl Fingerprint {
    /// 从文本计算指纹。首尾各取 64 字节，覆盖流式追加与尾部修改两种常见变更。
    pub fn of(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytes.len().hash(&mut hasher);
        let head = &bytes[..bytes.len().min(64)];
        let tail_start = bytes.len().saturating_sub(64);
        let tail = &bytes[tail_start..];
        head.hash(&mut hasher);
        tail.hash(&mut hasher);
        Self {
            len: bytes.len(),
            head_tail_hash: hasher.finish(),
        }
    }
}

/// 缓存键：指纹 + 渲染宽度。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct CacheKey {
    fp: Fingerprint,
    width: u16,
    /// true = 纯文本快路径（流式期间用），false = Markdown 完整解析
    plain: bool,
    /// 主题代次：切换主题后旧条目自然失效（颜色已变，不能复用）
    theme_gen: u64,
}

/// 一条消息的渲染产物。
pub struct RenderedMessage {
    /// Markdown 解析后的行（已含样式）
    pub lines: Vec<Line<'static>>,
    /// 该内容在给定宽度下折行后的视觉行数
    pub rows: usize,
}

// ---- 缓存主体 ----

/// 渲染缓存。容量受限，超出时整体清空（消息通常按顺序增长，简单策略足够）。
pub struct RenderCache {
    entries: HashMap<CacheKey, RenderedMessage>,
    /// 最大条目数（超过则清空重建，避免长会话无限增长）
    max_entries: usize,
}

impl Default for RenderCache {
    fn default() -> Self {
        Self::new(256)
    }
}

impl RenderCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries,
        }
    }

    /// 获取（或计算并缓存）消息的渲染结果。
    ///
    /// `content` 为空时返回空行与 1 行高度（占位，保持块间距一致）。
    /// `plain = true` 走纯文本快路径（流式期间，不做 Markdown 解析与高亮）。
    pub fn get(
        &mut self,
        content: &str,
        width: u16,
        plain: bool,
        theme: &Theme,
        theme_gen: u64,
    ) -> &RenderedMessage {
        let key = CacheKey {
            fp: Fingerprint::of(content),
            width,
            plain,
            theme_gen,
        };

        if !self.entries.contains_key(&key) {
            if self.entries.len() >= self.max_entries {
                self.entries.clear();
            }
            let lines = if content.is_empty() {
                Vec::new()
            } else if plain {
                markdown::render_plain(content, theme)
            } else {
                markdown::render_markdown(content, theme)
            };
            // 行数测量必须与实际渲染宽度一致，否则滚动位置会漂移。
            // 用 ratatui 自带的 `Paragraph::line_count`（与真实渲染同一套 WordWrapper，
            // 结果精确），这也是启用 unstable-rendered-line-info 的原因。
            // 注意：line_count 只在设置了 wrap 时才折行，否则退化为按行数计——
            // 所以必须与渲染端一样调用 `.wrap(Wrap { trim: false })`。
            let rows = if width == 0 || lines.is_empty() {
                lines.len().max(1)
            } else {
                Paragraph::new(Text::from(lines.clone()))
                    .wrap(Wrap { trim: false })
                    .line_count(width)
            };
            self.entries.insert(key, RenderedMessage { lines, rows });
        }

        self.entries.get(&key).expect("刚刚插入")
    }

    /// 清空缓存（切换会话 / 清屏时调用）。
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// 当前缓存条目数（仅测试断言用）
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// 测量一组已带样式的行在给定宽度下折行后的视觉行数（兜底实现）。
///
/// 正常情况下用 `Paragraph::line_count`（精确、与渲染一致）；此函数保留为
/// 纯计算版本，便于单元测试验证中文双宽折行语义。
#[allow(dead_code)]
fn measure_rows(lines: &[Line<'static>], width: u16) -> usize {
    if width == 0 {
        return lines.len().max(1);
    }
    let width = width as usize;
    let mut total = 0usize;
    for line in lines {
        let mut line_width = 0usize;
        let mut rows = 1usize;
        for span in &line.spans {
            for ch in span.content.chars() {
                let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                if line_width + w > width {
                    rows += 1;
                    line_width = w;
                } else {
                    line_width += w;
                }
            }
        }
        total += rows;
    }
    total.max(1)
}

// ---- 测试 ----

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fingerprint_distinguishes_content() {
        let a = Fingerprint::of("hello");
        let b = Fingerprint::of("world");
        assert_ne!(a, b);
        // 相同内容指纹稳定
        assert_eq!(a, Fingerprint::of("hello"));
    }

    #[test]
    fn test_fingerprint_detects_append() {
        let a = Fingerprint::of("hello");
        let b = Fingerprint::of("hello world");
        assert_ne!(a, b, "流式追加必须改变指纹");
    }

    #[test]
    fn test_measure_rows_ascii_wrap() {
        // 10 列宽，20 个字符 → 2 行
        let lines = vec![Line::from("01234567890123456789")];
        assert_eq!(measure_rows(&lines, 10), 2);
    }

    #[test]
    fn test_measure_rows_cjk_double_width() {
        // 中文占 2 列：10 列宽下 5 个汉字占满 1 行
        let lines = vec![Line::from("一二三四五")];
        assert_eq!(measure_rows(&lines, 10), 1);
        let lines = vec![Line::from("一二三四五六")];
        assert_eq!(measure_rows(&lines, 10), 2);
    }

    #[test]
    fn test_measure_rows_empty_and_zero_width() {
        assert_eq!(measure_rows(&[], 10), 1);
        let lines = vec![Line::from("abc"), Line::from("def")];
        assert_eq!(measure_rows(&lines, 0), 2, "宽度为 0 时退化为按行数");
    }

    #[test]
    fn test_cache_hit_returns_same() {
        let mut cache = RenderCache::new(4);
        let theme = Theme::default();
        let r1 = cache.get("# 标题", 80, false, &theme, 0);
        let rows1 = r1.rows;
        let r2 = cache.get("# 标题", 80, false, &theme, 0);
        assert_eq!(rows1, r2.rows);
        assert_eq!(cache.entries.len(), 1, "相同内容+宽度应命中缓存");
    }

    #[test]
    fn test_cache_width_change_recomputes() {
        let mut cache = RenderCache::new(4);
        let theme = Theme::default();
        let long = "这是一段很长的中文内容用于测试折行行为差异";
        let wide = cache.get(long, 80, false, &theme, 0).rows;
        let narrow = cache.get(long, 10, false, &theme, 0).rows;
        assert!(narrow > wide, "窄宽度应产生更多行：{narrow} vs {wide}");
    }

    #[test]
    fn test_cache_eviction_on_overflow() {
        let mut cache = RenderCache::new(2);
        let theme = Theme::default();
        cache.get("a", 80, false, &theme, 0);
        cache.get("b", 80, false, &theme, 0);
        cache.get("c", 80, false, &theme, 0); // 触发清空
        assert!(cache.entries.len() <= 2);
    }

    #[test]
    fn test_cache_empty_content() {
        let mut cache = RenderCache::new(4);
        let r = cache.get("", 80, false, &Theme::default(), 0);
        assert!(r.lines.is_empty());
        assert_eq!(r.rows, 1);
    }

    #[test]
    fn theme_gen_change_rerenders() {
        use ratatui::style::Color;

        let mut cache = RenderCache::new(8);
        let mut theme = Theme::default();
        theme.c.fg = Color::Red;
        let before = cache
            .get("hello", 40, true, &theme, 0)
            .lines[0]
            .spans[0]
            .style
            .fg;
        theme.c.fg = Color::Green;
        let after = cache
            .get("hello", 40, true, &theme, 1)
            .lines[0]
            .spans[0]
            .style
            .fg;
        assert_eq!(before, Some(Color::Red));
        assert_eq!(after, Some(Color::Green), "换主题代次后必须重新渲染");
    }
}
