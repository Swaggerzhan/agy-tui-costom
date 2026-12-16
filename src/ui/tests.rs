//! UI 端到端渲染、交互、划词复制与后台任务集成测试。

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::theme::{self, ThemePreset};

fn buffer_to_text(buf: &ratatui::buffer::Buffer, w: u16, h: u16) -> String {
    let mut rendered = String::new();
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let sym = buf[(x, y)].symbol();
            rendered.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        rendered.push('\n');
    }
    rendered
}

#[test]
fn demo_screen_renders_cleanly_at_wide_and_narrow_sizes() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, r"D:\Code\agy-tui".into(), None, true, true);
    app.tool_labels = crate::ui::rows::ToolLabelStyle::Zh;
    app.auto_follow = false;
    app.scroll = 0;

    for (w, h) in [(140, 46), (84, 34)] {
        app.auto_follow = false;
        app.scroll = 0;
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| app.render(f)).unwrap();
        let top_view = buffer_to_text(terminal.backend().buffer(), w, h);
        assert!(top_view.contains("修复方案输出"), "missing heading at {w}x{h}");
        assert!(top_view.contains("┌"), "missing boxed table at {w}x{h}");
        if w >= 115 {
            assert!(
                top_view.contains("Usage")
                    && top_view.contains("5h")
                    && top_view.contains("7d")
                    && top_view.contains("最近会话"),
                "missing sidebar quota usage or sessions at {w}x{h}:\n{top_view}"
            );
            assert!(top_view.contains("▰"), "missing progress bar fill at {w}x{h}");
            assert!(
                top_view.contains("3分") && !top_view.contains("3分前") && top_view.contains("昨天"),
                "sidebar recent sessions should show compact relative time at {w}x{h}:\n{top_view}"
            );
        }

        // 滚到底部验证新版 sai 风格代码块、右下角当前目录与 LiteMiyu 收尾元信息行
        app.auto_follow = true;
        terminal.draw(|f| app.render(f)).unwrap();
        let bottom_view = buffer_to_text(terminal.backend().buffer(), w, h);
        assert!(bottom_view.contains("kotlin"), "missing code language tag at {w}x{h}:\n{bottom_view}");
        assert!(
            !bottom_view.contains("╭─ code") && !bottom_view.contains('▎'),
            "code block should have no decorative borders/rails"
        );
        assert!(bottom_view.contains("▣"), "missing done meta row at {w}x{h}");
        let footer_row = bottom_view.lines().last().unwrap_or("");
        assert!(
            footer_row.contains("agy-tui"),
            "bottom-right footer should show current working directory at {w}x{h}: {footer_row:?}"
        );

        // 验证框选整块代码块时自动忽略语言标签与左侧边距，只复制纯净代码（保留代码自身缩进）
        if w == 140 {
            let bz = app.last_hits.body_text;
            let code_header_y = app
                .last_hits
                .row_copy_meta
                .iter()
                .find(|(y, m)| {
                    m.decorative
                        && app
                            .last_hits
                            .screen_snapshot
                            .slice_row_text(**y, bz.x, bz.right())
                            .trim()
                            == "kotlin"
                })
                .map(|(y, _)| *y)
                .expect("find kotlin code header row");
            let code_sel = crate::ui::TextSelection {
                anchor: (bz.x, code_header_y),
                head: (bz.right() - 1, code_header_y + 7),
                zone: bz,
            };
            let copied_code = app.last_hits.extract_selection(code_sel);
            assert!(
                !copied_code.contains("kotlin\n") && !copied_code.starts_with("kotlin"),
                "code copy must skip decorative language header:\n{copied_code}"
            );
            assert!(
                copied_code.starts_with("// OffToLockscreenTransitionViewModel.kt"),
                "code copy must strip decorative left margin without extra spaces:\n{copied_code:?}"
            );
            assert!(
                copied_code.contains("\n    transitionAnimation.sharedFlow("),
                "code copy must preserve code's own indentation:\n{copied_code:?}"
            );
        }

        // 验证正文区跨行划词提取：精准提取正文且绝不串入右侧边栏
        if w == 140 {
            let bz = app.last_hits.body_text;
            let sel = crate::ui::TextSelection {
                anchor: (bz.x, bz.y),
                head: (bz.right() - 1, bz.y + 8),
                zone: bz,
            };
            let picked = app.last_hits.extract_selection(sel);
            assert!(!picked.is_empty(), "selection should not be empty");
            assert!(!picked.contains("工作区"), "body selection must not bleed into sidebar: {picked}");

            // 验证点击滚动条、回到底部按钮与上下文进度条
            app.auto_follow = false;
            app.scroll = 0;
            terminal.draw(|f| app.render(f)).unwrap();
            let bar = app.last_hits.scrollbar;
            let btn = app.last_hits.bottom_button;
            let ctx = app.last_hits.footer.usage_cell;
            assert!(bar.width > 0 && bar.height > 0, "scrollbar hitbox should exist");
            assert!(btn.width > 0, "bottom button hitbox should exist when scrolled up");
            assert!(ctx.width > 0 && ctx.height > 0, "footer context bar hitbox should exist");

            // 1) 点击滚动条中段
            let mid_y = bar.y + bar.height / 2;
            app.handle_mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: bar.x,
                row: mid_y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            });
            app.handle_mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
                column: bar.x,
                row: mid_y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            });
            assert!(app.scroll > 0, "clicking scrollbar midpoint should scroll down");

            // 2) 点击回到底部按钮
            app.handle_mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: btn.x + 1,
                row: btn.y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            });
            app.handle_mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
                column: btn.x + 1,
                row: btn.y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            });
            assert!(app.auto_follow, "clicking bottom button should restore auto_follow");

            // 3) 点击侧边栏上下文进度条弹出状态/压缩浮层
            app.handle_mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: ctx.x + 2,
                row: ctx.bottom() - 1,
                modifiers: crossterm::event::KeyModifiers::NONE,
            });
            app.handle_mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
                column: ctx.x + 2,
                row: ctx.bottom() - 1,
                modifiers: crossterm::event::KeyModifiers::NONE,
            });
            assert!(
                app.picker
                    .as_ref()
                    .is_some_and(|p| p.kind == crate::ui::overlay::PickerKind::Status),
                "clicking context progress bar should open status/compact picker"
            );
            app.picker = None;

            // 4) 验证读取与编辑工具均默认折叠（显示行号范围/增删统计），展开后呈现 sai 风格预览与 Diff
            app.auto_follow = false;
            app.scroll = 0;
            terminal.draw(|f| app.render(f)).unwrap();
            let collapsed_view = buffer_to_text(terminal.backend().buffer(), w, h);
            assert!(collapsed_view.contains("44–48"), "missing read range badge:\n{collapsed_view}");
            assert!(collapsed_view.contains("+1 -0"), "missing diff summary counts:\n{collapsed_view}");
            assert!(
                !collapsed_view.contains("44  val lockscreenAlpha"),
                "read preview should be collapsed by default:\n{collapsed_view}"
            );
            assert!(
                !collapsed_view.contains("+          onFinish = { 1f },"),
                "diff should be collapsed by default:\n{collapsed_view}"
            );

            // 点击读取行（按 diff 相同的点击打开逻辑）单独展开读取预览
            let read_screen_y = collapsed_view
                .lines()
                .enumerate()
                .find(|(_, l)| l.contains("读取 · OffToLockscreenTransitionViewModel.kt"))
                .map(|(y, _)| y as u16)
                .expect("find read tool header row");
            app.handle_mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: bz.x + 2,
                row: read_screen_y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            });
            app.handle_mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
                column: bz.x + 2,
                row: read_screen_y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            });
            terminal.draw(|f| app.render(f)).unwrap();
            let read_open_view = buffer_to_text(terminal.backend().buffer(), w, h);
            assert!(
                read_open_view.contains("44  val lockscreenAlpha"),
                "clicking read tool should open sai-style numbered code preview:\n{read_open_view}"
            );
            assert!(
                read_open_view.contains("• D:\\Code\\Systemui-dev")
                    || read_open_view.contains("• D:/Code/Systemui-dev"),
                "expanded read tool should show clickable file path like diff:\n{read_open_view}"
            );

            app.transcript.toggle_all_details(true);
            terminal.draw(|f| app.render(f)).unwrap();
            let diff_view = buffer_to_text(terminal.backend().buffer(), w, h);
            assert!(
                diff_view.contains("│   5 +         onFinish = { 1f },"),
                "missing rendered side-by-side split diff line after expand:\n{diff_view}"
            );
            app.transcript.toggle_all_details(false);
        }
    }
}

#[test]
fn chat_input_box_grows_dynamically_and_caps_at_max_rows() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, r"D:\Code\agy-tui".into(), None, true, true);
    let backend = TestBackend::new(120, 40);
    let mut terminal = Terminal::new(backend).unwrap();

    // 空输入与 1 行输入默认均保持 2 行内高，框高 = 4 (2 + 2 边框)，且框内无占位提示文案
    app.editor.set_text("");
    terminal.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.last_hits.input_area.height, crate::ui::CHAT_INPUT_MIN_ROWS + 2);
    assert_eq!(app.last_hits.input_text_area.height, crate::ui::CHAT_INPUT_MIN_ROWS);
    let empty_rendered = buffer_to_text(terminal.backend().buffer(), 120, 40);
    assert!(
        !empty_rendered.contains("Shift+Enter") && !empty_rendered.contains("# skills"),
        "empty input box should not show placeholder text:\n{empty_rendered}"
    );

    app.editor.set_text("hello");
    terminal.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.last_hits.input_area.height, crate::ui::CHAT_INPUT_MIN_ROWS + 2);

    // 4 行时自动增高到 6 (4 + 2 边框)
    app.editor.set_text("line1\nline2\nline3\nline4");
    terminal.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.last_hits.input_area.height, 6);

    // 12 行时受 CHAT_INPUT_MAX_ROWS (8) 上限约束，框高 = 10，并显示行号提示
    let twelve = (1..=12).map(|i| format!("row {i}")).collect::<Vec<_>>().join("\n");
    app.editor.set_text(twelve);
    terminal.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.last_hits.input_area.height,
        crate::ui::CHAT_INPUT_MAX_ROWS + 2
    );
    let rendered = buffer_to_text(terminal.backend().buffer(), 120, 40);
    assert!(
        rendered.contains("Line 12/12"),
        "missing English overflow line counter:\n{rendered}"
    );
}

#[test]
fn home_input_box_defaults_to_two_lines_without_placeholder() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/demo".into(), None, false, true);
    app.connecting = false;
    let mut term = Terminal::new(TestBackend::new(120, 36)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.last_hits.input_area.height, crate::ui::HOME_INPUT_MIN_ROWS + 2);
    assert_eq!(app.last_hits.input_text_area.height, crate::ui::HOME_INPUT_MIN_ROWS);
    let rendered = buffer_to_text(term.backend().buffer(), 120, 36);
    assert!(
        !rendered.contains("drag & drop") && !rendered.contains("拖拽图片直传"),
        "home input box should not render placeholder text:\n{rendered}"
    );
}

#[test]
fn session_picker_only_shows_current_dir_and_displays_live_running_info() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, r"D:\Code\agy-tui".into(), None, true, true);
    app.busy = true;
    app.transcript.upsert_tool(
        "call_run_1".into(),
        Some("run_command".into()),
        Some("cargo test --quiet".into()),
        Some("execute".into()),
        Some("in_progress".into()),
        None,
        None,
        Vec::new(),
    );
    app.editor.set_text("/session");
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    ));
    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let cur_view = buffer_to_text(terminal.backend().buffer(), 120, 36);
    assert!(!cur_view.contains("全部会话"), "should not show scope tabs:\n{cur_view}");
    assert!(!cur_view.contains("[当前目录]"), "should not show dir filter badge:\n{cur_view}");
    assert!(
        !app.picker
            .as_ref()
            .unwrap()
            .items
            .iter()
            .any(|i| i.label.contains("Android SystemUI")),
        "picker must exclude other-dir sessions"
    );
    assert!(cur_view.contains("[Run]"), "should show English running badge:\n{cur_view}");
    assert!(
        cur_view.contains("▶ cargo test --quiet"),
        "should display live running activity:\n{cur_view}"
    );

    // Tab 不再切换范围，其他目录会话仍保持不可见
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Tab,
        crossterm::event::KeyModifiers::NONE,
    ));
    terminal.draw(|f| app.render(f)).unwrap();
    assert!(
        !app.picker
            .as_ref()
            .unwrap()
            .items
            .iter()
            .any(|i| i.label.contains("Android SystemUI")),
        "Tab must not reveal other-dir sessions"
    );
}

#[test]
fn busy_bottom_status_renders_sai_companion_and_status_label() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, r"D:\Code\agy-tui".into(), None, true, true);
    app.busy = true;
    app.transcript.turn_started = Some(std::time::Instant::now() - std::time::Duration::from_secs(3));
    app.transcript.append_thought("checking animation state");

    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let view = buffer_to_text(terminal.backend().buffer(), 120, 36);
    assert!(
        view.contains('‿'),
        "busy bottom pulse line should render sai companion face:\n{view}"
    );
    assert!(
        view.contains("Thinking"),
        "busy bottom pulse line should reflect English active thinking status:\n{view}"
    );
    assert!(
        view.contains("3s"),
        "busy bottom pulse line should show calm integer seconds:\n{view}"
    );
    assert!(
        view.contains("Esc cancel"),
        "busy bottom pulse line should keep right-aligned English Esc hint:\n{view}"
    );
    // 验证状态行紧贴输入框上方，且正文底部与底部固定任务栏/状态行之间留有 1 行空白分隔
    let pulse_y = app.last_hits.input_area.y.saturating_sub(1);
    let chrome_top = if app.last_hits.todo_bar_toggle.height > 0 {
        app.last_hits.todo_bar_toggle.y
    } else {
        pulse_y
    };
    assert_eq!(
        app.last_hits.body.bottom() + 1,
        chrome_top,
        "body bottom should keep 1 blank row above bottom todo bar / pulse line"
    );
    let lines: Vec<&str> = view.lines().collect();
    let pulse_row = lines[usize::from(pulse_y)];
    assert!(
        pulse_row.contains("Thinking") && pulse_row.contains("Esc cancel"),
        "pulse line should sit directly above input box (row {pulse_y}): {pulse_row:?}"
    );
}

#[test]
fn hover_highlights_sidebar_items_without_affecting_body_fold_rows() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, r"D:\Code\agy-tui".into(), None, true, true);
    let backend = TestBackend::new(140, 40);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();

    // 1. 悬停侧边栏最近会话条目：触发重绘并给该行铺上 row_focus_bg
    let (sess_y, sess_id) = app.last_hits.sidebar.session_rows[1].clone();
    let side_x = app.last_hits.sidebar.area.x + 3;
    let moved = app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column: side_x,
        row: sess_y,
        modifiers: crossterm::event::KeyModifiers::NONE,
    });
    assert!(moved);
    assert_eq!(app.hover, super::HoverTarget::SidebarSession(sess_id));

    // 同一条目内继续移动鼠标不触发无意义重绘
    let moved_same = app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column: side_x + 2,
        row: sess_y,
        modifiers: crossterm::event::KeyModifiers::NONE,
    });
    assert!(!moved_same);

    terminal.draw(|f| app.render(f)).unwrap();
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(side_x, sess_y)].bg, theme::palette().row_focus_bg);

    // 2. 悬停正文可折叠块（非行内链接）：不触发 hover，保持 HoverTarget::None
    if let Some((fold_y, _, _, _)) = app
        .last_hits
        .body_rows
        .iter()
        .find(|(_, _, clickable, links)| *clickable && links.is_empty())
        .cloned()
    {
        let _ = app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            column: app.last_hits.body.x + 1,
            row: fold_y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
        assert_eq!(app.hover, super::HoverTarget::None);
    }
}

#[test]
fn dragging_from_margins_never_copies_right_scrollbar_or_sidebar_divider() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, r"D:\Code\agy-tui".into(), None, true, true);
    app.auto_follow = true;
    let backend = TestBackend::new(140, 40);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();

    let bz = app.last_hits.body_text;
    let bar_col = app
        .last_hits
        .scrollbar_col
        .expect("demo body should have right scrollbar");
    let side_col = app
        .last_hits
        .sidebar_divider_col
        .expect("wide layout should have sidebar divider");
    assert!(bar_col >= bz.right(), "scrollbar must sit strictly right of body_text");
    assert!(side_col > bar_col, "sidebar divider must sit right of scrollbar");

    // 1) 从左侧留白边距 (col=0) 起手拖到右侧边栏内部及输入框下方：不能带入滚动条 ┃/│、侧栏 │、侧栏文字或输入框边框
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: 0,
        row: bz.y,
        modifiers: crossterm::event::KeyModifiers::NONE,
    });
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left),
        column: side_col + 10,
        row: bz.bottom() + 2,
        modifiers: crossterm::event::KeyModifiers::NONE,
    });
    let sel = app.selection.expect("margin drag should create selection");
    assert_eq!(sel.zone, bz, "left-margin drag must clamp to body_text");
    let picked = app.last_hits.extract_selection(sel);
    assert!(!picked.is_empty());
    assert!(
        !picked.contains('┃') && !picked.contains('╭') && !picked.contains('❯'),
        "copied text must exclude right scrollbar and input border:\n{picked}"
    );
    // 表格以外的正文/代码行绝不能带入右侧滚动条 `│` 或侧栏分隔竖线 `│`
    for line in picked.lines() {
        if !line.starts_with('│') && !line.starts_with('┌') && !line.starts_with('├') && !line.starts_with('└') {
            assert!(
                !line.contains('│') && !line.contains('┃'),
                "non-table line must not include right decorative bar: {line:?}"
            );
        }
    }
    assert!(
        !picked.contains("工作区") && !picked.contains("最近会话"),
        "copied text must not bleed into sidebar:\n{picked}"
    );

    // 2) 从滚动条右侧留白边距反向往左拖选底部代码块与正文：同样绝不能带入 ┃ 或 │
    let right_margin_col = (bar_col + 1).min(side_col.saturating_sub(1));
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: right_margin_col,
        row: bz.bottom().saturating_sub(1),
        modifiers: crossterm::event::KeyModifiers::NONE,
    });
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left),
        column: bz.x,
        row: bz.bottom().saturating_sub(10),
        modifiers: crossterm::event::KeyModifiers::NONE,
    });
    let rev_sel = app.selection.expect("right-margin drag should create selection");
    assert_eq!(rev_sel.zone, bz, "right-margin drag must clamp to body_text");
    let rev_picked = app.last_hits.extract_selection(rev_sel);
    assert!(
        !rev_picked.is_empty() && !rev_picked.contains('┃') && !rev_picked.contains('│'),
        "reverse drag from right margin must exclude decorative bars:\n{rev_picked}"
    );
}

#[test]
fn background_task_badge_appears_after_turn_finishes_and_clears_on_completion() {
    use crate::acp::{AcpEvent, SessionUpdate};

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/demo".into(), None, true, true);
    app.connecting = false;
    app.busy = true;

    // 1. 收到一个长时间运行工具调用，回合结束时仍处于 in_progress
    app.handle_acp_event(AcpEvent::Update {
        session_id: "demo-8a9f2c11".into(),
        update: SessionUpdate::ToolCall {
            call_id: "call_bg_1".into(),
            name: "run_command".into(),
            title: "sleep 10 && echo BG_OK".into(),
            kind: "execute".into(),
            status: "in_progress".into(),
            raw_input: Some(serde_json::json!({
                "CommandLine": "sleep 10 && echo BG_OK",
                "IsDaemon": false
            })),
            output: None,
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: 0,
        stop_reason: "end_turn".into(),
        usage: None,
    });
    assert!(!app.busy);
    assert!(app.has_background_tasks());

    let backend = TestBackend::new(140, 40);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();

    let screen_text = buffer_to_text(terminal.backend().buffer(), 140, 40);
    assert!(
        screen_text.contains("Background 1"),
        "idle pulse line should show English running background task badge:\n{screen_text}"
    );
    assert!(
        screen_text.contains("Bg 1"),
        "footer should show English compact background count:\n{screen_text}"
    );
    assert_eq!(
        app.last_hits.sidebar.bg_rows.len(),
        1,
        "sidebar should expose clickable row for running background task"
    );
    assert_eq!(
        app.last_hits.screen_snapshot.height, 40,
        "flat screen snapshot should cover terminal height without per-cell String allocations"
    );

    // 2. 收到后台完成通知后标记自动清除
    app.handle_acp_event(AcpEvent::Update {
        session_id: "demo-8a9f2c11".into(),
        update: SessionUpdate::ToolCallUpdate {
            call_id: "call_bg_1".into(),
            name: None,
            title: None,
            kind: None,
            status: Some("completed".into()),
            raw_input: None,
            output: Some("BG_OK".into()),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    assert!(!app.has_background_tasks());
    terminal.draw(|f| app.render(f)).unwrap();
    assert!(app.last_hits.sidebar.bg_rows.is_empty());
}

#[test]
fn async_followup_keeps_pulse_animation_and_emits_turn_done_line() {
    use std::time::{Duration, Instant};

    use crate::acp::{AcpEvent, SessionUpdate};

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/demo".into(), None, true, true);
    app.connecting = false;
    app.busy = false;

    // 1. 回合已空闲时收到服务端异步续答消息：自动进入生成动效活跃态并渲染底行流光
    app.handle_acp_event(AcpEvent::Update {
        session_id: "demo-8a9f2c11".into(),
        update: SessionUpdate::AgentMessageChunk("后台任务已完成，结果正常。".into()),
    });
    assert!(app.is_generating());

    let backend = TestBackend::new(140, 40);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let active_view = buffer_to_text(terminal.backend().buffer(), 140, 40);
    assert!(
        active_view.contains('‿') && active_view.contains("Generating"),
        "async follow-up should display English bottom pulse animation:\n{active_view}"
    );

    // 2. 收到末尾 usage_update 并静默超时后自动收尾，落盘 ▣ 轮次结束行并退出活跃态
    app.handle_acp_event(AcpEvent::Update {
        session_id: "demo-8a9f2c11".into(),
        update: SessionUpdate::Usage {
            used: 20_000,
            size: 1_000_000,
        },
    });
    app.async_turn_last_event = Some(Instant::now() - Duration::from_secs(1));
    assert!(app.tick_timers());
    assert!(!app.is_generating());

    let last = app.transcript.entries.last().expect("has assistant entry");
    assert!(
        matches!(&last.kind, crate::transcript::EntryKind::Assistant { done_line: Some(m) } if m.starts_with('▣')),
        "async follow-up must emit ▣ turn completion line"
    );
}

#[test]
fn finish_turn_emits_done_line_even_when_turn_ends_with_tool_call() {
    use crate::acp::{AcpEvent, SessionUpdate};

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/demo".into(), None, true, true);
    app.connecting = false;
    app.busy = true;
    app.transcript.push_user("检查构建".into(), Vec::new());
    app.handle_acp_event(AcpEvent::Update {
        session_id: "demo-8a9f2c11".into(),
        update: SessionUpdate::ToolCall {
            call_id: "c_only_tool".into(),
            name: "run_command".into(),
            title: "cargo check".into(),
            kind: "execute".into(),
            status: "completed".into(),
            raw_input: None,
            output: Some("ok".into()),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: 0,
        stop_reason: "end_turn".into(),
        usage: None,
    });

    let last = app.transcript.entries.last().expect("has done line entry");
    assert!(
        matches!(&last.kind, crate::transcript::EntryKind::Assistant { done_line: Some(m) } if m.starts_with('▣')),
        "tool-only turn must still emit ▣ turn completion line"
    );
}

#[test]
fn esc_cancels_active_async_followup_and_emits_cancelled_line() {
    use crate::acp::{AcpEvent, SessionUpdate};

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/demo".into(), None, true, true);
    app.connecting = false;
    app.busy = false;
    app.handle_acp_event(AcpEvent::Update {
        session_id: "demo-8a9f2c11".into(),
        update: SessionUpdate::AgentMessageChunk("异步续答中…".into()),
    });
    assert!(app.is_generating());

    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Esc,
        crossterm::event::KeyModifiers::NONE,
    ));
    assert!(!app.is_generating());
    let last = app.transcript.entries.last().expect("has cancelled done line");
    assert!(
        matches!(&last.kind, crate::transcript::EntryKind::Assistant { done_line: Some(m) } if m.contains("Cancelled")),
        "pressing Esc during async follow-up should finish turn as cancelled"
    );
}

#[test]
fn completion_menu_supports_slash_commands_hash_skills_and_at_files() {
    let root = std::env::temp_dir().join(format!(
        "agy_tui_ui_completion_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".agents/skills/demo-skill")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join(".agents/skills/demo-skill/SKILL.md"),
        "---\nname: demo-skill\ndescription: Skill demo for popup\n---\n",
    )
    .unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, root.to_string_lossy().into_owned(), None, true, true);
    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).unwrap();

    // 1. `@` 触发工作区文件搜索，Enter 仅补全路径不提交
    app.editor.set_text("帮我看下 @main");
    terminal.draw(|f| app.render(f)).unwrap();
    let file_view = buffer_to_text(terminal.backend().buffer(), 120, 36);
    assert!(
        file_view.contains("Workspace Files") && file_view.contains("@main.rs"),
        "expected English @ file completion popup:\n{file_view}"
    );
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    ));
    assert_eq!(app.editor.text(), "帮我看下 @src/main.rs ");

    // 2. `#` 触发 Skills 搜索，Tab 插入，Esc 优先收起弹窗不清空输入
    app.editor.set_text("请使用 #demo-sk");
    terminal.draw(|f| app.render(f)).unwrap();
    let skill_view = buffer_to_text(terminal.backend().buffer(), 120, 36);
    assert!(
        skill_view.contains("Skills") && skill_view.contains("#demo-skill"),
        "expected # skill completion popup:\n{skill_view}"
    );
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Esc,
        crossterm::event::KeyModifiers::NONE,
    ));
    assert_eq!(app.editor.text(), "请使用 #demo-sk");
    assert!(app.active_completion_menu().is_none());

    app.editor.insert_char('i');
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Tab,
        crossterm::event::KeyModifiers::NONE,
    ));
    assert_eq!(app.editor.text(), "请使用 #demo-skill ");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn session_picker_double_ctrl_d_confirms_and_deletes_session() {
    use crate::acp::{AcpEvent, SessionSummary};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/demo".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("sess-cur".into());
    app.recent_sessions = vec![
        SessionSummary {
            session_id: "sess-cur".into(),
            cwd: "/workspace/demo".into(),
            title: "Current Session".into(),
            updated_at: "2026-12-15T10:00:00Z".into(),
        },
        SessionSummary {
            session_id: "sess-old".into(),
            cwd: "/workspace/demo".into(),
            title: "Old Session".into(),
            updated_at: "2026-12-15T09:00:00Z".into(),
        },
    ];

    app.submit_text("/session".into());
    assert!(app.picker.as_ref().is_some_and(|p| p.kind == crate::ui::overlay::PickerKind::Resume));

    // Move to "sess-old"
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(
        app.picker
            .as_ref()
            .and_then(|p| p.selected_item())
            .map(|i| i.id.as_str()),
        Some("sess-old")
    );

    // 1st Ctrl+D arms confirmation without deleting
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert_eq!(app.recent_sessions.len(), 2);
    assert_eq!(
        app.picker
            .as_ref()
            .and_then(|p| p.delete_confirm.as_ref())
            .map(|(id, _)| id.as_str()),
        Some("sess-old")
    );

    let backend = TestBackend::new(110, 34);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let armed_screen = buffer_to_text(terminal.backend().buffer(), 110, 34);
    assert!(
        armed_screen.contains("Press Ctrl+D again to delete"),
        "expected English delete confirmation prompt on highlighted session:\n{armed_screen}"
    );

    // Esc cancels confirmation without dismissing /session
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.picker.is_some());
    assert!(app.picker.as_ref().unwrap().delete_confirm.is_none());

    // Arm and confirm with 2nd Ctrl+D -> deletes sess-old
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert!(!app.recent_sessions.iter().any(|s| s.session_id == "sess-old"));
    assert!(app.deleted_sessions.contains("sess-old"));
    assert!(
        app.picker
            .as_ref()
            .is_some_and(|p| !p.items.iter().any(|i| i.id == "sess-old"))
    );

    // Stale SessionsListed from backend must not resurrect deleted session
    app.handle_acp_event(AcpEvent::SessionsListed(vec![
        SessionSummary {
            session_id: "sess-cur".into(),
            cwd: "/workspace/demo".into(),
            title: "Current Session".into(),
            updated_at: "2026-12-15T10:00:00Z".into(),
        },
        SessionSummary {
            session_id: "sess-old".into(),
            cwd: "/workspace/demo".into(),
            title: "Old Session".into(),
            updated_at: "2026-12-15T09:00:00Z".into(),
        },
    ]));
    assert!(!app.recent_sessions.iter().any(|s| s.session_id == "sess-old"));

    // Deleting the foreground session clears it and transitions to connecting new session
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert!(app.transcript.session_id.is_none());
    assert!(app.connecting);
    assert!(app.deleted_sessions.contains("sess-cur"));
    assert!(!app.parallel_sessions.contains_key("sess-cur"));
}

#[test]
fn sidebar_renders_quota_5h_7d_used_bars_and_footer_renders_context_bar() {
    use crossterm::event::{MouseEvent, MouseEventKind, KeyModifiers};

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/demo".into(), None, true, true);
    app.transcript.context_used = 450_000;
    app.transcript.context_window = 1_000_000;
    app.transcript.total_input = 100_000;
    app.transcript.total_cached_read = 900_000;

    let mut term = Terminal::new(TestBackend::new(140, 36)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let screen = buffer_to_text(term.backend().buffer(), 140, 36);

    // 1. 侧边栏展示 5h / 7d used% 进度条（不再展示 Todo 与 Context）
    let q_area = app.last_hits.sidebar.quota_area;
    assert!(q_area.width > 0 && q_area.height >= 4, "quota area missing: {q_area:?}");
    assert_eq!(app.last_hits.sidebar.todo_area.height, 0);
    assert_eq!(app.last_hits.sidebar.context_area.height, 0);
    assert!(screen.contains("Usage"), "expected sidebar Usage header:\n{screen}");
    assert!(screen.contains("Gemini") && screen.contains("Claude / GPT"), "expected model groups:\n{screen}");
    assert!(screen.contains("5h") && screen.contains("13%"), "expected 5h used% (1 - 0.87):\n{screen}");
    assert!(screen.contains("7d") && screen.contains("15%"), "expected 7d used% (1 - 0.85):\n{screen}");
    assert!(screen.contains("25%"), "expected Claude/GPT 7d used% (1 - 0.75):\n{screen}");

    // 2. 聊天窗口底栏包含 12 格 Context 进度条
    let footer_row = screen.lines().last().unwrap_or("");
    assert!(
        footer_row.contains("▰▰▰▰▰▱▱▱▱▱▱▱ 450k/1M(45.0%,Σ90%)"),
        "expected context progress bar in chat footer: {footer_row:?}"
    );

    // 3. 悬停侧边栏 Usage 区块命中 SidebarQuota 并显示刷新提示
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: q_area.x + 1,
        row: q_area.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.hover, crate::ui::HoverTarget::SidebarQuota);
    term.draw(|f| app.render(f)).unwrap();
    let hover_screen = buffer_to_text(term.backend().buffer(), 140, 36);
    assert!(hover_screen.contains("↻ refresh"), "expected English hover refresh hint:\n{hover_screen}");
}

#[test]
fn wide_terminal_expands_chat_pane_past_116_columns() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/demo".into(), None, true, true);
    let mut term = Terminal::new(TestBackend::new(200, 36)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    // 200 total - 36 sidebar = 164 main_area; minus 4 horizontal margin = 160 body width (> old 116 cap)
    assert_eq!(app.last_hits.body.width, 160);
    assert_eq!(app.last_hits.input_area.width, 160);
}

#[test]
fn ui_chrome_defaults_to_english_and_switches_live_via_tools_command() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/demo".into(), None, true, true);
    assert_eq!(app.tool_labels, crate::ui::rows::ToolLabelStyle::Semantic);
    app.busy = true;
    app.queued_mode = crate::app::QueuedMode::SendImmediately;

    let mut term = Terminal::new(TestBackend::new(140, 36)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let en = buffer_to_text(term.backend().buffer(), 140, 36);
    assert!(en.contains("▸ Steer"), "input border should default to English:\n{en}");
    assert!(en.contains("Sessions"), "sidebar sessions header should default to English:\n{en}");

    // Switch live to Chinese via `/tools zh`
    app.submit_text("/tools zh".into());
    term.draw(|f| app.render(f)).unwrap();
    let zh = buffer_to_text(term.backend().buffer(), 140, 36);
    assert!(zh.contains("▸ 即时插话"), "input border should switch to Chinese after /tools zh:\n{zh}");
    assert!(zh.contains("最近会话"), "sidebar sessions header should switch to Chinese:\n{zh}");

    // Switch back to English via `/tools en`
    app.submit_text("/tools en".into());
    term.draw(|f| app.render(f)).unwrap();
    let back_en = buffer_to_text(term.backend().buffer(), 140, 36);
    assert!(
        back_en.contains("▸ Steer") && back_en.contains("Sessions"),
        "UI chrome should switch back to English after /tools en:\n{back_en}"
    );
}

#[test]
fn turn_done_line_switches_first_token_and_cancelled_live_between_en_and_zh() {
    use std::time::{Duration, Instant};

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/demo".into(), None, false, true);
    app.connecting = false;
    app.transcript.push_user("ping".into(), Vec::new());
    let now = Instant::now();
    app.transcript.turn_started = Some(now - Duration::from_secs(5));
    app.transcript.turn_first_token = Some(now - Duration::from_secs(3));
    app.transcript.append_assistant("pong");
    app.transcript.finish_turn("Gemini 4 Neon", "cancelled", None);

    let mut term = Terminal::new(TestBackend::new(140, 36)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let en = buffer_to_text(term.backend().buffer(), 140, 36);
    assert!(
        en.contains("First Token 2.0s") && en.contains("Cancelled") && !en.contains("首字 "),
        "done line should default to English:\n{en}"
    );

    app.submit_text("/tools zh".into());
    term.draw(|f| app.render(f)).unwrap();
    let zh = buffer_to_text(term.backend().buffer(), 140, 36);
    assert!(
        zh.contains("首字 2.0s") && zh.contains("已中断") && !zh.contains("First Token"),
        "done line should switch live to Chinese after /tools zh:\n{zh}"
    );

    app.submit_text("/tools en".into());
    term.draw(|f| app.render(f)).unwrap();
    let back_en = buffer_to_text(term.backend().buffer(), 140, 36);
    assert!(
        back_en.contains("First Token 2.0s") && back_en.contains("Cancelled"),
        "done line should switch back to English after /tools en:\n{back_en}"
    );
}

#[test]
fn sidebar_renders_collapsible_mcp_and_skills_below_sessions_with_hover_and_click() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    fn click(app: &mut App, col: u16, row: u16) {
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/demo".into(), None, true, true);
    let mut term = Terminal::new(TestBackend::new(140, 42)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let screen = buffer_to_text(term.backend().buffer(), 140, 42);

    // 1. 默认展开：位于 Sessions 下方，分别渲染 MCP 服务器名与模型可用 Skills 名
    let last_session_y = app
        .last_hits
        .sidebar
        .session_rows
        .iter()
        .map(|(y, _)| *y)
        .max()
        .expect("demo sessions visible");
    let mcp_hdr = app.last_hits.sidebar.mcp_header_area;
    let skills_hdr = app.last_hits.sidebar.skills_header_area;
    assert_eq!(mcp_hdr.height, 1, "MCP header area missing: {mcp_hdr:?}");
    assert_eq!(skills_hdr.height, 1, "Skills header area missing: {skills_hdr:?}");
    assert!(
        mcp_hdr.y > last_session_y && skills_hdr.y > mcp_hdr.y,
        "expected Sessions ({last_session_y}) < MCP ({}) < Skills ({})",
        mcp_hdr.y,
        skills_hdr.y
    );
    assert!(
        screen.contains("▾ MCP") && screen.contains("● tavily"),
        "expected expanded MCP section with server name only:\n{screen}"
    );
    assert!(
        screen.contains("▾ Skills")
            && screen.contains("commit")
            && screen.contains("design-doc")
            && screen.contains("system-views"),
        "expected expanded Skills section:\n{screen}"
    );

    // 2. 悬停 MCP 标题显示折叠提示（英/中双语）
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: mcp_hdr.x + 1,
        row: mcp_hdr.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.hover, crate::ui::HoverTarget::SidebarMcpHeader);
    term.draw(|f| app.render(f)).unwrap();
    let hover_en = buffer_to_text(term.backend().buffer(), 140, 42);
    assert!(hover_en.contains("Hide"), "expected English Hide hover hint:\n{hover_en}");

    // 3. 点击 MCP 标题仅折叠 MCP，不影响 Skills 展开
    click(&mut app, mcp_hdr.x + 1, mcp_hdr.y);
    assert!(app.sidebar_mcp_collapsed);
    assert!(!app.sidebar_skills_collapsed);
    term.draw(|f| app.render(f)).unwrap();
    let mcp_folded = buffer_to_text(term.backend().buffer(), 140, 42);
    assert!(
        mcp_folded.contains("▸ MCP") && !mcp_folded.contains("● tavily"),
        "MCP body should hide when collapsed:\n{mcp_folded}"
    );
    assert!(
        mcp_folded.contains("▾ Skills") && mcp_folded.contains("commit"),
        "Skills should stay expanded when only MCP is collapsed:\n{mcp_folded}"
    );

    // 4. 切换中文并悬停已折叠的 MCP 标题，应显示「展开」
    app.tool_labels = crate::ui::rows::ToolLabelStyle::Zh;
    let mcp_hdr = app.last_hits.sidebar.mcp_header_area;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: mcp_hdr.x + 1,
        row: mcp_hdr.y,
        modifiers: KeyModifiers::NONE,
    });
    term.draw(|f| app.render(f)).unwrap();
    let hover_zh = buffer_to_text(term.backend().buffer(), 140, 42);
    assert!(hover_zh.contains("展开"), "expected Chinese 展开 hover hint:\n{hover_zh}");

    // 5. 点击 Skill 项应将 #skill 插入输入框
    let (commit_y, _) = app
        .last_hits
        .sidebar
        .skill_rows
        .iter()
        .find(|(_, name)| name == "commit")
        .cloned()
        .expect("commit skill row visible");
    let skill_col = app.last_hits.sidebar.area.x + 3;
    click(&mut app, skill_col, commit_y);
    assert_eq!(app.editor.text(), "#commit ");

    // 6. 点击 Skills 标题折叠 Skills，再点击 MCP 标题重新展开 MCP
    let skills_hdr = app.last_hits.sidebar.skills_header_area;
    click(&mut app, skills_hdr.x + 1, skills_hdr.y);
    assert!(app.sidebar_skills_collapsed);
    term.draw(|f| app.render(f)).unwrap();
    let skills_folded = buffer_to_text(term.backend().buffer(), 140, 42);
    assert!(
        skills_folded.contains("▸ Skills") && !skills_folded.contains("design-doc"),
        "Skills body should hide when collapsed:\n{skills_folded}"
    );

    let mcp_hdr = app.last_hits.sidebar.mcp_header_area;
    click(&mut app, mcp_hdr.x + 1, mcp_hdr.y);
    assert!(!app.sidebar_mcp_collapsed);
    term.draw(|f| app.render(f)).unwrap();
    let mcp_reopened = buffer_to_text(term.backend().buffer(), 140, 42);
    assert!(
        mcp_reopened.contains("▾ MCP") && mcp_reopened.contains("● tavily"),
        "MCP should reopen on second click:\n{mcp_reopened}"
    );

    // 7. 旧版 prefs.json 缺少新字段时默认保持展开态
    let legacy: crate::app::UserPrefs = serde_json::from_str(r#"{"theme":"nord"}"#).unwrap();
    assert!(!legacy.sidebar_mcp_collapsed);
    assert!(!legacy.sidebar_skills_collapsed);
}

#[test]
fn sidebar_mcp_and_skills_collapse_works_after_scrolling_short_viewport() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/demo".into(), None, true, true);
    let mut term = Terminal::new(TestBackend::new(140, 22)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.last_hits.sidebar.max_scroll > 0, "short viewport should require sidebar scroll");

    // 向下滚动侧边栏直到 MCP 与 Skills 标题均进入可见区
    let side = app.last_hits.sidebar.area;
    for _ in 0..8 {
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: side.x + 2,
            row: side.y + 2,
            modifiers: KeyModifiers::NONE,
        });
    }
    term.draw(|f| app.render(f)).unwrap();
    let skills_hdr = app.last_hits.sidebar.skills_header_area;
    assert_eq!(skills_hdr.height, 1, "Skills header should be visible after scroll");

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: skills_hdr.x + 1,
        row: skills_hdr.y,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: skills_hdr.x + 1,
        row: skills_hdr.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(app.sidebar_skills_collapsed, "clicking scrolled Skills header should collapse it");
}
