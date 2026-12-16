//! 子代理协议状态、日志增量游标与会话隔离测试。

use super::*;
use serde_json::json;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
struct Logs(PathBuf);

impl Logs {
    /// 创建当前测试专用的空日志根目录并返回清理守卫。
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "agy-tui-agents-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    /// 向 `id` 对应的模拟日志追加原始字节 `text`。
    fn append(&self, id: &str, text: &str) {
        let file = crate::paths::agy_transcript_path(&self.0, id).unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    /// 原地覆盖 `id` 对应的模拟日志内容（模拟 agy 将步骤状态原地改写为 CANCELED/DONE）。
    fn overwrite(&self, id: &str, text: &str) {
        let file = crate::paths::agy_transcript_path(&self.0, id).unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text.as_bytes()).unwrap();
    }
}

impl Drop for Logs {
    /// 移除本测试创建的临时目录。
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 按 `entry`、`args`、`output` 和 `status` 构造一个 ACP 启动快照。
fn tool<'a>(entry: u64, args: &'a Value, output: &'a str, status: &'a str) -> ToolSnapshot<'a> {
    ToolSnapshot {
        entry_id: entry,
        name: "invoke_subagent",
        title: "invoke_subagent",
        status,
        raw_input: Some(args),
        output,
    }
}

/// 模拟下一次节拍，读取当前 `root` 对应的父子日志。
fn refresh(tracker: &mut Tracker, root: &Path) {
    tracker.enable_local(root.to_path_buf());
    tracker.last_poll = None;
    tracker.poll(Some("parent"));
}

/// 验证启动完成与子任务完成不同，且增量读取不会重复统计或提前处理半行。
#[test]
fn launcher_and_child_have_independent_lifetimes() {
    let logs = Logs::new();
    let mut tracker = Tracker::default();
    let args = json!({"Role":"校对","Model":"预设模型"});
    tracker.update(tool(1, &args, "", "in_progress"));
    tracker.update(tool(
        1,
        &args,
        "Created:\n{\"conversationId\":\"child\"}\nend",
        "completed",
    ));
    assert_eq!(tracker.agents.len(), 1);
    assert_eq!(tracker.agents[0].phase, Phase::Launched);
    assert!(!tracker.watching());
    logs.append("child", "not-json\n{\"type\":\"PLANNER_RESPONSE\",\"model\":\"实际模型\",\"output_tokens\":7,\"status\":\"DONE\",\"tool_calls\":[{\"name\":\"read\"}]}\n{\"type\":");
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].phase, Phase::Running);
    assert_eq!(tracker.agents[0].current_tool, "read");
    assert_eq!(tracker.agents[0].observed_model, "实际模型");
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].tokens, 7);
    logs.append("child", "\"PLANNER_RESPONSE\",\"tool_calls\":[{\"name\":\"send_message\",\"args\":{\"Recipient\":\"\\\"parent\\\"\"}}]}\n{\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"content\":\"完成\",\"output_tokens\":3}\n");
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].phase, Phase::Completed);
    assert_eq!(tracker.agents[0].tokens, 10);
    assert!(!tracker.watching());
    tracker.update(tool(1, &args, "", "completed"));
    assert_eq!(tracker.agents[0].phase, Phase::Completed);
}

/// 验证缺少 ACP 输出时可由当前父日志关联，且不能复用上次会话的缓存。
#[test]
fn parent_replay_matches_arguments_and_resets() {
    let logs = Logs::new();
    let launch = json!({"type":"PLANNER_RESPONSE", "tool_calls":[{"name":"invoke_subagent","args":{"Role":"\"研究\"","Prompt":"\"任务\""}}]});
    let result = json!({"type":"GENERIC","content":"Created the following subagent:\n{\"conversationId\":\"child\"}"});
    logs.append("parent", &format!("{launch}\n{result}\n"));
    let args = json!({"Role":"研究","Prompt":"任务"});
    let mut tracker = Tracker::default();
    tracker.update(tool(1, &args, "", "completed"));
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].id.as_deref(), Some("child"));
    tracker.clear();
    tracker.update(tool(2, &args, "", "completed"));
    tracker.poll(Some("unrelated"));
    assert_eq!(tracker.agents[0].id, None);
}

/// 验证多代理去重、失败状态和外部 URI 不会造成任意路径读取。
#[test]
fn group_results_keep_only_valid_distinct_ids() {
    let logs = Logs::new();
    let args = json!({"Role":"检查"});
    let mut tracker = Tracker::default();
    let result = r#"[{"conversationId":"one"},{"conversationId":"two"},{"conversationId":"../bad"},{"conversationId":"one"},{"logAbsoluteUri":"file:///etc/passwd"}]"#;
    tracker.update(tool(1, &args, result, "completed"));
    tracker.update(tool(1, &args, result, "completed"));
    assert_eq!(tracker.agents.len(), 2);
    logs.append("two", "{\"type\":\"SESSION_FAILED\"}\n");
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].phase, Phase::Launched);
    assert_eq!(tracker.agents[1].phase, Phase::Failed);
}

/// 验证单回合多并行子代理能通过父日志 FIFO 关联，且恢复历史会话时未完成子代理会收敛为 Completed / Stopped。
#[test]
fn resumed_session_reconciles_parallel_subagents_and_stops_stale_entries() {
    let logs = Logs::new();
    // 1. 父日志同一 PLANNER_RESPONSE 并行调用两个 invoke_subagent，附带一个普通 read_file
    let launch_row = json!({
        "type": "PLANNER_RESPONSE",
        "tool_calls": [
            {"name": "invoke_subagent", "args": {"Role": "\"审计员 A\"", "Prompt": "\"查布局\""}},
            {"name": "invoke_subagent", "args": {"Role": "\"审计员 B\"", "Prompt": "\"查配色\""}},
            {"name": "read_file", "args": {"Path": "\"src/main.rs\""}}
        ]
    });
    let res_a = json!({"type": "GENERIC", "content": "Created the following subagent:\n{\"conversationId\":\"child-a\"}"});
    let res_b = json!({"type": "GENERIC", "content": "Created the following subagent:\n{\"conversationId\":\"child-b\"}"});
    logs.append("parent", &format!("{launch_row}\n{res_a}\n{res_b}\n"));

    // 2. child-a 已向父会话汇报并完成；child-b 仅运行到旧时间戳后因服务重启中断
    logs.append(
        "child-a",
        concat!(
            "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-01-01T00:00:00Z\",\"tool_calls\":[{\"name\":\"send_message\",\"args\":{\"Recipient\":\"\\\"parent\\\"\",\"Message\":\"\\\"报告完成\\\"\"}}]}\n",
            "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-01-01T00:00:12Z\",\"status\":\"DONE\",\"content\":\"已完成\"}\n"
        ),
    );
    logs.append(
        "child-b",
        "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-01-01T00:00:05Z\",\"tool_calls\":[{\"name\":\"read_file\"}]}\n",
    );

    let args_a = json!({"Role": "审计员 A", "Prompt": "查布局"});
    let args_b = json!({"Role": "审计员 B", "Prompt": "查配色"});
    let args_c = json!({"Role": "无日志子代理", "Prompt": "历史回放"});
    let mut tracker = Tracker::default();
    tracker.enable_local(logs.0.clone());
    tracker.update(tool(1, &args_a, "", "completed"));
    tracker.update(tool(2, &args_b, "", "completed"));
    tracker.update(tool(3, &args_c, "", "completed"));

    tracker.on_session_loaded(Some("parent"));

    assert_eq!(tracker.agents[0].id.as_deref(), Some("child-a"));
    assert_eq!(tracker.agents[0].phase, Phase::Completed);
    assert_eq!(tracker.agents[1].id.as_deref(), Some("child-b"));
    assert_eq!(tracker.agents[1].phase, Phase::Stopped);
    assert_eq!(tracker.agents[2].phase, Phase::Stopped);
    assert!(!tracker.watching());
    assert_eq!(
        tracker.agents[0].headline_styled(crate::ui::rows::ToolLabelStyle::Semantic),
        "Completed · 审计员 A"
    );
    assert_eq!(
        tracker.agents[1].headline_styled(crate::ui::rows::ToolLabelStyle::Semantic),
        "Stopped · 审计员 B"
    );
}

/// 构造指定工具名的 ACP 工具快照，便于测试 `manage_subagents`、`swarm` 与 `send_message`。
fn named_tool<'a>(
    entry: u64,
    name: &'a str,
    args: &'a Value,
    output: &'a str,
    status: &'a str,
) -> ToolSnapshot<'a> {
    ToolSnapshot {
        entry_id: entry,
        name,
        title: name,
        status,
        raw_input: Some(args),
        output,
    }
}

/// 验证真实 agy 日志中的 `status: "CANCELED"`（GENERIC 与 PLANNER_RESPONSE）能立刻停止 Running，
/// 同时单个工具执行失败（GENERIC + status: ERROR）不会误将子代理标为 Failed。
#[test]
fn canceled_generic_and_planner_steps_stop_running_subagent() {
    let logs = Logs::new();
    let mut tracker = Tracker::default();
    let args_a = json!({"Role": "QA Inspector"});
    let args_b = json!({"Role": "Branch Researcher"});
    let args_c = json!({"Role": "Gap Analyst"});

    tracker.update(tool(1, &args_a, r#"{"conversationId":"child-a"}"#, "completed"));
    tracker.update(tool(2, &args_b, r#"{"conversationId":"child-b"}"#, "completed"));
    tracker.update(tool(3, &args_c, r#"{"conversationId":"child-c"}"#, "completed"));

    // child-a：先执行工具、遇到单个 GENERIC ERROR（如 hook deny）仍保持 Running，随后 GENERIC CANCELED 才停
    logs.append(
        "child-a",
        concat!(
            "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"tool_calls\":[{\"name\":\"run_command\"},{\"name\":\"read_file\"}]}\n",
            "{\"step_index\":2,\"type\":\"GENERIC\",\"status\":\"ERROR\",\"error\":\"tool call denied by hook\"}\n"
        ),
    );
    // child-b：PLANNER_RESPONSE 自身 status: CANCELED，不得再被刷回 Running
    logs.append(
        "child-b",
        "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"CANCELED\",\"content\":\"\"}\n",
    );
    // child-c：PLANNER_RESPONSE 自身失败，直接落为 Failed
    logs.append(
        "child-c",
        "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"ERROR\",\"error\":\"quota exceeded\"}\n",
    );

    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].phase, Phase::Running);
    assert_eq!(tracker.agents[1].phase, Phase::Stopped);
    assert_eq!(tracker.agents[2].phase, Phase::Failed);
    assert!(tracker.watching());

    logs.append(
        "child-a",
        "{\"step_index\":3,\"type\":\"GENERIC\",\"status\":\"CANCELED\",\"content\":\"Step was canceled\"}\n",
    );
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].phase, Phase::Stopped);
    assert!(tracker.agents[0].current_tool.is_empty());
    assert!(!tracker.watching());
}

/// 验证子日志原地从 `RUNNING` 改写为 `CANCELED`（文件略微变长或原子替换）时游标能感知并收敛状态，且不重复累加 token。
#[test]
fn in_place_log_rewrite_from_running_to_canceled_converges_without_double_counting_tokens() {
    let logs = Logs::new();
    let mut tracker = Tracker::default();
    let args = json!({"Role": "Coverage Analyst"});
    tracker.update(tool(1, &args, r#"{"conversationId":"child-rw"}"#, "completed"));

    let step1 = "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"output_tokens\":120,\"tool_calls\":[{\"name\":\"run_command\"}]}\n";
    let step2_running = "{\"step_index\":2,\"type\":\"GENERIC\",\"status\":\"RUNNING\",\"content\":\"running\"}\n";
    logs.overwrite("child-rw", &format!("{step1}{step2_running}"));
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].phase, Phase::Running);
    assert_eq!(tracker.agents[0].tokens, 120);

    // 原地改写 step 2 为 CANCELED（"CANCELED" 比 "RUNNING" 多 1 字节，传统 len < offset 判断会漏掉）
    let step2_canceled = "{\"step_index\":2,\"type\":\"GENERIC\",\"status\":\"CANCELED\",\"content\":\"running\"}\n";
    logs.overwrite("child-rw", &format!("{step1}{step2_canceled}"));
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].phase, Phase::Stopped);
    assert_eq!(tracker.agents[0].tokens, 120);
    assert!(!tracker.watching());
}

/// 验证 `manage_subagents` 的 `kill`、`list` 与 `kill_all` 能实时收敛 TUI 状态，且不生成多余卡片。
#[test]
fn manage_subagents_kill_kill_all_and_list_reconcile_live_agents() {
    let logs = Logs::new();
    let mut tracker = Tracker::default();
    let args1 = json!({"Role": "QA Case & RD02 Inspector"});
    let args2 = json!({"Role": "Codebase Branch Researcher"});
    let args3 = json!({"Role": "Direct-Connect Coverage Gap Analyst"});

    tracker.update(tool(1, &args1, r#"{"conversationId":"c1"}"#, "completed"));
    tracker.update(tool(2, &args2, r#"{"conversationId":"c2"}"#, "completed"));
    tracker.update(tool(3, &args3, r#"{"conversationId":"c3"}"#, "completed"));
    for id in ["c1", "c2", "c3"] {
        logs.append(
            id,
            "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"tool_calls\":[{\"name\":\"read_file\"}]}\n",
        );
    }
    refresh(&mut tracker, &logs.0);
    assert!(tracker.agents.iter().all(|a| a.phase == Phase::Running));

    // 1. 进行中的 kill 不提前改状态
    let kill_c2 = json!({"Action": "kill", "ConversationIds": ["c2"]});
    tracker.update(named_tool(4, "manage_subagents", &kill_c2, "", "in_progress"));
    assert_eq!(tracker.agents[1].phase, Phase::Running);

    // 2. 完成的 kill 只停止 c2
    tracker.update(named_tool(4, "manage_subagents", &kill_c2, "Killed c2", "completed"));
    assert_eq!(tracker.agents.len(), 3);
    assert_eq!(tracker.agents[0].phase, Phase::Running);
    assert_eq!(tracker.agents[1].phase, Phase::Stopped);
    assert_eq!(tracker.agents[2].phase, Phase::Running);

    // 3. list 返回 c1 为 idle、c3 仍 running -> 收敛 c1、保留 c3
    let list_args = json!({"Action": "list"});
    let list_out = r#"[{"conversationId":"c1","state":"idle"},{"conversationId":"c3","state":"running"}]"#;
    tracker.update(named_tool(5, "manage_subagents", &list_args, list_out, "completed"));
    assert_eq!(tracker.agents[0].phase, Phase::Stopped);
    assert_eq!(tracker.agents[2].phase, Phase::Running);

    // 4. kill_all 停止其余未结束子代理，但不会影响之后新启动的子代理
    let kill_all = json!({"Action": "kill_all"});
    tracker.update(named_tool(6, "manage_subagents", &kill_all, "Killed all", "completed"));
    assert_eq!(tracker.agents[2].phase, Phase::Stopped);
    assert!(!tracker.watching());

    let args4 = json!({"Role": "Fresh Worker"});
    tracker.update(tool(7, &args4, r#"{"conversationId":"c4"}"#, "completed"));
    assert_eq!(tracker.agents.len(), 4);
    assert_eq!(tracker.agents[3].phase, Phase::Launched);
}

/// 验证无 `tool_calls` 的 `PLANNER_RESPONSE(status: DONE)` 无论是否调用 `send_message` 或 `content` 为空都能结束，
/// 且父会话通过 `send_message` 追问时能重新唤醒跟踪第二回合。
#[test]
fn planner_done_without_tool_calls_completes_and_supports_send_message_wakeup() {
    let logs = Logs::new();
    let mut tracker = Tracker::default();
    let args_a = json!({"Role": "Silent Reporter"});
    let args_b = json!({"Role": "Direct Analyst"});

    tracker.update(tool(1, &args_a, r#"{"conversationId":"child-a"}"#, "completed"));
    tracker.update(tool(2, &args_b, r#"{"conversationId":"child-b"}"#, "completed"));

    // child-a：汇报给父会话后，尾步 content 为空字符串也应正常 Completed
    logs.append(
        "child-a",
        concat!(
            "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"tool_calls\":[{\"name\":\"send_message\",\"args\":{\"Recipient\":\"\\\"parent\\\"\",\"Message\":\"\\\"done\\\"\"}}]}\n",
            "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"content\":\"\"}\n"
        ),
    );
    // child-b：未调用 send_message，直接输出结论结束回合，同样应 Completed 而非永久 Running
    logs.append(
        "child-b",
        concat!(
            "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"tool_calls\":[{\"name\":\"read_file\"}]}\n",
            "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"content\":\"Analysis finished.\"}\n"
        ),
    );

    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].phase, Phase::Completed);
    assert_eq!(tracker.agents[1].phase, Phase::Completed);
    assert!(!tracker.watching());

    // 父会话发 send_message 唤醒 child-b 进入第二回合
    let wake = json!({"Recipient": "child-b", "Message": "check edge case"});
    tracker.update(named_tool(3, "send_message", &wake, "Message sent", "completed"));
    assert_eq!(tracker.agents[1].phase, Phase::Launched);
    assert!(tracker.watching());

    logs.append(
        "child-b",
        "{\"step_index\":3,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"tool_calls\":[{\"name\":\"grep\"}]}\n",
    );
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[1].phase, Phase::Running);

    logs.append(
        "child-b",
        "{\"step_index\":4,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"content\":\"Edge case checked.\"}\n",
    );
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[1].phase, Phase::Completed);
    assert!(!tracker.watching());
}

/// 验证 `swarm` 的查询类动作不新建子代理记录，`kill` 动作能精准收敛对应的 swarm 成员。
#[test]
fn swarm_non_add_actions_do_not_create_fake_agents_and_kill_stops_matching_worker() {
    let mut tracker = Tracker::default();
    let status_args = json!({"action": "status"});
    tracker.update(named_tool(1, "swarm", &status_args, "{}", "completed"));
    assert!(tracker.agents.is_empty());

    let add_args = json!({"action": "add", "name": "reviewer"});
    tracker.update(named_tool(
        2,
        "swarm",
        &add_args,
        r#"{"conversationId":"swarm-1"}"#,
        "completed",
    ));
    assert_eq!(tracker.agents.len(), 1);
    assert_eq!(tracker.agents[0].phase, Phase::Launched);

    let kill_args = json!({"action": "kill", "name": "reviewer"});
    tracker.update(named_tool(3, "swarm", &kill_args, "killed", "completed"));
    assert_eq!(tracker.agents.len(), 1);
    assert_eq!(tracker.agents[0].phase, Phase::Stopped);
}

/// 验证实时运行中父日志出现服务端重启停止通知时，已绑定 ID 的子代理也会立刻收敛，且不影响后续新启动的子代理。
#[test]
fn parent_restart_stop_notice_stops_running_agents_live_without_affecting_later_launch() {
    let logs = Logs::new();
    let mut tracker = Tracker::default();
    let args_a = json!({"Role": "Worker A"});
    tracker.update(tool(1, &args_a, r#"{"conversationId":"child-a"}"#, "completed"));
    logs.append(
        "child-a",
        "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"tool_calls\":[{\"name\":\"run_command\"}]}\n",
    );
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].phase, Phase::Running);

    logs.append(
        "parent",
        "{\"step_index\":5,\"type\":\"GENERIC\",\"status\":\"DONE\",\"content\":\"All your subagents and background tasks have been stopped.\"}\n",
    );
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[0].phase, Phase::Stopped);
    assert!(!tracker.watching());

    // 之后再启动新子代理不受上次停止通知影响
    let args_b = json!({"Role": "Worker B"});
    tracker.update(tool(2, &args_b, r#"{"conversationId":"child-b"}"#, "completed"));
    refresh(&mut tracker, &logs.0);
    assert_eq!(tracker.agents[1].phase, Phase::Launched);
}
