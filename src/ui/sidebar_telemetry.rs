//! 侧边栏账号配额 Usage（5h / 7d used% 进度条）区块渲染。

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::quota::{QuotaBucket, format_snapshot_age};
use crate::theme;

use super::HoverTarget;
use super::rows::ToolLabelStyle;
use super::sidebar::{SidebarData, build_section_header, pad_hover_line};

/// 追加侧边栏账号配额（Usage）区块：展示各模型组的 `5h` 与 `7d` 已用百分比进度条及重置倒计时。
///
/// 参数:
/// - `lines`: 侧边栏行缓冲
/// - `data`: 侧边栏只读状态快照
/// - `w`: 侧边栏内容净宽
/// - `spinner`: 旋转指示符字符
/// - `hover_bg`: 悬停态行背景色
///
/// 返回:
/// - `Some((start_row, end_row))` 配额区块行区间，供鼠标悬停与点击手动刷新命中计算
pub(super) fn append_quota_section(
    lines: &mut Vec<Line<'static>>,
    data: &SidebarData<'_>,
    w: u16,
    spinner: &str,
    hover_bg: Color,
) -> Option<(usize, usize)> {
    let q = data.quota;
    if !q.is_enabled() && q.snapshot.is_none() && !q.refreshing && q.last_error.is_none() {
        return None;
    }

    lines.push(Line::default());
    let start = lines.len();
    let hovered = matches!(data.hover, HoverTarget::SidebarQuota);
    let row_bg = if hovered {
        Style::new().bg(hover_bg)
    } else {
        Style::new()
    };
    let english = data.tool_labels == ToolLabelStyle::Semantic;

    let title_style = if hovered {
        let s = theme::accent_bold().patch(row_bg);
        if hover_bg == Color::Reset {
            s.add_modifier(Modifier::UNDERLINED)
        } else {
            s
        }
    } else {
        theme::side_title()
    };

    let now_unix = chrono::Utc::now().timestamp();
    let right_spans = if hovered {
        vec![Span::styled(
            if english { "↻ refresh" } else { "↻ 刷新" },
            theme::accent().patch(row_bg),
        )]
    } else if q.refreshing {
        vec![Span::styled(
            format!("{spinner} {}", if english { "sync" } else { "刷新中" }),
            theme::accent(),
        )]
    } else if let Some(snap) = &q.snapshot {
        let age = format_snapshot_age(snap.fetched_at_unix, now_unix, english);
        vec![Span::styled(age, theme::faint())]
    } else if q.last_error.is_some() {
        vec![Span::styled(
            if english { "error" } else { "失败" },
            theme::error(),
        )]
    } else {
        vec![Span::styled("…", theme::faint())]
    };

    lines.push(build_section_header(
        "Usage",
        title_style,
        right_spans,
        w,
        hovered,
        hover_bg,
    ));

    if let Some(snap) = &q.snapshot {
        for group in &snap.groups {
            lines.push(pad_hover_line(
                vec![Span::styled(
                    linebreak::clip(group.short_name(), w),
                    if hovered {
                        theme::text().patch(row_bg)
                    } else {
                        theme::dim()
                    },
                )],
                w,
                hovered,
                hover_bg,
            ));
            for bucket in &group.buckets {
                lines.push(render_bucket_line(
                    bucket, now_unix, w, hovered, hover_bg, row_bg,
                ));
            }
        }
    } else if q.refreshing {
        lines.push(pad_hover_line(
            vec![Span::styled(
                format!(
                    "{spinner} {}",
                    if english {
                        "Fetching quota…"
                    } else {
                        "正在获取配额…"
                    }
                ),
                theme::dim().patch(row_bg),
            )],
            w,
            hovered,
            hover_bg,
        ));
    } else if let Some(err) = &q.last_error {
        lines.push(pad_hover_line(
            vec![Span::styled(
                linebreak::clip(err, w),
                theme::error().patch(row_bg),
            )],
            w,
            hovered,
            hover_bg,
        ));
    } else {
        lines.push(pad_hover_line(
            vec![Span::styled(
                if english {
                    "Click to refresh"
                } else {
                    "点击刷新配额"
                },
                theme::faint().patch(row_bg),
            )],
            w,
            hovered,
            hover_bg,
        ));
    }

    Some((start, lines.len()))
}

fn render_bucket_line(
    bucket: &QuotaBucket,
    now_unix: i64,
    w: u16,
    hovered: bool,
    hover_bg: Color,
    row_bg: Style,
) -> Line<'static> {
    let total_w = usize::from(w);
    let used_pct = bucket.used_pct();
    let label = format!("{:<2} ", bucket.short_label());
    let pct_str = format!(" {:>3.0}%", used_pct);
    let reset_raw = bucket.format_reset_countdown(now_unix);
    let reset_str = if reset_raw.is_empty() {
        String::new()
    } else {
        format!(" {reset_raw}")
    };

    let fill_style = if used_pct >= 85.0 {
        theme::error()
    } else if used_pct >= 65.0 {
        theme::warn()
    } else {
        theme::accent()
    };
    let pct_style = if used_pct >= 65.0 {
        fill_style.add_modifier(Modifier::BOLD)
    } else if hovered {
        theme::text()
    } else {
        theme::dim()
    };

    let base_fixed = label.width() + pct_str.width();
    let with_reset_avail = total_w.saturating_sub(base_fixed + reset_str.width());
    let (bar_w, show_reset) = if !reset_str.is_empty() && with_reset_avail >= 6 {
        (with_reset_avail.clamp(6, 14), true)
    } else {
        (total_w.saturating_sub(base_fixed).clamp(4, 14), false)
    };

    let filled = if used_pct > 0.0 {
        ((used_pct / 100.0) * bar_w as f64).round().max(1.0) as usize
    } else {
        0
    }
    .min(bar_w);
    let empty = bar_w.saturating_sub(filled);

    let mut spans = vec![
        Span::styled(label, theme::dim().patch(row_bg)),
        Span::styled("▰".repeat(filled), fill_style.patch(row_bg)),
        Span::styled("▱".repeat(empty), theme::faint().patch(row_bg)),
        Span::styled(pct_str, pct_style.patch(row_bg)),
    ];

    if show_reset {
        let used_w: usize = spans.iter().map(|s| s.content.width()).sum();
        let gap = total_w.saturating_sub(used_w + reset_str.width());
        if gap > 0 {
            spans.push(Span::styled(" ".repeat(gap), row_bg));
        }
        spans.push(Span::styled(reset_str, theme::faint().patch(row_bg)));
    }

    pad_hover_line(spans, w, hovered, hover_bg)
}
