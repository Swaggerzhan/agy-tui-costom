//! 模态选择器（模型/思考等级/模式/历史会话/主题/状态/队列/帮助）状态与渲染模块。

use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::theme;
use crate::transcript::short_id;
pub use super::format::{
    format_relative_time, format_relative_time_styled, parse_timestamp_secs, same_directory,
    shorten_path_left,
};
pub use super::overlay_drawers::{draw_completion_menu, draw_permission_drawer};
use super::HoverTarget;
use super::overlay_hits::{OverlayFooterAction, PickerHits, build_right_hint_line};

#[derive(Debug, Clone)]
pub struct PickerItem {
    pub id: String,
    pub label: String,
    pub detail: String,
    /// 右侧附加元信息（如最近时间 `3分钟前`）
    pub meta: String,
    /// 是否属于当前工作目录（供 `/resume` 筛选与徽标展示）
    pub same_cwd: bool,
    pub active: bool,
}

impl PickerItem {
    pub fn simple(
        id: impl Into<String>,
        label: impl Into<String>,
        detail: impl Into<String>,
        active: bool,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            detail: detail.into(),
            meta: String::new(),
            same_cwd: false,
            active,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKind {
    Model,
    Effort,
    Mode,
    Queue,
    ToolLabels,
    ThoughtDisplay,
    TodosDisplay,
    Wechat,
    Resume,
    Commands,
    UserMessages,
    Theme,
    Status,
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeScope {
    CurrentDir,
    All,
}

pub const RESUME_DELETE_CONFIRM_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub struct PickerState {
    pub kind: PickerKind,
    pub title: String,
    pub query: String,
    pub items: Vec<PickerItem>,
    pub selected: usize,
    pub scope: ResumeScope,
    pub current_cwd: String,
    pub delete_confirm: Option<(String, Instant)>,
}

impl PickerState {
    pub fn new(
        kind: PickerKind,
        title: impl Into<String>,
        items: Vec<PickerItem>,
        selected: usize,
    ) -> Self {
        Self {
            kind,
            title: title.into(),
            query: String::new(),
            items,
            selected,
            scope: ResumeScope::All,
            current_cwd: String::new(),
            delete_confirm: None,
        }
    }

    pub fn filtered(&self) -> Vec<(usize, &PickerItem)> {
        let q = self.query.trim().to_ascii_lowercase();
        let mut out: Vec<(usize, &PickerItem)> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                if self.kind == PickerKind::Resume
                    && self.scope == ResumeScope::CurrentDir
                    && !item.same_cwd
                {
                    return false;
                }
                q.is_empty()
                    || item.label.to_ascii_lowercase().contains(&q)
                    || item.detail.to_ascii_lowercase().contains(&q)
                    || item.id.to_ascii_lowercase().contains(&q)
                    || item.meta.to_ascii_lowercase().contains(&q)
            })
            .collect();
        if self.kind == PickerKind::Commands && !q.is_empty() {
            out.sort_by_key(|(idx, item)| {
                let id = item.id.to_ascii_lowercase();
                let rank = if id == q {
                    0u8
                } else if id.starts_with(&q) {
                    1u8
                } else if id.contains(&q) {
                    2u8
                } else {
                    3u8
                };
                (rank, *idx)
            });
        }
        out
    }

    #[allow(dead_code)]
    pub fn current_dir_count(&self) -> usize {
        self.items.iter().filter(|i| i.same_cwd).count()
    }

    pub fn toggle_scope(&mut self) {
        if self.kind != PickerKind::Resume {
            return;
        }
        self.scope = match self.scope {
            ResumeScope::CurrentDir => ResumeScope::All,
            ResumeScope::All => ResumeScope::CurrentDir,
        };
        self.selected = 0;
    }

    pub fn move_up(&mut self) {
        let len = self.filtered().len();
        if len == 0 {
            return;
        }
        self.delete_confirm = None;
        self.selected = if self.selected == 0 {
            len - 1
        } else {
            self.selected - 1
        };
    }

    pub fn move_down(&mut self) {
        let len = self.filtered().len();
        if len == 0 {
            return;
        }
        self.delete_confirm = None;
        self.selected = (self.selected + 1) % len;
    }

    pub fn page_up(&mut self, step: usize) {
        let len = self.filtered().len();
        if len == 0 {
            return;
        }
        self.delete_confirm = None;
        self.selected = self.selected.saturating_sub(step);
    }

    pub fn page_down(&mut self, step: usize) {
        let len = self.filtered().len();
        if len == 0 {
            return;
        }
        self.delete_confirm = None;
        self.selected = (self.selected + step).min(len - 1);
    }

    pub fn selected_item(&self) -> Option<&PickerItem> {
        let list = self.filtered();
        list.get(self.selected)
            .or_else(|| list.first())
            .map(|(_, item)| *item)
    }
}

pub fn draw_picker(
    frame: &mut Frame,
    area: Rect,
    picker: &PickerState,
    hover: &HoverTarget,
    tick: usize,
    lang: crate::ui::rows::ToolLabelStyle,
) -> PickerHits {
    if picker.kind == PickerKind::Resume {
        return draw_resume_picker(frame, area, picker, hover, tick, lang);
    }

    let max_w = area.width.max(1);
    let w = area.width.saturating_sub(6).clamp(36.min(max_w), 82.min(max_w));
    let filtered = picker.filtered();
    let body_rows = filtered.len().clamp(3, 14) as u16;
    let max_h = area.height.max(1);
    let h = (body_rows + 5)
        .min(area.height.saturating_sub(4).max(1))
        .max(7.min(max_h))
        .min(max_h);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let popup = Rect::new(x, y, w, h);
    let mut hits = PickerHits {
        popup,
        ..PickerHits::default()
    };

    let p = theme::palette();
    frame.render_widget(Clear, popup);
    let title_line = Line::from(vec![Span::styled(
        format!(" {} ", picker.title),
        theme::accent_bold(),
    )]);
    let bottom_y = popup.bottom().saturating_sub(1);
    let (hint_line, footer_actions) = if picker.kind == PickerKind::Help {
        build_right_hint_line(
            popup,
            bottom_y,
            &[
                (lang.pick("↑↓/滚轮 浏览 · ", "↑↓/Scroll browse · "), None),
                (
                    lang.pick("Esc/点外部 关闭", "Esc/Outside close"),
                    Some(OverlayFooterAction::Close),
                ),
            ],
            hover,
        )
    } else {
        build_right_hint_line(
            popup,
            bottom_y,
            &[
                (lang.pick("↑↓/点击 选择 · ", "↑↓/Click select · "), None),
                (
                    lang.pick("Enter 确认", "Enter confirm"),
                    Some(OverlayFooterAction::Confirm),
                ),
                (" · ", None),
                (
                    lang.pick("Esc/点外部 关闭", "Esc/Outside close"),
                    Some(OverlayFooterAction::Close),
                ),
            ],
            hover,
        )
    };
    hits.footer_actions = footer_actions;
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(title_line)
        .title_bottom(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    if filtered.len() > 3 && picker.kind != PickerKind::Help {
        let pos = format!(
            " {}/{} ",
            picker.selected.min(filtered.len().saturating_sub(1)) + 1,
            filtered.len()
        );
        block = block.title_top(Line::styled(pos, theme::dim()).right_aligned());
    }
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.height < 2 {
        return hits;
    }

    // 搜索栏（Help / Status / Queue / ToolLabels / Wechat 不需要搜索栏）
    let no_search = matches!(
        picker.kind,
        PickerKind::Help
            | PickerKind::Status
            | PickerKind::Queue
            | PickerKind::ToolLabels
            | PickerKind::ThoughtDisplay
            | PickerKind::TodosDisplay
            | PickerKind::Wechat
    );
    let list_area = if !no_search {
        let search_line = if picker.query.is_empty() {
            Line::from(vec![
                Span::styled(" ❯ ", theme::accent()),
                Span::styled(
                    lang.pick("输入关键字筛选…", "Type to filter…"),
                    theme::faint(),
                ),
            ])
        } else {
            Line::from(vec![
                Span::styled(" ❯ ", theme::accent()),
                Span::styled(picker.query.clone(), theme::text()),
            ])
        };
        frame.render_widget(
            Paragraph::new(search_line),
            Rect::new(inner.x, inner.y, inner.width, 1),
        );
        // 带搜索输入栏的模态选择器主动绘制硬件光标，提供明确输入焦点反馈
        let q_w = u16::try_from(picker.query.width()).unwrap_or(0);
        let cx = inner
            .x
            .saturating_add(3)
            .saturating_add(q_w)
            .min(inner.right().saturating_sub(1));
        frame.set_cursor_position((cx, inner.y));
        frame.render_widget(
            Paragraph::new(Line::styled(
                "─".repeat(usize::from(inner.width)),
                theme::faint(),
            )),
            Rect::new(inner.x, inner.y + 1, inner.width, 1),
        );
        Rect::new(
            inner.x,
            inner.y + 2,
            inner.width,
            inner.height.saturating_sub(2),
        )
    } else {
        inner
    };

    let visible = usize::from(list_area.height);
    if visible == 0 {
        return hits;
    }
    let sel = picker.selected.min(filtered.len().saturating_sub(1));
    let start = if sel >= visible { sel + 1 - visible } else { 0 };
    let max_w = usize::from(list_area.width);

    let mut lines = Vec::new();
    if filtered.is_empty() {
        lines.push(Line::styled(
            lang.pick("  无匹配项", "  No matches"),
            theme::dim(),
        ));
    } else {
        for (row_offset, (i, (_, item))) in filtered.iter().enumerate().skip(start).take(visible).enumerate() {
            if picker.kind != PickerKind::Help {
                hits.items.push((
                    Rect::new(list_area.x, list_area.y + row_offset as u16, list_area.width, 1),
                    i,
                ));
            }
            let is_sel = i == sel && picker.kind != PickerKind::Help;
            let mark = if item.active {
                "● "
            } else if is_sel {
                "▸ "
            } else {
                "  "
            };
            let swatches = if picker.kind == PickerKind::Theme {
                theme::swatches_for_id(&item.id)
            } else {
                None
            };
            // 主题选择器在右侧绘制 5 色代表色块（宽屏留间隔 11 列，窄屏紧凑 7 列）
            let (swatch_w, spaced_swatches) = if swatches.is_some() && max_w >= 44 {
                (11usize, true)
            } else if swatches.is_some() && max_w >= 26 {
                (7usize, false)
            } else {
                (0usize, false)
            };
            let text_max_w = max_w.saturating_sub(swatch_w);
            let left = format!(" {mark}{}", item.label);
            let detail_room = text_max_w.saturating_sub(left.width() + 3);
            let detail = if detail_room >= 6 && !item.detail.is_empty() {
                format!("  {}", linebreak::clip(&item.detail, detail_room as u16))
            } else {
                String::new()
            };
            let full = format!("{left}{detail}");
            let clipped = linebreak::clip(&full, text_max_w as u16);
            let pad_to_swatch = text_max_w.saturating_sub(clipped.width());
            if is_sel {
                let bar = theme::picked_bar();
                let mut spans = vec![Span::styled(
                    format!("{clipped}{}", " ".repeat(pad_to_swatch)),
                    bar,
                )];
                if let Some(colors) = swatches.filter(|_| swatch_w > 0) {
                    // 选中行色板垫上主题面板底色，避免强调色色块与选中行背景同色隐身
                    let swatch_bg = theme::palette().panel_bg;
                    spans.push(Span::styled(" ", Style::new().bg(swatch_bg)));
                    for (idx_c, color) in colors.into_iter().enumerate() {
                        if spaced_swatches && idx_c > 0 {
                            spans.push(Span::styled(" ", Style::new().bg(swatch_bg)));
                        }
                        spans.push(Span::styled("■", Style::new().fg(color).bg(swatch_bg)));
                    }
                    spans.push(Span::styled(" ", Style::new().bg(swatch_bg)));
                }
                lines.push(Line::from(spans));
            } else {
                let clipped_label = linebreak::clip(&item.label, text_max_w.saturating_sub(3) as u16);
                let used_w = 1 + mark.width() + clipped_label.width() + detail.width();
                let mut spans = vec![
                    Span::styled(" ", Style::new()),
                    Span::styled(
                        mark,
                        if item.active {
                            theme::good()
                        } else {
                            theme::faint()
                        },
                    ),
                    Span::styled(
                        clipped_label,
                        if item.active {
                            theme::accent_bold()
                        } else {
                            theme::text()
                        },
                    ),
                    Span::styled(detail, theme::dim()),
                ];
                if let Some(colors) = swatches.filter(|_| swatch_w > 0) {
                    let gap = text_max_w.saturating_sub(used_w) + 1;
                    spans.push(Span::styled(" ".repeat(gap), Style::new()));
                    for (idx_c, color) in colors.into_iter().enumerate() {
                        if spaced_swatches && idx_c > 0 {
                            spans.push(Span::styled(" ", Style::new()));
                        }
                        spans.push(Span::styled("■", Style::new().fg(color)));
                    }
                    spans.push(Span::styled(" ", Style::new()));
                }
                lines.push(Line::from(spans));
            }
        }
    }
    frame.render_widget(Paragraph::new(lines), list_area);
    hits
}

/// 专属 `/session` 会话面板：仅展示当前目录会话、显示实时运行中旋转动画与正在执行的活动。
fn draw_resume_picker(
    frame: &mut Frame,
    area: Rect,
    picker: &PickerState,
    hover: &HoverTarget,
    tick: usize,
    lang: crate::ui::rows::ToolLabelStyle,
) -> PickerHits {
    let max_w = area.width.max(1);
    let w = area.width.saturating_sub(4).clamp(46.min(max_w), 96.min(max_w));
    let filtered = picker.filtered();
    let card_rows = filtered.len().clamp(3, 8) as u16 * 2;
    let max_h = area.height.max(1);
    let h = (card_rows + 5)
        .min(area.height.saturating_sub(4).max(1))
        .max(11.min(max_h))
        .min(max_h);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let popup = Rect::new(x, y, w, h);
    let mut hits = PickerHits {
        popup,
        ..PickerHits::default()
    };

    let p = theme::palette();
    frame.render_widget(Clear, popup);

    let sel = picker.selected.min(filtered.len().saturating_sub(1));

    let title_line = Line::from(vec![Span::styled(
        lang.pick(" 会话列表 ", " Sessions "),
        theme::accent_bold(),
    )]);
    let pos_label = if filtered.is_empty() {
        lang.pick(" 0 条 ", " 0 ").to_string()
    } else {
        format!(" {}/{} ", sel + 1, filtered.len())
    };
    let bottom_y = popup.bottom().saturating_sub(1);
    let (hint_line, footer_actions) = build_right_hint_line(
        popup,
        bottom_y,
        &[
            (lang.pick("↑↓/点击 选择 · ", "↑↓/Click select · "), None),
            (
                lang.pick("Enter 切换", "Enter switch"),
                Some(OverlayFooterAction::Confirm),
            ),
            (
                lang.pick(" · Ctrl+D×2 删除 · ", " · Ctrl+D×2 delete · "),
                None,
            ),
            (
                lang.pick("Esc/点外部 关闭", "Esc/Outside close"),
                Some(OverlayFooterAction::Close),
            ),
        ],
        hover,
    );
    hits.footer_actions = footer_actions;

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(title_line)
        .title_top(Line::styled(pos_label, theme::dim()).right_aligned())
        .title_bottom(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.height < 4 || inner.width < 20 {
        return hits;
    }

    // 1. 搜索栏
    let search_line = if picker.query.is_empty() {
        Line::from(vec![
            Span::styled(" ❯ ", theme::accent()),
            Span::styled(
                lang.pick(
                    "输入关键字筛选（标题 / ID / 运行状态）…",
                    "Filter sessions (title / ID / status)…",
                ),
                theme::faint(),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(" ❯ ", theme::accent()),
            Span::styled(picker.query.clone(), theme::text()),
        ])
    };
    frame.render_widget(
        Paragraph::new(search_line),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    let q_w = u16::try_from(picker.query.width()).unwrap_or(0);
    let cx = inner
        .x
        .saturating_add(3)
        .saturating_add(q_w)
        .min(inner.right().saturating_sub(1));
    frame.set_cursor_position((cx, inner.y));

    // 2. 分隔线
    frame.render_widget(
        Paragraph::new(Line::styled(
            "─".repeat(usize::from(inner.width)),
            theme::faint(),
        )),
        Rect::new(inner.x, inner.y + 1, inner.width, 1),
    );

    // 3. 双行结构化会话卡片列表
    let list_area = Rect::new(
        inner.x,
        inner.y + 2,
        inner.width,
        inner.height.saturating_sub(2),
    );
    let visible_cards = usize::from(list_area.height) / 2;
    if visible_cards == 0 {
        return hits;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    if filtered.is_empty() {
        let empty_msg = if !picker.query.is_empty() {
            lang.pick("  无匹配的会话", "  No matching sessions")
        } else {
            lang.pick("  暂无历史会话", "  No sessions")
        };
        lines.push(Line::default());
        lines.push(Line::styled(
            linebreak::clip(empty_msg, list_area.width),
            theme::dim(),
        ));
        frame.render_widget(Paragraph::new(lines), list_area);
        return hits;
    }

    let start = if sel >= visible_cards {
        sel + 1 - visible_cards
    } else {
        0
    };
    let max_w = usize::from(list_area.width);

    let delete_confirm_id = picker
        .delete_confirm
        .as_ref()
        .filter(|(_, at)| at.elapsed() < RESUME_DELETE_CONFIRM_TIMEOUT)
        .map(|(id, _)| id.as_str());

    for (card_offset, (i, (_, item))) in filtered
        .iter()
        .enumerate()
        .skip(start)
        .take(visible_cards)
        .enumerate()
    {
        hits.items.push((
            Rect::new(list_area.x, list_area.y + (card_offset * 2) as u16, list_area.width, 2),
            i,
        ));
        let is_sel = i == sel;
        let is_delete_armed = is_sel && delete_confirm_id == Some(item.id.as_str());
        let row_bg = if is_sel {
            Some(p.row_focus_bg)
        } else {
            None
        };
        let with_bg = |st: Style| match row_bg {
            Some(bg) => st.bg(bg),
            None => st,
        };

        let is_waiting = item.meta.starts_with("[待输入]") || item.meta.starts_with("[Wait]");
        let is_running = item.meta.starts_with("[运行中]") || item.meta.starts_with("[Run]");
        let is_unread_done = item.meta.starts_with("[Done]") || item.meta.starts_with("[已完成]");
        let spinner_sym = match (tick / 2) % 4 {
            0 => "◐ ",
            1 => "◓ ",
            2 => "◑ ",
            _ => "◒ ",
        };

        let bar = if is_sel { "▎ " } else { "  " };
        let bar_style = if is_delete_armed {
            with_bg(theme::error().add_modifier(Modifier::BOLD))
        } else if is_sel {
            with_bg(theme::accent_bold())
        } else {
            with_bg(theme::faint())
        };
        // 绿色仅专属给 Done；运行中用动态旋转指示符；其余普通/已连接会话一律用默认灰色
        let (dot, dot_style) = if is_delete_armed {
            ("✕ ", with_bg(theme::error().add_modifier(Modifier::BOLD)))
        } else if is_waiting {
            ("◈ ", with_bg(theme::warn().add_modifier(Modifier::BOLD)))
        } else if is_running {
            (spinner_sym, with_bg(theme::accent_bold()))
        } else if is_unread_done {
            ("◉ ", with_bg(theme::good().add_modifier(Modifier::BOLD)))
        } else if item.active {
            ("● ", with_bg(theme::dim()))
        } else {
            ("○ ", with_bg(theme::faint()))
        };

        // 第 1 行：左 [标题] + 右 [实时状态与最近时间 / 删除二次确认提示]
        let time_str = if is_delete_armed {
            lang.pick(" 再按 Ctrl+D 确认删除 ", " Press Ctrl+D again to delete ")
                .to_string()
        } else if item.meta.is_empty() {
            String::new()
        } else {
            format!(" {} ", item.meta)
        };
        let time_w = time_str.width();
        let title_room = max_w.saturating_sub(4 + time_w + 1).max(6);
        let title_clipped = linebreak::clip(&item.label, title_room as u16);
        let title_style = if is_delete_armed {
            with_bg(theme::error().add_modifier(Modifier::BOLD))
        } else if is_sel || item.active || is_running || is_waiting || is_unread_done {
            with_bg(Style::new().fg(p.text).add_modifier(Modifier::BOLD))
        } else {
            with_bg(theme::dim())
        };
        let time_style = if is_delete_armed {
            with_bg(theme::error().add_modifier(Modifier::BOLD))
        } else if is_waiting {
            with_bg(theme::warn().add_modifier(Modifier::BOLD))
        } else if is_running {
            with_bg(theme::accent_bold())
        } else if is_unread_done {
            with_bg(theme::good().add_modifier(Modifier::BOLD))
        } else if is_sel {
            with_bg(theme::dim())
        } else {
            with_bg(theme::faint())
        };
        let line1_used = 4 + title_clipped.width() + time_w;
        let line1_gap = max_w.saturating_sub(line1_used);

        lines.push(Line::from(vec![
            Span::styled(bar, bar_style),
            Span::styled(dot, dot_style),
            Span::styled(title_clipped, title_style),
            Span::styled(" ".repeat(line1_gap), with_bg(Style::new())),
            Span::styled(time_str, time_style),
        ]));

        // 第 2 行：左 [#id · ▶ 正在运行的信息] + 右 [当前会话]
        let id_str = format!("#{}", short_id(&item.id));
        let active_tag = if item.active {
            lang.pick(" 当前会话 ", " Current ")
        } else {
            ""
        };
        let fixed_w = 4 + id_str.width() + active_tag.width() + 4;
        let info_room = max_w.saturating_sub(fixed_w);
        let live_str = if !item.detail.is_empty() && info_room >= 4 {
            format!(" · {}", linebreak::clip(&item.detail, info_room as u16))
        } else {
            String::new()
        };
        let live_style = if is_waiting {
            with_bg(theme::warn())
        } else if is_running {
            with_bg(theme::accent())
        } else {
            with_bg(theme::dim())
        };

        let line2_used = 4 + id_str.width() + live_str.width() + active_tag.width();
        let line2_gap = max_w.saturating_sub(line2_used);

        let mut row2 = vec![
            Span::styled(bar, bar_style),
            Span::styled("  ", with_bg(Style::new())),
            Span::styled(id_str, with_bg(theme::faint())),
        ];
        if !live_str.is_empty() {
            row2.push(Span::styled(live_str, live_style));
        }
        row2.push(Span::styled(" ".repeat(line2_gap), with_bg(Style::new())));
        if !active_tag.is_empty() {
            row2.push(Span::styled(active_tag, with_bg(theme::dim())));
        }
        lines.push(Line::from(row2));
    }

    frame.render_widget(Paragraph::new(lines), list_area);
    hits
}
