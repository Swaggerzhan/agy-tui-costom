//! 关联 ACP 启动调用与子会话；仅本地 agy 后端可补充日志摘要。

mod log;
mod metadata;
mod parent;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::transcript::{ToolSnapshot, format_duration, short_id};
use log::Cursor;
use metadata::{
    Launch, ReportedSubagentState, child_ids, field, parse_subagent_list, session_id_list,
};
use parent::ParentLog;

const LAUNCH_IDLE_TIMEOUT: Duration = Duration::from_secs(90);

/// 根据 `name` 判断该工具是否属于子代理启动族；消息发送和管理操作不新建卡片记录。
pub fn is_subagent_family_tool(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "invoke_subagent" | "swarm" | "run_workflow"
    )
}

/// 判断一次工具调用是否实际创建/启动子代理（排除 `swarm` 的查询、改名与终止等管理动作）。
pub(super) fn is_subagent_launch_call(name: &str, args: Option<&Value>) -> bool {
    if !is_subagent_family_tool(name) {
        return false;
    }
    if name.eq_ignore_ascii_case("swarm") {
        let action = args
            .map(|value| field(value, &["action", "Action"]).to_ascii_lowercase())
            .unwrap_or_default();
        return action.is_empty() || action == "add";
    }
    true
}

fn is_tool_succeeded(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "completed" | "succeeded" | "done"
    )
}

fn is_tool_failed(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "failed" | "error" | "cancelled" | "canceled"
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StepSignature {
    kind: String,
    status: String,
    has_error: bool,
    has_content: bool,
    tool_calls_len: usize,
    output_tokens: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Launching,
    Launched,
    Running,
    Completed,
    Stopped,
    Failed,
}

impl Phase {
    /// 按当前工具描述语言风格返回阶段标签；仅启动成功时不推断子任务已经结束。
    ///
    /// 参数:
    /// - `style`: 工具与侧栏语言风格（中文或英文语义）
    ///
    /// 返回:
    /// - 对应的短状态标签
    pub fn label_styled(self, style: crate::ui::rows::ToolLabelStyle) -> &'static str {
        match (style, self) {
            (crate::ui::rows::ToolLabelStyle::Zh, Self::Launching) => "启动中",
            (crate::ui::rows::ToolLabelStyle::Zh, Self::Launched) => "已启动",
            (crate::ui::rows::ToolLabelStyle::Zh, Self::Running) => "运行中",
            (crate::ui::rows::ToolLabelStyle::Zh, Self::Completed) => "已完成",
            (crate::ui::rows::ToolLabelStyle::Zh, Self::Stopped) => "已停止",
            (crate::ui::rows::ToolLabelStyle::Zh, Self::Failed) => "失败",
            (crate::ui::rows::ToolLabelStyle::Semantic, Self::Launching) => "Launching",
            (crate::ui::rows::ToolLabelStyle::Semantic, Self::Launched) => "Launched",
            (crate::ui::rows::ToolLabelStyle::Semantic, Self::Running) => "Running",
            (crate::ui::rows::ToolLabelStyle::Semantic, Self::Completed) => "Completed",
            (crate::ui::rows::ToolLabelStyle::Semantic, Self::Stopped) => "Stopped",
            (crate::ui::rows::ToolLabelStyle::Semantic, Self::Failed) => "Failed",
        }
    }

    /// 返回当前阶段是否已有明确的结束或停止信号。
    pub fn finished(self) -> bool {
        matches!(self, Self::Completed | Self::Stopped | Self::Failed)
    }
}

pub struct Agent {
    pub entry_id: u64,
    pub phase: Phase,
    tool: String,
    launch: Launch,
    pub id: Option<String>,
    started: Instant,
    last_activity: Instant,
    cursor: Cursor,
    observed_model: String,
    reported_to_parent: bool,
    current_tool: String,
    reply: String,
    first_stamp: Option<chrono::DateTime<chrono::FixedOffset>>,
    last_stamp: Option<chrono::DateTime<chrono::FixedOffset>>,
    observed_duration: Duration,
    last_step: Option<u64>,
    last_planner_step: Option<u64>,
    seen_steps: HashMap<u64, StepSignature>,
    killed_by_parent: bool,
    last_wakeup_entry_id: Option<u64>,
    tokens: u64,
}

impl Agent {
    /// 用已合并的 ACP 工具快照 `tool` 初始化单个子任务记录。
    fn new(tool: &ToolSnapshot<'_>, launch: Launch, id: Option<String>) -> Self {
        Self {
            entry_id: tool.entry_id,
            tool: tool.name.into(),
            launch,
            id,
            phase: Phase::Launching,
            started: Instant::now(),
            last_activity: Instant::now(),
            cursor: Cursor::default(),
            observed_model: String::new(),
            reported_to_parent: false,
            current_tool: String::new(),
            tokens: 0,
            reply: String::new(),
            first_stamp: None,
            last_stamp: None,
            observed_duration: Duration::ZERO,
            last_step: None,
            last_planner_step: None,
            seen_steps: HashMap::new(),
            killed_by_parent: false,
            last_wakeup_entry_id: None,
        }
    }

    /// 将当前子代理收敛为明确的已停止状态，并清理当前执行工具。
    fn mark_stopped(&mut self, killed_by_parent: bool) {
        self.phase = Phase::Stopped;
        self.current_tool.clear();
        if killed_by_parent {
            self.killed_by_parent = true;
        }
    }

    /// 按是否已向父会话汇报过结果，将活跃子代理收敛为 `Completed` 或 `Stopped`。
    fn settle_idle(&mut self) {
        self.phase = if self.reported_to_parent {
            Phase::Completed
        } else {
            Phase::Stopped
        };
        self.current_tool.clear();
    }

    /// 返回子代理纯角色名称（去除重复状态前缀，供侧边栏配合前置状态图标精简展示）。
    pub fn role_label(&self) -> &str {
        [&self.launch.role, &self.launch.kind, &self.tool]
            .into_iter()
            .find(|s| !s.is_empty())
            .map(String::as_str)
            .unwrap_or(&self.tool)
    }

    /// 返回角色与阶段的单行摘要（适配中文/英文语义风格），供正文卡片使用。
    ///
    /// 参数:
    /// - `style`: 当前语义语言风格
    ///
    /// 返回:
    /// - 格式化后的 `<阶段> · <角色>` 单行摘要
    pub fn headline_styled(&self, style: crate::ui::rows::ToolLabelStyle) -> String {
        format!("{} · {}", self.phase.label_styled(style), self.role_label())
    }

    /// 返回可确认的模型、会话、工具及用量，不展示日志步骤或思考正文。
    pub fn details(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let model = if self.observed_model.is_empty() {
            &self.launch.model
        } else {
            &self.observed_model
        };
        if !model.is_empty() {
            lines.push(format!("模型：{model}"));
        }
        if !self.launch.kind.is_empty() {
            lines.push(format!("类型：{}", self.launch.kind));
        }
        if let Some(id) = &self.id {
            lines.push(format!("会话：#{}", short_id(id)));
        }
        if !self.launch.task.is_empty() {
            lines.push(format!("任务：{}", self.launch.task));
        }
        if !self.current_tool.is_empty() && self.phase == Phase::Running {
            lines.push(format!("当前工具：{}", self.current_tool));
        }
        if self.tokens > 0 {
            lines.push(format!("累计输出：{} token", self.tokens));
        }
        if !self.reply.is_empty() {
            lines.push(format!("回复：{}", self.reply));
        }
        lines
    }

    /// 返回观察到的运行时间；未收到运行证据时不显示估算耗时。
    pub fn elapsed_label(&self) -> String {
        if self.phase.finished() && self.first_stamp.is_some() {
            format_duration(self.observed_duration)
        } else if self.phase == Phase::Running {
            format_duration(if self.first_stamp.is_some() {
                self.observed_duration + self.last_activity.elapsed()
            } else {
                self.started.elapsed()
            })
        } else {
            String::new()
        }
    }

    /// 归纳 `row` 的模型、工具与终态；`parent_id` 用于区分向父会话和其他代理发送的消息。
    ///
    /// 返回:
    /// - 本条记录为新记录或同一步状态发生变化时返回 `true`，完全重复回放返回 `false`
    fn observe(&mut self, row: &Value, parent_id: &str) -> bool {
        if self.killed_by_parent {
            return false;
        }
        let kind = row["type"].as_str().unwrap_or("");
        let status_upper = row["status"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_ascii_uppercase();
        let has_error = !row["error"].is_null()
            && row["error"]
                .as_str()
                .is_none_or(|text| !text.trim().is_empty());
        let has_content = row["content"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty());
        let tool_calls = row["tool_calls"]
            .as_array()
            .filter(|calls| !calls.is_empty());
        let tool_calls_len = tool_calls.map_or(0, Vec::len);
        let output_tokens = row["output_tokens"].as_u64().unwrap_or(0);

        // 1. 按步骤签名去重：完全一致的回放直接跳过，但同一步状态发生跃迁（如 RUNNING -> CANCELED/DONE）必须放行且不重复累加 token
        let step_index = row["step_index"].as_u64();
        let mut token_delta = output_tokens;
        if let Some(step) = step_index {
            let sig = StepSignature {
                kind: kind.to_string(),
                status: status_upper.clone(),
                has_error,
                has_content,
                tool_calls_len,
                output_tokens,
            };
            if let Some(prev) = self.seen_steps.get(&step) {
                if *prev == sig {
                    return false;
                }
                token_delta = output_tokens.saturating_sub(prev.output_tokens);
            }
            self.seen_steps.insert(step, sig);
            self.last_step = Some(self.last_step.map_or(step, |prev| prev.max(step)));
        }

        if let Some(stamp) = row["created_at"]
            .as_str()
            .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
        {
            let first = *self.first_stamp.get_or_insert(stamp);
            if self.last_stamp.is_none_or(|prev| stamp >= prev) {
                self.last_stamp = Some(stamp);
                self.observed_duration = (stamp - first).to_std().unwrap_or_default();
            }
        }

        // 仅允许当前回合或更新步骤驱动阶段切换，避免旧回合记录覆盖新回合状态
        let is_current_or_newer_turn =
            step_index.is_none_or(|step| self.last_planner_step.is_none_or(|p| step >= p));

        if matches!(kind, "SESSION_FAILED" | "CONVERSATION_FAILED") {
            if is_current_or_newer_turn {
                self.phase = Phase::Failed;
                self.current_tool.clear();
            }
            return true;
        }
        if matches!(kind, "CANCELLED" | "CANCELED") {
            if is_current_or_newer_turn {
                self.mark_stopped(false);
            }
            return true;
        }
        if kind != "PLANNER_RESPONSE" {
            // 2. agy 真实日志将中断标记在 GENERIC / PLANNER_RESPONSE 的 `status: "CANCELED"` 字段中；
            //    单个工具调用失败（GENERIC + status: ERROR）不代表子代理终止，不能误判为 Failed
            if matches!(status_upper.as_str(), "CANCELED" | "CANCELLED") {
                if is_current_or_newer_turn {
                    self.mark_stopped(false);
                }
            } else if kind == "GENERIC"
                && is_current_or_newer_turn
                && ((matches!(status_upper.as_str(), "RUNNING" | "PENDING" | "IN_PROGRESS")
                    && !self.phase.finished())
                    || (matches!(status_upper.as_str(), "DONE" | "ERROR")
                        && self.phase == Phase::Running))
            {
                self.last_activity = Instant::now();
            }
            return true;
        }

        // 3. PLANNER_RESPONSE：先累加增量 token 与观测模型，再按状态与 tool_calls 决定阶段
        if let Some(model) = row["model"].as_str()
            && !model.is_empty()
        {
            self.observed_model = model.into();
        }
        self.tokens = self.tokens.saturating_add(token_delta);

        if step_index.is_some_and(|step| self.last_planner_step.is_some_and(|p| step < p)) {
            return true;
        }
        if let Some(step) = step_index {
            self.last_planner_step = Some(step);
        }

        if matches!(status_upper.as_str(), "CANCELED" | "CANCELLED") {
            self.mark_stopped(false);
            return true;
        }
        if matches!(status_upper.as_str(), "ERROR" | "FAILED") || has_error {
            self.phase = Phase::Failed;
            self.current_tool.clear();
            return true;
        }

        self.current_tool.clear();
        if let Some(calls) = tool_calls {
            self.phase = Phase::Running;
            self.last_activity = Instant::now();
            // 仅摘录明确发往父会话的回复，不展示思考、参数清单或逐步日志
            for call in calls {
                let name = call["name"].as_str().unwrap_or("");
                self.current_tool = name.to_string();
                if name == "send_message"
                    && field(&call["args"], &["Recipient", "recipient"]) == parent_id
                {
                    self.reported_to_parent = true;
                    self.reply = field(&call["args"], &["Message", "message"])
                        .chars()
                        .take(160)
                        .collect();
                }
            }
        } else if status_upper == "DONE" {
            // 无 tool_calls 且 status == DONE 表示本轮执行已结束进入 idle，不再保持 Running
            self.phase = if self.reported_to_parent || has_content {
                Phase::Completed
            } else {
                Phase::Stopped
            };
        } else {
            self.phase = Phase::Running;
            self.last_activity = Instant::now();
        }
        true
    }
}

#[derive(Default)]
pub struct Tracker {
    root: Option<PathBuf>,
    parent: ParentLog,
    pub agents: Vec<Agent>,
    last_poll: Option<Instant>,
    next_agent: usize,
}

impl Tracker {
    /// 仅为明确启动的本地 agy 设置 `root`；解析失败时保留纯协议显示。
    pub fn enable_local(&mut self, root: PathBuf) {
        self.root = root.canonicalize().ok();
    }

    /// 返回已启用的本地 `agy` 会话脑根目录（只读，未启用时返回 `None`）。
    pub fn local_root(&self) -> Option<&std::path::Path> {
        self.root.as_deref()
    }

    /// 会话切换或断连时清除展示记录与所有日志偏移，但保留后端设置。
    pub fn clear(&mut self) {
        *self = Self {
            root: self.root.take(),
            ..Self::default()
        };
    }

    /// 创建一个共享相同本地日志根目录的全新空子代理追踪器（供新建并行会话使用）。
    ///
    /// 返回:
    /// - 保留 `root` 配置的空 `Tracker`
    pub fn fresh_with_same_root(&self) -> Self {
        Self {
            root: self.root.clone(),
            ..Self::default()
        }
    }

    /// 【子代理】【接收工具事件】合并子代理启动、`manage_subagents` 管理操作、`swarm` 终止以及 `send_message` 唤醒事件。
    pub fn update(&mut self, tool: ToolSnapshot<'_>) {
        if tool.name.eq_ignore_ascii_case("manage_subagents") {
            self.handle_manage_subagents(tool);
            return;
        }
        if tool.name.eq_ignore_ascii_case("send_message") {
            self.handle_send_message_wakeup(tool);
            return;
        }
        if tool.name.eq_ignore_ascii_case("swarm") {
            let action = tool
                .raw_input
                .map(|value| field(value, &["action", "Action"]).to_ascii_lowercase())
                .unwrap_or_default();
            if action == "kill" {
                self.handle_swarm_kill(tool);
                return;
            }
            if matches!(action.as_str(), "status" | "models" | "title" | "model") {
                return;
            }
        }
        if !is_subagent_family_tool(tool.name) {
            return;
        }
        let mut launch = Launch::from_args(tool.raw_input.unwrap_or(&Value::Null));
        if launch.role.is_empty() && launch.kind.is_empty() && tool.title != tool.name {
            launch.role = tool.title.into();
        }
        let ids = child_ids(tool.output);
        // 1. 将临时启动记录绑定到返回的会话，多代理调用允许一个条目关联多个会话
        if !self
            .agents
            .iter()
            .any(|agent| agent.entry_id == tool.entry_id)
        {
            self.parent.saw_restart_stop = false;
            self.agents.push(Agent::new(&tool, launch.clone(), None));
        }
        for id in ids {
            if self
                .agents
                .iter()
                .any(|agent| agent.entry_id == tool.entry_id && agent.id.as_ref() == Some(&id))
            {
                continue;
            }
            if let Some(agent) = self
                .agents
                .iter_mut()
                .find(|agent| agent.entry_id == tool.entry_id && agent.id.is_none())
            {
                agent.id = Some(id);
            } else {
                self.agents
                    .push(Agent::new(&tool, launch.clone(), Some(id)));
            }
        }
        // 2. 不用启动工具的迟到通知覆盖子日志已经确认的终态
        for agent in self
            .agents
            .iter_mut()
            .filter(|agent| agent.entry_id == tool.entry_id)
        {
            agent.launch = launch.clone();
            if matches!(agent.phase, Phase::Launching | Phase::Launched) {
                agent.phase = if is_tool_failed(tool.status) {
                    Phase::Failed
                } else if is_tool_succeeded(tool.status) {
                    Phase::Launched
                } else {
                    agent.phase
                };
            }
        }
    }

    /// 处理 `manage_subagents` 的 `kill_all`、`kill` 与 `list` 完成事件，及时收敛已被终止或已空闲的子代理。
    fn handle_manage_subagents(&mut self, tool: ToolSnapshot<'_>) {
        if !is_tool_succeeded(tool.status) {
            return;
        }
        let raw_input = tool.raw_input.unwrap_or(&Value::Null);
        let action = field(raw_input, &["Action", "action"]).to_ascii_lowercase();
        match action.as_str() {
            "kill_all" => {
                for agent in &mut self.agents {
                    if agent.entry_id < tool.entry_id && !agent.phase.finished() {
                        agent.mark_stopped(true);
                    }
                }
            }
            "kill" => {
                let mut target_ids = session_id_list(
                    raw_input,
                    &["ConversationIds", "conversationIds", "conversation_ids"],
                );
                for id in child_ids(tool.output) {
                    if !target_ids.contains(&id) {
                        target_ids.push(id);
                    }
                }
                if target_ids.is_empty() {
                    return;
                }
                for agent in &mut self.agents {
                    if agent.entry_id < tool.entry_id
                        && !agent.phase.finished()
                        && agent
                            .id
                            .as_ref()
                            .is_some_and(|id| target_ids.contains(id))
                    {
                        agent.mark_stopped(true);
                    }
                }
            }
            "list" => {
                let known_ids: Vec<&str> = self
                    .agents
                    .iter()
                    .filter(|agent| agent.entry_id < tool.entry_id)
                    .filter_map(|agent| agent.id.as_deref())
                    .collect();
                let report = parse_subagent_list(tool.output, &known_ids);
                for agent in &mut self.agents {
                    if agent.entry_id >= tool.entry_id || agent.phase.finished() {
                        continue;
                    }
                    if let Some(id) = agent.id.as_deref() {
                        if let Some(&state) = report.states.get(id) {
                            match state {
                                ReportedSubagentState::Running => {}
                                ReportedSubagentState::Idle => agent.settle_idle(),
                                ReportedSubagentState::Stopped => agent.mark_stopped(false),
                                ReportedSubagentState::Failed => {
                                    agent.phase = Phase::Failed;
                                    agent.current_tool.clear();
                                }
                            }
                        } else if report.complete_snapshot
                            && agent.tool.eq_ignore_ascii_case("invoke_subagent")
                        {
                            agent.settle_idle();
                        }
                    } else if report.complete_snapshot
                        && report.states.is_empty()
                        && agent.tool.eq_ignore_ascii_case("invoke_subagent")
                    {
                        agent.mark_stopped(false);
                    }
                }
            }
            _ => {}
        }
    }

    /// 处理 `swarm(action: "kill")` 完成事件，将对应的 swarm 子代理收敛为已停止。
    fn handle_swarm_kill(&mut self, tool: ToolSnapshot<'_>) {
        if !is_tool_succeeded(tool.status) {
            return;
        }
        let raw_input = tool.raw_input.unwrap_or(&Value::Null);
        let name = field(raw_input, &["name", "Name"]);
        let target_ids = child_ids(tool.output);
        if name.is_empty() && target_ids.is_empty() {
            return;
        }
        let prefix = format!("{name}-");
        for agent in &mut self.agents {
            if agent.entry_id >= tool.entry_id
                || !agent.tool.eq_ignore_ascii_case("swarm")
                || agent.phase.finished()
            {
                continue;
            }
            let id_matched = agent
                .id
                .as_ref()
                .is_some_and(|id| target_ids.contains(id));
            let name_matched = !name.is_empty()
                && (agent.launch.role == name || agent.launch.role.starts_with(&prefix));
            if id_matched || name_matched {
                agent.mark_stopped(true);
            }
        }
    }

    /// 父会话通过 `send_message` 唤醒此前已空闲的子代理时，重新开启本地日志观察。
    fn handle_send_message_wakeup(&mut self, tool: ToolSnapshot<'_>) {
        if is_tool_failed(tool.status) {
            return;
        }
        let recipient = tool
            .raw_input
            .map(|value| field(value, &["Recipient", "recipient"]))
            .unwrap_or_default();
        if recipient.is_empty() {
            return;
        }
        for agent in &mut self.agents {
            if agent.id.as_deref() == Some(recipient.as_str())
                && agent.entry_id < tool.entry_id
                && !agent.killed_by_parent
                && agent.phase.finished()
                && agent.last_wakeup_entry_id != Some(tool.entry_id)
            {
                agent.last_wakeup_entry_id = Some(tool.entry_id);
                agent.phase = Phase::Launched;
                agent.reported_to_parent = false;
                agent.current_tool.clear();
                agent.last_activity = Instant::now();
            }
        }
    }

    /// 返回是否还有需要观察的本地日志；缺失的日志不会永久唤醒终端。
    pub fn watching(&self) -> bool {
        self.root.is_some() && self.agents.iter().any(Self::watch_agent)
    }

    /// 返回 `agent` 是否仍需轮询（未到终态的本地子代理在 `poll()` 内按规则观测或超时收敛）。
    fn watch_agent(agent: &Agent) -> bool {
        !agent.phase.finished()
    }

    /// 【子代理】【恢复会话结算】历史会话加载完成后一次性追平父/子日志，并将无实时运行证据的历史子代理收敛为终态，
    /// 彻底避免恢复旧会话时将已停止的子代理误判为「启动中 / 已启动 / 运行中」。
    ///
    /// 参数:
    /// - `parent_id`: 当前恢复的父会话 ID
    pub fn on_session_loaded(&mut self, parent_id: Option<&str>) {
        const LOAD_READ_CAP: u64 = 16 * 1024 * 1024;
        // 1. 若具备本地日志目录与父会话 ID，立即追平父日志与全部已关联子日志以恢复真实的已完成/失败状态
        if let Some((root, pid)) = self.root.as_deref().zip(parent_id) {
            let _ = self
                .parent
                .reconcile_with_cap(root, pid, &mut self.agents, LOAD_READ_CAP);
            for agent in &mut self.agents {
                if agent.killed_by_parent || agent.phase == Phase::Failed {
                    continue;
                }
                if let Some(id) = agent.id.clone()
                    && id != pid
                {
                    for record in agent.cursor.read_bounded(root, &id, LOAD_READ_CAP) {
                        agent.observe(&record, pid);
                    }
                }
            }
            self.last_poll = Some(Instant::now());
        }

        // 2. 追平后仍未落定终态的历史子代理：仅保留 60 秒内仍有日志写入的活跃任务，其余全部收敛为已停止/已完成
        let now_utc = chrono::Utc::now();
        let saw_restart_stop = self.parent.saw_restart_stop;
        for agent in &mut self.agents {
            if agent.phase.finished() {
                continue;
            }
            match agent.phase {
                Phase::Launching | Phase::Launched => {
                    agent.mark_stopped(false);
                }
                Phase::Running => {
                    let is_stale = saw_restart_stop
                        || agent.id.is_none()
                        || agent.last_stamp.is_none_or(|ts| {
                            now_utc.signed_duration_since(ts.with_timezone(&chrono::Utc))
                                > chrono::Duration::seconds(60)
                        });
                    if is_stale {
                        agent.settle_idle();
                    }
                }
                Phase::Completed | Phase::Stopped | Phase::Failed => {}
            }
        }
    }

    /// 【子代理】【刷新摘要】按 250 毫秒节拍观察 `parent_id` 及其已识别的子日志，返回是否需要重绘。
    pub fn poll(&mut self, parent_id: Option<&str>) -> bool {
        let Some((root, parent_id)) = self.root.as_deref().zip(parent_id) else {
            return false;
        };
        if self.agents.is_empty()
            || self
                .last_poll
                .is_some_and(|last| last.elapsed() < Duration::from_millis(250))
        {
            return false;
        }
        self.last_poll = Some(Instant::now());
        let mut changed = false;
        // 1. 只要仍有活跃子代理，就持续轻量监听父日志，既可补齐缺失 ID 也能实时感知服务端重启停止通知
        if self.agents.iter().any(Self::watch_agent) {
            let outcome = self.parent.reconcile(root, parent_id, &mut self.agents);
            changed |= outcome.changed;
            if outcome.restart_stopped_now {
                for agent in &mut self.agents {
                    if !agent.phase.finished() {
                        agent.settle_idle();
                        changed = true;
                    }
                }
            }
        }
        // 2. 每个节拍最多读取八个子日志，避免大量并发任务阻塞输入
        let count = self.agents.len();
        for _ in 0..count.min(8) {
            let agent = &mut self.agents[self.next_agent % count];
            self.next_agent = (self.next_agent + 1) % count;
            if !Self::watch_agent(agent) {
                continue;
            }
            if let Some(id) = &agent.id
                && id != parent_id
            {
                for record in agent.cursor.read(root, id) {
                    changed |= agent.observe(&record, parent_id);
                }
            }
            if matches!(agent.phase, Phase::Launching | Phase::Launched)
                && agent.last_activity.elapsed() >= LAUNCH_IDLE_TIMEOUT
            {
                agent.mark_stopped(false);
                changed = true;
            }
        }
        changed
    }
}
