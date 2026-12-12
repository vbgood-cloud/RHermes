//! 通用选择弹窗（P3）
//!
//! 提供 `/model use`（无参数形态）等场景的模态选择列表：
//! - [`SelectionItem`]：单个可选项（主文本 label + 右侧次要信息 hint）
//! - [`SelectionPopup`]：标题 + 选项 + 选中索引的纯状态机，附渲染逻辑
//!
//! 渲染约定：在 anchor（composer 区域）上方居中显示；
//! 宽度 = min(anchor 宽, 56)；可见行上限 8，超出内部滚动（选中行始终可见）；
//! 底部固定一行键位提示（DarkGray）。
//! 弹窗自身不感知业务语义——「确认后做什么」由 App 侧（`InputMode::Selection` 分流）决定。

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::tui::theme::Theme;

// ---- 常量 ----

/// 弹窗可见条目上限（超出内部滚动，选中行始终保持在窗口内）
const MAX_VISIBLE: usize = 8;
/// 弹窗最大宽度
const MAX_WIDTH: u16 = 56;
/// 底部键位提示文案
const HINT_LINE: &str = "↑↓ 选择 · Enter 确认 · Esc 取消 · 1-9 直达";

// ---- 数据结构 ----

/// 单个可选项：label 主文本（如 provider 名），hint 右侧次要信息（如模型名 / ★ 当前标记）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionItem {
    /// 主文本
    pub label: String,
    /// 右侧次要信息
    pub hint: String,
}

impl SelectionItem {
    /// 便捷构造
    pub fn new(label: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            hint: hint.into(),
        }
    }
}

/// 选择弹窗（通用）：标题 + 选项列表 + 选中索引
#[derive(Debug, Clone)]
pub struct SelectionPopup {
    /// 弹窗标题（渲染为 Block title）
    pub title: String,
    /// 选项列表
    pub items: Vec<SelectionItem>,
    /// 当前选中索引（空列表时保持 0，不影响各 API 行为）
    pub selected: usize,
}

impl SelectionPopup {
    /// 构造弹窗，默认选中第一项（如有）
    pub fn new(title: impl Into<String>, items: Vec<SelectionItem>) -> Self {
        Self {
            title: title.into(),
            items,
            selected: 0,
        }
    }

    /// 上移（循环到末尾）；空列表不动作
    pub fn move_up(&mut self) {
        let len = self.items.len();
        if len > 0 {
            self.selected = (self.selected + len - 1) % len;
        }
    }

    /// 下移（循环到开头）；空列表不动作
    pub fn move_down(&mut self) {
        let len = self.items.len();
        if len > 0 {
            self.selected = (self.selected + 1) % len;
        }
    }

    /// 直达选择（数字键 1-9 映射 idx = 数字-1）；越界忽略（保持原选中）
    pub fn select_index(&mut self, idx: usize) {
        if idx < self.items.len() {
            self.selected = idx;
        }
    }

    /// 当前选中项（空列表或索引失效返回 None）
    pub fn selected_item(&self) -> Option<&SelectionItem> {
        self.items.get(self.selected)
    }

    /// 条目数
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 滚动窗口起点：保证选中行可见（选中行滑出窗口底部时窗口跟随下移）
    fn scroll_top(&self) -> usize {
        let visible = MAX_VISIBLE.min(self.items.len());
        if self.selected >= visible {
            self.selected + 1 - visible
        } else {
            0
        }
    }

    /// 在 anchor（composer 区域）上方居中渲染：
    /// Clear 清背景 → Block(title) 圆角边框 → 条目列表（选中行反显）→ 底部键位提示行。
    /// 空列表只画边框 + 提示行，不 panic。
    pub fn render(&self, frame: &mut Frame, anchor: Rect, theme: &Theme) {
        // 宽 = min(anchor 宽, 56)；高 = min(条数, 8) + 2 边框 + 1 提示行
        let width = anchor.width.min(MAX_WIDTH);
        let visible = self.items.len().min(MAX_VISIBLE) as u16;
        let height = visible + 2 + 1;
        // 上方居中锚定（空间不足时 saturating 贴边，不越界）
        let x = anchor.x + anchor.width.saturating_sub(width) / 2;
        let y = anchor.y.saturating_sub(height);
        let area = Rect {
            x,
            y,
            width,
            height,
        };

        // 清背景，压在已有内容之上
        frame.render_widget(Clear, area);
        // 重铺主题底色（否则浅色主题下会露出终端背景）
        frame.render_widget(
            Block::default().style(Style::default().bg(theme.c.panel_bg)),
            area,
        );

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.c.border))
            .title(format!(" {} ", self.title));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        if inner.width == 0 || inner.height == 0 {
            return; // 极端小区域：只画边框
        }

        let top = self.scroll_top();
        let mut lines: Vec<Line> = Vec::new();
        let inner_w = inner.width as usize;

        for (row, item) in self
            .items
            .iter()
            .enumerate()
            .skip(top)
            .take(MAX_VISIBLE)
        {
            let selected = row == self.selected;
            // 选中行反显：主文本用 selection_fg + selection_bg；hint 降为 muted 保可读
            let label_style = if selected {
                Style::default()
                    .fg(theme.c.selection_fg)
                    .bg(theme.c.selection_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.c.fg)
            };
            let hint_style = if selected {
                Style::default()
                    .fg(theme.c.muted)
                    .bg(theme.c.selection_bg)
            } else {
                Style::default().fg(theme.c.dim)
            };

            // label + hint 行内右对齐：按显示宽度计算中间填充
            let label_w = item.label.width();
            let hint_w = item.hint.width();
            // 预留左右各 1 格呼吸 + 至少 1 格间隔
            let usable = inner_w.saturating_sub(4);
            let gap = usable.saturating_sub(label_w + hint_w).max(1);
            let line = if label_w + hint_w + gap + 2 > inner_w.saturating_sub(1) {
                // 空间不足：退化为紧凑单行（hint 紧跟 label，至少 1 空格）
                Line::from(vec![
                    Span::styled(item.label.clone(), label_style),
                    Span::styled(format!(" {}", item.hint), hint_style),
                ])
            } else {
                Line::from(vec![
                    Span::styled(format!(" {} ", item.label), label_style),
                    Span::styled(format!("{}{}", " ".repeat(gap), item.hint), hint_style),
                ])
            };
            lines.push(line);
        }

        // 底部键位提示行（占 inner 最后一行）
        let hint_style = Style::default().fg(theme.c.dim);
        lines.push(Line::from(Span::styled(HINT_LINE, hint_style)));

        let list = Paragraph::new(lines);
        frame.render_widget(list, inner);
    }
}

// ---- 单元测试 ----

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::buffer::CellWidth;
    use ratatui::{backend::TestBackend, Terminal};

    /// 构造测试用条目列表
    fn sample_items(n: usize) -> Vec<SelectionItem> {
        (0..n)
            .map(|i| SelectionItem::new(format!("item{i}"), format!("hint{i}")))
            .collect()
    }

    /// 从 Buffer 提取逐行文本（去掉右侧空白），便于断言渲染内容。
    /// 双宽 CJK 字符会把续格 reset 成 " "，须按 ratatui Debug impl 的 skip 步进跳过续格，
    /// 否则「选择」会被拆成「选 择」。
    fn buffer_lines(buffer: &ratatui::buffer::Buffer) -> Vec<String> {
        let width = buffer.area.width as usize;
        buffer
            .content
            .chunks(width)
            .map(|row| {
                let mut line = String::new();
                let mut skip: u16 = 0;
                for c in row {
                    if skip == 0 {
                        line.push_str(c.symbol());
                    }
                    skip = std::cmp::max(skip, c.cell_width()).saturating_sub(1);
                }
                line.trim_end().to_string()
            })
            .collect()
    }

    #[test]
    fn test_new_initial_state() {
        let popup = SelectionPopup::new("标题", sample_items(3));
        assert_eq!(popup.title, "标题");
        assert_eq!(popup.len(), 3);
        assert!(!popup.is_empty());
        assert_eq!(popup.selected, 0);
        assert_eq!(popup.selected_item().map(|i| i.label.as_str()), Some("item0"));
    }

    #[test]
    fn test_move_down_wraps() {
        let mut popup = SelectionPopup::new("t", sample_items(3));
        assert_eq!(popup.selected, 0);
        popup.move_down();
        assert_eq!(popup.selected, 1);
        popup.move_down();
        assert_eq!(popup.selected, 2);
        popup.move_down();
        assert_eq!(popup.selected, 0, "下移到末尾应循环回开头");
    }

    #[test]
    fn test_move_up_wraps() {
        let mut popup = SelectionPopup::new("t", sample_items(3));
        popup.move_up();
        assert_eq!(popup.selected, 2, "开头上移应循环到末尾");
        popup.move_up();
        assert_eq!(popup.selected, 1);
    }

    #[test]
    fn test_move_on_empty_does_nothing() {
        let mut popup = SelectionPopup::new("t", vec![]);
        popup.move_up();
        popup.move_down();
        assert_eq!(popup.selected, 0);
        assert!(popup.is_empty());
        assert!(popup.selected_item().is_none());
    }

    #[test]
    fn test_select_index_valid_and_out_of_range() {
        let mut popup = SelectionPopup::new("t", sample_items(5));
        popup.select_index(3);
        assert_eq!(popup.selected, 3);
        popup.select_index(99); // 越界忽略
        assert_eq!(popup.selected, 3);
        popup.select_index(5); // 边界外（== len）忽略
        assert_eq!(popup.selected, 3);
    }

    #[test]
    fn test_selected_item_after_navigation() {
        let mut popup = SelectionPopup::new("t", sample_items(2));
        popup.move_down();
        assert_eq!(popup.selected_item().unwrap().label, "item1");
        assert_eq!(popup.selected_item().unwrap().hint, "hint1");
    }

    #[test]
    fn test_render_empty_items_no_panic() {
        let popup = SelectionPopup::new("空", vec![]);
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal
            .draw(|f| {
                let anchor = Rect::new(2, 18, 56, 2);
                popup.render(f, anchor, &Theme::default());
            })
            .unwrap();
        // 空列表也应渲染出标题与提示行
        let lines = buffer_lines(terminal.backend().buffer());
        assert!(lines.iter().any(|l| l.contains("空")), "应包含标题: {lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("Esc 取消")),
            "应包含键位提示: {lines:?}"
        );
    }

    #[test]
    fn test_render_items_and_hint_line() {
        let items = vec![
            SelectionItem::new("deepseek", "model-a ★"),
            SelectionItem::new("ollama", "model-b"),
        ];
        let popup = SelectionPopup::new("选择提供商", items);
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal
            .draw(|f| {
                let anchor = Rect::new(0, 18, 60, 2);
                popup.render(f, anchor, &Theme::default());
            })
            .unwrap();
        let lines = buffer_lines(terminal.backend().buffer());
        assert!(
            lines.iter().any(|l| l.contains("选择提供商")),
            "应包含标题: {lines:?}"
        );
        assert!(lines.iter().any(|l| l.contains("deepseek")), "应含条目1: {lines:?}");
        assert!(lines.iter().any(|l| l.contains("ollama")), "应含条目2: {lines:?}");
        assert!(lines.iter().any(|l| l.contains("model-a")), "应含 hint1: {lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("↑↓ 选择")),
            "应包含底部键位提示: {lines:?}"
        );
        // 弹窗渲染在 anchor 上方（y=18，高=2+2+1=5，即 y13..18 之间），标题行应在 y<18
        let title_y = lines
            .iter()
            .position(|l| l.contains("选择提供商"))
            .expect("标题存在");
        assert!(title_y < 18, "弹窗应在 composer 上方: y={title_y}");
    }

    #[test]
    fn test_render_scrolls_to_keep_selected_visible() {
        let popup = SelectionPopup::new("t", sample_items(12));
        let mut popup = popup;
        // 选中第 11 项（超出首屏 8 条）
        popup.select_index(11);
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        terminal
            .draw(|f| {
                let anchor = Rect::new(0, 22, 60, 2);
                popup.render(f, anchor, &Theme::default());
            })
            .unwrap();
        let lines = buffer_lines(terminal.backend().buffer());
        // 选中行必须可见；窗口应为 top=4..12（只显示 8 条）
        assert!(
            lines.iter().any(|l| l.contains("item11")),
            "选中行应滚动可见: {lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("item0")),
            "窗口外的首行不应渲染: {lines:?}"
        );
    }

    #[test]
    fn test_scroll_top_logic() {
        let mut popup = SelectionPopup::new("t", sample_items(12));
        assert_eq!(popup.scroll_top(), 0, "首屏从 0 开始");
        popup.select_index(7);
        assert_eq!(popup.scroll_top(), 0, "第 8 项仍在首屏（0-7）");
        popup.select_index(8);
        assert_eq!(popup.scroll_top(), 1, "第 9 项起窗口下移");
        popup.select_index(11);
        assert_eq!(popup.scroll_top(), 4, "末项窗口 top=4");
    }
}
