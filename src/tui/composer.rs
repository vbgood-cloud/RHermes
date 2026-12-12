//! 多行输入 composer（TUI Codex 化 P2）
//!
//! 取代单行 `input: String + cursor_pos` 的多行编辑核心：
//! - 逻辑行 `Vec<String>`（不含换行符）+ `(row, col)` 字符级光标；
//! - 软折行：按 unicode-width 贪心折行，供高度计算 / 渲染切分 / 光标可视定位；
//! - 粘贴 `paste()` 只做插入（可含换行），**绝不触发提交**；
//! - 渲染 `render()`：Rounded 边框 + 标题「输入」+ 内容 + terminal 级光标定位，
//!   mod.rs 只透传调用，保持主文件简洁。
//!
//! 中文等 East Asian 宽字符按 unicode-width 计双宽（汉 = 2 列）。

use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
};

use crate::tui::theme::Theme;

// ---------------------------------------------------------------------------
// Composer 结构
// ---------------------------------------------------------------------------

/// 多行输入编辑器（App 的唯一输入缓冲）
pub struct Composer {
    /// 逻辑行（不含换行符；恒至少 1 行）
    lines: Vec<String>,
    /// 光标所在逻辑行
    row: usize,
    /// 光标在该行的【字符】位置（char index，非字节偏移）
    col: usize,
    /// 占位提示文本（空且非 running 时显示在首行）
    placeholder: String,
}

impl Composer {
    // ---- 基础 API ----

    /// 创建空 composer（单空行，光标行首）
    pub fn new(placeholder: &str) -> Self {
        Self {
            lines: vec![String::new()],
            row: 0,
            col: 0,
            placeholder: placeholder.to_string(),
        }
    }

    /// 全文本（逻辑行以 '\n' 连接）
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// 整体替换文本（光标落到文本末尾；历史回填 / 复位清空共用）
    pub fn set_text(&mut self, text: &str) {
        self.lines = text.split('\n').map(|s| s.to_string()).collect();
        if self.lines.is_empty() {
            // 防御兜底：split 至少返回一段，正常不会走到
            self.lines.push(String::new());
        }
        self.row = self.lines.len() - 1;
        self.col = self.lines[self.row].chars().count();
    }

    /// 是否为空（无任何字符与换行，等价 text().is_empty()）
    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].is_empty()
    }

    /// 取出全部文本并复位（清空 + 光标回行首）
    pub fn take_text(&mut self) -> String {
        let text = self.text();
        self.lines = vec![String::new()];
        self.row = 0;
        self.col = 0;
        text
    }

    // ---- 编辑 ----

    /// 插入单个字符（'\n' 视为换行，等价 newline()）
    pub fn insert_char(&mut self, ch: char) {
        if ch == '\n' {
            self.newline();
            return;
        }
        let line = &mut self.lines[self.row];
        let byte = char_to_byte(line, self.col);
        line.insert(byte, ch);
        self.col += 1;
    }

    /// 插入字符串（可含 '\n'，换行处拆行）。
    /// 分段批量插入（split('\n') + push），避免逐字符 insert 的 O(n²)。
    pub fn insert_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let mut parts = s.split('\n');
        // 第一段：插入当前行光标处
        if let Some(head) = parts.next() {
            let line = &mut self.lines[self.row];
            let byte = char_to_byte(line, self.col);
            line.insert_str(byte, head);
            self.col += head.chars().count();
        }
        // 后续段：先换行再插入（newline 在光标处拆行，原光标后内容随拆行落到新行，
        // 段须插在新行行首、接在原尾部内容之前）
        for seg in parts {
            self.newline();
            if !seg.is_empty() {
                self.lines[self.row].insert_str(0, seg);
                self.col += seg.chars().count();
            }
        }
    }

    /// 光标处换行：当前行按光标拆为两行，光标落新行行首
    pub fn newline(&mut self) {
        let byte = char_to_byte(&self.lines[self.row], self.col);
        let tail = self.lines[self.row].split_off(byte);
        self.lines.insert(self.row + 1, tail);
        self.row += 1;
        self.col = 0;
    }

    /// 退格：删光标前一个字符；行首则与上一行合并
    /// （本行接到上一行尾，光标停在接缝处）
    pub fn backspace(&mut self) {
        if self.col > 0 {
            let line = &mut self.lines[self.row];
            let byte = char_to_byte(line, self.col - 1);
            line.remove(byte);
            self.col -= 1;
        } else if self.row > 0 {
            let cur = self.lines.remove(self.row);
            self.row -= 1;
            self.col = self.lines[self.row].chars().count();
            self.lines[self.row].push_str(&cur);
        }
    }

    /// 删除：删光标处字符；行尾则与下一行合并
    /// （下一行接到本行尾，光标位置不动）
    pub fn delete(&mut self) {
        let line_len = self.lines[self.row].chars().count();
        if self.col < line_len {
            let line = &mut self.lines[self.row];
            let byte = char_to_byte(line, self.col);
            line.remove(byte);
        } else if self.row + 1 < self.lines.len() {
            let next = self.lines.remove(self.row + 1);
            self.lines[self.row].push_str(&next);
        }
    }

    // ---- 光标移动 ----

    /// 左移（行首则移到上一行行尾）
    pub fn left(&mut self) {
        if self.col > 0 {
            self.col -= 1;
        } else if self.row > 0 {
            self.row -= 1;
            self.col = self.lines[self.row].chars().count();
        }
    }

    /// 右移（行尾则移到下一行行首）
    pub fn right(&mut self) {
        if self.col < self.lines[self.row].chars().count() {
            self.col += 1;
        } else if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = 0;
        }
    }

    /// 上移（跨行时列位置 clamp 到目标行长度）
    pub fn up(&mut self) {
        if self.row > 0 {
            self.row -= 1;
            self.clamp_col();
        }
    }

    /// 下移（跨行时列位置 clamp 到目标行长度）
    pub fn down(&mut self) {
        if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.clamp_col();
        }
    }

    /// 光标到当前行行首
    pub fn home(&mut self) {
        self.col = 0;
    }

    /// 光标到当前行行尾
    pub fn end(&mut self) {
        self.col = self.lines[self.row].chars().count();
    }

    /// 粘贴：插入文本（可含换行），**绝不触发提交**（composer 无提交语义）。
    /// 终端 bracketed paste 常送 CRLF，这里把 `\r\n` / `\r` 归一为 `\n`。
    pub fn paste(&mut self, s: &str) {
        if s.contains('\r') {
            let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
            self.insert_str(&normalized);
        } else {
            self.insert_str(s);
        }
    }

    // ---- 访问器（mod.rs 键位分流 / 测试断言用） ----

    /// 光标所在逻辑行
    pub fn row(&self) -> usize {
        self.row
    }

    /// 光标列（字符位置）
    pub fn col(&self) -> usize {
        self.col
    }

    /// 逻辑行数
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    // ---- 软折行度量 ----

    /// 可视总行数：每逻辑行按 unicode-width 贪心折行的段数总和。
    /// `width < 4` 视为退化宽度，直接返回 1（避免极窄终端上高度爆炸）。
    pub fn visual_height(&self, width: u16) -> usize {
        if width < 4 {
            return 1;
        }
        self.lines.iter().map(|l| wrap_line(l, width).len()).sum()
    }

    /// 光标的可视 (行, 列)：按当前行光标前缀 `text[..col]` 折行推导。
    /// 贪心折行具有前缀一致性（前缀的切段 = 全行切段的头部 + 残段），
    /// 因此与 `visual_lines` 的切分天然对齐，渲染层可直接使用。
    pub fn cursor_visual(&self, width: u16) -> (usize, usize) {
        if width < 4 {
            // 退化宽度：不折行，可视行 = 逻辑行，列 = 前缀显示宽度
            let prefix: String = self.lines[self.row].chars().take(self.col).collect();
            return (self.row, display_width(&prefix));
        }
        let mut vrow = 0;
        for line in &self.lines[..self.row] {
            vrow += wrap_line(line, width).len();
        }
        let prefix: String = self.lines[self.row].chars().take(self.col).collect();
        let segs = wrap_line(&prefix, width);
        let last_w = segs.last().map(|s| display_width(s)).unwrap_or(0);
        (vrow + segs.len() - 1, last_w)
    }

    /// 渲染用可视行列表（软折行切分；`width < 4` 时不折行原样返回）
    pub fn visual_lines(&self, width: u16) -> Vec<String> {
        if width < 4 {
            return self.lines.clone();
        }
        let mut out = Vec::new();
        for line in &self.lines {
            out.extend(wrap_line(line, width));
        }
        out
    }

    // ---- 渲染 ----

    /// 渲染到给定区域：Rounded 边框（标题「输入」）+ 软折行内容 + 可视光标定位。
    ///
    /// - running = 请求进行中：内容照常显示但灰暗、不设光标（沿用 P2 前行为）；
    /// - 空 + 非 running：首行显示 placeholder（dim + DIM）；
    /// - 可视行超出区域高度时内部滚动（简单平移，保证光标可见）。
    pub fn render(&self, frame: &mut Frame, area: Rect, running: bool, theme: &Theme) {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.c.border))
            .title(" 输入 ");
        let inner = block.inner(area);
        frame.render_widget(block, area);

        if inner.width == 0 || inner.height == 0 {
            return; // 极端小区域：只画边框
        }

        let vlines = self.visual_lines(inner.width);
        let (cur_row, cur_col) = self.cursor_visual(inner.width);

        // 内容样式：运行中灰暗（对应旧 input_style），平时用主题正文色
        let style = if running {
            Style::default()
                .fg(theme.c.muted)
                .add_modifier(Modifier::DIM)
        } else {
            Style::default().fg(theme.c.fg)
        };
        let lines: Vec<Line> = if self.is_empty() && !running {
            vec![Line::from(Span::styled(
                self.placeholder.clone(),
                Style::default()
                    .fg(theme.c.dim)
                    .add_modifier(Modifier::DIM),
            ))]
        } else {
            vlines
                .iter()
                .map(|l| Line::from(Span::styled(l.clone(), style)))
                .collect()
        };

        // 内部滚动：光标可见为准的简单平移
        let visible = inner.height as usize;
        let scroll = if cur_row + 1 > visible {
            cur_row + 1 - visible
        } else {
            0
        };
        let shown: Vec<Line> = lines.into_iter().skip(scroll).take(visible).collect();
        // 注意：内容已自行软折行，Paragraph 不再开 .wrap()（避免二次折行）
        frame.render_widget(Paragraph::new(shown), inner);

        // terminal 级光标定位（running 时隐藏，沿用旧行为）
        if !running {
            let cx = (cur_col as u16).min(inner.width.saturating_sub(1));
            let cy = (cur_row - scroll).min(inner.height as usize - 1) as u16;
            frame.set_cursor_position(Position::new(inner.x + cx, inner.y + cy));
        }
    }

    /// 跨行移动后把列位置 clamp 到当前行长度
    fn clamp_col(&mut self) {
        let len = self.lines[self.row].chars().count();
        if self.col > len {
            self.col = len;
        }
    }
}

// ---------------------------------------------------------------------------
// 软折行辅助
// ---------------------------------------------------------------------------

/// 贪心软折行：按显示宽度切段，段宽不超 `width`；零宽字符（组合符等）随前字符不触发换段。
/// 空行返回 `[""]`（占 1 可视行）。调用方保证 `width >= 4`（退化宽度在外层拦截）。
fn wrap_line(line: &str, width: u16) -> Vec<String> {
    let width = width as usize;
    let mut segs: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0usize;
    for ch in line.chars() {
        let ch_w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        // 放不下当前段则换段（ch_w ≤ 2 < 4 ≤ width，段空时永不触发）
        if ch_w > 0 && !cur.is_empty() && cur_w + ch_w > width {
            segs.push(std::mem::take(&mut cur));
            cur_w = 0;
        }
        cur.push(ch);
        cur_w += ch_w;
    }
    segs.push(cur);
    segs
}

/// 字符串显示宽度（unicode-width，中文双宽）
fn display_width(s: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(s)
}

/// 字符位置 → 字节偏移（String::insert / remove 等按字节 API 使用）
fn char_to_byte(s: &str, char_pos: usize) -> usize {
    s.chars().take(char_pos).map(char::len_utf8).sum()
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // ---- 基础与往返 ----

    #[test]
    fn test_new_is_empty() {
        let c = Composer::new("提示");
        assert!(c.is_empty());
        assert_eq!(c.text(), "");
        assert_eq!(c.line_count(), 1);
        assert_eq!((c.row(), c.col()), (0, 0));
    }

    #[test]
    fn test_set_text_multiline_and_roundtrip() {
        let mut c = Composer::new("");
        c.set_text("a\nb\nc");
        assert_eq!(c.text(), "a\nb\nc");
        assert_eq!(c.line_count(), 3);
        assert!(!c.is_empty());
        // 光标落在文本末尾（末行行尾）
        assert_eq!((c.row(), c.col()), (2, 1));
        // 空串往返 + 复位
        c.set_text("");
        assert!(c.is_empty());
        assert_eq!(c.text(), "");
        assert_eq!((c.row(), c.col()), (0, 0));
        // 末尾换行保留
        c.set_text("a\n");
        assert_eq!(c.text(), "a\n");
        assert_eq!(c.line_count(), 2);
    }

    #[test]
    fn test_take_text_resets() {
        let mut c = Composer::new("");
        c.set_text("q\nr");
        let taken = c.take_text();
        assert_eq!(taken, "q\nr");
        assert!(c.is_empty());
        assert_eq!(c.text(), "");
        assert_eq!((c.row(), c.col()), (0, 0));
        assert_eq!(c.line_count(), 1);
    }

    // ---- 编辑 ----

    #[test]
    fn test_insert_char_and_cursor() {
        let mut c = Composer::new("");
        c.insert_char('a');
        c.insert_char('中');
        assert_eq!(c.text(), "a中");
        assert_eq!(c.col(), 2);
        // 行中插入
        c.left();
        c.insert_char('X');
        assert_eq!(c.text(), "aX中");
        assert_eq!(c.col(), 2);
    }

    #[test]
    fn test_insert_str_with_newlines_midline() {
        let mut c = Composer::new("");
        c.set_text("ab");
        c.left(); // col 1
        c.insert_str("X\nY");
        assert_eq!(c.text(), "aX\nYb");
        assert_eq!(c.line_count(), 2);
        assert_eq!((c.row(), c.col()), (1, 1));
    }

    #[test]
    fn test_newline_splits_at_cursor() {
        let mut c = Composer::new("");
        c.set_text("abc");
        c.left(); // col 2
        c.newline();
        assert_eq!(c.text(), "ab\nc");
        assert_eq!((c.row(), c.col()), (1, 0));
        // 行尾换行：产生空末行
        c.set_text("ab");
        c.newline();
        assert_eq!(c.text(), "ab\n");
        assert_eq!((c.row(), c.col()), (1, 0));
    }

    #[test]
    fn test_backspace_merges_previous_line() {
        let mut c = Composer::new("");
        c.set_text("ab\ncd");
        c.home(); // 末行行首
        c.backspace();
        assert_eq!(c.text(), "abcd");
        assert_eq!((c.row(), c.col()), (0, 2));
        assert_eq!(c.line_count(), 1);
        // 合并后光标停在接缝（col 2）：再按退格按普通删除删掉 'b'
        c.backspace();
        assert_eq!(c.text(), "acd");
        assert_eq!(c.col(), 1);
        // 真正的行首且无上行：无操作
        c.home();
        c.backspace();
        assert_eq!(c.text(), "acd");
        assert_eq!(c.col(), 0);
    }

    #[test]
    fn test_delete_merges_next_line() {
        let mut c = Composer::new("");
        c.set_text("ab\ncd");
        // set_text 光标在末行行尾；回到首行行尾
        c.up();
        c.end();
        c.delete();
        assert_eq!(c.text(), "abcd");
        assert_eq!((c.row(), c.col()), (0, 2));
        // 行中删除
        c.set_text("abc");
        c.left(); // col 2
        c.delete(); // 删 'c'
        assert_eq!(c.text(), "ab");
    }

    // ---- 粘贴 ----

    #[test]
    fn test_paste_multiline_no_submit_effect() {
        let mut c = Composer::new("");
        c.paste("l1\nl2\nl3");
        // 粘贴只插入（含换行），composer 无提交语义：内容即所见
        assert_eq!(c.text(), "l1\nl2\nl3");
        assert_eq!(c.line_count(), 3);
        assert!(!c.is_empty());
        // 行中粘贴带换行
        let mut c2 = Composer::new("");
        c2.set_text("ab");
        c2.left();
        c2.paste("X\nY");
        assert_eq!(c2.text(), "aX\nYb");
    }

    #[test]
    fn test_paste_normalizes_crlf() {
        let mut c = Composer::new("");
        c.paste("a\r\nb\rc");
        assert_eq!(c.text(), "a\nb\nc");
    }

    #[test]
    fn test_paste_no_internal_clamp() {
        // 上限截断由 mod.rs handle_paste（外部）负责，composer 自身不设内部上限
        let mut c = Composer::new("");
        let big = "x".repeat(1000);
        c.paste(&big);
        assert_eq!(c.text().chars().count(), 1000);
    }

    // ---- 光标移动 ----

    #[test]
    fn test_left_right_across_lines() {
        let mut c = Composer::new("");
        c.set_text("ab\ncd");
        assert_eq!((c.row(), c.col()), (1, 2));
        c.left(); // (1,1)
        c.left(); // (1,0)
        c.left(); // 跨行 → (0,2)
        assert_eq!((c.row(), c.col()), (0, 2));
        c.right(); // 行尾 → (1,0)
        assert_eq!((c.row(), c.col()), (1, 0));
    }

    #[test]
    fn test_up_down_clamp_col() {
        let mut c = Composer::new("");
        c.set_text("abcdef\nxy");
        assert_eq!((c.row(), c.col()), (1, 2));
        c.up(); // col 2 ≤ 6，不 clamp
        assert_eq!((c.row(), c.col()), (0, 2));
        c.end(); // col 6
        c.down(); // clamp 到末行长度 2
        assert_eq!((c.row(), c.col()), (1, 2));
        // 边界外无操作
        c.down();
        assert_eq!(c.row(), 1);
        c.up();
        c.up();
        assert_eq!(c.row(), 0);
        c.up();
        assert_eq!(c.row(), 0);
    }

    #[test]
    fn test_home_end() {
        let mut c = Composer::new("");
        c.set_text("abc\ndef");
        c.home();
        assert_eq!(c.col(), 0);
        c.end();
        assert_eq!(c.col(), 3);
        c.up(); // col 3 → clamp min(3, 3) = 3
        assert_eq!((c.row(), c.col()), (0, 3));
        c.home();
        assert_eq!(c.col(), 0);
    }

    // ---- 软折行度量 ----

    #[test]
    fn test_visual_height_single_line_wrap() {
        let mut c = Composer::new("");
        c.set_text("aaaaaa"); // 6 列
        assert_eq!(c.visual_height(4), 2); // "aaaa" + "aa"
        assert_eq!(c.visual_height(6), 1);
        assert_eq!(c.visual_height(7), 1);
        // 空文本占 1 行
        let c2 = Composer::new("");
        assert_eq!(c2.visual_height(10), 1);
        // 退化宽度（<4）固定 1
        let mut c3 = Composer::new("");
        c3.set_text("aaaa\nbbbb");
        assert_eq!(c3.visual_height(3), 1);
        // 多逻辑行求和
        let mut c4 = Composer::new("");
        c4.set_text("aaaa\nbb");
        assert_eq!(c4.visual_height(4), 2);
    }

    #[test]
    fn test_visual_height_cjk_double_width() {
        let mut c = Composer::new("");
        c.set_text("汉汉汉"); // 每字 2 列
        assert_eq!(c.visual_height(4), 2); // "汉汉"(4) + "汉"(2)
        assert_eq!(c.visual_height(6), 1); // 总宽 6 = width
        c.set_text("汉a汉");
        assert_eq!(c.visual_height(4), 2); // "汉a"(3) + "汉"(2)
        assert_eq!(c.visual_height(3), 1); // 退化宽度
    }

    #[test]
    fn test_visual_lines_matches_height() {
        let mut c = Composer::new("");
        c.set_text("汉汉汉\nab");
        let v = c.visual_lines(4);
        assert_eq!(
            v,
            vec!["汉汉".to_string(), "汉".to_string(), "ab".to_string()]
        );
        assert_eq!(v.len(), c.visual_height(4));
        // 退化宽度：不折行原样返回
        let v2 = c.visual_lines(3);
        assert_eq!(v2, vec!["汉汉汉".to_string(), "ab".to_string()]);
    }

    #[test]
    fn test_cursor_visual_wrap_position() {
        let mut c = Composer::new("");
        c.set_text("abcdef"); // 光标行尾 col 6；宽 4 折为 "abcd" / "ef"
        assert_eq!(c.cursor_visual(4), (1, 2)); // 行尾
        c.left(); // col 5 → 前缀 "abcde" → ["abcd","e"]
        assert_eq!(c.cursor_visual(4), (1, 1));
        c.left(); // col 4 → 前缀 "abcd" → 折行边界：行 0 列 4
        assert_eq!(c.cursor_visual(4), (0, 4));
        c.left(); // col 3 → 前缀 "abc"
        assert_eq!(c.cursor_visual(4), (0, 3));
    }

    #[test]
    fn test_cursor_visual_multiline_and_degenerate() {
        let mut c = Composer::new("");
        c.set_text("ab\ncdef");
        assert_eq!(c.cursor_visual(4), (1, 4)); // 末行行尾
        c.left();
        c.left();
        assert_eq!(c.cursor_visual(4), (1, 2));
        // 退化宽度：可视行 = 逻辑行
        let mut c3 = Composer::new("");
        c3.set_text("ab\ncdef");
        c3.up();
        assert_eq!(c3.cursor_visual(3), (0, 2));
    }

    #[test]
    fn test_cursor_visual_cjk() {
        let mut c = Composer::new("");
        c.set_text("汉a"); // 光标行尾 col 2 → 前缀 "汉a" 宽 3
        assert_eq!(c.cursor_visual(4), (0, 3));
        c.left(); // col 1 → 前缀 "汉" 宽 2
        assert_eq!(c.cursor_visual(4), (0, 2));
    }
}
