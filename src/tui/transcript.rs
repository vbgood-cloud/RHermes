//! 完整对话记录弹窗（P4）
//!
//! 主面板为滚动性能只渲染可见窗口；此弹窗按消息快照重建完整内容，
//! 支持上下滚动，Esc 关闭。

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr;

use crate::tui::theme::Theme;

/// 完整记录弹窗：打开时持有消息快照，滚动独立于主面板。
#[derive(Debug, Clone)]
pub struct TranscriptPopup {
    /// 逻辑行（按角色分组）
    lines: Vec<Line<'static>>,
    /// 距顶部滚动行数
    scroll: usize,
}

impl TranscriptPopup {
    /// 从消息快照构建内容。
    pub fn from_messages(messages: &[crate::tui::Message], theme: &Theme) -> Self {
        let mut lines = Vec::new();
        for message in messages {
            let (label, style) = match message.role {
                crate::tui::Role::User => (
                    "用户",
                    Style::default().fg(theme.c.user).add_modifier(Modifier::BOLD),
                ),
                crate::tui::Role::Assistant => (
                    "AI",
                    Style::default()
                        .fg(theme.c.assistant)
                        .add_modifier(Modifier::BOLD),
                ),
                crate::tui::Role::System => (
                    "系统",
                    Style::default().fg(theme.c.system).add_modifier(Modifier::DIM),
                ),
            };
            lines.push(Line::from(Span::styled(format!("【{label}】"), style)));
            if let Some(output) = &message.tool_output {
                lines.push(Line::from(Span::styled(
                    "── 完整工具输出 ──",
                    Style::default().fg(theme.c.dim),
                )));
                lines.extend(output.lines().map(|content| Line::from(content.to_string())));
                lines.push(Line::from(String::new()));
            }
            lines.extend(
                message
                    .content
                    .lines()
                    .map(|content| Line::from(content.to_string())),
            );
            lines.push(Line::from(String::new()));
        }
        Self { lines, scroll: 0 }
    }

    /// 上移一行。
    pub fn scroll_up(&mut self) {
        self.scroll = self.scroll.saturating_sub(1);
    }

    /// 下移一行；渲染时收敛边界。
    pub fn scroll_down(&mut self) {
        self.scroll = self.scroll.saturating_add(1);
    }

    /// 跳到顶部。
    pub fn scroll_top(&mut self) {
        self.scroll = 0;
    }

    /// 跳到底部；渲染时收敛边界。
    pub fn scroll_bottom(&mut self) {
        self.scroll = usize::MAX;
    }

    /// 渲染全屏弹窗。
    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        frame.render_widget(Clear, area);
        frame.render_widget(
            Block::default().style(Style::default().bg(theme.c.panel_bg)),
            area,
        );
        let inner_width = area.width.saturating_sub(2) as usize;
        let mut wrapped = Vec::new();
        for line in &self.lines {
            let width: usize = line.spans.iter().map(|span| span.content.width()).sum();
            if width <= inner_width {
                wrapped.push(line.clone());
                continue;
            }
            let style = line.spans.first().map(|span| span.style).unwrap_or_default();
            let text: String = line.spans.iter().map(|span| span.content.to_string()).collect();
            let mut current = String::new();
            let mut current_width = 0;
            for character in text.chars() {
                let character_width = character.to_string().width();
                if current_width + character_width > inner_width && !current.is_empty() {
                    wrapped.push(Line::from(Span::styled(current.clone(), style)));
                    current.clear();
                    current_width = 0;
                }
                current.push(character);
                current_width += character_width;
            }
            if !current.is_empty() {
                wrapped.push(Line::from(Span::styled(current, style)));
            }
        }

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.c.border_focus))
            .title(format!(" 会话记录 · {} 行 ", wrapped.len()));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let max_scroll = wrapped.len().saturating_sub(inner.height as usize);
        self.scroll = self.scroll.min(max_scroll);
        let visible: Vec<Line<'static>> = wrapped
            .iter()
            .skip(self.scroll)
            .take(inner.height as usize)
            .cloned()
            .collect();
        let body = if visible.is_empty() {
            Paragraph::new("暂无消息").style(Style::default().fg(theme.c.dim))
        } else {
            Paragraph::new(visible).wrap(Wrap { trim: false })
        };
        frame.render_widget(body, inner);
    }
}
