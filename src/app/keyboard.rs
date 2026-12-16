//! 键盘快捷键分发、括号/剪贴板粘贴、图片附件与外部编辑器协同。

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::clipboard::{self, ClipboardContent, LoadedImage};
use crate::completion::CompletionKind;
use crate::input::AtomKind;
use crate::paste::WindowsPasteOutcome;

use crate::ui::overlay::PickerKind;

use super::{App, PendingImage};

impl App {
    #[cfg(test)]
    pub fn handle_key(&mut self, key: KeyEvent) {
        self.handle_key_queued(key, false);
    }

    pub fn handle_key_queued(&mut self, key: KeyEvent, has_more_queued_keys: bool) {
        // Windows crossterm 会同时上报 Release 事件，Kitty 增强协议可能上报裸修饰键，统一忽略
        if key.kind == KeyEventKind::Release || matches!(key.code, KeyCode::Modifier(_)) {
            return;
        }

        // 0. 微信扫码登录浮层优先捕获按键（Esc 关闭 / R 刷新 / 验证码输入）
        if self.wechat.login_overlay.is_some() {
            self.windows_paste.reset();
            self.handle_wechat_login_key(key);
            return;
        }

        // 1. 权限审批抽屉与代理提问表单优先
        if self.permission.is_some() {
            self.windows_paste.reset();
            self.handle_permission_key(key);
            return;
        }
        if self.elicitation.is_some() {
            self.windows_paste.reset();
            self.handle_elicitation_key(key);
            return;
        }

        // 2. 模态选择器优先
        if self.picker.is_some() {
            self.windows_paste.reset();
            self.leader_pending = None;
            self.handle_picker_key(key);
            return;
        }

        // 2.5 Leader 前缀键（Ctrl+N）二次按键分发（对齐 OpenCode cli.json）
        if let Some(at) = self.leader_pending.take() {
            if at.elapsed() < Duration::from_secs(2) {
                self.windows_paste.reset();
                self.handle_leader_key(key);
                return;
            }
        }
        if is_ctrl_char(key.code, key.modifiers, 'n') {
            self.windows_paste.reset();
            self.leader_pending = Some(Instant::now());
            self.toast(
                self.tr(
                    "Ctrl+N … (q 退出 · m 模型 · l 清空/下个 · h/j/k 切会话)",
                    "Ctrl+N … (q quit · m model · l clear/next · h/j/k workers)",
                ),
                false,
            );
            return;
        }
        if is_ctrl_char(key.code, key.modifiers, 'u') {
            self.windows_paste.reset();
            let step = (self.last_hits.visible_body_rows / 4).max(1);
            self.scroll_up(step);
            return;
        }
        if is_ctrl_char(key.code, key.modifiers, 'd') {
            self.windows_paste.reset();
            let step = (self.last_hits.visible_body_rows / 4).max(1);
            self.scroll_down(step);
            return;
        }
        if is_ctrl_char(key.code, key.modifiers, 'p') {
            self.windows_paste.reset();
            self.open_command_palette();
            return;
        }

        // 3. 全局快捷键
        if is_ctrl_char(key.code, key.modifiers, 'g')
            || (matches!(key.code, KeyCode::Char('g' | 'G'))
                && key.modifiers == KeyModifiers::ALT)
        {
            self.windows_paste.reset();
            self.selection = None;
            self.dragging = false;
            self.external_editor_pending = true;
            return;
        }
        if is_ctrl_char(key.code, key.modifiers, 'a') {
            self.windows_paste.reset();
            self.selection = None;
            self.dragging = false;
            self.editor.move_to_start();
            return;
        }
        if is_ctrl_char(key.code, key.modifiers, 'e') {
            self.windows_paste.reset();
            self.selection = None;
            self.dragging = false;
            self.editor.move_to_end();
            return;
        }
        if is_ctrl_char(key.code, key.modifiers, 't') {
            self.windows_paste.reset();
            self.toggle_todo_bar();
            return;
        }
        if is_ctrl_char(key.code, key.modifiers, 'v')
            || (matches!(key.code, KeyCode::Char('v' | 'V'))
                && key.modifiers == KeyModifiers::ALT)
        {
            self.windows_paste.reset();
            self.paste_from_clipboard(false);
            return;
        }
        // Alt+1..9 一键切入右侧边栏对应序号的 Worker（阻塞待审与报错已自动置顶）
        if key.modifiers == KeyModifiers::ALT
            && let KeyCode::Char(ch @ '1'..='9') = key.code
        {
            let idx = (ch as u8 - b'0') as usize;
            if self.switch_to_worker_by_hotkey(idx) {
                self.windows_paste.reset();
                self.selection = None;
                self.dragging = false;
                return;
            }
        }
        match (key.code, key.modifiers) {
            (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                self.windows_paste.reset();
                // 若存在鼠标划词选区，Ctrl+C 直接复制选区并取消高亮
                if let Some(sel) = self.selection.take() {
                    let text = self.last_hits.extract_selection(sel);
                    if !text.is_empty() {
                        let count = text.chars().count();
                        clipboard::copy_text(&text);
                        let msg = if self.tool_labels.is_en() {
                            format!("Copied selection ({count} chars)")
                        } else {
                            format!("已复制选中内容 ({count} 字符)")
                        };
                        self.toast(msg, false);
                        return;
                    }
                }
                if self.is_generating() {
                    self.cancel_turn();
                } else if !self.editor.is_empty() || !self.pending_images.is_empty() {
                    self.editor.clear();
                    self.pending_images.clear();
                    self.toast(
                        self.tr(
                            "已清空输入框（再按一次 Ctrl+C 退出）",
                            "Input cleared (press Ctrl+C again to quit)",
                        ),
                        false,
                    );
                    self.last_ctrl_c = Some(Instant::now());
                } else if self
                    .last_ctrl_c
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
                {
                    self.should_quit = true;
                } else {
                    self.last_ctrl_c = Some(Instant::now());
                    self.toast(
                        self.tr("再按一次 Ctrl+C 退出", "Press Ctrl+C again to quit"),
                        false,
                    );
                }
                return;
            }
            (KeyCode::Char('b'), KeyModifiers::CONTROL) => {
                self.windows_paste.reset();
                self.show_sidebar = !self.show_sidebar;
                self.save_prefs();
                self.toast(
                    if self.show_sidebar {
                        self.tr("已开启右侧边栏", "Sidebar shown")
                    } else {
                        self.tr("已隐藏右侧边栏", "Sidebar hidden")
                    },
                    false,
                );
                return;
            }
            (KeyCode::Char('o'), KeyModifiers::CONTROL) => {
                self.windows_paste.reset();
                self.all_expanded = !self.all_expanded;
                self.transcript.toggle_all_details(self.all_expanded);
                self.toast(
                    if self.all_expanded {
                        self.tr("已展开全部思考与工具详情", "Expanded all thoughts & tool details")
                    } else {
                        self.tr("已折叠全部思考与工具详情", "Collapsed all thoughts & tool details")
                    },
                    false,
                );
                return;
            }
            (KeyCode::Char('s' | 'S'), KeyModifiers::CONTROL) => {
                self.windows_paste.reset();
                self.completion_dismissed_text = None;
                self.completion_selected = 0;
                let (_raw, expanded) = self.editor.take_and_record();
                if !expanded.trim().is_empty() || !self.pending_images.is_empty() {
                    self.submit_message(expanded, true);
                } else if !self.send_queued_head_immediately() {
                    self.toast(
                        self.tr("输入框与待发队列均为空", "Input and queue are empty"),
                        false,
                    );
                }
                return;
            }
            (KeyCode::BackTab, _) => {
                self.windows_paste.reset();
                self.cycle_mode();
                return;
            }
            (KeyCode::Tab, m) if m.contains(KeyModifiers::SHIFT) => {
                self.windows_paste.reset();
                self.cycle_mode();
                return;
            }
            (KeyCode::PageUp, _) | (KeyCode::PageDown, _) => {
                // 对齐 OpenCode cli.json：禁用 PgUp/PgDn 整页翻页，改用 Ctrl+U/Ctrl+D 半页翻页
                self.windows_paste.reset();
                return;
            }
            (KeyCode::Char('k' | 'K'), KeyModifiers::ALT) => {
                self.windows_paste.reset();
                self.jump_to_prev_user_message();
                return;
            }
            (KeyCode::Char('j' | 'J'), KeyModifiers::ALT) => {
                self.windows_paste.reset();
                self.jump_to_next_user_message();
                return;
            }
            (KeyCode::Char('u' | 'U'), KeyModifiers::ALT) => {
                self.windows_paste.reset();
                self.jump_to_last_user_message();
                return;
            }
            (KeyCode::Up, KeyModifiers::ALT) => {
                self.windows_paste.reset();
                self.scroll_up(3);
                return;
            }
            (KeyCode::Down, KeyModifiers::ALT) => {
                self.windows_paste.reset();
                self.scroll_down(3);
                return;
            }
            (KeyCode::End, _) => {
                self.windows_paste.reset();
                self.jump_to_bottom();
                return;
            }
            (KeyCode::Home, _) => {
                self.windows_paste.reset();
                self.auto_follow = false;
                self.scroll = 0;
                return;
            }
            (KeyCode::Esc, _) => {
                self.windows_paste.reset();
                // 优先收起当前弹出的 `/ # @` 补全菜单，不误清空用户输入
                if self.active_completion_menu().is_some() {
                    self.completion_dismissed_text = Some(self.editor.text().to_string());
                    self.completion_selected = 0;
                    return;
                }
                if self.selection.take().is_some() {
                    self.dragging = false;
                } else if self.is_generating() {
                    self.cancel_turn();
                } else if !self.editor.is_empty() || !self.pending_images.is_empty() {
                    self.editor.clear();
                    self.pending_images.clear();
                }
                return;
            }
            _ => {}
        }

        // 3.5 Windows 无括号多行粘贴检测与回放吞并（Linux/macOS 原生支持 Bracketed Paste，避免误拦截快打）
        if cfg!(windows) {
            match self.windows_paste.handle_key(
                key,
                self.editor.text_before_cursor(),
                has_more_queued_keys,
                Instant::now(),
                clipboard::read_clipboard_text,
            ) {
                WindowsPasteOutcome::ConsumedReplay => {
                    self.windows_paste.drain_console_replay();
                    return;
                }
                WindowsPasteOutcome::ReplacePrefixWithPaste {
                    prefix_bytes,
                    full_text,
                } => {
                    self.editor.delete_bytes_before_cursor(prefix_bytes);
                    self.insert_pasted_text(full_text);
                    self.windows_paste.drain_console_replay();
                    return;
                }
                WindowsPasteOutcome::InsertBurstChar(ch) => {
                    self.editor.insert_char(ch);
                    return;
                }
                WindowsPasteOutcome::NotPaste => {}
            }
        }

        // 4. 统一输入补全菜单导航（`/` 命令、`#` Skills、`@` 文件）
        if let Some(menu) = self.active_completion_menu() {
            let len = menu.items.len();
            let sel = self.completion_selected.min(len.saturating_sub(1));
            match key.code {
                KeyCode::Up => {
                    self.completion_selected = if sel == 0 { len - 1 } else { sel - 1 };
                    return;
                }
                KeyCode::Down => {
                    self.completion_selected = (sel + 1) % len;
                    return;
                }
                KeyCode::Tab => {
                    if let Some(item) = menu.items.get(sel) {
                        if menu.kind == CompletionKind::Command
                            && item.command_name.as_deref() == Some("session")
                        {
                            self.editor.clear();
                            self.completion_selected = 0;
                            self.submit_text("/session".into());
                        } else {
                            self.editor
                                .replace_before_cursor(menu.replace_start, &item.insert_text);
                            self.completion_selected = 0;
                        }
                    }
                    return;
                }
                KeyCode::Enter if key.modifiers.is_empty() => {
                    if let Some(item) = menu.items.get(sel) {
                        match menu.kind {
                            CompletionKind::Command => {
                                let typed_query = self
                                    .editor
                                    .text()
                                    .trim()
                                    .strip_prefix('/')
                                    .unwrap_or("");
                                let is_ascii_cmd_query = !typed_query.is_empty()
                                    && typed_query.bytes().all(|b| {
                                        b.is_ascii_alphanumeric()
                                            || matches!(b, b'-' | b'_' | b':')
                                    });
                                if item.description_only_match && is_ascii_cmd_query {
                                    // 输入了合法 ASCII 斜杠命令（如 /plan、/status）但仅靠描述撞上无关命令时，
                                    // 不劫持回车，交由下方正常提交逻辑按原样发给后端（Tab 仍可采纳该建议）。
                                    self.completion_selected = 0;
                                } else {
                                    let cmd = item
                                        .command_name
                                        .as_deref()
                                        .map(|n| format!("/{n}"))
                                        .unwrap_or_else(|| item.label.clone());
                                    self.editor.clear();
                                    self.completion_selected = 0;
                                    self.submit_text(cmd);
                                    return;
                                }
                            }
                            CompletionKind::Skill | CompletionKind::File => {
                                self.editor
                                    .replace_before_cursor(menu.replace_start, &item.insert_text);
                                self.completion_selected = 0;
                                return;
                            }
                        }
                    } else {
                        return;
                    }
                }
                _ => {}
            }
        }

        // 5. 普通输入框编辑（开始输入时清除旧的划词高亮）
        if self.selection.is_some() {
            self.selection = None;
            self.dragging = false;
        }
        let input_w = self.last_hits.input_text_width.max(16);
        match (key.code, key.modifiers) {
            (KeyCode::Enter, m)
                if m.contains(KeyModifiers::SHIFT)
                    || m.contains(KeyModifiers::ALT)
                    || m.contains(KeyModifiers::CONTROL) =>
            {
                self.editor.insert_char('\n');
            }
            (KeyCode::Char('\n'), _)
            | (KeyCode::Char('j' | 'J'), KeyModifiers::CONTROL) => {
                self.editor.insert_char('\n');
            }
            (KeyCode::Tab, KeyModifiers::NONE)
                if self.editor.text().trim().eq_ignore_ascii_case("/session") =>
            {
                self.editor.clear();
                self.completion_selected = 0;
                self.submit_text("/session".into());
            }
            (KeyCode::Enter, KeyModifiers::NONE) => {
                self.windows_paste.reset();
                let (_raw, expanded) = self.editor.take_and_record();
                if !expanded.trim().is_empty() || !self.pending_images.is_empty() {
                    self.submit_text(expanded);
                }
            }
            (KeyCode::Backspace, _) => {
                if let Some(atom) = self.editor.backspace()
                    && atom.kind == AtomKind::Image {
                        self.prune_pending_images();
                    }
            }
            (KeyCode::Delete, _) => {
                if let Some(atom) = self.editor.delete()
                    && atom.kind == AtomKind::Image {
                        self.prune_pending_images();
                    }
            }
            (KeyCode::Char('b' | 'B'), KeyModifiers::ALT) => self.editor.move_word_left(),
            (KeyCode::Char('f' | 'F'), KeyModifiers::ALT) => self.editor.move_word_right(),
            (KeyCode::Left, m)
                if m.contains(KeyModifiers::ALT) || m.contains(KeyModifiers::CONTROL) =>
            {
                self.editor.move_word_left();
            }
            (KeyCode::Right, m)
                if m.contains(KeyModifiers::ALT) || m.contains(KeyModifiers::CONTROL) =>
            {
                self.editor.move_word_right();
            }
            (KeyCode::Left, _) => self.editor.move_left(),
            (KeyCode::Right, _) => self.editor.move_right(),
            (KeyCode::Char('w'), KeyModifiers::CONTROL) => {
                self.editor.delete_word_back();
                self.prune_pending_images();
            }
            (KeyCode::Char('k'), KeyModifiers::CONTROL) => {
                self.editor.delete_to_end();
                self.prune_pending_images();
            }
            (KeyCode::Up, _) => {
                if !self.editor.move_up(input_w) {
                    if self.editor.is_empty()
                        && self.pending_images.is_empty()
                        && self.recall_last_queued_to_editor()
                    {
                        return;
                    }
                    self.editor.history_prev();
                }
            }
            (KeyCode::Down, _) => {
                if !self.editor.move_down(input_w) {
                    self.editor.history_next();
                }
            }
            (KeyCode::Char(c), m)
                if !m.contains(KeyModifiers::CONTROL) && !m.contains(KeyModifiers::ALT) =>
            {
                self.editor.insert_char(c);
            }
            _ => {}
        }
    }

    /// 准备写入外部编辑器（`$EDITOR` / `notepad.exe`）的输入正文（展开大段粘贴块）。
    pub fn prepare_external_editor_buffer(&self) -> String {
        self.editor.expanded_text()
    }

    /// 外部编辑器退出后，将编辑后的正文替换回输入框并同步待发送图片附件。
    pub fn apply_external_editor_result(&mut self, result: Result<String, String>) {
        self.windows_paste.reset();
        match result {
            Ok(edited) => {
                let prev = self.editor.expanded_text();
                let markers: Vec<String> = self
                    .pending_images
                    .iter()
                    .map(|img| img.label.clone())
                    .collect();
                self.editor.replace_from_external(edited.clone(), &markers);
                self.prune_pending_images();
                if edited == prev {
                    self.toast("外部编辑器未修改内容", false);
                } else {
                    let chars = edited.chars().count();
                    self.toast(format!("已从外部编辑器替换输入 ({chars} 字符)"), false);
                }
            }
            Err(err) => {
                self.toast(err, true);
            }
        }
    }

    pub fn handle_paste(&mut self, text: String) {
        self.windows_paste.reset();
        if let Some(picker) = &mut self.picker {
            if picker.kind != PickerKind::Help {
                picker.query.push_str(text.trim());
                picker.selected = 0;
            }
            return;
        }
        if self.permission.is_some() {
            return;
        }
        // 部分终端在剪贴板为图片时会发出空 Bracketed Paste 事件，趁机主动探测系统剪贴板图片
        if text.is_empty() {
            self.paste_from_clipboard(true);
            return;
        }
        // 拖拽图片进终端或粘贴图片文件路径时自动加载为图片芯片
        if let Some(imgs) = clipboard::try_load_pasted_image_paths(&text) {
            self.attach_images(imgs);
            return;
        }
        self.insert_pasted_text(text);
    }

    fn insert_pasted_text(&mut self, text: String) {
        if let Some(imgs) = clipboard::try_load_pasted_image_paths(&text) {
            self.attach_images(imgs);
            return;
        }
        if let Some((_marker, lines, chars)) = self.editor.insert_pasted_text(&text) {
            self.toast(
                format!("已粘贴为原子文本块 ({lines} 行 / {chars} 字，退格一键删除)"),
                false,
            );
        }
    }

    pub(super) fn paste_from_clipboard(&mut self, image_only: bool) {
        match clipboard::read_clipboard(image_only) {
            ClipboardContent::Images(imgs) => self.attach_images(imgs),
            ClipboardContent::Text(s) => self.insert_pasted_text(s),
            ClipboardContent::Empty => {
                self.toast("剪贴板中没有图片或文字", true);
            }
        }
    }

    fn prune_pending_images(&mut self) {
        let current = self.editor.text();
        self.pending_images
            .retain(|img| current.contains(&img.label));
    }

    pub(super) fn attach_images(&mut self, imgs: Vec<LoadedImage>) {
        if imgs.is_empty() {
            return;
        }
        let mut labels = Vec::new();
        let mut total_kb = 0usize;
        for img in imgs {
            self.image_seq += 1;
            let label = format!("[图片 {}]", self.image_seq);
            total_kb += img.byte_len.div_ceil(1024);
            self.editor.insert_image_atom(label.clone());
            labels.push(label.clone());
            self.pending_images.push(PendingImage { label, image: img });
        }
        self.toast(
            format!("已附加 {} ({total_kb} KB，退格一键删除)", labels.join(" ")),
            false,
        );
    }

    /// 处理 Leader 前缀（`Ctrl+N`）后的第二键，对齐 OpenCode `cli.json`。
    fn handle_leader_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Esc || is_ctrl_char(key.code, key.modifiers, 'n') {
            self.toast = None;
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT) {
            return;
        }
        match key.code {
            KeyCode::Char('q' | 'Q') => {
                self.should_quit = true;
            }
            KeyCode::Char('m' | 'M') => {
                self.open_config_picker(
                    "model",
                    self.tr("选择模型", "Select Model"),
                    PickerKind::Model,
                );
            }
            KeyCode::Char('j' | 'J') => {
                if !self.switch_to_worker_by_hotkey(1) {
                    self.toast(
                        self.tr("当前没有可切换的子 Worker", "No worker sessions available"),
                        false,
                    );
                }
            }
            KeyCode::Char('k' | 'K') => {
                self.switch_to_parent_session();
            }
            KeyCode::Char('h' | 'H') => {
                self.cycle_worker_session(-1);
            }
            KeyCode::Char('l' | 'L') => {
                if !self.editor.is_empty() || !self.pending_images.is_empty() {
                    self.editor.clear();
                    self.pending_images.clear();
                    self.toast(self.tr("已清空输入框", "Input cleared"), false);
                } else {
                    self.cycle_worker_session(1);
                }
            }
            _ => {
                self.toast = None;
            }
        }
    }

    /// 从当前 Worker 切回父会话（`<leader>k`）。
    fn switch_to_parent_session(&mut self) {
        let Some(parent_id) = self
            .active_worker
            .as_ref()
            .map(|w| w.parent_session_id.clone())
            .filter(|id| !id.is_empty())
        else {
            self.toast(self.tr("当前已在主会话", "Already in parent session"), false);
            return;
        };
        if self.parallel_sessions.contains_key(&parent_id) {
            self.switch_or_load_session(parent_id);
        } else if let Some(main_key) = self
            .parallel_sessions
            .keys()
            .find(|k| crate::worker::parse_worker_slot_key(k).is_none())
            .cloned()
        {
            self.switch_or_load_session(main_key);
        } else {
            self.toast("未找到父会话", true);
        }
    }

    /// 在 Worker 列表中前后循环切换（`<leader>h` / `<leader>l`）。
    fn cycle_worker_session(&mut self, delta: isize) {
        let workers = self.build_sidebar_workers();
        if workers.is_empty() {
            self.toast("当前没有可切换的 Worker", false);
            return;
        }
        let cur_key = self.active_slot_key();
        let next_idx = match cur_key
            .as_deref()
            .and_then(|k| workers.iter().position(|w| w.slot_key == k))
        {
            Some(pos) => {
                let len = workers.len() as isize;
                ((pos as isize + delta).rem_euclid(len)) as usize
            }
            None => {
                if delta >= 0 {
                    0
                } else {
                    workers.len() - 1
                }
            }
        };
        self.switch_or_load_session(workers[next_idx].slot_key.clone());
    }

    /// 按时间顺序列出当前帧中全部用户消息对应的正文起始行号（升序去重）。
    fn collect_user_message_rows(&self) -> Vec<usize> {
        let mut rows: Vec<usize> = self
            .transcript
            .user_prompts(usize::MAX)
            .into_iter()
            .filter_map(|(eid, _)| self.last_hits.entry_starts.get(&eid).copied())
            .collect();
        rows.sort_unstable();
        rows.dedup();
        rows
    }

    /// 跳到上一条用户消息（`Alt+K`）。
    fn jump_to_prev_user_message(&mut self) {
        let rows = self.collect_user_message_rows();
        if rows.is_empty() {
            return;
        }
        let max_scroll = self
            .last_hits
            .total_body_rows
            .saturating_sub(self.last_hits.visible_body_rows);
        let cur = if self.auto_follow { max_scroll } else { self.scroll };
        let target = rows
            .iter()
            .rev()
            .copied()
            .find(|&r| r < cur)
            .unwrap_or(rows[0]);
        self.auto_follow = false;
        self.scroll = target;
    }

    /// 跳到下一条用户消息（`Alt+J`）；已过最后一条时回到底部。
    fn jump_to_next_user_message(&mut self) {
        let rows = self.collect_user_message_rows();
        if rows.is_empty() {
            return;
        }
        let max_scroll = self
            .last_hits
            .total_body_rows
            .saturating_sub(self.last_hits.visible_body_rows);
        let cur = if self.auto_follow { max_scroll } else { self.scroll };
        if let Some(target) = rows.iter().copied().find(|&r| r > cur) {
            self.auto_follow = false;
            self.scroll = target;
        } else {
            self.jump_to_bottom();
        }
    }

    /// 跳到最后一条用户消息（`Alt+U`）。
    fn jump_to_last_user_message(&mut self) {
        let rows = self.collect_user_message_rows();
        if let Some(&last) = rows.last() {
            self.auto_follow = false;
            self.scroll = last;
        }
    }

}

fn is_ctrl_char(code: KeyCode, modifiers: KeyModifiers, target: char) -> bool {
    let lower = target.to_ascii_lowercase();
    let upper = target.to_ascii_uppercase();
    if modifiers == KeyModifiers::CONTROL
        && matches!(code, KeyCode::Char(c) if c == lower || c == upper)
    {
        return true;
    }
    // 兼容部分终端直接发送 ASCII 控制字符（Ctrl+A = 0x01 .. Ctrl+Z = 0x1A）
    if lower.is_ascii_lowercase() {
        let ctrl_ch = ((lower as u8) - b'a' + 1) as char;
        if matches!(code, KeyCode::Char(c) if c == ctrl_ch)
            && !modifiers.contains(KeyModifiers::ALT)
        {
            return true;
        }
    }
    false
}


#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::*;

    #[test]
    fn ctrl_a_ctrl_e_and_ctrl_g_shortcuts_work_on_multiline_input() {
        let mut app = App::new(None, r"D:\Code\agy-tui".into(), None, true, true);
        app.editor.set_text("line1\nline2\nline3");

        // Ctrl+A 回到整个输入框最开头（即便在多行末尾）
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert_eq!(app.editor.text_before_cursor(), "");

        // Ctrl+E 回到整个输入框最末尾
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert_eq!(app.editor.text_before_cursor(), "line1\nline2\nline3");

        // 兼容 ASCII 控制字符形式（0x01 / 0x05 / 0x07）
        app.handle_key(KeyEvent::new(KeyCode::Char('\x01'), KeyModifiers::NONE));
        assert_eq!(app.editor.text_before_cursor(), "");
        app.handle_key(KeyEvent::new(KeyCode::Char('\x05'), KeyModifiers::NONE));
        assert_eq!(app.editor.text_before_cursor(), "line1\nline2\nline3");

        // Ctrl+G 触发外部编辑器挂起标志，回调替换后光标落在末尾
        assert!(!app.external_editor_pending);
        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert!(app.external_editor_pending);
        app.external_editor_pending = false;

        let initial = app.prepare_external_editor_buffer();
        assert_eq!(initial, "line1\nline2\nline3");
        app.apply_external_editor_result(Ok("外部编辑后的新内容\n第二行".into()));
        assert_eq!(app.editor.text(), "外部编辑后的新内容\n第二行");
        assert_eq!(app.editor.text_before_cursor(), "外部编辑后的新内容\n第二行");
    }

    #[test]
    fn shift_enter_and_lf_insert_newline_without_submitting() {
        let mut app = App::new(None, r"D:\Code\agy-tui".into(), None, true, true);
        let initial_entries = app.transcript.entries.len();
        app.editor.set_text("第一行");

        // 1. Kitty 键盘增强协议上报的 Shift+Enter 插入换行，不提交消息
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        assert_eq!(app.editor.text(), "第一行\n");
        assert_eq!(app.transcript.entries.len(), initial_entries);

        // 2. 终端直接发送的裸 LF（\n）同样插入换行，不提交消息
        app.handle_key(KeyEvent::new(KeyCode::Char('\n'), KeyModifiers::NONE));
        assert_eq!(app.editor.text(), "第一行\n\n");
        assert_eq!(app.transcript.entries.len(), initial_entries);

        // 3. 裸修饰键事件被忽略，不清空输入
        app.handle_key(KeyEvent::new(
            KeyCode::Modifier(crossterm::event::ModifierKeyCode::LeftShift),
            KeyModifiers::SHIFT,
        ));
        assert_eq!(app.editor.text(), "第一行\n\n");
    }

    #[test]
    fn opencode_scroll_leader_word_and_message_jump_shortcuts_work() {
        let mut app = App::new(None, "/repo".into(), None, true, true);
        app.last_hits.total_body_rows = 200;
        app.last_hits.visible_body_rows = 40;
        app.scroll = 100;
        app.auto_follow = false;

        // 1. Ctrl+U / Ctrl+D 1/4 页翻页，且不删除输入或退出
        app.editor.set_text("hello world foo");
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(app.scroll, 90);
        assert_eq!(app.editor.text(), "hello world foo");
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert_eq!(app.scroll, 100);
        assert!(!app.should_quit);

        // 2. PgUp / PgDn 已禁用
        app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert_eq!(app.scroll, 100);
        app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        assert_eq!(app.scroll, 100);

        // 3. Home / End 滚到顶部 / 底部
        app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert_eq!(app.scroll, 0);
        assert!(!app.auto_follow);
        app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(app.scroll, 160);
        assert!(app.auto_follow);

        // 4. 按词左右移动（Alt+B / Ctrl+Left / Alt+F / Alt+Right）
        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT));
        assert_eq!(app.editor.text_before_cursor(), "hello world ");
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(app.editor.text_before_cursor(), "hello ");
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT));
        assert_eq!(app.editor.text_before_cursor(), "hello world");
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        assert_eq!(app.editor.text_before_cursor(), "hello world foo");

        // 5. Alt+K / Alt+J / Alt+U 按用户消息跳转
        app.transcript.entries.clear();
        app.transcript.push_user("q1".into(), Vec::new());
        let id1 = app.transcript.entries.last().unwrap().id;
        app.transcript.push_user("q2".into(), Vec::new());
        let id2 = app.transcript.entries.last().unwrap().id;
        app.transcript.push_user("q3".into(), Vec::new());
        let id3 = app.transcript.entries.last().unwrap().id;
        app.last_hits.entry_starts.insert(id1, 10);
        app.last_hits.entry_starts.insert(id2, 50);
        app.last_hits.entry_starts.insert(id3, 120);

        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::ALT));
        assert_eq!(app.scroll, 120);
        app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::ALT));
        assert_eq!(app.scroll, 50);
        app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::ALT));
        assert_eq!(app.scroll, 10);
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT));
        assert_eq!(app.scroll, 50);

        // 6. Ctrl+P 打开命令面板，Esc 关闭
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert!(app.picker.as_ref().is_some_and(|p| p.kind == PickerKind::Commands));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.picker.is_none());

        // 7. Leader Ctrl+N -> l 清空输入框，Ctrl+N -> q 退出
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert!(app.editor.is_empty());

        // 8. 输入 /ses 命中 /session 补全时按 Tab 直接打开会话列表，其他命令仍仅补全
        app.editor.set_text("/mod");
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(app.picker.is_none());
        assert_eq!(app.editor.text().trim(), "/model");

        app.editor.set_text("/ses");
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(app.picker.as_ref().is_some_and(|p| p.kind == PickerKind::Resume));
        assert!(app.editor.is_empty());
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(app.should_quit);
    }

    #[test]
    fn compact_command_stays_available_across_resume_stale_and_empty_updates() {
        use crate::acp::{AcpEvent, SessionUpdate, SlashCommandInfo};

        let mut app = App::new(None, "/tmp".into(), Some("sess-target".into()), false, false);
        // 1. 即使处于 --resume 冷恢复且尚未收到后端 available_commands_update，/compact 也保底存在
        app.editor.set_text("/comp");
        let menu = app.active_completion_menu().expect("compact menu");
        assert_eq!(menu.items[0].label, "/compact");
        assert!(!menu.items[0].description_only_match);

        app.open_command_palette();
        let palette = app.picker.as_ref().expect("command palette");
        assert!(
            palette.items.iter().any(|i| i.id == "compact"),
            "command palette should include fallback /compact"
        );
        app.picker = None;

        // 2. 切会话/加载期来自其他会话 ID 的 available_commands_update 不会被当作 stale 扔掉
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-old".into(),
            update: SessionUpdate::AvailableCommands(vec![
                SlashCommandInfo {
                    name: "compact".into(),
                    description: "Backend compact desc".into(),
                },
                SlashCommandInfo {
                    name: "review".into(),
                    description: "Review changes".into(),
                },
            ]),
        });
        assert_eq!(app.available_commands.len(), 2);

        // 3. 空列表推送不得清空已缓存命令，且 /compact 不会重复出现
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-target".into(),
            update: SessionUpdate::AvailableCommands(Vec::new()),
        });
        assert_eq!(app.available_commands.len(), 2);

        let menu2 = app.active_completion_menu().expect("compact menu after update");
        let compact_count = menu2.items.iter().filter(|i| i.label == "/compact").count();
        assert_eq!(compact_count, 1);
        assert_eq!(menu2.items[0].description, "Backend compact desc");
    }

    #[test]
    fn ascii_slash_command_not_hijacked_by_description_only_match_on_enter() {
        use crate::acp::{AcpClient, AcpCommand};

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            Some(AcpClient::dummy_for_test(tx)),
            "/tmp".into(),
            None,
            false,
            false,
        );
        app.connecting = false;
        app.transcript.session_id = Some("sess-1".into());

        // 1. `/plan` 未在远端命令表中时，仅靠描述命中 `/mode (default/accept-edits/plan)`；
        //    按 Enter 应原样发送 `/plan`，不得被劫持打开 `/mode` 选择器
        app.editor.set_text("/plan");
        let menu = app.active_completion_menu().expect("description match menu");
        assert_eq!(menu.items[0].label, "/mode");
        assert!(menu.items[0].description_only_match);

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.picker.is_none(), "must not hijack /plan into /mode picker");
        match rx.try_recv().unwrap() {
            AcpCommand::Prompt { text, .. } => assert_eq!(text, "/plan"),
            other => panic!("expected /plan prompt, got {other:?}"),
        }

        // 2. 按 Tab 仍可显式采纳描述命中项
        app.editor.set_text("/plan");
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.editor.text(), "/mode ");

        // 3. 中文描述搜索（非 ASCII）按 Enter 仍正常触发对应本地命令
        app.tool_labels = crate::ui::rows::ToolLabelStyle::Zh;
        app.editor.set_text("/主题");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            app.picker.as_ref().is_some_and(|p| p.kind == PickerKind::Theme),
            "non-ASCII description search should still execute matched local command"
        );
    }
}
