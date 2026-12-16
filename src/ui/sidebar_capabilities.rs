//! 侧边栏 MCP 与模型可用 Skills 两个可折叠分区渲染（位于 Sessions 下方）。

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::linebreak;
use crate::theme;

use super::HoverTarget;
use super::rows::ToolLabelStyle;
use super::sidebar::{SidebarData, build_section_header, pad_hover_line};

/// 侧边栏 MCP 与 Skills 分区在逻辑行缓冲中的命中标记。
#[derive(Default)]
pub(super) struct CapabilitiesMarks {
    pub mcp_header_row: Option<usize>,
    pub skills_header_row: Option<usize>,
    pub skill_rows: Vec<(usize, String)>,
}

/// 在 Sessions 下方追加可折叠的 `MCP` 与 `Skills` 两个独立分区。
///
/// 参数:
/// - `lines`: 侧边栏行缓冲
/// - `data`: 侧边栏只读状态快照
/// - `w`: 侧边栏内容净宽
/// - `hover_bg`: 悬停态行背景色
/// - `divider_line`: 侧边栏统一发丝分隔线
///
/// 返回:
/// - 供鼠标悬停与点击折叠/插入映射的 `CapabilitiesMarks`
pub(super) fn append_capabilities_sections(
    lines: &mut Vec<Line<'static>>,
    data: &SidebarData<'_>,
    w: u16,
    hover_bg: Color,
    divider_line: &Line<'static>,
) -> CapabilitiesMarks {
    let mut marks = CapabilitiesMarks::default();
    let snap = &data.capabilities.snapshot;
    if !data.capabilities.is_enabled() && snap.mcp_servers.is_empty() && snap.skills.is_empty() {
        return marks;
    }

    if lines.len() > 4 {
        lines.push(Line::default());
        lines.push(divider_line.clone());
    }

    let english = data.tool_labels == ToolLabelStyle::Semantic;
    let transparent_hover = hover_bg == Color::Reset;
    let empty_label = if english { "  None" } else { "  无" };

    // 1. MCP 可折叠分区（仅展示服务器名）
    lines.push(Line::default());
    marks.mcp_header_row = Some(lines.len());
    let mcp_hovered = matches!(data.hover, HoverTarget::SidebarMcpHeader);
    lines.push(render_collapsible_header(
        "MCP",
        snap.mcp_servers.len(),
        data.sidebar_mcp_collapsed,
        mcp_hovered,
        english,
        w,
        hover_bg,
        transparent_hover,
    ));
    if !data.sidebar_mcp_collapsed {
        if snap.mcp_servers.is_empty() {
            lines.push(Line::styled(empty_label, theme::faint()));
        } else {
            let name_room = w.saturating_sub(2);
            for server in &snap.mcp_servers {
                lines.push(Line::from(vec![
                    Span::styled("● ", theme::good()),
                    Span::styled(linebreak::clip(server, name_room), theme::dim()),
                ]));
            }
        }
    }

    // 2. Skills 可折叠分区（仅展示模型可用的用户/工作区 Skills 名，支持点击插入 #skill）
    lines.push(Line::default());
    marks.skills_header_row = Some(lines.len());
    let skills_hovered = matches!(data.hover, HoverTarget::SidebarSkillsHeader);
    lines.push(render_collapsible_header(
        "Skills",
        snap.skills.len(),
        data.sidebar_skills_collapsed,
        skills_hovered,
        english,
        w,
        hover_bg,
        transparent_hover,
    ));
    if !data.sidebar_skills_collapsed {
        if snap.skills.is_empty() {
            lines.push(Line::styled(empty_label, theme::faint()));
        } else {
            let name_room = w.saturating_sub(2);
            for skill in &snap.skills {
                let row_idx = lines.len();
                marks.skill_rows.push((row_idx, skill.clone()));
                let is_hover = matches!(data.hover, HoverTarget::SidebarSkill(s) if s == skill);
                let row_bg = if is_hover {
                    Style::new().bg(hover_bg)
                } else {
                    Style::new()
                };
                let (sym, sym_style) = if is_hover {
                    ("› ", theme::accent().patch(row_bg))
                } else {
                    ("· ", theme::faint().patch(row_bg))
                };
                let text_style = if is_hover {
                    let s = theme::text().add_modifier(Modifier::BOLD).patch(row_bg);
                    if transparent_hover {
                        s.add_modifier(Modifier::UNDERLINED)
                    } else {
                        s
                    }
                } else {
                    theme::dim().patch(row_bg)
                };
                lines.push(pad_hover_line(
                    vec![
                        Span::styled(sym, sym_style),
                        Span::styled(linebreak::clip(skill, name_room), text_style),
                    ],
                    w,
                    is_hover,
                    hover_bg,
                ));
            }
        }
    }

    marks
}

#[allow(clippy::too_many_arguments)]
fn render_collapsible_header(
    name: &str,
    count: usize,
    collapsed: bool,
    hovered: bool,
    english: bool,
    w: u16,
    hover_bg: Color,
    transparent_hover: bool,
) -> Line<'static> {
    let row_bg = if hovered {
        Style::new().bg(hover_bg)
    } else {
        Style::new()
    };
    let arrow = if collapsed { "▸" } else { "▾" };
    let title = format!("{arrow} {name}");
    let title_style = if hovered {
        let s = theme::accent_bold().patch(row_bg);
        if transparent_hover {
            s.add_modifier(Modifier::UNDERLINED)
        } else {
            s
        }
    } else {
        theme::side_title()
    };
    let right_spans = if hovered {
        let hint = match (collapsed, english) {
            (true, true) => "Show",
            (true, false) => "展开",
            (false, true) => "Hide",
            (false, false) => "收起",
        };
        vec![Span::styled(hint, theme::accent().patch(row_bg))]
    } else {
        let count_style = if count > 0 {
            theme::dim()
        } else {
            theme::faint()
        };
        vec![Span::styled(count.to_string(), count_style)]
    };

    build_section_header(&title, title_style, right_spans, w, hovered, hover_bg)
}
