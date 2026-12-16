//! 从 ACP 启动工具的入参与返回值提取展示字段，不采用后端指定的任意文件路径。

use std::collections::HashMap;

use serde_json::Value;

use crate::paths::{is_safe_session_id, parse_file_uri};

#[derive(Clone, Debug, Default)]
pub(super) struct Launch {
    pub role: String,
    pub model: String,
    pub kind: String,
    pub task: String,
}

/// 读取 `args` 中首个匹配 `keys` 的文本，兼容日志双重编码的字符串。
pub(super) fn field(args: &Value, keys: &[&str]) -> String {
    let raw = keys
        .iter()
        .find_map(|key| args[*key].as_str())
        .unwrap_or("");
    let decoded = serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.to_owned());
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Launch {
    /// 将 `args` 转换为角色、模型、类型和任务摘要，缺失的字段保持为空。
    pub fn from_args(args: &Value) -> Self {
        Self {
            role: field(args, &["Role", "role", "Name", "name"]),
            model: field(args, &["Model", "model"]),
            kind: field(args, &["TypeName", "typeName", "type_name"]),
            task: field(args, &["Prompt", "prompt", "Task", "task"])
                .chars()
                .take(300)
                .collect(),
        }
    }

    /// 根据 `other` 的非空字段确认两个来源描述了相同的启动请求。
    pub fn matches(&self, other: &Self) -> bool {
        (!self.role.is_empty() || !self.task.is_empty())
            && self.role == other.role
            && self.task == other.task
    }
}

/// 【子代理】【解析标识】从结构化结果或带说明的 JSON 中提取去重的合法会话标识。
pub(super) fn child_ids(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut rest = text;
    // 1. 逐个解析完整 JSON 值，同时兼容说明文字包裹的多代理结果
    while let Some(start) = rest.find(['{', '[']) {
        rest = &rest[start..];
        let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        if let Some(Ok(value)) = stream.next() {
            collect_ids(&value, &mut ids);
            rest = &rest[stream.byte_offset()..];
        } else {
            rest = &rest[1..];
        }
    }
    ids
}

/// 收集 `value` 中明确命名的子会话标识；日志 URI 仅用于识别标识，不用作读取路径。
fn collect_ids(value: &Value, ids: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            let explicit = field(value, &["conversationId", "conversation_id"]);
            let uri_id = || {
                let path = parse_file_uri(value.get("logAbsoluteUri")?.as_str()?)?;
                if !path.ends_with(".system_generated/logs/transcript.jsonl") {
                    return None;
                }
                let log_dir = path.ancestors().nth(3)?;
                Some(log_dir.file_name()?.to_str()?.to_owned())
            };
            let candidate = if explicit.is_empty() {
                uri_id()
            } else {
                Some(explicit)
            };
            if let Some(id) = candidate
                && is_safe_session_id(&id)
                && !ids.contains(&id)
            {
                ids.push(id);
            }
            for child in object.values() {
                collect_ids(child, ids);
            }
        }
        Value::Array(children) => {
            for child in children {
                collect_ids(child, ids);
            }
        }
        _ => {}
    }
}

/// 从 `args` 提取合法的会话 ID 列表（兼容数组、双重编码 JSON 数组与单字符串字段）。
pub(super) fn session_id_list(args: &Value, keys: &[&str]) -> Vec<String> {
    let mut ids = Vec::new();
    let push_id = |raw: &str, ids: &mut Vec<String>| {
        let decoded = serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.to_owned());
        let id = decoded.trim();
        if is_safe_session_id(id) && !ids.iter().any(|seen| seen == id) {
            ids.push(id.to_owned());
        }
    };
    for key in keys {
        match &args[*key] {
            Value::Array(items) => {
                for item in items {
                    if let Some(raw) = item.as_str() {
                        push_id(raw, &mut ids);
                    }
                }
            }
            Value::String(raw) => {
                let decoded =
                    serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.to_owned());
                if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(decoded.trim()) {
                    for item in items {
                        if let Some(s) = item.as_str() {
                            push_id(s, &mut ids);
                        }
                    }
                } else {
                    push_id(&decoded, &mut ids);
                }
            }
            _ => {}
        }
    }
    ids
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReportedSubagentState {
    Running,
    Idle,
    Stopped,
    Failed,
}

#[derive(Debug, Default)]
pub(super) struct SubagentListReport {
    /// 是否确认返回内容构成一份完整的直接子代理活跃清单（结构化数组或明确声明「无活跃子代理」）。
    pub complete_snapshot: bool,
    /// 从清单中解析出的各子代理状态。
    pub states: HashMap<String, ReportedSubagentState>,
}

/// 【子代理】【解析清单】从 `manage_subagents(Action: "list")` 返回文本中解析活跃状态，兼容 JSON 与常见纯文本格式。
pub(super) fn parse_subagent_list(output: &str, known_ids: &[&str]) -> SubagentListReport {
    let mut report = SubagentListReport::default();
    let mut rest = output;
    while let Some(start) = rest.find(['{', '[']) {
        rest = &rest[start..];
        let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        if let Some(Ok(value)) = stream.next() {
            collect_list_value(&value, &mut report);
            rest = &rest[stream.byte_offset()..];
        } else {
            rest = &rest[1..];
        }
    }
    if report.complete_snapshot || !report.states.is_empty() {
        return report;
    }

    let lower = output.to_ascii_lowercase();
    if [
        "no active subagent",
        "no direct subagent",
        "no running subagent",
        "no subagents",
        "active subagents: none",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        report.complete_snapshot = true;
        return report;
    }

    for line in output.lines() {
        let mut matched: Option<&str> = None;
        let mut multiple = false;
        for &id in known_ids {
            if !id.is_empty() && line.contains(id) {
                if matched.is_some() {
                    multiple = true;
                    break;
                }
                matched = Some(id);
            }
        }
        if multiple {
            continue;
        }
        let Some(id) = matched else {
            continue;
        };
        let without_id = line.replace(id, " ");
        if let Some(state) = classify_state_line(&without_id) {
            report.states.insert(id.to_owned(), state);
        }
    }
    report
}

fn collect_list_value(value: &Value, report: &mut SubagentListReport) {
    match value {
        Value::Array(items) => {
            if items.is_empty() {
                report.complete_snapshot = true;
                return;
            }
            let mut saw_entry = false;
            for item in items {
                saw_entry |= collect_list_entry(item, report);
            }
            if saw_entry {
                report.complete_snapshot = true;
            }
        }
        Value::Object(map) => {
            for key in [
                "subagents",
                "agents",
                "directSubagents",
                "direct_subagents",
                "items",
            ] {
                if let Some(Value::Array(items)) = map.get(key) {
                    if items.is_empty() {
                        report.complete_snapshot = true;
                    } else {
                        let mut saw_entry = false;
                        for item in items {
                            saw_entry |= collect_list_entry(item, report);
                        }
                        if saw_entry {
                            report.complete_snapshot = true;
                        }
                    }
                }
            }
            let _ = collect_list_entry(value, report);
        }
        _ => {}
    }
}

fn collect_list_entry(value: &Value, report: &mut SubagentListReport) -> bool {
    let Value::Object(_) = value else {
        return false;
    };
    let id = field(value, &["conversationId", "conversation_id", "id"]);
    if !is_safe_session_id(&id) {
        return false;
    }
    let raw_state = field(
        value,
        &["liveState", "live_state", "state", "status", "phase"],
    );
    if let Some(state) = parse_reported_state(&raw_state) {
        report.states.insert(id, state);
    }
    true
}

fn parse_reported_state(raw: &str) -> Option<ReportedSubagentState> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "running" | "working" | "active" | "in_progress" | "in-progress" | "starting"
        | "launching" | "busy" => Some(ReportedSubagentState::Running),
        "idle" | "waiting" | "done" | "completed" | "finished" | "ready" => {
            Some(ReportedSubagentState::Idle)
        }
        "stopped" | "killed" | "canceled" | "cancelled" | "terminated" | "exited" => {
            Some(ReportedSubagentState::Stopped)
        }
        "failed" | "error" | "crashed" => Some(ReportedSubagentState::Failed),
        _ => None,
    }
}

fn classify_state_line(line: &str) -> Option<ReportedSubagentState> {
    let tokens: Vec<String> = line
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if tokens
        .iter()
        .any(|t| matches!(t.as_str(), "running" | "working" | "in_progress" | "starting" | "launching" | "busy"))
    {
        return Some(ReportedSubagentState::Running);
    }
    if tokens
        .iter()
        .any(|t| matches!(t.as_str(), "failed" | "error" | "crashed"))
    {
        return Some(ReportedSubagentState::Failed);
    }
    if tokens.iter().any(|t| {
        matches!(
            t.as_str(),
            "killed" | "stopped" | "canceled" | "cancelled" | "terminated" | "exited"
        )
    }) {
        return Some(ReportedSubagentState::Stopped);
    }
    if tokens
        .iter()
        .any(|t| matches!(t.as_str(), "idle" | "waiting" | "done" | "completed" | "finished"))
    {
        return Some(ReportedSubagentState::Idle);
    }
    None
}
