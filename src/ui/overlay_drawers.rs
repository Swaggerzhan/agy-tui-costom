//! 输入框上方补全悬浮菜单与权限审批抽屉渲染模块。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::acp::PermissionRequest;
use crate::completion::{CompletionKind, CompletionMenu};
use crate::linebreak;
use crate::theme;

use super::HoverTarget;
use super::overlay_hits::{
    CompletionHits, OverlayFooterAction, PermissionHits, build_right_hint_line,
};

/// 绘制输入框上方的统一悬浮补全菜单（支持 `/` 命令、`#` Skills 与 `@` 工作区文件），并返回鼠标命中热区。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `input_frame`: 输入框外框区域
/// - `menu`: 补全菜单快照
/// - `selected`: 当前选中项索引
/// - `hover`: 当前悬停目标（用于顶部提示按钮前景高亮）
///
/// 返回:
/// - 补全菜单外框及各可见候选项的鼠标热区
pub fn draw_completion_menu(
    frame: &mut Frame,
    input_frame: Rect,
    menu: &CompletionMenu,
    selected: usize,
    hover: &HoverTarget,
    lang: crate::ui::rows::ToolLabelStyle,
) -> CompletionHits {
    let suggestions = &menu.items;
    if suggestions.is_empty() || input_frame.y < 3 {
        return CompletionHits::default();
    }
    let max_visible = usize::from(input_frame.y.saturating_sub(2)).min(8);
    if max_visible == 0 {
        return CompletionHits::default();
    }
    let visible = suggestions.len().min(max_visible);
    let height = visible as u16 + 2;
    let y = input_frame.y.saturating_sub(height);
    let area = Rect::new(input_frame.x, y, input_frame.width, height);
    let mut hits = CompletionHits {
        area,
        items: Vec::with_capacity(visible),
        footer_actions: Vec::new(),
    };

    let (title, accept_label) = match menu.kind {
        CompletionKind::Command => (
            format!(
                " {} ({}) ",
                lang.pick("命令", "Commands"),
                suggestions.len()
            ),
            lang.pick("Enter 执行", "Enter run"),
        ),
        CompletionKind::Skill => (
            format!(" Skills ({}) ", suggestions.len()),
            lang.pick("Enter 插入", "Enter insert"),
        ),
        CompletionKind::File => (
            format!(
                " {} ({}) ",
                lang.pick("工作区文件", "Workspace Files"),
                suggestions.len()
            ),
            lang.pick("Enter 插入", "Enter insert"),
        ),
    };
    let narrow_hdr = usize::from(area.width) < title.width() + 34;
    let hint_segs: &[(&str, Option<OverlayFooterAction>)] = if narrow_hdr {
        &[
            ("Enter", Some(OverlayFooterAction::AcceptCompletion)),
            (" · ", None),
            ("Esc", Some(OverlayFooterAction::Close)),
        ]
    } else {
        &[
            (lang.pick("↑↓/点击 选择 · ", "↑↓/Click select · "), None),
            (accept_label, Some(OverlayFooterAction::AcceptCompletion)),
            (" · ", None),
            (lang.pick("Esc 关闭", "Esc close"), Some(OverlayFooterAction::Close)),
        ]
    };
    let (hint_line, footer_actions) = build_right_hint_line(area, area.y, hint_segs, hover);
    hits.footer_actions = footer_actions;

    let p = theme::palette();
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::faint())
        .title_top(Line::styled(title, theme::accent_bold()).left_aligned())
        .title_top(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let start = if selected >= visible {
        selected + 1 - visible
    } else {
        0
    };
    let mut lines = Vec::new();
    let max_w = usize::from(inner.width);
    let label_cap = match menu.kind {
        CompletionKind::File => 28,
        CompletionKind::Command | CompletionKind::Skill => 24,
    };
    for (row_offset, (idx, item)) in suggestions
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .enumerate()
    {
        if row_offset < usize::from(inner.height) {
            hits.items.push((
                Rect::new(inner.x, inner.y + row_offset as u16, inner.width, 1),
                idx,
            ));
        }
        let is_sel = idx == selected;
        let clipped_label = linebreak::clip(&item.label, label_cap);
        let label_w = clipped_label.width().max(16);
        let pad_after_label = label_w.saturating_sub(clipped_label.width());
        let desc_room = max_w.saturating_sub(label_w + 4);
        let desc = linebreak::clip(&item.description, desc_room as u16);
        let row_text = format!(
            " {}{}  {}",
            clipped_label,
            " ".repeat(pad_after_label),
            desc
        );

        if is_sel {
            let pad = max_w.saturating_sub(row_text.width());
            lines.push(Line::styled(
                format!("{row_text}{}", " ".repeat(pad)),
                theme::picked_bar(),
            ));
        } else {
            let label_style = match menu.kind {
                CompletionKind::File => theme::md_url(),
                CompletionKind::Skill => theme::picked(),
                CompletionKind::Command => {
                    if item.accent_primary {
                        theme::accent()
                    } else {
                        theme::picked()
                    }
                }
            };
            lines.push(Line::from(vec![
                Span::raw(" "),
                Span::styled(clipped_label, label_style),
                Span::raw(" ".repeat(pad_after_label + 2)),
                Span::styled(desc, theme::dim()),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
    hits
}

/// 绘制底部权限审批抽屉，并返回各权限选项行的鼠标命中热区。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `area`: 抽屉外框区域
/// - `req`: 服务端发起的权限请求
/// - `selected`: 当前高亮选项索引
///
/// 返回:
/// - 抽屉外框与各可见选项行的鼠标热区
pub fn draw_permission_drawer(
    frame: &mut Frame,
    area: Rect,
    req: &PermissionRequest,
    selected: usize,
    hover: &HoverTarget,
    lang: crate::ui::rows::ToolLabelStyle,
) -> PermissionHits {
    let mut hits = PermissionHits {
        area,
        options: Vec::with_capacity(req.options.len()),
        footer_actions: Vec::new(),
    };
    let p = theme::palette();
    frame.render_widget(Clear, area);
    let bottom_y = area.bottom().saturating_sub(1);
    let (hint_line, footer_actions) = build_right_hint_line(
        area,
        bottom_y,
        &[
            (lang.pick("↑↓/点击 选择 · ", "↑↓/Click select · "), None),
            (
                lang.pick("Enter 确认", "Enter confirm"),
                Some(OverlayFooterAction::Confirm),
            ),
            (" · ", None),
            (
                lang.pick("Esc 拒绝", "Esc reject"),
                Some(OverlayFooterAction::Close),
            ),
        ],
        hover,
    );
    hits.footer_actions = footer_actions;
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::warn())
        .title_top(Line::styled(
            lang.pick(" △ 权限确认 ", " △ Permission "),
            theme::warn().add_modifier(ratatui::style::Modifier::BOLD),
        ))
        .title_bottom(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    if req.options.len() > 3 {
        block = block.title_top(
            Line::styled(
                format!(" {}/{} ", selected.min(req.options.len().saturating_sub(1)) + 1, req.options.len()),
                theme::dim(),
            )
            .right_aligned(),
        );
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(lang.pick("工具: ", "Tool: "), theme::dim()),
        Span::styled(
            linebreak::clip(&req.title, inner.width.saturating_sub(6)),
            theme::accent_bold(),
        ),
    ]));

    if let Some(raw) = &req.raw_input {
        if let Some(cmd) = raw["CommandLine"]
            .as_str()
            .or_else(|| raw["command"].as_str())
        {
            let one_line = cmd.replace('\n', " ");
            let clipped = linebreak::clip(&one_line, inner.width.saturating_sub(2));
            let mut spans = vec![Span::styled("$ ", theme::picked())];
            for piece in crate::markdown::code::highlight_shell_line(&clipped, None) {
                spans.push(Span::styled(piece.text, piece.style));
            }
            lines.push(Line::from(spans));
        } else {
            let preview = raw["Path"]
                .as_str()
                .or_else(|| raw["path"].as_str())
                .map(String::from)
                .unwrap_or_else(|| raw.to_string());
            lines.push(Line::styled(
                linebreak::clip(&preview.replace('\n', " "), inner.width),
                theme::md_code(),
            ));
        }
    }
    if usize::from(inner.height) > lines.len() + 1 {
        lines.push(Line::default());
    }

    let max_w = usize::from(inner.width);
    let header_rows = lines.len();
    let avail_opt_rows = usize::from(inner.height).saturating_sub(header_rows);
    let opt_start = if avail_opt_rows > 0 && selected >= avail_opt_rows {
        selected + 1 - avail_opt_rows
    } else {
        0
    };
    for (idx, opt) in req
        .options
        .iter()
        .enumerate()
        .skip(opt_start)
        .take(avail_opt_rows)
    {
        let row_offset = lines.len();
        hits.options.push((
            Rect::new(inner.x, inner.y + row_offset as u16, inner.width, 1),
            idx,
        ));
        let is_sel = idx == selected;
        let (sem_sym, sem_style) = if opt.kind.contains("reject") {
            ("✕", theme::error())
        } else if opt.kind.contains("allow") {
            ("✓", theme::good())
        } else {
            ("•", theme::text())
        };
        let lead_mark = if is_sel { "▸" } else { " " };
        let raw_label = format!("{lead_mark} {sem_sym} [{}] {}", idx + 1, opt.name);
        let label = linebreak::clip(&raw_label, inner.width);
        if is_sel {
            // 选中态保留允许/拒绝语义色与非色差符号，防止误批准高危操作
            let sel_style = if p.row_focus_bg == ratatui::style::Color::Reset {
                sem_style.add_modifier(ratatui::style::Modifier::BOLD | ratatui::style::Modifier::UNDERLINED)
            } else {
                sem_style
                    .bg(p.row_focus_bg)
                    .add_modifier(ratatui::style::Modifier::BOLD)
            };
            let pad = max_w.saturating_sub(label.width());
            lines.push(Line::styled(
                format!("{label}{}", " ".repeat(pad)),
                sel_style,
            ));
        } else {
            lines.push(Line::styled(label, sem_style));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
    hits
}
