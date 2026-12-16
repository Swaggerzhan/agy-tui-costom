//! 运行中用户输入的消息队列与并发插话（steer）调度逻辑。

use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::acp::{AcpCommand, ImagePayload, TurnUsage};
use crate::transcript::ImageChip;
use crate::ui::overlay::{PickerItem, PickerKind, PickerState};

use super::{App, PendingImage};

/// Agent 运行期间新提交消息的处理策略。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QueuedMode {
    /// 先进入本地待发队列，等待当前回合结束后自动发送
    #[default]
    Queue,
    /// 不阻塞等待，直接并发发出 Prompt（由支持 steer 的后端中途融合）
    SendImmediately,
}

impl QueuedMode {
    /// 返回用于选择器展示的完整标签（随中英文风格切换）。
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        self.label_styled(crate::ui::rows::ToolLabelStyle::Zh)
    }

    pub fn label_styled(self, style: crate::ui::rows::ToolLabelStyle) -> &'static str {
        match self {
            Self::Queue => style.pick("排队等待 (queue)", "Queue (wait)"),
            Self::SendImmediately => style.pick("即时插话 (steer)", "Steer (send now)"),
        }
    }

    /// 返回用于底栏紧凑徽标的简短标签（随中英文风格切换）。
    #[allow(dead_code)]
    pub fn short_label(self) -> &'static str {
        self.short_label_styled(crate::ui::rows::ToolLabelStyle::Zh)
    }

    pub fn short_label_styled(self, style: crate::ui::rows::ToolLabelStyle) -> &'static str {
        match self {
            Self::Queue => style.pick("排队", "Queue"),
            Self::SendImmediately => style.pick("即时插话", "Steer"),
        }
    }

    /// 解析 `/queue` 命令参数。
    ///
    /// 参数:
    /// - `raw`: 用户传入的子参数
    ///
    /// 返回:
    /// - 匹配时返回目标 `QueuedMode`，无法识别返回 `None`
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "queue" | "q" | "wait" | "排队" => Some(Self::Queue),
            "steer" | "immediate" | "send-immediately" | "now" | "插话" | "即时" => {
                Some(Self::SendImmediately)
            }
            _ => None,
        }
    }
}

/// 一条已提交但等待发出或在途并发发送的用户消息。
#[derive(Debug, Clone)]
pub struct QueuedMessage {
    pub text: String,
    pub images: Vec<PendingImage>,
    /// 并发插话被后端拒绝并回退队列后若已插入记录，不再重复写入一条用户气泡
    pub already_displayed: bool,
}

impl QueuedMessage {
    /// 生成单行队列预览文本（折叠换行并在仅附带图片时展示数量占位）。
    ///
    /// 返回:
    /// - 单行紧凑摘要文本
    pub fn preview(&self) -> String {
        let single_line: String = self
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if single_line.is_empty() && !self.images.is_empty() {
            return format!("[图片 x{}]", self.images.len());
        }
        single_line
    }
}

/// 判断一条待发提示词是否为 `/compact` 上下文压缩命令（支持 `/compact` 及 `/compact <说明>`）。
pub(crate) fn is_compact_prompt(text: &str) -> bool {
    let Some(rest) = text.trim().strip_prefix('/') else {
        return false;
    };
    rest.split_whitespace()
        .next()
        .is_some_and(|cmd| cmd.eq_ignore_ascii_case("compact"))
}

/// `/compact` 结束后异步补读本地 `CHECKPOINT` 日志的轮询间隔与最大等待时长。
pub(crate) const COMPACT_SUMMARY_POLL_INTERVAL: Duration = Duration::from_millis(100);
pub(crate) const COMPACT_SUMMARY_POLL_TIMEOUT: Duration = Duration::from_secs(3);

/// 记录发送 `/compact` 前 `transcript_full.jsonl` 与 `transcript.jsonl` 各自的字节偏移，
/// 避免把全量日志的大偏移错用到精简日志上导致回退归零读出历史旧摘要。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CompactLogOffsets {
    pub full_offset: u64,
    pub compact_offset: u64,
}

/// 跟踪一次 `/compact` 回合结束时尚未落盘的 `CHECKPOINT` 摘要，在短窗口内异步补齐正文。
#[derive(Debug, Clone)]
pub(crate) struct PendingCompactSummary {
    pub session_id: String,
    pub entry_id: u64,
    pub header: String,
    pub offsets: CompactLogOffsets,
    pub started_at: Instant,
    pub next_poll_at: Instant,
}

/// 查询本地 `agy` 会话日志当前字节偏移（仅在发送 `/compact` 前只读 `stat` 打点）。
pub(crate) fn compact_log_offsets_for_session(
    brain_root: Option<&Path>,
    session_id: &str,
) -> CompactLogOffsets {
    let Some(root) = brain_root else {
        return CompactLogOffsets::default();
    };
    let full_offset = crate::paths::agy_transcript_full_path(root, session_id)
        .and_then(|p| std::fs::metadata(p).ok())
        .map_or(0, |m| m.len());
    let compact_offset = crate::paths::agy_transcript_path(root, session_id)
        .and_then(|p| std::fs::metadata(p).ok())
        .map_or(0, |m| m.len());
    CompactLogOffsets {
        full_offset,
        compact_offset,
    }
}

/// 从 `agy` `CHECKPOINT` 原始正文提取结构化压缩摘要 Markdown（优先截取 `<summary>...</summary>` 正文）。
pub(crate) fn extract_compact_summary_markdown(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(start) = trimmed.find("<summary>") {
        let after_open = &trimmed[start + "<summary>".len()..];
        let body = match after_open.find("</summary>") {
            Some(end) => &after_open[..end],
            None => after_open,
        };
        let cleaned = body.trim();
        if !cleaned.is_empty() {
            return cleaned.to_string();
        }
    }
    trimmed.to_string()
}

/// 从 `USER_INPUT` 记录的 `content` 字段提取 `<USER_REQUEST>...</USER_REQUEST>` 用户原话。
fn extract_user_request_text(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(start) = trimmed.find("<USER_REQUEST>") {
        let after_open = &trimmed[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after_open.find("</USER_REQUEST>") {
            return after_open[..end].trim();
        }
        return after_open.trim();
    }
    trimmed
}

/// 判断一条 `CHECKPOINT` 记录是否已进入终态（过滤尚未写完的 `RUNNING` / `PENDING` 记录）。
fn is_checkpoint_final(val: &serde_json::Value) -> bool {
    val.get("status")
        .and_then(serde_json::Value::as_str)
        .is_none_or(|st| {
            !st.eq_ignore_ascii_case("RUNNING") && !st.eq_ignore_ascii_case("PENDING")
        })
}

/// 从单个 JSONL 日志文件的指定字节偏移之后提取最新一条已完成的 `CHECKPOINT` 摘要。
fn read_compact_summary_from_file(path: &Path, pre_offset: u64) -> Option<String> {
    use std::io::{BufRead, BufReader, Seek, SeekFrom};

    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().map_or(0, |m| m.len());
    let start = if pre_offset <= len { pre_offset } else { 0 };
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut latest: Option<String> = None;
    while let Ok(n) = reader.read_line(&mut line) {
        if n == 0 {
            break;
        }
        if line.contains("\"CHECKPOINT\"")
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&line)
            && val.get("type").and_then(serde_json::Value::as_str) == Some("CHECKPOINT")
            && is_checkpoint_final(&val)
            && let Some(content) = val.get("content").and_then(serde_json::Value::as_str)
        {
            let extracted = extract_compact_summary_markdown(content);
            if !extracted.is_empty() {
                latest = Some(extracted);
            }
        }
        line.clear();
    }
    latest
}

/// 从本地 `agy` 只读会话日志中读取 `/compact` 本轮新追加的 `CHECKPOINT` 压缩摘要。
///
/// 优先使用 `transcript_full.jsonl`（未截断正文）；仅当 `allow_compact_fallback` 为 `true`
/// 或全量日志文件本身不存在时，才使用 `transcript.jsonl` 及其独立偏移回退。
pub(crate) fn read_compact_summary_after(
    brain_root: Option<&Path>,
    session_id: &str,
    offsets: CompactLogOffsets,
    allow_compact_fallback: bool,
) -> Option<String> {
    let root = brain_root?;
    let full_path = crate::paths::agy_transcript_full_path(root, session_id);
    let full_exists = full_path.as_ref().is_some_and(|p| p.exists());
    if let Some(path) = full_path
        && full_exists
        && let Some(summary) = read_compact_summary_from_file(&path, offsets.full_offset)
    {
        return Some(summary);
    }
    if (allow_compact_fallback || !full_exists)
        && let Some(path) = crate::paths::agy_transcript_path(root, session_id)
        && let Some(summary) = read_compact_summary_from_file(&path, offsets.compact_offset)
    {
        return Some(summary);
    }
    None
}

/// 按时间顺序从本地会话日志提取每一次 `/compact` 用户指令对应的 `CHECKPOINT` 摘要（中断未产出时记为 `None`）。
fn read_compact_turn_summaries(brain_root: Option<&Path>, session_id: &str) -> Vec<Option<String>> {
    use std::io::{BufRead, BufReader};

    let Some(root) = brain_root else {
        return Vec::new();
    };
    let path = crate::paths::agy_transcript_full_path(root, session_id)
        .filter(|p| p.exists())
        .or_else(|| crate::paths::agy_transcript_path(root, session_id));
    let Some(path) = path else {
        return Vec::new();
    };
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut pending_compact = false;
    let mut results: Vec<Option<String>> = Vec::new();
    while let Ok(n) = reader.read_line(&mut line) {
        if n == 0 {
            break;
        }
        if (line.contains("\"USER_INPUT\"") || line.contains("\"CHECKPOINT\""))
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&line)
        {
            match val.get("type").and_then(serde_json::Value::as_str) {
                Some("USER_INPUT") => {
                    if pending_compact {
                        results.push(None);
                    }
                    let req = val
                        .get("content")
                        .and_then(serde_json::Value::as_str)
                        .map(extract_user_request_text)
                        .unwrap_or("");
                    pending_compact = is_compact_prompt(req);
                }
                Some("CHECKPOINT") if pending_compact && is_checkpoint_final(&val) => {
                    let extracted = val
                        .get("content")
                        .and_then(serde_json::Value::as_str)
                        .map(extract_compact_summary_markdown)
                        .filter(|s| !s.is_empty());
                    results.push(extracted);
                    pending_compact = false;
                }
                _ => {}
            }
        }
        line.clear();
    }
    if pending_compact {
        results.push(None);
    }
    results
}

/// 恢复历史会话（`session/load`）后，为未携带助手回复的 `/compact` 回合回填本地 `CHECKPOINT` 压缩摘要。
pub(crate) fn backfill_compact_summaries_on_load(
    transcript: &mut crate::transcript::Transcript,
    brain_root: Option<&Path>,
    session_id: &str,
    lang: crate::ui::rows::ToolLabelStyle,
) -> bool {
    let compact_user_indices: Vec<usize> = transcript
        .entries
        .iter()
        .enumerate()
        .filter_map(|(idx, e)| {
            (matches!(e.kind, crate::transcript::EntryKind::User { .. })
                && is_compact_prompt(&e.text))
            .then_some(idx)
        })
        .collect();
    if compact_user_indices.is_empty() {
        return false;
    }

    let log_results = read_compact_turn_summaries(brain_root, session_id);
    if log_results.is_empty() {
        return false;
    }

    // 后端历史回放若截断早期回合，则按尾部对齐最近几次 `/compact`
    let aligned: Vec<(usize, Option<&String>)> = if log_results.len() >= compact_user_indices.len()
    {
        let start = log_results.len() - compact_user_indices.len();
        compact_user_indices
            .iter()
            .copied()
            .zip(log_results[start..].iter().map(Option::as_ref))
            .collect()
    } else {
        compact_user_indices
            .iter()
            .copied()
            .zip(log_results.iter().map(Option::as_ref))
            .collect()
    };

    let header = if lang.is_en() {
        "**Context compacted**"
    } else {
        "**上下文已压缩**"
    };
    let mut inserted = false;
    for (user_idx, summary) in aligned.into_iter().rev() {
        let Some(body) = summary else {
            continue;
        };
        let turn_end = transcript.entries[user_idx + 1..]
            .iter()
            .position(|e| matches!(e.kind, crate::transcript::EntryKind::User { .. }))
            .map_or(transcript.entries.len(), |rel| user_idx + 1 + rel);
        let has_reply = transcript.entries[user_idx + 1..turn_end].iter().any(|e| {
            matches!(e.kind, crate::transcript::EntryKind::Assistant { .. })
                && !e.text.trim().is_empty()
        });
        if has_reply {
            continue;
        }
        transcript.insert_assistant_at(turn_end, format!("{header}\n\n{body}"));
        inserted = true;
    }
    inserted
}

/// 当 `/compact` 结束且后端未流式返回文本时，将压缩结果与 `CHECKPOINT` 摘要渲染到对话时间线；
/// 若 `agy` 尚未将 `CHECKPOINT` 刷盘，则返回短窗口异步补读任务供定时器继续拉取。
pub(crate) fn attach_compact_result_to_transcript(
    transcript: &mut crate::transcript::Transcript,
    brain_root: Option<&Path>,
    session_id: Option<&str>,
    offsets: CompactLogOffsets,
    range: Option<(u64, u64)>,
    lang: crate::ui::rows::ToolLabelStyle,
) -> Option<PendingCompactSummary> {
    let has_reply = transcript
        .entries
        .iter()
        .rev()
        .take_while(|e| !matches!(e.kind, crate::transcript::EntryKind::User { .. }))
        .any(|e| {
            matches!(e.kind, crate::transcript::EntryKind::Assistant { .. })
                && !e.text.trim().is_empty()
        });
    if has_reply {
        return None;
    }

    let summary =
        session_id.and_then(|sid| read_compact_summary_after(brain_root, sid, offsets, false));
    let prefix = if transcript.context_estimated { "~" } else { "" };
    let header = match range {
        Some((before, after)) if before > 0 => {
            let b = crate::transcript::format_short(before);
            let a = crate::transcript::format_short(after);
            if lang.is_en() {
                format!("**Context compacted** (`{b} → {prefix}{a}`)")
            } else {
                format!("**上下文已压缩**（`{b} → {prefix}{a}`）")
            }
        }
        Some((_, after)) => {
            let a = crate::transcript::format_short(after);
            if lang.is_en() {
                format!("**Context compacted** (`{prefix}{a}`)")
            } else {
                format!("**上下文已压缩**（`{prefix}{a}`）")
            }
        }
        None => {
            if lang.is_en() {
                "**Context compacted**".to_string()
            } else {
                "**上下文已压缩**".to_string()
            }
        }
    };
    // 若末尾残留仅空白的未封口助手条目，先清空白再写入，避免头部多出空行
    if let Some(last) = transcript.entries.last_mut()
        && matches!(last.kind, crate::transcript::EntryKind::Assistant { done_line: None })
        && last.text.trim().is_empty()
    {
        last.text.clear();
    }
    let reply = match &summary {
        Some(body) => format!("{header}\n\n{body}"),
        None => header.clone(),
    };
    transcript.append_assistant(&reply);

    if summary.is_none()
        && brain_root.is_some()
        && let Some(sid) = session_id
        && let Some(entry_id) = transcript.entries.last().map(|e| e.id)
    {
        let now = Instant::now();
        return Some(PendingCompactSummary {
            session_id: sid.to_string(),
            entry_id,
            header,
            offsets,
            started_at: now,
            next_poll_at: now + COMPACT_SUMMARY_POLL_INTERVAL,
        });
    }
    None
}

/// 推进一次 `/compact` 压缩摘要的延迟补读，命中后原地回填正文并自动清除等待状态。
pub(crate) fn poll_pending_compact_summary(
    pending: &mut Option<PendingCompactSummary>,
    transcript: &mut crate::transcript::Transcript,
    brain_root: Option<&Path>,
    now: Instant,
) -> bool {
    let Some(task) = pending.as_mut() else {
        return false;
    };
    if now < task.next_poll_at {
        return false;
    }
    let timed_out = now.saturating_duration_since(task.started_at) >= COMPACT_SUMMARY_POLL_TIMEOUT;
    if let Some(body) =
        read_compact_summary_after(brain_root, &task.session_id, task.offsets, timed_out)
    {
        let entry_id = task.entry_id;
        let updated_text = format!("{}\n\n{body}", task.header);
        *pending = None;
        if let Some(entry) = transcript.entries.iter_mut().rev().find(|e| e.id == entry_id) {
            entry.text = updated_text;
            return true;
        }
        return false;
    }
    if timed_out {
        *pending = None;
        return false;
    }
    task.next_poll_at = now + COMPACT_SUMMARY_POLL_INTERVAL;
    false
}

/// 跟踪单个已发往 ACP 后端但尚未返回响应的 Prompt 请求。
#[derive(Debug, Clone)]
pub struct InFlightPrompt {
    pub id: u64,
    pub message: QueuedMessage,
    pub user_entry_id: Option<u64>,
    pub was_concurrent: bool,
    pub is_compact: bool,
    pub pre_compact_context: u64,
    pub(crate) pre_compact_log_offsets: CompactLogOffsets,
}

impl App {
    /// 组装一条标准待发/插话消息的展示文案与图片元信息。
    pub(super) fn build_prompt_payloads(
        msg: &QueuedMessage,
    ) -> (String, Vec<ImageChip>, Vec<ImagePayload>) {
        let trimmed = msg.text.trim();
        let display_text = if trimmed.is_empty() {
            msg.images
                .iter()
                .map(|a| a.label.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            msg.text.clone()
        };
        let chips = msg
            .images
            .iter()
            .map(|a| ImageChip {
                label: a.label.clone(),
                path: a
                    .image
                    .path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
                mime_type: Some(a.image.mime_type.clone()),
                base64_data: Some(a.image.base64_data.clone()),
                expanded: true,
            })
            .collect();
        let payloads = msg
            .images
            .iter()
            .map(|a| ImagePayload {
                mime_type: a.image.mime_type.clone(),
                base64_data: a.image.base64_data.clone(),
            })
            .collect();
        (display_text, chips, payloads)
    }

    /// 立即向 ACP 后端分发一条消息（支持空闲直发与生成期并发插话）。
    ///
    /// 参数:
    /// - `msg`: 待发送的消息载荷（含文本与附加图片）
    pub(super) fn dispatch_prompt(&mut self, msg: QueuedMessage) {
        if self.active_worker.as_ref().is_some_and(|w| w.closed) {
            self.toast("该 Worker 已关闭，无法继续发送消息", true);
            return;
        }
        let Some(sid) = self.transcript.session_id.clone() else {
            self.queued_messages.push_front(msg);
            self.toast(
                self.tr(
                    "ACP 会话尚未就绪，消息已暂存队列",
                    "ACP session not ready, message queued",
                ),
                true,
            );
            return;
        };

        // 1. 构建用户可见文本、图片标签与协议二进制载荷，并透明转译 #skill 引用
        let (display_text, chips, payloads) = Self::build_prompt_payloads(&msg);
        let prompt_text = if msg.text.contains('#') {
            let skills = self.completion_cache.skills_for(&self.cwd);
            crate::completion::rewrite_skill_mentions(&msg.text, skills, &self.available_commands)
        } else {
            msg.text.clone()
        };

        // 2. 非并发新回合前闭合遗留异步续答并重置回合计时；并发插话保持现有回合计时
        let was_concurrent = !self.in_flight_prompts.is_empty();
        if !was_concurrent {
            self.finish_async_turn();
            self.transcript.begin_turn();
        }

        // 3. 写入对话用户消息记录（拒绝回滚保留条目时不重复追加）
        let user_entry_id = if msg.already_displayed {
            None
        } else {
            self.transcript.push_user(display_text, chips);
            self.transcript.entries.last().map(|e| e.id)
        };

        self.auto_follow = true;
        if self.active_client().is_some() {
            // 4. 登记在途 Prompt 编号并发送到当前前台会话绑定的 ACP 后端
            let prompt_id = self.next_prompt_id;
            self.next_prompt_id = self.next_prompt_id.wrapping_add(1).max(1);
            let is_compact = is_compact_prompt(&prompt_text);
            let pre_compact_context = self.transcript.context_used;
            let pre_compact_log_offsets = if is_compact {
                compact_log_offsets_for_session(self.subagents.local_root(), &sid)
            } else {
                CompactLogOffsets::default()
            };
            self.in_flight_prompts.push(InFlightPrompt {
                id: prompt_id,
                message: msg,
                user_entry_id,
                was_concurrent,
                is_compact,
                pre_compact_context,
                pre_compact_log_offsets,
            });
            self.busy = true;
            self.sync_wechat_state();
            if let Some(client) = self.active_client() {
                client.send(AcpCommand::Prompt {
                    prompt_id,
                    session_id: sid,
                    text: prompt_text,
                    images: payloads,
                });
            }
            if was_concurrent {
                self.toast(
                    self.tr(
                        "已并发插话发送，等待 Agent 融合处理",
                        "Sent immediately (steer), waiting for agent",
                    ),
                    false,
                );
            }
        } else {
            self.busy = false;
            self.transcript
                .push_notice("当前为 --demo 离线预览模式，去掉 --demo 即可连接 agy acp", false);
        }
    }

    /// 将当前消息加入本地待发队列尾部并给出提示。
    ///
    /// 参数:
    /// - `msg`: 待排队的消息
    pub(super) fn enqueue_message(&mut self, msg: QueuedMessage) {
        self.queued_messages.push_back(msg);
        let count = self.queued_messages.len();
        let toast_msg = if self.tool_labels.is_en() {
            format!("Queued (#{count} · Ctrl+S steer · ↑ recall)")
        } else {
            format!("已加入待发队列（第 {count} 条 · Ctrl+S 立即插话 · ↑ 撤回）")
        };
        self.toast(toast_msg, false);
    }

    /// 当处于纯空闲且无异步续答时，自动出队发送下一条排队消息。
    pub(super) fn flush_next_queued_message(&mut self) {
        if self.busy || self.async_turn_last_event.is_some() || self.transcript.session_id.is_none()
        {
            return;
        }
        if let Some(next) = self.queued_messages.pop_front() {
            self.dispatch_prompt(next);
        }
    }

    /// 立即出队发送队首消息（运行期按并发插话发出，空闲期直接发送）。
    ///
    /// 返回:
    /// - 队列非空并成功触发发送返回 `true`，队列为空返回 `false`
    pub(super) fn send_queued_head_immediately(&mut self) -> bool {
        let Some(next) = self.queued_messages.pop_front() else {
            return false;
        };
        self.dispatch_prompt(next);
        true
    }

    /// 将最近加入队列的一条消息撤回至输入框，便于继续修改。
    ///
    /// 返回:
    /// - 成功撤回返回 `true`，队列为空返回 `false`
    pub(super) fn recall_last_queued_to_editor(&mut self) -> bool {
        let Some(last) = self.queued_messages.pop_back() else {
            return false;
        };
        let markers: Vec<String> = last.images.iter().map(|img| img.label.clone()).collect();
        let restored = if last.text.trim().is_empty() && !markers.is_empty() {
            markers.join(" ")
        } else {
            last.text
        };
        self.editor.replace_from_external(restored, &markers);
        self.pending_images = last.images;
        self.toast(
            self.tr("已将排队消息撤回至输入框", "Recalled queued message to input"),
            false,
        );
        true
    }

    /// 清空当前全部待发送排队消息。
    ///
    /// 返回:
    /// - 清理的消息条数
    pub(super) fn clear_queued_messages(&mut self) -> usize {
        let count = self.queued_messages.len();
        self.queued_messages.clear();
        count
    }

    /// 切换运行中默认发送模式并持久化到偏好设置。
    ///
    /// 参数:
    /// - `mode`: 目标队列/插话模式
    pub(super) fn set_queued_mode(&mut self, mode: QueuedMode) {
        self.queued_mode = mode;
        self.save_prefs();
        let msg = if self.tool_labels.is_en() {
            format!("Send mode switched to: {}", mode.label_styled(self.tool_labels))
        } else {
            format!("运行中发送模式已切换为：{}", mode.label_styled(self.tool_labels))
        };
        self.toast(msg, false);
    }

    /// 处理某个 `session/prompt` 正常结束响应，仅在全部在途请求收尾后闭合回合与自动出队。
    pub(super) fn handle_prompt_finished(
        &mut self,
        prompt_id: u64,
        stop_reason: String,
        usage: Option<TurnUsage>,
    ) {
        // 1. 移除已结束的在途 Prompt（兼容单元测试传入 prompt_id=0 的情况）
        let finished_prompt = if let Some(pos) =
            self.in_flight_prompts.iter().position(|p| p.id == prompt_id)
        {
            Some(self.in_flight_prompts.remove(pos))
        } else if prompt_id == 0 && !self.in_flight_prompts.is_empty() {
            Some(self.in_flight_prompts.remove(0))
        } else {
            None
        };
        self.busy = !self.in_flight_prompts.is_empty();

        // 1.1 若刚结束的是 `/compact`：成功时立即刷新上下文进度条并展示压缩摘要，中断时恢复压缩前上下文避免残留摘要回合的虚高数值
        let compact_toast = if let Some(ref prompt) = finished_prompt
            && prompt.is_compact
        {
            if stop_reason == "cancelled" {
                if prompt.pre_compact_context > 0 {
                    self.transcript.context_used = prompt.pre_compact_context;
                    self.transcript.context_estimated = false;
                }
                None
            } else {
                let range = self
                    .transcript
                    .apply_post_compact_context(prompt.pre_compact_context, usage.as_ref());
                let sid = self.transcript.session_id.clone();
                self.pending_compact_summary = attach_compact_result_to_transcript(
                    &mut self.transcript,
                    self.subagents.local_root(),
                    sid.as_deref(),
                    prompt.pre_compact_log_offsets,
                    range,
                    self.tool_labels,
                );
                range
            }
        } else {
            None
        };

        // 2. 仍有其他并发插话/主回合在途时，暂不闭合 ▣ 结束行也不自动出队
        if self.busy {
            return;
        }

        // 3. 所有在途请求完结，闭合当前回合记录并视终止原因决定是否自动发送队列下一条
        self.async_turn_last_event = None;
        self.async_turn_saw_usage = false;
        self.permission = None;
        self.elicitation = None;
        self.background.on_prompt_finished(&stop_reason);
        let label = self.turn_done_model_label();
        self.transcript
            .finish_turn(&label, &stop_reason, usage.as_ref());

        if let Some((before, after)) = compact_toast {
            let prefix = if self.transcript.context_estimated {
                "~"
            } else {
                ""
            };
            let after_s = crate::transcript::format_short(after);
            let msg = if before > 0 {
                let before_s = crate::transcript::format_short(before);
                if self.tool_labels.is_en() {
                    format!("Compacted context: {before_s} → {prefix}{after_s}")
                } else {
                    format!("已压缩上下文：{before_s} → {prefix}{after_s}")
                }
            } else if self.tool_labels.is_en() {
                format!("Compacted context: {prefix}{after_s}")
            } else {
                format!("已压缩上下文：{prefix}{after_s}")
            };
            self.toast(msg, false);
        }

        if stop_reason == "cancelled" {
            self.sync_wechat_state();
            let remaining = self.queued_messages.len();
            if remaining > 0 {
                self.toast(
                    format!(
                        "已中断生成（队列保留 {remaining} 条 · ↑ 撤回 · Ctrl+S 发送 · /queue clear 清空）"
                    ),
                    false,
                );
            }
        } else {
            self.notify_wechat_turn_finished();
            self.sync_wechat_state();
            self.flush_next_queued_message();
        }
    }

    /// 处理单个 `session/prompt` 返回 RPC 错误（并发插话被拒绝时无损转入待发队列）。
    pub(super) fn handle_prompt_rejected(&mut self, prompt_id: u64, message: String) {
        let removed = self
            .in_flight_prompts
            .iter()
            .position(|p| p.id == prompt_id)
            .map(|pos| self.in_flight_prompts.remove(pos));
        self.busy = !self.in_flight_prompts.is_empty();

        // 1. 若属于运行中的并发插话被后端拒绝，撤回刚写入的末尾用户气泡并放回队列头部；
        //    独立 `/compact` 失败时恢复压缩前上下文避免残留摘要回合虚高值
        if let Some(mut entry) = removed {
            if entry.was_concurrent || self.busy {
                let popped_trailing = entry.user_entry_id.is_some_and(|uid| {
                    if self.transcript.entries.last().is_some_and(|e| e.id == uid) {
                        self.transcript.entries.pop();
                        true
                    } else {
                        false
                    }
                });
                if !popped_trailing && entry.user_entry_id.is_some() {
                    entry.message.already_displayed = true;
                }
                self.queued_messages.push_front(entry.message);
                let msg = if self.tool_labels.is_en() {
                    format!("Backend rejected steer, moved to queue: {message}")
                } else {
                    format!("当前后端拒绝并发插话，已转入待发队列：{message}")
                };
                self.toast(msg, true);
                return;
            }
            if entry.is_compact && entry.pre_compact_context > 0 {
                self.transcript.context_used = entry.pre_compact_context;
                self.transcript.context_estimated = false;
            }
        }

        // 2. 独立请求失败时按错误收尾并提示用户
        self.async_turn_last_event = None;
        self.async_turn_saw_usage = false;
        self.permission = None;
        self.elicitation = None;
        self.background.on_prompt_finished("error");
        let label = self.turn_done_model_label();
        self.transcript.finish_turn(&label, "error", None);
        self.transcript.push_notice(message.clone(), true);
        self.toast(message, true);
        self.sync_wechat_state();
    }

    /// 打开 `/queue` 交互选择器，便于切换排队/插话模式及管理当前队列。
    pub(super) fn open_queue_picker(&mut self) {
        let lang = self.tool_labels;
        let mut items = vec![
            PickerItem::simple(
                "mode:queue",
                QueuedMode::Queue.label_styled(lang),
                lang.pick(
                    "Agent 运行期间按 Enter 将消息加入待发队列，回合完成后自动发出",
                    "Queue messages while running and send automatically after the turn",
                ),
                self.queued_mode == QueuedMode::Queue,
            ),
            PickerItem::simple(
                "mode:steer",
                QueuedMode::SendImmediately.label_styled(lang),
                lang.pick(
                    "Agent 运行期间按 Enter 直接并发发出消息（需后端支持并发 Prompt）",
                    "Send messages immediately while running (requires backend steer support)",
                ),
                self.queued_mode == QueuedMode::SendImmediately,
            ),
        ];

        if let Some(head) = self.queued_messages.front() {
            let count = self.queued_messages.len();
            items.push(PickerItem::simple(
                "send_next",
                lang.pick("立即插话发送队首消息 (Ctrl+S)", "Send next queued message now (Ctrl+S)"),
                head.preview(),
                false,
            ));
            items.push(PickerItem::simple(
                "recall_last",
                lang.pick("撤回最近排队消息到输入框 (↑)", "Recall last queued message (↑)"),
                self.queued_messages
                    .back()
                    .map(QueuedMessage::preview)
                    .unwrap_or_default(),
                false,
            ));
            items.push(PickerItem::simple(
                "clear",
                if lang.is_en() {
                    format!("Clear queue ({count})")
                } else {
                    format!("清空待发队列（共 {count} 条）")
                },
                lang.pick("丢弃当前所有尚未发出的排队消息", "Discard all queued messages"),
                false,
            ));
        }

        self.picker = Some(PickerState::new(
            PickerKind::Queue,
            lang.pick("运行中消息发送与队列管理 (/queue)", "Message Queue & Steer (/queue)"),
            items,
            usize::from(self.queued_mode == QueuedMode::SendImmediately),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{AcpClient, AcpEvent};
    use crate::clipboard::LoadedImage;

    fn make_test_image(label: &str) -> PendingImage {
        PendingImage {
            label: label.to_string(),
            image: LoadedImage {
                mime_type: "image/png".to_string(),
                base64_data: "AQID".to_string(),
                byte_len: 3,
                path: None,
            },
        }
    }

    #[test]
    fn queue_mode_enqueues_while_busy_and_flushes_after_turn_finishes() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Some(AcpClient::dummy_for_test(tx)), "/tmp".into(), None, false, false);
        app.connecting = false;
        app.transcript.session_id = Some("sess-1".into());
        app.queued_mode = QueuedMode::Queue;

        app.submit_text("第一条请求".into());
        assert!(app.busy);
        assert_eq!(app.in_flight_prompts.len(), 1);
        let first_pid = match rx.try_recv().unwrap() {
            AcpCommand::Prompt { prompt_id, text, .. } => {
                assert_eq!(text, "第一条请求");
                prompt_id
            }
            other => panic!("unexpected cmd: {other:?}"),
        };

        // 运行中按 Queue 模式提交第二条，应进入待发队列而非立即发往后端
        app.submit_text("第二条排队".into());
        assert!(rx.try_recv().is_err());
        assert_eq!(app.queued_messages.len(), 1);
        assert_eq!(app.in_flight_prompts.len(), 1);

        // 第一轮结束后自动出队发送第二条
        app.handle_acp_event(AcpEvent::PromptFinished {
            prompt_id: first_pid,
            stop_reason: "end_turn".into(),
            usage: None,
        });
        assert!(app.busy);
        assert!(app.queued_messages.is_empty());
        assert_eq!(app.in_flight_prompts.len(), 1);
        match rx.try_recv().unwrap() {
            AcpCommand::Prompt { text, .. } => assert_eq!(text, "第二条排队"),
            other => panic!("unexpected cmd: {other:?}"),
        }
    }

    #[test]
    fn steer_mode_and_rejection_rollback_restore_to_front_of_queue() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Some(AcpClient::dummy_for_test(tx)), "/tmp".into(), None, false, false);
        app.connecting = false;
        app.transcript.session_id = Some("sess-1".into());
        app.queued_mode = QueuedMode::SendImmediately;

        app.submit_text("主回合".into());
        let p1 = match rx.try_recv().unwrap() {
            AcpCommand::Prompt { prompt_id, .. } => prompt_id,
            _ => panic!("expected first prompt"),
        };

        // 即时插话直接并发发送第二条，保留图片附件载荷
        app.pending_images.push(make_test_image("[图片 1]"));
        app.submit_text("并发插话 [图片 1]".into());
        assert_eq!(app.in_flight_prompts.len(), 2);
        let p2 = match rx.try_recv().unwrap() {
            AcpCommand::Prompt { prompt_id, images, .. } => {
                assert_eq!(images.len(), 1);
                prompt_id
            }
            _ => panic!("expected second prompt"),
        };

        // 若后端拒绝并发插话，应撤回末尾用户气泡并无损转入待发队列首部，同时保持主回合 busy
        let entries_before_reject = app.transcript.entries.len();
        app.handle_acp_event(AcpEvent::PromptRejected {
            prompt_id: p2,
            message: "session busy".into(),
        });
        assert!(app.busy);
        assert_eq!(app.in_flight_prompts.len(), 1);
        assert_eq!(app.transcript.entries.len(), entries_before_reject - 1);
        assert_eq!(app.queued_messages.len(), 1);
        assert_eq!(app.queued_messages[0].images.len(), 1);

        // 主回合结束后自动重新发出刚才被拒绝转入队列的插话
        app.handle_acp_event(AcpEvent::PromptFinished {
            prompt_id: p1,
            stop_reason: "end_turn".into(),
            usage: None,
        });
        assert!(app.busy);
        assert!(app.queued_messages.is_empty());
        match rx.try_recv().unwrap() {
            AcpCommand::Prompt { text, images, .. } => {
                assert_eq!(text, "并发插话 [图片 1]");
                assert_eq!(images.len(), 1);
            }
            _ => panic!("expected flushed prompt"),
        }
    }

    #[test]
    fn cancelled_turn_preserves_queue_and_allows_recall_to_editor() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Some(AcpClient::dummy_for_test(tx)), "/tmp".into(), None, false, false);
        app.connecting = false;
        app.transcript.session_id = Some("sess-1".into());
        app.queued_mode = QueuedMode::Queue;

        app.submit_text("运行中任务".into());
        let p1 = match rx.try_recv().unwrap() {
            AcpCommand::Prompt { prompt_id, .. } => prompt_id,
            _ => panic!("expected prompt"),
        };
        app.submit_text("待编辑后续".into());

        // 中断后不应自动发送队列消息
        app.handle_acp_event(AcpEvent::PromptFinished {
            prompt_id: p1,
            stop_reason: "cancelled".into(),
            usage: None,
        });
        assert!(!app.busy);
        assert!(rx.try_recv().is_err());
        assert_eq!(app.queued_messages.len(), 1);

        // 撤回队列消息回到输入框
        assert!(app.recall_last_queued_to_editor());
        assert!(app.queued_messages.is_empty());
        assert_eq!(app.editor.text(), "待编辑后续");
    }

    #[test]
    fn ctrl_s_steers_current_input_or_flushes_queued_head_immediately() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Some(AcpClient::dummy_for_test(tx)), "/tmp".into(), None, false, false);
        app.connecting = false;
        app.transcript.session_id = Some("sess-1".into());
        app.queued_mode = QueuedMode::Queue;

        // 1. 发起主回合
        app.submit_text("主任务".into());
        let _p1 = rx.try_recv().unwrap();

        // 2. 先按 Queue 模式排队一条
        app.submit_text("队列第一条".into());
        assert_eq!(app.queued_messages.len(), 1);
        assert!(rx.try_recv().is_err());

        // 3. 输入新内容并按 Ctrl+S，应直接并发插话发出，且不影响原待发队列
        app.editor.insert_str("紧急插话");
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(app.in_flight_prompts.len(), 2);
        assert_eq!(app.queued_messages.len(), 1);
        match rx.try_recv().unwrap() {
            AcpCommand::Prompt { text, .. } => assert_eq!(text, "紧急插话"),
            other => panic!("expected steered prompt: {other:?}"),
        }

        // 4. 输入框为空时再按 Ctrl+S，应立即插话发出待发队列首条
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(app.queued_messages.is_empty());
        assert_eq!(app.in_flight_prompts.len(), 3);
        match rx.try_recv().unwrap() {
            AcpCommand::Prompt { text, .. } => assert_eq!(text, "队列第一条"),
            other => panic!("expected flushed head prompt: {other:?}"),
        }
    }

    #[test]
    fn compact_prompt_immediately_updates_context_and_calibrates_on_next_usage() {
        use crate::acp::SessionUpdate;

        assert!(is_compact_prompt("/compact"));
        assert!(is_compact_prompt("  /COMPACT focus on tests  "));
        assert!(!is_compact_prompt("/compact-extra"));
        assert!(!is_compact_prompt("please run /compact"));

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Some(AcpClient::dummy_for_test(tx)), "/tmp".into(), None, false, false);
        app.connecting = false;
        app.transcript.session_id = Some("sess-1".into());

        // 1. 首轮轻对话校准系统基线 token 数
        app.submit_text("hi".into());
        let p0 = match rx.try_recv().unwrap() {
            AcpCommand::Prompt { prompt_id, .. } => prompt_id,
            _ => panic!("expected initial prompt"),
        };
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-1".into(),
            update: SessionUpdate::Usage {
                used: 11_400,
                size: 1_048_576,
            },
        });
        assert_eq!(app.transcript.base_context_tokens, Some(11_400));
        app.handle_acp_event(AcpEvent::PromptFinished {
            prompt_id: p0,
            stop_reason: "end_turn".into(),
            usage: None,
        });

        // 2. 模拟长对话达到 470.5k，随后触发 `/compact`
        app.transcript.record_usage_update(470_535, 1_048_576);
        app.submit_text("/compact".into());
        let p_compact = match rx.try_recv().unwrap() {
            AcpCommand::Prompt { prompt_id, text, .. } => {
                assert_eq!(text, "/compact");
                prompt_id
            }
            _ => panic!("expected /compact prompt"),
        };

        // 3. `agy acp` 仅上报摘要回合本身的压缩前用量（475,983），随后结束回合
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-1".into(),
            update: SessionUpdate::Usage {
                used: 475_983,
                size: 1_048_576,
            },
        });
        app.handle_acp_event(AcpEvent::PromptFinished {
            prompt_id: p_compact,
            stop_reason: "end_turn".into(),
            usage: Some(TurnUsage {
                input_tokens: 2_352,
                output_tokens: 4_406,
                cached_read_tokens: 469_225,
                thought_tokens: 61,
                total_tokens: 475_983,
            }),
        });

        // 立即刷新为基线 11,400 + 摘要净输出 (4,406 - 61) = 15,745，并标记估算态
        assert_eq!(app.transcript.context_used, 15_745);
        assert!(app.transcript.context_estimated);
        let toast_text = app.toast.as_ref().map(|(m, _, _)| m.as_str()).unwrap_or("");
        assert!(
            toast_text.contains("Compacted context:") && toast_text.contains("~15.7k"),
            "expected compact confirmation toast, got: {toast_text:?}"
        );

        // 4. 下一轮真实 `usage_update` 到达后无缝校准为服务端精确值并清除估算标记
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-1".into(),
            update: SessionUpdate::Usage {
                used: 17_612,
                size: 1_048_576,
            },
        });
        assert_eq!(app.transcript.context_used, 17_612);
        assert!(!app.transcript.context_estimated);
    }

    #[test]
    fn compact_preserves_native_backend_post_usage_and_restores_on_cancel() {
        use crate::acp::SessionUpdate;

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Some(AcpClient::dummy_for_test(tx)), "/tmp".into(), None, false, false);
        app.connecting = false;
        app.transcript.session_id = Some("sess-1".into());
        app.transcript.record_usage_update(400_000, 1_000_000);

        // 1. 若未来后端已在 /compact 末尾主动上报压缩后精确 usage_update，直接信任不加 `~`
        app.submit_text("/compact".into());
        let p1 = match rx.try_recv().unwrap() {
            AcpCommand::Prompt { prompt_id, .. } => prompt_id,
            _ => panic!("expected /compact"),
        };
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-1".into(),
            update: SessionUpdate::Usage {
                used: 18_500,
                size: 1_000_000,
            },
        });
        app.handle_acp_event(AcpEvent::PromptFinished {
            prompt_id: p1,
            stop_reason: "end_turn".into(),
            usage: Some(TurnUsage {
                input_tokens: 2_000,
                output_tokens: 3_000,
                cached_read_tokens: 398_000,
                thought_tokens: 50,
                total_tokens: 403_000,
            }),
        });
        assert_eq!(app.transcript.context_used, 18_500);
        assert!(!app.transcript.context_estimated);

        // 2. 若 `/compact` 中途被取消，应恢复压缩前上下文，避免残留摘要回合虚高值
        app.transcript.record_usage_update(350_000, 1_000_000);
        app.submit_text("/compact".into());
        let p2 = match rx.try_recv().unwrap() {
            AcpCommand::Prompt { prompt_id, .. } => prompt_id,
            _ => panic!("expected second /compact"),
        };
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-1".into(),
            update: SessionUpdate::Usage {
                used: 356_000,
                size: 1_000_000,
            },
        });
        app.handle_acp_event(AcpEvent::PromptFinished {
            prompt_id: p2,
            stop_reason: "cancelled".into(),
            usage: None,
        });
        assert_eq!(app.transcript.context_used, 350_000);
        assert!(!app.transcript.context_estimated);
    }

    #[test]
    fn compact_renders_new_checkpoint_summary_in_timeline_without_duplicating_old_or_streamed() {
        use std::io::Write;
        use crate::acp::SessionUpdate;

        let dir = std::env::temp_dir().join(format!(
            "agy-tui-compact-summary-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sid = "sess-compact-01";
        let logs_dir = dir.join(sid).join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let full_log = logs_dir.join("transcript_full.jsonl");

        // 1. 预先写入一条旧 CHECKPOINT，确保本次 `/compact` 不会重复拉出历史摘要
        std::fs::write(
            &full_log,
            "{\"step_index\":10,\"type\":\"CHECKPOINT\",\"status\":\"DONE\",\"content\":\"<summary>OLD SUMMARY</summary>\"}\n",
        )
        .unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Some(AcpClient::dummy_for_test(tx)), "/tmp".into(), None, false, false);
        app.subagents.enable_local(dir.clone());
        app.connecting = false;
        app.transcript.session_id = Some(sid.into());
        app.transcript.record_usage_update(420_000, 1_048_576);

        // 2. 提交 `/compact`（记录提交前文件偏移）
        app.submit_text("/compact".into());
        let p1 = match rx.try_recv().unwrap() {
            AcpCommand::Prompt { prompt_id, .. } => prompt_id,
            _ => panic!("expected /compact"),
        };

        // 3. 模拟 agy acp 写入本轮新的 CHECKPOINT 到 transcript_full.jsonl，然后结束回合（无 agent_message_chunk）
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&full_log).unwrap();
            let raw = serde_json::json!({
                "step_index": 25,
                "type": "CHECKPOINT",
                "status": "DONE",
                "content": "# Resuming from a compaction\n\n# User Requests\n1. hi\n<summary>\n### 1. Task Overview\n- Refactored input box\n\n### 2. Next Steps\n- Ship musl build\n</summary>\n\n# Conversation Logs\n"
            });
            writeln!(f, "{raw}").unwrap();
        }
        app.handle_acp_event(AcpEvent::Update {
            session_id: sid.into(),
            update: SessionUpdate::Usage {
                used: 425_000,
                size: 1_048_576,
            },
        });
        app.handle_acp_event(AcpEvent::PromptFinished {
            prompt_id: p1,
            stop_reason: "end_turn".into(),
            usage: Some(TurnUsage {
                input_tokens: 3_000,
                output_tokens: 3_500,
                cached_read_tokens: 418_500,
                thought_tokens: 100,
                total_tokens: 425_000,
            }),
        });

        let last = app.transcript.entries.last().expect("compact should append assistant reply");
        assert!(
            matches!(&last.kind, crate::transcript::EntryKind::Assistant { done_line: Some(m) } if m.starts_with('▣')),
            "compact reply should have assistant kind and done_line: {:?}",
            last.kind
        );
        assert!(
            last.text.contains("Context compacted") && last.text.contains("420.0k → ~15.4k"),
            "missing compact header:\n{}",
            last.text
        );
        assert!(
            last.text.contains("### 1. Task Overview") && last.text.contains("Ship musl build"),
            "missing extracted checkpoint summary:\n{}",
            last.text
        );
        assert!(
            !last.text.contains("OLD SUMMARY") && !last.text.contains("# Resuming from a compaction"),
            "must not include old checkpoint or system boilerplate:\n{}",
            last.text
        );

        // 4. 若后端本身已经流式返回了文本回复，则不覆盖也不重复追加
        app.submit_text("/compact".into());
        let p2 = match rx.try_recv().unwrap() {
            AcpCommand::Prompt { prompt_id, .. } => prompt_id,
            _ => panic!("expected second /compact"),
        };
        app.handle_acp_event(AcpEvent::Update {
            session_id: sid.into(),
            update: SessionUpdate::AgentMessageChunk("Backend native compact summary".into()),
        });
        app.handle_acp_event(AcpEvent::PromptFinished {
            prompt_id: p2,
            stop_reason: "end_turn".into(),
            usage: None,
        });
        let last2 = app.transcript.entries.last().expect("native reply");
        assert_eq!(last2.text, "Backend native compact summary");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compact_retries_delayed_checkpoint_without_falling_back_to_stale_compact_log() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!(
            "agy-tui-compact-retry-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sid = "sess-compact-retry";
        let logs_dir = dir.join(sid).join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let full_log = logs_dir.join("transcript_full.jsonl");
        let compact_log = logs_dir.join("transcript.jsonl");

        // 1. 全量日志体积显著大于精简日志，且精简日志中含一条历史旧 CHECKPOINT，复现跨文件偏移归零串读 Bug
        let filler = "x".repeat(4096);
        std::fs::write(
            &full_log,
            format!(
                "{{\"step_index\":1,\"type\":\"CHECKPOINT\",\"status\":\"DONE\",\"content\":\"<summary>OLD FULL</summary>\"}}\n\
                 {{\"step_index\":2,\"type\":\"GENERIC\",\"status\":\"DONE\",\"content\":\"{filler}\"}}\n"
            ),
        )
        .unwrap();
        std::fs::write(
            &compact_log,
            "{\"step_index\":1,\"type\":\"CHECKPOINT\",\"status\":\"DONE\",\"content\":\"<summary>OLD STALE</summary>\"}\n",
        )
        .unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Some(AcpClient::dummy_for_test(tx)), "/tmp".into(), None, false, false);
        app.subagents.enable_local(dir.clone());
        app.connecting = false;
        app.transcript.session_id = Some(sid.into());
        app.transcript.record_usage_update(300_000, 1_048_576);

        // 2. 提交 `/compact`，且在 `PromptFinished` 到达时 `agy` 尚未将新 CHECKPOINT 刷入磁盘
        app.submit_text("/compact".into());
        let p1 = match rx.try_recv().unwrap() {
            AcpCommand::Prompt { prompt_id, .. } => prompt_id,
            _ => panic!("expected /compact"),
        };
        app.handle_acp_event(AcpEvent::PromptFinished {
            prompt_id: p1,
            stop_reason: "end_turn".into(),
            usage: Some(TurnUsage {
                input_tokens: 2_000,
                output_tokens: 3_000,
                cached_read_tokens: 298_000,
                thought_tokens: 0,
                total_tokens: 303_000,
            }),
        });

        // 未落盘前只展示压缩头并挂起异步补读，绝不能误拉出 `OLD STALE`
        let entry_id = app.transcript.entries.last().expect("compact entry").id;
        let initial_text = app.transcript.entries.last().unwrap().text.clone();
        assert!(initial_text.contains("Context compacted"), "got: {initial_text}");
        assert!(!initial_text.contains("OLD STALE"), "must not read stale checkpoint: {initial_text}");
        assert!(app.pending_compact_summary.is_some());
        assert!(app.next_timer_delay().is_some());

        // 3. 模拟 agy 先写入 RUNNING 状态或半行，随后数毫秒后刷出完整的 DONE CHECKPOINT
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&full_log).unwrap();
            writeln!(
                f,
                "{{\"step_index\":10,\"type\":\"CHECKPOINT\",\"status\":\"RUNNING\",\"content\":\"partial\"}}"
            )
            .unwrap();
        }
        let t1 = Instant::now() + COMPACT_SUMMARY_POLL_INTERVAL + Duration::from_millis(10);
        assert!(!poll_pending_compact_summary(
            &mut app.pending_compact_summary,
            &mut app.transcript,
            app.subagents.local_root(),
            t1,
        ));
        assert!(app.pending_compact_summary.is_some());

        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&full_log).unwrap();
            writeln!(
                f,
                "{{\"step_index\":11,\"type\":\"CHECKPOINT\",\"status\":\"DONE\",\"content\":\"<summary>FRESH DELAYED SUMMARY</summary>\"}}"
            )
            .unwrap();
        }
        let t2 = t1 + COMPACT_SUMMARY_POLL_INTERVAL + Duration::from_millis(10);
        assert!(poll_pending_compact_summary(
            &mut app.pending_compact_summary,
            &mut app.transcript,
            app.subagents.local_root(),
            t2,
        ));
        assert!(app.pending_compact_summary.is_none());

        let updated = app
            .transcript
            .entries
            .iter()
            .find(|e| e.id == entry_id)
            .expect("compact entry preserved");
        assert!(
            updated.text.contains("Context compacted")
                && updated.text.contains("FRESH DELAYED SUMMARY"),
            "expected delayed summary backfilled in-place:\n{}",
            updated.text
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_load_backfills_compact_checkpoint_summaries_without_duplicating() {
        use crate::acp::SessionUpdate;

        let dir = std::env::temp_dir().join(format!(
            "agy-tui-compact-reload-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sid = "sess-compact-reload";
        let logs_dir = dir.join(sid).join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let full_log = logs_dir.join("transcript_full.jsonl");

        // 包含：普通对话 + 自动压缩 CHECKPOINT（非 /compact 触发） + /compact + 后续对话
        let log_lines = [
            serde_json::json!({"type": "USER_INPUT", "content": "<USER_REQUEST>\nhi\n</USER_REQUEST>"}),
            serde_json::json!({"type": "CHECKPOINT", "status": "DONE", "content": "<summary>AUTO COMPACT</summary>"}),
            serde_json::json!({"type": "USER_INPUT", "content": "<USER_REQUEST>\n/compact\n</USER_REQUEST>"}),
            serde_json::json!({"type": "SYSTEM_MESSAGE", "content": "notice"}),
            serde_json::json!({"type": "CHECKPOINT", "status": "DONE", "content": "# Resuming\n<summary>\n## Restored Summary\n- Ready\n</summary>"}),
            serde_json::json!({"type": "USER_INPUT", "content": "<USER_REQUEST>\nnext\n</USER_REQUEST>"}),
        ];
        let body = log_lines
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(&full_log, body).unwrap();

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Some(AcpClient::dummy_for_test(tx)), "/tmp".into(), Some(sid.into()), false, false);
        app.subagents.enable_local(dir.clone());

        // 模拟 session/load 回放（agy 不会回放 CHECKPOINT，仅回放用户与助手消息）
        app.handle_acp_event(AcpEvent::Update {
            session_id: sid.into(),
            update: SessionUpdate::UserMessageChunk {
                text: "hi".into(),
                images: Vec::new(),
            },
        });
        app.handle_acp_event(AcpEvent::Update {
            session_id: sid.into(),
            update: SessionUpdate::AgentMessageChunk("hello".into()),
        });
        app.handle_acp_event(AcpEvent::Update {
            session_id: sid.into(),
            update: SessionUpdate::UserMessageChunk {
                text: "/compact".into(),
                images: Vec::new(),
            },
        });
        app.handle_acp_event(AcpEvent::Update {
            session_id: sid.into(),
            update: SessionUpdate::UserMessageChunk {
                text: "next".into(),
                images: Vec::new(),
            },
        });
        app.handle_acp_event(AcpEvent::Update {
            session_id: sid.into(),
            update: SessionUpdate::AgentMessageChunk("done".into()),
        });
        app.handle_acp_event(AcpEvent::SessionReady {
            session_id: sid.into(),
            config_options: Vec::new(),
            modes: Vec::new(),
            current_mode: None,
            current_model_name: None,
            tier: None,
            is_load: true,
        });

        let texts: Vec<&str> = app.transcript.entries.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts.len(), 6, "expected backfilled compact entry: {texts:?}");
        assert_eq!(texts[2], "/compact");
        assert!(
            texts[3].contains("Context compacted") && texts[3].contains("## Restored Summary"),
            "expected compact summary inserted right after /compact, got: {:?}",
            texts[3]
        );
        assert!(!texts[3].contains("AUTO COMPACT"));
        assert_eq!(texts[4], "next");
        assert_eq!(texts[5], "done");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
