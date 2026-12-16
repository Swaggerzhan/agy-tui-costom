//! 会话对话记录与格式化工具。

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::Local;
use serde_json::Value;

use crate::acp::{PlanItem, ToolDiff, ToolImage, TurnUsage};

mod fold;
mod format;
mod question;
mod tool_merge;
pub use fold::{FoldReveal, FoldSection, ThoughtDisplay};
pub use format::{format_duration, format_short, short_id};
pub use question::{
    QuestionAnswer, QuestionRecord, QuestionRecordItem, is_generic_elicitation_message,
    is_question_tool,
};
use format::{format_latency, format_token_speed, generated_tokens};

/// 工具条目的合并状态快照（供子代理追踪器读取完整入参、输出与状态）。
#[derive(Debug, Clone)]
pub struct ToolSnapshot<'a> {
    pub entry_id: u64,
    pub name: &'a str,
    pub title: &'a str,
    pub status: &'a str,
    pub raw_input: Option<&'a Value>,
    pub output: &'a str,
}

#[derive(Debug, Clone)]
pub struct ImageChip {
    pub label: String,
    pub path: Option<String>,
    pub mime_type: Option<String>,
    pub base64_data: Option<String>,
    pub expanded: bool,
}

#[derive(Debug, Clone)]
pub enum EntryKind {
    User {
        images: Vec<ImageChip>,
    },
    Thought {
        started: Instant,
        elapsed: Option<Duration>,
        display: ThoughtDisplay,
    },
    Tool {
        call_id: String,
        name: String,
        title: String,
        kind: String,
        status: String,
        raw_input: Option<Value>,
        output: String,
        diffs: Vec<ToolDiff>,
        images: Vec<ToolImage>,
        expanded: bool,
        image_collapsed: bool,
    },
    Assistant {
        done_line: Option<String>,
    },
    Plan {
        items: Vec<PlanItem>,
        expanded: bool,
    },
    Notice {
        is_error: bool,
    },
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub id: u64,
    pub text: String,
    pub kind: EntryKind,
}

pub struct Transcript {
    pub session_id: Option<String>,
    pub title: Option<String>,
    pub entries: Vec<Entry>,
    pub latest_plan: Vec<PlanItem>,
    pub latest_plan_entry_id: Option<u64>,
    /// 新建思考块的默认展示形态（可由 `/thought` 配置为单行收起或 3 行预览）
    pub default_thought_display: ThoughtDisplay,
    /// 新建待办卡片的默认展开状态（默认 `false`，即单行收起）
    pub default_plan_expanded: bool,
    pub context_used: u64,
    pub context_window: u64,
    /// 当前 `context_used` 是否为 `/compact` 后推算的估算值（下一轮收到真实 `usage_update` 后自动清除）。
    pub context_estimated: bool,
    /// 首个轻回合观测到的系统提示与工具定义基线 Token 数（辅助 `/compact` 后即时推算上下文）。
    pub base_context_tokens: Option<u64>,
    pub total_input: u64,
    pub total_output: u64,
    pub total_cached_read: u64,
    pub turn_started: Option<Instant>,
    pub turn_first_token: Option<Instant>,
    turn_stream_chunks: usize,
    fold_reveals: HashMap<(u64, FoldSection), FoldReveal>,
    full_file_reads: HashSet<u64>,
    expanded_read_groups: HashSet<u64>,
    pub(crate) question_records: HashMap<u64, QuestionRecord>,
    next_id: u64,
}

impl Transcript {
    pub fn new() -> Self {
        Self {
            session_id: None,
            title: None,
            entries: Vec::new(),
            latest_plan: Vec::new(),
            latest_plan_entry_id: None,
            default_thought_display: ThoughtDisplay::Preview,
            default_plan_expanded: false,
            context_used: 0,
            context_window: 0,
            context_estimated: false,
            base_context_tokens: None,
            total_input: 0,
            total_output: 0,
            total_cached_read: 0,
            turn_started: None,
            turn_first_token: None,
            turn_stream_chunks: 0,
            fold_reveals: HashMap::new(),
            full_file_reads: HashSet::new(),
            expanded_read_groups: HashSet::new(),
            question_records: HashMap::new(),
            next_id: 1,
        }
    }

    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.entries.clear();
        self.latest_plan.clear();
        self.latest_plan_entry_id = None;
        self.title = None;
        self.context_used = 0;
        self.context_estimated = false;
        self.base_context_tokens = None;
        self.total_input = 0;
        self.total_output = 0;
        self.total_cached_read = 0;
        self.turn_started = None;
        self.turn_first_token = None;
        self.turn_stream_chunks = 0;
        self.fold_reveals.clear();
        self.full_file_reads.clear();
        self.expanded_read_groups.clear();
        self.question_records.clear();
    }

    /// 记录服务端推送的真实上下文用量，并在首个轻对话回合校准系统基线 Token 数。
    ///
    /// 参数:
    /// - `used`: 服务端上报的当前上下文 Token 用量
    /// - `size`: 服务端上报的上下文窗口上限（为 0 时保持原值）
    pub fn record_usage_update(&mut self, used: u64, size: u64) {
        self.context_used = used;
        self.context_estimated = false;
        if size > 0 {
            self.context_window = size;
        }
        if self.base_context_tokens.is_none() && used > 0 {
            let user_msgs = self
                .entries
                .iter()
                .filter(|e| matches!(e.kind, EntryKind::User { .. }))
                .count();
            let tool_entries = self
                .entries
                .iter()
                .filter(|e| matches!(e.kind, EntryKind::Tool { .. }))
                .count();
            if user_msgs <= 1 && tool_entries == 0 {
                let user_est = self
                    .entries
                    .iter()
                    .filter(|e| matches!(e.kind, EntryKind::User { .. }))
                    .map(|e| (e.text.len() as u64) / 3)
                    .sum::<u64>();
                let approx_base = used.saturating_sub(user_est);
                if (1_000..=40_000).contains(&approx_base) {
                    self.base_context_tokens = Some(approx_base);
                }
            }
        }
    }

    /// `/compact` 正常结束后立即刷新上下文用量：
    /// - 若后端已在压缩结束前主动推送了低于压缩前且不同于摘要回合总耗的真实 `usage_update`，直接保留该精确值；
    /// - 否则基于系统基线与摘要输出 Token 数即时推算压缩后上下文，标记 `context_estimated = true`，
    ///   待下一轮真实 `usage_update` 到达时自动校准为精确值。
    ///
    /// 参数:
    /// - `pre_compact_used`: 发送 `/compact` 前的上下文用量（若为 0 则回退取本轮输入 Token 总和）
    /// - `usage`: `/compact` 回合返回的 `TurnUsage`
    ///
    /// 返回:
    /// - `Some((before, after))` 供状态提示展示压缩前后变化；无有效数据时返回 `None`
    pub fn apply_post_compact_context(
        &mut self,
        pre_compact_used: u64,
        usage: Option<&TurnUsage>,
    ) -> Option<(u64, u64)> {
        const DEFAULT_COMPACT_BASE_TOKENS: u64 = 12_000;

        let turn_total = usage.map_or(0, |u| u.total_tokens);
        let turn_input_total = usage.map_or(0, |u| {
            u.input_tokens.saturating_add(u.cached_read_tokens)
        });
        let before = if pre_compact_used > 0 {
            pre_compact_used
        } else if turn_input_total > 0 {
            turn_input_total
        } else {
            self.context_used
        };

        let backend_already_updated = self.context_used > 0
            && before > 0
            && self.context_used < before
            && (turn_total == 0 || self.context_used != turn_total);
        if backend_already_updated {
            self.context_estimated = false;
            return Some((before, self.context_used));
        }

        let summary_tokens = usage.map_or(0, |u| {
            if u.output_tokens > u.thought_tokens {
                u.output_tokens - u.thought_tokens
            } else {
                u.output_tokens
            }
        });
        let default_base = if self.context_window > 0 {
            DEFAULT_COMPACT_BASE_TOKENS
                .min(self.context_window / 10)
                .max(1)
        } else {
            DEFAULT_COMPACT_BASE_TOKENS
        };
        let base = self.base_context_tokens.unwrap_or(default_base);
        let mut estimated = base.saturating_add(summary_tokens);
        if before > 0 {
            estimated = estimated.min(before);
        }
        if self.context_window > 0 {
            estimated = estimated.min(self.context_window);
        }
        if estimated == 0 {
            return None;
        }
        self.context_used = estimated;
        self.context_estimated = true;
        Some((before, estimated))
    }

    /// 标记新回合开始，重置首字延迟与流式输出块计数。
    pub fn begin_turn(&mut self) {
        self.turn_started = Some(Instant::now());
        self.turn_first_token = None;
        self.turn_stream_chunks = 0;
    }

    /// 记录当前活跃回合首个模型输出到达时刻并累计流式输出块数。
    fn note_turn_token(&mut self) {
        if self.turn_started.is_some() {
            self.turn_first_token.get_or_insert_with(Instant::now);
            self.turn_stream_chunks = self.turn_stream_chunks.saturating_add(1);
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn push_user(&mut self, text: String, images: Vec<ImageChip>) {
        if let Some(last) = self.entries.last_mut()
            && matches!(last.kind, EntryKind::User { .. })
                && self.turn_started.is_none()
                && last.text.is_empty()
            {
                last.text = text;
                last.kind = EntryKind::User { images };
                return;
            }
        let id = self.alloc_id();
        self.entries.push(Entry {
            id,
            text,
            kind: EntryKind::User { images },
        });
    }

    /// 追加用户消息流式片段（兼容会话恢复 `user_message_chunk` 携带文本与图片块）。
    ///
    /// 参数:
    /// - `chunk`: 本次到达的用户文本片段
    /// - `new_images`: 本次片段内附带的 ACP 图片块列表
    pub fn append_user_chunk(&mut self, chunk: &str, new_images: Vec<crate::acp::ToolImage>) {
        if let Some(last) = self.entries.last_mut()
            && let EntryKind::User { images } = &mut last.kind
        {
            // `session/load` 回放中 `/compact` 无助手回复，下一条用户消息的 `user_message_chunk`
            // 会紧随其后到达；若不拆分会被拼成 `/compact下一条消息` 且丢失压缩摘要挂载位。
            let prev_is_compact = last
                .text
                .trim()
                .strip_prefix('/')
                .and_then(|rest| rest.split_whitespace().next())
                .is_some_and(|cmd| cmd.eq_ignore_ascii_case("compact"));
            let starts_new_after_compact = prev_is_compact
                && (!new_images.is_empty()
                    || (!chunk.is_empty() && !chunk.starts_with(char::is_whitespace)));
            if !starts_new_after_compact {
                if !chunk.is_empty() {
                    last.text.push_str(chunk);
                }
                format::merge_user_chunk_images(&last.text, images, new_images);
                return;
            }
        }
        let id = self.alloc_id();
        let mut images = Vec::new();
        let text = chunk.to_string();
        format::merge_user_chunk_images(&text, &mut images, new_images);
        self.entries.push(Entry {
            id,
            text,
            kind: EntryKind::User { images },
        });
    }

    pub fn append_thought(&mut self, chunk: &str) {
        if !chunk.is_empty() {
            self.note_turn_token();
        }
        if let Some(last) = self.entries.last_mut()
            && let EntryKind::Thought { elapsed, .. } = &mut last.kind
                && elapsed.is_none() {
                    last.text.push_str(chunk);
                    return;
                }
        let id = self.alloc_id();
        self.entries.push(Entry {
            id,
            text: chunk.to_string(),
            kind: EntryKind::Thought {
                started: Instant::now(),
                elapsed: None,
                display: self.default_thought_display,
            },
        });
    }

    pub fn finish_open_thoughts(&mut self) {
        for e in self.entries.iter_mut().rev() {
            if let EntryKind::Thought {
                started, elapsed, ..
            } = &mut e.kind
                && elapsed.is_none() {
                    *elapsed = Some(started.elapsed());
                }
        }
    }

    pub fn append_assistant(&mut self, chunk: &str) {
        if !chunk.is_empty() {
            self.note_turn_token();
        }
        self.finish_open_thoughts();
        if let Some(last) = self.entries.last_mut()
            && let EntryKind::Assistant { done_line } = &last.kind
                && done_line.is_none() {
                    last.text.push_str(chunk);
                    return;
                }
        let id = self.alloc_id();
        self.entries.push(Entry {
            id,
            text: chunk.to_string(),
            kind: EntryKind::Assistant { done_line: None },
        });
    }

    /// 在指定位置插入一条助手条目（用于恢复历史会话时回填 `/compact` 压缩摘要）。
    pub fn insert_assistant_at(&mut self, index: usize, text: String) -> u64 {
        let id = self.alloc_id();
        let pos = index.min(self.entries.len());
        self.entries.insert(
            pos,
            Entry {
                id,
                text,
                kind: EntryKind::Assistant { done_line: None },
            },
        );
        id
    }

    /// 向指定工具条目追加解析出的图片附件（自动去重）。
    ///
    /// 参数:
    /// - `entry_id`: 目标工具条目 ID
    /// - `new_images`: 新增图片附件列表
    pub fn attach_tool_images(&mut self, entry_id: u64, new_images: Vec<ToolImage>) {
        if new_images.is_empty() {
            return;
        }
        if let Some(entry) = self.entries.iter_mut().rev().find(|e| e.id == entry_id)
            && let EntryKind::Tool { images, .. } = &mut entry.kind
        {
            for img in new_images {
                if !images.contains(&img) {
                    images.push(img);
                }
            }
        }
    }

    /// 更新当前会话的任务清单：同步持久化最新状态，并在当前回合内原地更新已有任务卡片避免刷屏。
    ///
    /// 参数:
    /// - `items`: 最新的完整任务步骤列表
    pub fn update_plan(&mut self, items: Vec<PlanItem>) {
        self.latest_plan = items.clone();
        if items.is_empty() {
            self.latest_plan_entry_id = None;
            // 1. 收到空任务清单时同步移除当前回合已有的任务卡片，避免正文与底栏状态不一致
            let mut remove_idx = None;
            for (idx, e) in self.entries.iter().enumerate().rev() {
                if matches!(e.kind, EntryKind::User { .. }) {
                    break;
                }
                if matches!(e.kind, EntryKind::Plan { .. }) {
                    remove_idx = Some(idx);
                    break;
                }
            }
            if let Some(idx) = remove_idx {
                self.entries.remove(idx);
            }
            return;
        }
        // 2. 若当前回合（最近一条用户消息之后）已存在任务卡片，则原地更新内容，不重复堆叠多张清单
        for e in self.entries.iter_mut().rev() {
            if matches!(e.kind, EntryKind::User { .. }) {
                break;
            }
            if let EntryKind::Plan { items: existing, .. } = &mut e.kind {
                *existing = items;
                self.latest_plan_entry_id = Some(e.id);
                return;
            }
        }
        // 3. 当前回合首次出现任务清单时新建单行折叠卡片（完整清单固定展示在底部任务栏）
        let id = self.alloc_id();
        self.latest_plan_entry_id = Some(id);
        self.entries.push(Entry {
            id,
            text: String::new(),
            kind: EntryKind::Plan {
                items,
                expanded: self.default_plan_expanded,
            },
        });
    }

    pub fn push_notice(&mut self, text: impl Into<String>, is_error: bool) {
        let id = self.alloc_id();
        self.entries.push(Entry {
            id,
            text: text.into(),
            kind: EntryKind::Notice { is_error },
        });
    }

    pub fn finish_turn(&mut self, model_label: &str, stop_reason: &str, usage: Option<&TurnUsage>) {
        self.finish_open_thoughts();
        let finished_at = Instant::now();
        let started = self.turn_started.take();
        let first_token = self.turn_first_token.take();
        let stream_chunks = std::mem::take(&mut self.turn_stream_chunks);
        let elapsed = started
            .map(|t| finished_at.saturating_duration_since(t))
            .unwrap_or_default();
        let ttft = started
            .zip(first_token)
            .map(|(s, f)| f.saturating_duration_since(s));

        if let Some(u) = usage {
            self.total_input = self.total_input.saturating_add(u.input_tokens);
            self.total_output = self.total_output.saturating_add(u.output_tokens);
            self.total_cached_read = self.total_cached_read.saturating_add(u.cached_read_tokens);
        }

        let now = Local::now().format("%H:%M").to_string();
        let mut parts = vec![now];
        if !model_label.is_empty() {
            parts.push(model_label.to_string());
        }
        if elapsed.as_millis() > 0 {
            parts.push(format_duration(elapsed));
        }
        // 1. 首字延迟（TTFT）：过滤掉异步续答瞬时启动产生的 <1ms 伪零值
        if let Some(latency) = ttft
            && latency >= Duration::from_millis(1)
        {
            parts.push(format!("First Token {}", format_latency(latency)));
        }
        // 2. Token 生成速度：多流式块扣除首字等待时间，单块回退总耗时，避免分母过小失真
        if let Some(u) = usage {
            let gen_tokens = generated_tokens(u);
            if gen_tokens > 0 {
                let decode_dur = if stream_chunks >= 2 {
                    let after_first = ttft
                        .map(|t| elapsed.saturating_sub(t))
                        .unwrap_or(elapsed);
                    if after_first >= Duration::from_millis(50) {
                        after_first
                    } else {
                        elapsed
                    }
                } else {
                    elapsed
                };
                if decode_dur >= Duration::from_millis(50) {
                    let tps = gen_tokens as f64 / decode_dur.as_secs_f64();
                    parts.push(format_token_speed(tps));
                }
            }
        }
        if self.context_used > 0 {
            let prefix = if self.context_estimated { "~" } else { "" };
            let mut ctx = format!("{prefix}{}", format_short(self.context_used));
            if let Some(u) = usage {
                let denom = u.input_tokens + u.cached_read_tokens;
                if denom > 0 && u.cached_read_tokens > 0 {
                    let pct = (u.cached_read_tokens * 100) / denom;
                    ctx.push_str(&format!("(C{pct}%)"));
                }
            }
            parts.push(ctx);
        }
        if stop_reason == "cancelled" {
            parts.push("Cancelled".into());
        }
        let meta = format!("▣ {}", parts.join(" · "));

        // 1. 末条为未关闭的助手回答时直接附着轮次结束行
        if let Some(last) = self.entries.last_mut()
            && let EntryKind::Assistant { done_line } = &mut last.kind
                && done_line.is_none()
            {
                *done_line = Some(meta);
                return;
            }
        // 2. 本轮以工具/计划/思考结尾或被中断时，追加独立的轮次结束行，避免 ▣ 汇总丢失
        let has_turn_output = self
            .entries
            .iter()
            .rev()
            .take_while(|e| !matches!(e.kind, EntryKind::User { .. }))
            .any(|e| {
                !matches!(
                    &e.kind,
                    EntryKind::Assistant { done_line: Some(_) } if e.text.trim().is_empty()
                )
            });
        if has_turn_output || stop_reason == "cancelled" {
            let id = self.alloc_id();
            self.entries.push(Entry {
                id,
                text: String::new(),
                kind: EntryKind::Assistant {
                    done_line: Some(meta),
                },
            });
        }
    }

    /// 显式设置思考或工具条目的展开状态（侧栏点击子代理自动展开时使用）。
    ///
    /// 参数:
    /// - `id`: 时间线条目 ID
    /// - `expand`: 目标展开状态
    ///
    /// 返回:
    /// - 找到并更新目标条目时返回 `true`
    pub fn set_entry_expanded(&mut self, id: u64, expand: bool) -> bool {
        let mut matched = false;
        for e in &mut self.entries {
            if e.id == id {
                match &mut e.kind {
                    EntryKind::Thought { display, .. } => {
                        *display = if expand {
                            ThoughtDisplay::Expanded
                        } else {
                            ThoughtDisplay::Collapsed
                        };
                        matched = true;
                    }
                    EntryKind::Plan { expanded, .. } => {
                        *expanded = expand;
                        matched = true;
                    }
                    EntryKind::Tool {
                        expanded,
                        image_collapsed,
                        ..
                    } => {
                        *expanded = expand;
                        *image_collapsed = !expand;
                        matched = true;
                    }
                    EntryKind::User { .. } => {
                        matched = true;
                        if expand {
                            self.reveal_fold(id, FoldSection::UserText, true);
                        }
                    }
                    _ => {}
                }
                break;
            }
        }
        if matched && !expand {
            self.reset_entry_reveals(id);
        }
        matched
    }

    /// 提取当前回合的最后一条非空助手正文（用于回合结束后向微信推送最终答复）。
    ///
    /// 返回:
    /// - 命中时返回 `Some((entry_id, text))`，无正文时返回 `None`
    pub fn last_turn_final_assistant_text(&self) -> Option<(u64, String)> {
        format::last_turn_final_assistant_text(&self.entries)
    }

    pub fn toggle_entry(&mut self, id: u64) -> bool {
        let mut collapsed = false;
        let mut matched = false;
        for e in &mut self.entries {
            if e.id == id {
                match &mut e.kind {
                    EntryKind::Thought { display, .. } => {
                        // 常态 3 行预览或展开态点击即完全收起为单行；单行收起态点击恢复常态 3 行预览
                        *display = match *display {
                            ThoughtDisplay::Collapsed => ThoughtDisplay::Preview,
                            ThoughtDisplay::Preview | ThoughtDisplay::Expanded => {
                                ThoughtDisplay::Collapsed
                            }
                        };
                        collapsed = *display == ThoughtDisplay::Collapsed;
                        matched = true;
                        break;
                    }
                    EntryKind::Tool {
                        expanded,
                        ..
                    } => {
                        *expanded = !*expanded;
                        collapsed = !*expanded;
                        matched = true;
                        break;
                    }
                    EntryKind::Plan { expanded, .. } => {
                        *expanded = !*expanded;
                        collapsed = !*expanded;
                        matched = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
        if collapsed {
            self.reset_entry_reveals(id);
        }
        matched
    }

    /// 整条切换指定用户消息下全部附加小图的展开/收起状态（任意一张展开则全部收起，否则全部展开）。
    ///
    /// 参数:
    /// - `entry_id`: 用户消息条目 ID
    ///
    /// 返回:
    /// - 找到对应用户消息且存在图片时返回 `true`，否则返回 `false`
    pub fn toggle_user_images_all(&mut self, entry_id: u64) -> bool {
        for e in &mut self.entries {
            if e.id == entry_id {
                if let EntryKind::User { images } = &mut e.kind
                    && !images.is_empty()
                {
                    let next = !images.iter().any(|img| img.expanded);
                    for img in images.iter_mut() {
                        img.expanded = next;
                    }
                    return true;
                }
                break;
            }
        }
        false
    }

    /// 读取指定用户消息中的第 `image_index` 张图片芯片（供鼠标点击用外部看图器打开）。
    ///
    /// 参数:
    /// - `entry_id`: 用户消息条目 ID
    /// - `image_index`: 图片下标
    ///
    /// 返回:
    /// - 命中时返回 `Some(&ImageChip)`，否则返回 `None`
    pub fn user_image_chip(&self, entry_id: u64, image_index: usize) -> Option<&ImageChip> {
        self.entries.iter().find_map(|e| {
            if e.id == entry_id
                && let EntryKind::User { images } = &e.kind
            {
                images.get(image_index)
            } else {
                None
            }
        })
    }

    /// 批量设置默认及当前会话所有思考块的展示形态（供 `/thought` 即时生效）。
    ///
    /// 参数:
    /// - `display`: 目标思考展示形态（单行收起 / 3 行预览 / 全部展开）
    pub fn apply_thought_display_all(&mut self, display: ThoughtDisplay) {
        self.default_thought_display = display;
        for e in &mut self.entries {
            if let EntryKind::Thought { display: cur, .. } = &mut e.kind {
                *cur = display;
                if display == ThoughtDisplay::Collapsed {
                    self.fold_reveals.retain(|(id, _), _| *id != e.id);
                }
            }
        }
    }

    /// 批量设置默认及当前会话待办卡片的展开状态（供 `/todos` 即时生效）。
    ///
    /// 参数:
    /// - `expanded`: 是否展开待办列表（`false` 表示收起为单行）
    pub fn apply_plan_expanded_all(&mut self, expanded: bool) {
        self.default_plan_expanded = expanded;
        for e in &mut self.entries {
            if let EntryKind::Plan { expanded: cur, .. } = &mut e.kind {
                *cur = expanded;
            }
        }
    }

    /// 判断以 `group_id` 为首条的连续读取探索组是否已展开为逐条 `读取 ...` 明细。
    pub fn is_read_group_expanded(&self, group_id: u64) -> bool {
        self.expanded_read_groups.contains(&group_id)
    }

    /// 切换指定连续读取探索组的展开/收起状态。
    pub fn toggle_read_group(&mut self, group_id: u64) -> bool {
        if !self.expanded_read_groups.remove(&group_id) {
            self.expanded_read_groups.insert(group_id);
        }
        true
    }

    pub fn toggle_all_details(&mut self, expand: bool) {
        self.fold_reveals.clear();
        self.full_file_reads.clear();
        self.expanded_read_groups.clear();
        for e in &mut self.entries {
            match &mut e.kind {
                EntryKind::Thought { display, .. } => {
                    *display = if expand {
                        ThoughtDisplay::Expanded
                    } else {
                        ThoughtDisplay::Collapsed
                    };
                }
                EntryKind::Tool {
                    expanded,
                    image_collapsed,
                    ..
                } => {
                    *expanded = expand;
                    *image_collapsed = !expand;
                    if expand {
                        self.expanded_read_groups.insert(e.id);
                    }
                }
                EntryKind::User { images } => {
                    for img in images {
                        img.expanded = expand;
                    }
                }
                _ => {}
            }
        }
    }

    pub fn nth_assistant_text(&self, n: usize) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .filter(|e| matches!(e.kind, EntryKind::Assistant { .. }) && !e.text.trim().is_empty())
            .nth(n.saturating_sub(1))
            .map(|e| e.text.as_str())
    }

    pub fn full_conversation_markdown(&self) -> String {
        format::export_conversation_markdown(&self.entries)
    }

    pub fn user_prompts(&self, limit: usize) -> Vec<(u64, String)> {
        format::collect_user_prompts(&self.entries, limit)
    }
}
