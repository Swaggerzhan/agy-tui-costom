//! 权限审批抽屉与模态选择器（模型/思考等级/模式/历史会话/主题/状态/帮助）交互。

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::acp::AcpCommand;
use crate::clipboard;
use crate::theme;
use crate::transcript::short_id;
use crate::ui::overlay::{
    PickerItem, PickerKind, PickerState, RESUME_DELETE_CONFIRM_TIMEOUT, ResumeScope,
    format_relative_time_styled, parse_timestamp_secs, same_directory,
};
use crate::ui::rows::ToolLabelStyle;

use super::{App, QueuedMode};

impl App {
    pub(super) fn handle_permission_key(&mut self, key: KeyEvent) {
        let Some((req, sel)) = &mut self.permission else {
            return;
        };
        let len = req.options.len();
        match key.code {
            KeyCode::Up => {
                if len > 0 {
                    *sel = if *sel == 0 { len - 1 } else { *sel - 1 };
                }
            }
            KeyCode::Down => {
                if len > 0 {
                    *sel = (*sel + 1) % len;
                }
            }
            KeyCode::Enter => {
                let opt_id = req.options.get(*sel).map(|o| o.option_id.clone());
                self.answer_permission(opt_id);
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                let opt_id = req
                    .options
                    .iter()
                    .find(|o| o.kind.contains("allow"))
                    .or_else(|| req.options.first())
                    .map(|o| o.option_id.clone());
                self.answer_permission(opt_id);
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                let opt_id = req
                    .options
                    .iter()
                    .find(|o| o.kind.contains("reject"))
                    .map(|o| o.option_id.clone());
                self.answer_permission(opt_id);
            }
            KeyCode::Char(c) if ('1'..='9').contains(&c) => {
                let idx = (c as usize) - ('1' as usize);
                if let Some(opt) = req.options.get(idx) {
                    let id = opt.option_id.clone();
                    self.answer_permission(Some(id));
                }
            }
            _ => {}
        }
    }

    pub(super) fn answer_permission(&mut self, option_id: Option<String>) {
        if let Some((req, _)) = self.permission.take()
            && let Some(client) = self.active_client()
        {
            client.send(AcpCommand::AnswerPermission {
                rpc_id: req.rpc_id,
                option_id,
            });
        }
        self.sync_wechat_state();
    }

    pub(super) fn handle_picker_key(&mut self, key: KeyEvent) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        if picker.kind == PickerKind::Resume
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('d' | 'D'))
        {
            let Some(target_id) = picker.selected_item().map(|item| item.id.clone()) else {
                return;
            };
            let confirmed = picker.delete_confirm.as_ref().is_some_and(|(id, at)| {
                id == &target_id && at.elapsed() < RESUME_DELETE_CONFIRM_TIMEOUT
            });
            if confirmed {
                picker.delete_confirm = None;
                self.delete_resume_session(target_id);
            } else {
                picker.delete_confirm = Some((target_id, Instant::now()));
            }
            return;
        }
        let mut selection_moved = false;
        match key.code {
            KeyCode::Esc => {
                if picker.delete_confirm.take().is_some() {
                    return;
                }
                self.dismiss_picker();
                return;
            }
            KeyCode::Up => {
                picker.move_up();
                selection_moved = true;
            }
            KeyCode::Down => {
                picker.move_down();
                selection_moved = true;
            }
            KeyCode::PageUp => {
                picker.page_up(5);
                selection_moved = true;
            }
            KeyCode::PageDown => {
                picker.page_down(5);
                selection_moved = true;
            }
            KeyCode::Backspace
                if !matches!(
                    picker.kind,
                    PickerKind::Help
                        | PickerKind::Status
                        | PickerKind::Queue
                        | PickerKind::ToolLabels
                        | PickerKind::ThoughtDisplay
                        | PickerKind::TodosDisplay
                        | PickerKind::Wechat
                ) =>
            {
                picker.delete_confirm = None;
                picker.query.pop();
                picker.selected = 0;
                selection_moved = true;
            }
            KeyCode::Char(c)
                if !matches!(
                    picker.kind,
                    PickerKind::Help
                        | PickerKind::Status
                        | PickerKind::Queue
                        | PickerKind::ToolLabels
                        | PickerKind::ThoughtDisplay
                        | PickerKind::TodosDisplay
                        | PickerKind::Wechat
                )
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                picker.delete_confirm = None;
                picker.query.push(c);
                picker.selected = 0;
                selection_moved = true;
            }
            KeyCode::Enter => {
                picker.delete_confirm = None;
                self.confirm_picker_selection();
                return;
            }
            _ => {}
        }
        if selection_moved {
            self.preview_selected_theme();
        }
    }

    /// 取消并关闭当前模态选择器；若处于主题实时预览状态则还原原主题与背景设置。
    pub(super) fn dismiss_picker(&mut self) {
        self.picker = None;
        if let Some((orig_id, orig_paint_bg)) = self.theme_preview_origin.take() {
            theme::restore_state(&orig_id, orig_paint_bg);
        }
    }

    /// 在主题选择器中实时预览当前高亮条目，不写入用户偏好文件。
    pub(super) fn preview_selected_theme(&mut self) {
        let Some(picker) = &self.picker else {
            return;
        };
        if picker.kind != PickerKind::Theme {
            return;
        }
        let Some((_, orig_paint_bg)) = &self.theme_preview_origin else {
            return;
        };
        if let Some(item) = picker.selected_item() {
            let _ = theme::preview_by_id(&item.id, *orig_paint_bg);
        }
    }

    /// 确认并执行当前模态选择器中的高亮条目，随后关闭弹窗。
    pub(super) fn confirm_picker_selection(&mut self) {
        let Some(picker) = self.picker.take() else {
            return;
        };
        let kind = picker.kind;
        if let Some(item) = picker.selected_item().cloned() {
            self.theme_preview_origin = None;
            self.apply_picker_choice(kind, item);
        } else if let Some((orig_id, orig_paint_bg)) = self.theme_preview_origin.take() {
            theme::restore_state(&orig_id, orig_paint_bg);
        }
    }

    pub(super) fn apply_picker_choice(&mut self, kind: PickerKind, item: PickerItem) {
        match kind {
            PickerKind::Model => {
                self.set_config_option("model", &item.id);
                let msg = if self.tool_labels.is_en() {
                    format!("Switched model: {}", item.label)
                } else {
                    format!("已切换模型：{}", item.label)
                };
                self.toast(msg, false);
            }
            PickerKind::Effort => {
                self.set_config_option("thought_level", &item.id);
                let msg = if self.tool_labels.is_en() {
                    format!("Switched effort: {}", item.label)
                } else {
                    format!("已切换思考等级：{}", item.label)
                };
                self.toast(msg, false);
            }
            PickerKind::Mode => {
                self.set_mode(&item.id);
                let msg = if self.tool_labels.is_en() {
                    format!("Switched mode: {}", item.label)
                } else {
                    format!("已切换模式：{}", item.label)
                };
                self.toast(msg, false);
            }
            PickerKind::Resume => {
                self.load_session(item.id);
            }
            PickerKind::Commands => {
                let cmd = format!("/{}", item.id);
                self.submit_text(cmd);
            }
            PickerKind::UserMessages => {
                if let Ok(eid) = item.id.parse::<u64>()
                    && let Some(&target_row) = self.last_hits.entry_starts.get(&eid)
                {
                    self.auto_follow = false;
                    self.scroll = target_row;
                }
            }
            PickerKind::Theme => {
                if let Some(label) = theme::set_by_id(&item.id) {
                    self.save_prefs();
                    let msg = if self.tool_labels.is_en() {
                        format!("Switched theme: {label}")
                    } else {
                        format!("已切换主题：{label}")
                    };
                    self.toast(msg, false);
                }
            }
            PickerKind::Status => match item.id.as_str() {
                "compact" => self.submit_text("/compact".into()),
                "copy_id" => {
                    if let Some(sid) = self.transcript.session_id.clone() {
                        clipboard::copy_text(&sid);
                        let msg = if self.tool_labels.is_en() {
                            format!("Copied session ID: {sid}")
                        } else {
                            format!("已复制会话 ID：{sid}")
                        };
                        self.toast(msg, false);
                    }
                }
                "model" => self.open_config_picker(
                    "model",
                    self.tr("选择模型", "Select Model"),
                    PickerKind::Model,
                ),
                _ => {}
            },
            PickerKind::Queue => match item.id.as_str() {
                "mode:queue" => self.set_queued_mode(QueuedMode::Queue),
                "mode:steer" => self.set_queued_mode(QueuedMode::SendImmediately),
                "send_next" => {
                    if !self.send_queued_head_immediately() {
                        self.toast(self.tr("当前待发队列为空", "Queue is empty"), false);
                    }
                }
                "recall_last" => {
                    if !self.recall_last_queued_to_editor() {
                        self.toast(self.tr("当前待发队列为空", "Queue is empty"), false);
                    }
                }
                "clear" => {
                    let cleared = self.clear_queued_messages();
                    let msg = if self.tool_labels.is_en() {
                        format!("Cleared {cleared} queued message(s)")
                    } else {
                        format!("已清空 {cleared} 条待发队列消息")
                    };
                    self.toast(msg, false);
                }
                _ => {}
            },
            PickerKind::ToolLabels => {
                if let Some(style) = ToolLabelStyle::parse(&item.id) {
                    self.set_tool_labels_style(style);
                }
            }
            PickerKind::ThoughtDisplay => match item.id.as_str() {
                "compact" => self.set_thought_compact(true),
                "preview" => self.set_thought_compact(false),
                "expanded" => {
                    self.thought_compact = false;
                    self.transcript
                        .apply_thought_display_all(crate::transcript::ThoughtDisplay::Expanded);
                    self.save_prefs();
                    self.toast(
                        self.tr("思考展示已切换为展开全部", "Thought display: expanded"),
                        false,
                    );
                }
                _ => {}
            },
            PickerKind::TodosDisplay => match item.id.as_str() {
                "compact" => self.set_todos_compact(true),
                "expand" => self.set_todos_compact(false),
                _ => {}
            },
            PickerKind::Wechat => match item.id.as_str() {
                "session_toggle" => self.set_wechat_session_enabled(!self.wechat.enabled),
                "default_toggle" => self.set_wechat_default_enabled(!self.wechat.persisted_enabled),
                "login" => self.open_wechat_login_overlay(),
                "logout" => self.logout_wechat(),
                _ => {}
            },
            PickerKind::Help => {}
        }
    }


    pub(super) fn open_config_picker(&mut self, config_id: &str, title: &str, kind: PickerKind) {
        let Some(opt) = self
            .config_options
            .iter()
            .find(|c| c.id == config_id || c.category == config_id)
        else {
            let msg = if self.tool_labels.is_en() {
                format!("ACP backend does not provide option: {title}")
            } else {
                format!("当前 ACP 后端未提供 {title} 选项")
            };
            self.toast(msg, true);
            return;
        };
        let items: Vec<PickerItem> = opt
            .options
            .iter()
            .map(|o| {
                PickerItem::simple(
                    o.value.clone(),
                    o.name.clone(),
                    if o.description.is_empty() {
                        o.value.clone()
                    } else {
                        o.description.clone()
                    },
                    o.value == opt.current_value,
                )
            })
            .collect();
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        self.picker = Some(PickerState::new(kind, title, items, selected));
    }

    pub(super) fn open_mode_picker(&mut self) {
        let title = self.tr("切换执行模式", "Switch Mode");
        if self
            .config_options
            .iter()
            .any(|c| c.id == "mode" || c.category == "mode")
        {
            self.open_config_picker("mode", title, PickerKind::Mode);
            return;
        }
        let items: Vec<PickerItem> = self
            .modes
            .iter()
            .map(|m| {
                PickerItem::simple(
                    m.id.clone(),
                    m.name.clone(),
                    m.description.clone(),
                    m.id == self.current_mode,
                )
            })
            .collect();
        if items.is_empty() {
            self.toast(
                self.tr("当前 ACP 后端未提供模式列表", "ACP backend provides no modes"),
                true,
            );
            return;
        }
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        self.picker = Some(PickerState::new(PickerKind::Mode, title, items, selected));
    }

    /// 提取会话当前正在执行的实时活动摘要（工具调用、后台任务、子代理、生成/思考、排队与待输入）。
    fn summarize_live_activity(
        has_permission: bool,
        has_elicitation: bool,
        transcript: &crate::transcript::Transcript,
        background: &crate::background::BackgroundTracker,
        subagents: &crate::subagent::Tracker,
        is_generating: bool,
        queued_count: usize,
        lang: ToolLabelStyle,
    ) -> String {
        let is_en = lang.is_en();
        let mut parts: Vec<String> = Vec::new();
        if has_permission {
            parts.push(lang.pick("等待权限确认", "Waiting permission").into());
        } else if has_elicitation {
            parts.push(lang.pick("等待提问回复", "Waiting answer").into());
        } else {
            // 1. 最近一条仍在运行中的工具调用（限于当前回合）
            for entry in transcript.entries.iter().rev() {
                if matches!(entry.kind, crate::transcript::EntryKind::User { .. }) {
                    break;
                }
                if let crate::transcript::EntryKind::Tool {
                    name,
                    title,
                    status,
                    ..
                } = &entry.kind
                {
                    let terminal = matches!(
                        status.trim().to_ascii_lowercase().as_str(),
                        "completed" | "failed" | "error" | "cancelled" | "canceled" | "done" | "succeeded"
                    );
                    if !terminal {
                        let label = if !title.trim().is_empty() {
                            title.trim().to_string()
                        } else {
                            name.trim().to_string()
                        };
                        if !label.is_empty() {
                            parts.push(label);
                        }
                        break;
                    }
                }
            }
        }

        // 2. 运行中的后台任务
        let bg_tasks = background.running_tasks();
        if bg_tasks.len() == 1 {
            parts.push(if is_en {
                format!("Bg: {}", bg_tasks[0].label)
            } else {
                format!("后台: {}", bg_tasks[0].label)
            });
        } else if bg_tasks.len() > 1 {
            parts.push(if is_en {
                format!("{} bg running", bg_tasks.len())
            } else {
                format!("后台 {} 个运行中", bg_tasks.len())
            });
        }

        // 3. 运行中的子代理
        let running_subs: Vec<&crate::subagent::Agent> = subagents
            .agents
            .iter()
            .filter(|a| !a.phase.finished())
            .collect();
        if running_subs.len() == 1 {
            parts.push(if is_en {
                format!("Subagent: {}", running_subs[0].role_label())
            } else {
                format!("子代理: {}", running_subs[0].role_label())
            });
        } else if running_subs.len() > 1 {
            parts.push(if is_en {
                format!("{} subagents running", running_subs.len())
            } else {
                format!("子代理 {} 个运行中", running_subs.len())
            });
        }

        // 4. 若仍在生成但无具体工具/子代理，区分思考中与生成回复中
        if parts.is_empty() && is_generating {
            let thinking = transcript.entries.iter().rev().any(|e| {
                matches!(
                    e.kind,
                    crate::transcript::EntryKind::Thought { elapsed: None, .. }
                )
            });
            parts.push(if thinking {
                lang.pick("思考中…", "Thinking…").into()
            } else {
                lang.pick("生成回复中…", "Responding…").into()
            });
        }

        if queued_count > 0 {
            parts.push(if is_en {
                format!("Queued {queued_count}")
            } else {
                format!("排队 {queued_count}")
            });
        }

        if parts.is_empty() {
            String::new()
        } else {
            format!("▶ {}", parts.join(" · "))
        }
    }

    fn build_resume_items(&self) -> Vec<PickerItem> {
        use super::session_slot::SessionLiveStatus;

        let lang = self.tool_labels;
        let cur = self.transcript.session_id.as_deref();
        let mut seen = std::collections::HashSet::new();
        let mut ranked: Vec<(u8, bool, i64, PickerItem)> = Vec::new();

        let format_meta = |st: SessionLiveStatus, updated_at: &str| -> String {
            let rel = format_relative_time_styled(updated_at, lang);
            let badge = match st {
                SessionLiveStatus::WaitingInput => Some(lang.pick("待输入", "Wait")),
                SessionLiveStatus::Running => Some(lang.pick("运行中", "Run")),
                SessionLiveStatus::ActiveIdle { unread_done: true } => Some("Done"),
                // 已连接但空闲的会话不显示“已激活/已连接”，保持与普通历史会话一致的默认灰色
                SessionLiveStatus::ActiveIdle { unread_done: false }
                | SessionLiveStatus::Inactive => None,
            };
            match (badge, rel.is_empty()) {
                (Some(b), true) => format!("[{b}]"),
                (Some(b), false) => format!("[{b}] {rel}"),
                (None, _) => rel,
            }
        };

        // 1. 当前前台会话（始终属于当前目录）
        if self.active_worker.is_none()
            && let Some(cur_sid) = cur
            && !cur_sid.is_empty()
        {
            seen.insert(cur_sid.to_string());
            let title = self
                .transcript
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(|| {
                    self.recent_sessions
                        .iter()
                        .find(|s| s.session_id == cur_sid && !s.title.trim().is_empty())
                        .map(|s| s.title.clone())
                })
                .unwrap_or_else(|| {
                    format!("{} #{}", lang.sidebar_untitled_session(), short_id(cur_sid))
                });
            let updated_at = self
                .recent_sessions
                .iter()
                .find(|s| s.session_id == cur_sid)
                .map(|s| s.updated_at.clone())
                .unwrap_or_default();
            let st = self.current_session_live_status();
            let live_info = Self::summarize_live_activity(
                self.permission.is_some(),
                self.elicitation.is_some(),
                &self.transcript,
                &self.background,
                &self.subagents,
                self.is_generating(),
                self.queued_messages.len(),
                lang,
            );
            let ts = parse_timestamp_secs(&updated_at).unwrap_or(i64::MAX);
            ranked.push((
                st.sort_rank(),
                true,
                ts,
                PickerItem {
                    id: cur_sid.to_string(),
                    label: title,
                    detail: live_info,
                    meta: format_meta(st, &updated_at),
                    same_cwd: true,
                    active: true,
                },
            ));
        }

        // 2. 后台并行池中属于当前目录的活跃会话（排除独立 Worker）
        for slot in self.parallel_sessions.values() {
            if slot.worker.is_some()
                || slot.session_id.is_empty()
                || !same_directory(&slot.cwd, &self.cwd)
                || !seen.insert(slot.session_id.clone())
            {
                continue;
            }
            let st = slot.live_status();
            let live_info = Self::summarize_live_activity(
                slot.permission.is_some(),
                slot.elicitation.is_some(),
                &slot.transcript,
                &slot.background,
                &slot.subagents,
                slot.is_generating(),
                slot.queued_messages.len(),
                lang,
            );
            let ts = parse_timestamp_secs(&slot.updated_at).unwrap_or(0);
            ranked.push((
                st.sort_rank(),
                false,
                ts,
                PickerItem {
                    id: slot.session_id.clone(),
                    label: slot.display_title(),
                    detail: live_info,
                    meta: format_meta(st, &slot.updated_at),
                    same_cwd: true,
                    active: false,
                },
            ));
        }

        // 3. 历史会话列表中严格属于当前目录的会话
        for s in &self.recent_sessions {
            if !same_directory(&s.cwd, &self.cwd) || !seen.insert(s.session_id.clone()) {
                continue;
            }
            let title = if s.title.trim().is_empty() {
                format!(
                    "{} #{}",
                    lang.sidebar_untitled_session(),
                    short_id(&s.session_id)
                )
            } else {
                s.title.clone()
            };
            let st = self.session_live_status_for(&s.session_id);
            let ts = parse_timestamp_secs(&s.updated_at).unwrap_or(0);
            ranked.push((
                st.sort_rank(),
                cur == Some(s.session_id.as_str()),
                ts,
                PickerItem {
                    id: s.session_id.clone(),
                    label: title,
                    detail: String::new(),
                    meta: format_meta(st, &s.updated_at),
                    same_cwd: true,
                    active: cur == Some(s.session_id.as_str()),
                },
            ));
        }

        // 待输入 > 运行中 > 已完成 > 已激活 > 历史会话；同级当前会话优先，其次按时间倒序
        ranked.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.2.cmp(&a.2))
        });

        ranked.into_iter().map(|(_, _, _, item)| item).collect()
    }

    pub(super) fn refresh_resume_picker_items(&mut self) {
        let is_resume_open = self
            .picker
            .as_ref()
            .is_some_and(|p| p.kind == PickerKind::Resume);
        if !is_resume_open {
            return;
        }
        let items = self.build_resume_items();
        if let Some(picker) = &mut self.picker {
            picker.items = items;
            picker.scope = ResumeScope::CurrentDir;
            let len = picker.filtered().len();
            if len == 0 {
                picker.selected = 0;
            } else {
                picker.selected = picker.selected.min(len - 1);
            }
            let keep_confirm = picker.delete_confirm.as_ref().is_some_and(|(id, at)| {
                at.elapsed() < RESUME_DELETE_CONFIRM_TIMEOUT
                    && picker.filtered().iter().any(|(_, item)| &item.id == id)
            });
            if !keep_confirm {
                picker.delete_confirm = None;
            }
        }
    }

    /// 在 `/session` 弹窗中双击 `Ctrl+D` 删除指定会话（调用 `agy conversations clean --yes` 并清理本地状态）。
    fn delete_resume_session(&mut self, session_id: String) {
        if session_id.trim().is_empty() {
            return;
        }
        let is_foreground = self.active_worker.is_none()
            && self.transcript.session_id.as_deref() == Some(session_id.as_str());
        let in_parallel = self.parallel_sessions.contains_key(&session_id);
        let in_recent = self
            .recent_sessions
            .iter()
            .any(|s| s.session_id == session_id);

        if is_foreground
            && (self.is_generating() || self.permission.is_some() || self.elicitation.is_some())
            && let Some(client) = self.active_client()
        {
            client.send(AcpCommand::Cancel {
                session_id: session_id.clone(),
            });
        } else if let Some(slot) = self.parallel_sessions.get(&session_id)
            && matches!(
                slot.live_status(),
                super::session_slot::SessionLiveStatus::Running
                    | super::session_slot::SessionLiveStatus::WaitingInput
            )
            && slot.backend_id == 0
            && let Some(client) = &self.client
        {
            client.send(AcpCommand::Cancel {
                session_id: session_id.clone(),
            });
        }

        if let Err(err) =
            self.delete_persisted_session(&session_id, is_foreground || in_parallel, in_recent)
        {
            let msg = if self.tool_labels.is_en() {
                format!("Failed to delete session: {err}")
            } else {
                format!("删除会话失败：{err}")
            };
            self.toast(msg, true);
            return;
        }

        self.deleted_sessions.insert(session_id.clone());
        self.recent_sessions.retain(|s| s.session_id != session_id);
        self.parallel_sessions.remove(&session_id);
        if is_foreground {
            self.reset_foreground_to_new_session();
        }
        self.refresh_resume_picker_items();
        if let Some(client) = &self.client {
            client.send(AcpCommand::ListSessions { cwd: None });
        }
        self.sync_wechat_state();
        let msg = if self.tool_labels.is_en() {
            format!("Deleted session #{}", short_id(&session_id))
        } else {
            format!("已删除会话 #{}", short_id(&session_id))
        };
        self.toast(msg, false);
    }

    fn delete_persisted_session(
        &self,
        session_id: &str,
        is_in_memory: bool,
        in_recent: bool,
    ) -> Result<(), String> {
        #[cfg(test)]
        {
            let _ = (session_id, is_in_memory, in_recent);
            Ok(())
        }
        #[cfg(not(test))]
        {
            use std::process::{Command, Stdio};

            let (program, _) =
                crate::worker::parse_command_line(&self.workers.default_acp_cmd);
            let is_agy = std::path::Path::new(&program)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.eq_ignore_ascii_case("agy") || name.eq_ignore_ascii_case("agy.exe")
                });
            if !is_agy {
                return Err("当前 ACP 后端不支持直接删除会话".to_string());
            }
            let output = Command::new(&program)
                .args(["conversations", "clean", "--yes", "--", session_id])
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("无法执行 {program}: {e}"))?;
            if output.status.success() {
                return Ok(());
            }
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let combined = if !stderr.is_empty() { stderr } else { stdout };
            if is_in_memory && !in_recent && combined.to_ascii_lowercase().contains("not found") {
                return Ok(());
            }
            Err(if combined.is_empty() {
                format!("退出码 {}", output.status)
            } else {
                combined
            })
        }
    }

    pub(super) fn open_resume_picker(&mut self) {
        if let Some(client) = &self.client {
            client.send(AcpCommand::ListSessions { cwd: None });
        }
        let items = self.build_resume_items();
        let title = self.tr("会话列表", "Sessions");
        let mut picker = PickerState::new(PickerKind::Resume, title, items, 0);
        picker.scope = ResumeScope::CurrentDir;
        picker.current_cwd = self.cwd.clone();
        if let Some(pos) = picker.filtered().iter().position(|(_, item)| item.active) {
            picker.selected = pos;
        }
        self.picker = Some(picker);
    }

    pub(super) fn open_theme_picker(&mut self) {
        // 1. 每次打开时自动扫描自定义主题目录，保证新增/编辑的 JSON 即刻可见
        let custom_count = theme::reload_custom_themes();
        let cur_id = theme::current_theme_id();
        self.theme_preview_origin = Some((cur_id.clone(), theme::paint_bg()));
        let list = theme::list_themes();
        let items: Vec<PickerItem> = list
            .into_iter()
            .map(|t| {
                let active = t.id.eq_ignore_ascii_case(&cur_id);
                PickerItem::simple(t.id, t.label, t.detail, active)
            })
            .collect();
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        let title = if self.tool_labels.is_en() {
            if custom_count > 0 {
                format!("Select Theme ({custom_count} custom · live preview)")
            } else {
                "Select Theme (live preview · /theme export)".to_string()
            }
        } else if custom_count > 0 {
            format!("选择配色主题（含 {custom_count} 套自定义 · 上下实时预览）")
        } else {
            "选择配色主题（上下实时预览 · /theme export 导出自定义模板）".to_string()
        };
        self.picker = Some(PickerState::new(PickerKind::Theme, title, items, selected));
    }

    pub(super) fn open_status_picker(&mut self) {
        use crate::transcript::format_short;
        let is_en = self.tool_labels.is_en();
        let used = self.transcript.context_used;
        let win = self.transcript.context_window;
        let pct = if win > 0 {
            (used as f64 / win as f64) * 100.0
        } else {
            0.0
        };
        let denom = self.transcript.total_input + self.transcript.total_cached_read;
        let hit = (self.transcript.total_cached_read * 100)
            .checked_div(denom)
            .unwrap_or(0);
        let sid = self
            .transcript
            .session_id
            .as_deref()
            .unwrap_or(if is_en { "Disconnected" } else { "未连接" })
            .to_string();

        let used_prefix = if self.transcript.context_estimated {
            "~"
        } else {
            ""
        };
        let items = vec![
            PickerItem::simple(
                "compact",
                self.tr("压缩上下文 (/compact)", "Compact Context (/compact)"),
                if is_en {
                    format!(
                        "{used_prefix}{}/{} ({:.1}%) · Press Enter to compact context",
                        format_short(used),
                        format_short(win),
                        pct
                    )
                } else {
                    format!(
                        "当前 {used_prefix}{}/{} ({:.1}%) · 回车立即压缩释放上下文",
                        format_short(used),
                        format_short(win),
                        pct
                    )
                },
                true,
            ),
            PickerItem::simple(
                "model",
                if is_en {
                    format!("Switch Model ({})", self.model_label())
                } else {
                    format!("切换模型（当前 {}）", self.model_label())
                },
                if is_en {
                    format!(
                        "In {} · Out {} · Cache hit {}%",
                        format_short(self.transcript.total_input),
                        format_short(self.transcript.total_output),
                        hit
                    )
                } else {
                    format!(
                        "累计 输入 {} · 输出 {} · 缓存命中 {}%",
                        format_short(self.transcript.total_input),
                        format_short(self.transcript.total_output),
                        hit
                    )
                },
                false,
            ),
            PickerItem::simple(
                "copy_id",
                self.tr("复制完整会话 ID", "Copy Full Session ID"),
                sid,
                false,
            ),
        ];
        self.picker = Some(PickerState::new(
            PickerKind::Status,
            self.tr("上下文与会话状态", "Context & Session Status"),
            items,
            0,
        ));
    }

    /// 打开界面语言与工具描述风格选择弹窗（English vs 中文）。
    pub(super) fn open_tool_labels_picker(&mut self) {
        let items = vec![
            PickerItem::simple(
                ToolLabelStyle::Semantic.id(),
                ToolLabelStyle::Semantic.label(),
                "English UI · Ran / Running · Read / Reading · Edited · Explored",
                self.tool_labels == ToolLabelStyle::Semantic,
            ),
            PickerItem::simple(
                ToolLabelStyle::Zh.id(),
                ToolLabelStyle::Zh.label(),
                "中文界面 · 执行 · 读取 · 编辑 · 搜索 · 探索",
                self.tool_labels == ToolLabelStyle::Zh,
            ),
        ];
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        self.picker = Some(PickerState::new(
            PickerKind::ToolLabels,
            self.tr("界面与工具语言 (/tools)", "UI & Tool Language (/tools)"),
            items,
            selected,
        ));
    }

    /// 打开思考块展示形态选择弹窗（单行收起 / 末尾 3 行预览 / 展开全部）。
    pub(super) fn open_thought_picker(&mut self) {
        let cur = self.transcript.default_thought_display;
        let items = vec![
            PickerItem::simple(
                "compact",
                self.tr("单行收起 (compact)", "Compact (1-line summary)"),
                self.tr(
                    "思考块默认折叠为单行摘要，点击可展开查看",
                    "Collapse thoughts to a single summary line by default",
                ),
                self.thought_compact || cur == crate::transcript::ThoughtDisplay::Collapsed,
            ),
            PickerItem::simple(
                "preview",
                self.tr("末尾 3 行预览 (preview·默认)", "Preview (last 3 lines · default)"),
                self.tr(
                    "流式与完成后默认展示末尾 3 行思考，上方可步进展开",
                    "Show the last 3 lines of thought with step-expand above",
                ),
                !self.thought_compact && cur == crate::transcript::ThoughtDisplay::Preview,
            ),
            PickerItem::simple(
                "expanded",
                self.tr("展开全部 (expanded)", "Expanded (full text)"),
                self.tr("完整展示全部思考正文", "Show full thought text"),
                !self.thought_compact && cur == crate::transcript::ThoughtDisplay::Expanded,
            ),
        ];
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        self.picker = Some(PickerState::new(
            PickerKind::ThoughtDisplay,
            self.tr("思考展示形态 (/thought)", "Thought Display (/thought)"),
            items,
            selected,
        ));
    }

    /// 打开待办 Todos 展示形态选择弹窗（默认单行收起 vs 展开清单）。
    pub(super) fn open_todos_picker(&mut self) {
        let items = vec![
            PickerItem::simple(
                "compact",
                self.tr("单行收起 (compact·默认)", "Compact (1-line · default)"),
                self.tr(
                    "时间线与底部停靠待办条默认收为单行摘要",
                    "Collapse timeline and docked Todos bar to a single line",
                ),
                self.todos_compact,
            ),
            PickerItem::simple(
                "expand",
                self.tr("展开清单 (expand)", "Expanded (full checklist)"),
                self.tr(
                    "时间线与底部停靠待办条默认展开步骤列表与实时进度",
                    "Expand step checklist and progress by default",
                ),
                !self.todos_compact,
            ),
        ];
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        self.picker = Some(PickerState::new(
            PickerKind::TodosDisplay,
            self.tr("待办 Todos 展示形态 (/todos)", "Todos Display (/todos)"),
            items,
            selected,
        ));
    }

    /// 打开用户消息跳转弹窗（列出当前会话全部用户消息并支持搜索定位）。
    pub(super) fn open_user_messages_picker(&mut self) {
        let prompts: Vec<(u64, String)> = self
            .transcript
            .user_prompts(usize::MAX)
            .into_iter()
            .filter(|(_, text)| !text.is_empty())
            .collect();
        if prompts.is_empty() {
            self.toast(
                self.tr("当前会话暂无用户消息", "No user messages in this session"),
                false,
            );
            return;
        }
        // 标记当前视口顶部附近对应的用户消息为活跃项
        let active_eid = if self.auto_follow {
            prompts.last().map(|(id, _)| *id)
        } else {
            prompts
                .iter()
                .rev()
                .find(|(id, _)| {
                    self.last_hits
                        .entry_starts
                        .get(id)
                        .is_some_and(|&start| start <= self.scroll)
                })
                .map(|(id, _)| *id)
                .or_else(|| prompts.first().map(|(id, _)| *id))
        };
        let total = prompts.len();
        let items: Vec<PickerItem> = prompts
            .into_iter()
            .enumerate()
            .rev()
            .map(|(idx, (eid, text))| {
                let mut item = PickerItem::simple(
                    eid.to_string(),
                    text,
                    format!("#{} / {}", idx + 1, total),
                    active_eid == Some(eid),
                );
                item.meta = format!("#{}", idx + 1);
                item
            })
            .collect();
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        let title = match self.tool_labels {
            ToolLabelStyle::Zh => "跳转用户消息",
            ToolLabelStyle::Semantic => "Jump to User Message",
        };
        self.picker = Some(PickerState::new(
            PickerKind::UserMessages,
            title,
            items,
            selected,
        ));
    }

    /// 打开微信接入控制弹窗（当前会话按需接入、启动默认策略、扫码登录二维码、注销凭证）。
    pub(super) fn open_wechat_picker(&mut self) {
        let state_label = self.wechat.state.label();
        let session_toggle_label = if self.wechat.enabled {
            "当前会话断开微信守护"
        } else {
            "当前会话接入微信守护（异步连接或拉起）"
        };
        let default_toggle_label = if self.wechat.persisted_enabled {
            "启动默认自动接入：已开启（点击改为按需手动）"
        } else {
            "启动默认自动接入：已关闭（点击改为启动自动接入）"
        };
        let items = vec![
            PickerItem::simple(
                "session_toggle",
                session_toggle_label,
                format!("当前状态：{state_label}（未接入的会话不参与微信路由）"),
                self.wechat.enabled,
            ),
            PickerItem::simple(
                "default_toggle",
                default_toggle_label,
                "配置新启动 agy-tui 是否自动接入；也可通过 --wechat / --no-wechat 按次覆盖",
                self.wechat.persisted_enabled,
            ),
            PickerItem::simple(
                "login",
                "扫码登录 / 刷新微信二维码",
                "在终端弹窗渲染二维码接入微信；微信端支持 /help、/model、/new、/ws、/resume、/ls、/use",
                false,
            ),
            PickerItem::simple(
                "logout",
                "退出登录并清除微信凭证",
                "断开当前会话并删除本地 account.json / context.json",
                false,
            ),
        ];
        self.picker = Some(PickerState::new(
            PickerKind::Wechat,
            format!("微信接入 (/wechat) · {state_label}"),
            items,
            0,
        ));
    }

    /// 打开命令面板（`Ctrl+P`）：汇总本地内置命令与 ACP 后端斜杠命令，支持模糊检索并回车执行。
    pub(super) fn open_command_palette(&mut self) {
        let mut seen = std::collections::HashSet::new();
        let mut items = Vec::new();
        for &(name, desc) in super::local_commands(self.tool_labels) {
            if seen.insert(name.to_ascii_lowercase()) {
                items.push(PickerItem::simple(name, format!("/{name}"), desc, false));
            }
        }
        let remote_cmds = self.effective_remote_commands();
        for cmd in remote_cmds.iter() {
            let name = cmd.name.trim().trim_start_matches('/');
            if name.is_empty() || !seen.insert(name.to_ascii_lowercase()) {
                continue;
            }
            items.push(PickerItem::simple(
                name,
                format!("/{name}"),
                cmd.description.clone(),
                false,
            ));
        }
        self.picker = Some(PickerState::new(
            PickerKind::Commands,
            self.tr("命令面板 (Ctrl+P)", "Command Palette (Ctrl+P)"),
            items,
            0,
        ));
    }

    pub(super) fn open_help_picker(&mut self) {
        let rows: &[(&str, &str)] = if self.tool_labels.is_en() {
            &[
                ("Ctrl+N (Leader)", "Prefix: q quit · m model · l clear/next worker · h/j/k workers"),
                ("Ctrl+P", "Open command palette (fuzzy search all / commands)"),
                ("Ctrl+U / Ctrl+D", "Scroll up / down 1/4 page (PgUp/PgDn disabled)"),
                ("Home / End", "Scroll to top / bottom and resume auto-follow"),
                ("Alt+K / Alt+J / Alt+U", "Jump to previous / next / last user message"),
                ("Alt+B/F · Ctrl/Alt+←/→", "Move cursor left / right by word"),
                ("Enter / Shift+Enter", "Send message / newline (also Ctrl/Alt+Enter, Ctrl+J)"),
                ("Ctrl+K / Delete", "Delete to end of line / delete forward"),
                ("Ctrl+A / Ctrl+E", "Move cursor to start / end of input"),
                ("Ctrl+G (Alt+G)", "Edit input in $EDITOR"),
                ("Ctrl+O", "Expand / collapse all thoughts, diffs, and tool details"),
                ("Ctrl+S / ↑(empty)", "Send immediately (steer) / recall queued message"),
                ("Ctrl+V / Alt+V / Drop", "Paste image or large text (collapsed as atomic chip)"),
                ("Shift + Tab", "Cycle execution mode (default / accept-edits / plan)"),
                ("Ctrl + B / Ctrl + T", "Toggle sidebar / toggle docked Todos"),
                ("Ctrl+C / Esc", "Cancel generation / close overlay / clear input"),
                ("/model · /effort · /mode", "Switch model, reasoning effort, execution mode"),
                ("/session · /new · /usage", "Switch or Ctrl+D×2 delete session / new / refresh quota"),
                ("/theme · /bg · /tools", "Switch theme / background fill / UI language (en/zh)"),
                ("/wechat · /copy · /mouse", "WeChat bridge / copy reply / toggle mouse capture"),
            ]
        } else {
            &[
                ("Ctrl+N (Leader)", "前缀键：q 退出 · m 模型 · l 清空输入/下个会话 · h/j/k 切会话"),
                ("Ctrl+P", "打开命令面板（支持模糊过滤执行全部 / 命令）"),
                ("Ctrl+U / Ctrl+D", "正文 1/4 页向上 / 向下滚动（已禁用 PgUp/PgDn）"),
                ("Home / End", "滚回对话顶部 / 滚到底部并恢复自动跟随"),
                ("Alt+K / Alt+J / Alt+U", "跳到上一条 / 下一条 / 最后一条用户消息"),
                ("Alt+B/F · Ctrl/Alt+←/→", "输入框按词向左 / 向右移动光标"),
                ("Enter / Shift+Enter", "发送消息 / 输入换行（亦支持 Ctrl+Enter、Alt+Enter、Ctrl+J）"),
                ("Ctrl+K / Delete", "删到行尾 / 向后删除字符"),
                ("Ctrl+A / Ctrl+E", "光标移至输入框最开头 / 最末尾"),
                ("Ctrl+G (Alt+G)", "用 $EDITOR 打开输入框正文，保存退出后替换"),
                ("Ctrl+O", "展开 / 折叠全部思考过程与长 Diff / 工具详情"),
                ("Ctrl+S / ↑(空输入框)", "运行中立即并发插话发送（或发出队首） / 撤回排队消息到输入框"),
                ("Ctrl+V / Alt+V / 拖拽", "粘贴截图/图片或大段文本（自动折叠为原子块，退格一键删除）"),
                ("Shift + Tab", "循环切换执行模式 (default / accept-edits / plan)"),
                ("Ctrl + B / Ctrl + T", "显示或隐藏右侧边栏 / 展开或收起待办 Todos"),
                ("Ctrl+C / Esc", "中断当前生成 / 关闭浮层 / 清空输入框"),
                ("/model · /effort · /mode", "交互式切换模型、思考等级、执行模式"),
                ("/session · /new · /usage", "切换或双击 Ctrl+D 删除当前目录会话 / 新建 / 刷新配额"),
                ("/theme · /bg · /tools", "切换配色主题 / 透明背景 / 中英文界面风格 (en/zh)"),
                ("/wechat · /copy · /mouse", "微信桥接 / 复制回答原文 / 开关鼠标捕获"),
            ]
        };
        let items = rows
            .iter()
            .map(|(k, v)| PickerItem::simple(*k, format!("{k:<24}"), *v, false))
            .collect();
        self.picker = Some(PickerState::new(
            PickerKind::Help,
            self.tr("agy-tui 快捷键与命令帮助", "agy-tui Keybindings & Commands"),
            items,
            0,
        ));
    }

}
