//! 【ACP 适配】【Codex / Claude 归一化与渲染测试】验证 Claude/Codex 工具名、MCP、Shell 数组、
//! Diff 提取、流式增量输出以及中英文双风格渲染效果。

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use crate::acp::parse::parse_session_update;
use crate::acp::tool_norm::{
    extract_locations, extract_raw_tool_name, is_non_shell_tool, normalize_tool_call,
};
use crate::acp::{AcpEvent, ToolDiff};
use crate::app::App;
use crate::theme::{self, ThemePreset};

fn screen_text(term: &Terminal<TestBackend>) -> String {
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut x = 0u16;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        out.push('\n');
    }
    out
}

#[test]
fn normalizes_claude_acp_meta_tool_names_and_mcp_acp_wrappers() {
    let node = json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "toolu_1",
        "title": "Read File",
        "kind": "read",
        "locations": [{ "path": "/repo/src/main.rs", "line": 10 }],
        "_meta": { "claudeCode": { "toolName": "mcp__acp__Read" } }
    });
    let raw_name = extract_raw_tool_name(&node);
    let locs = extract_locations(&node);
    let norm = normalize_tool_call(
        raw_name.as_deref(),
        node["kind"].as_str(),
        node["title"].as_str(),
        node.get("rawInput"),
        &locs,
        &[],
        false,
    );
    assert_eq!(norm.name, "read_file");
    assert_eq!(norm.kind, "read");
    #[cfg(windows)]
    assert_eq!(norm.title, r"\repo\src\main.rs");
    #[cfg(not(windows))]
    assert_eq!(norm.title, "/repo/src/main.rs");

    let bash = json!({
        "title": "`cargo test --quiet`",
        "kind": "execute",
        "rawInput": { "command": "cargo test --quiet" },
        "_meta": { "claudeCode": { "toolName": "Bash" } }
    });
    let bn = extract_raw_tool_name(&bash);
    let bnorm = normalize_tool_call(
        bn.as_deref(),
        bash["kind"].as_str(),
        bash["title"].as_str(),
        bash.get("rawInput"),
        &[],
        &[],
        false,
    );
    assert_eq!(bnorm.name, "run_command");
    assert_eq!(bnorm.kind, "execute");
    assert_eq!(bnorm.title, "cargo test --quiet");

    let agent = json!({
        "title": "Agent",
        "kind": "other",
        "rawInput": { "subagent_type": "Explore", "description": "Inspect ACP parser" },
        "_meta": { "claudeCode": { "toolName": "Agent" } }
    });
    let an = extract_raw_tool_name(&agent);
    let anorm = normalize_tool_call(
        an.as_deref(),
        agent["kind"].as_str(),
        agent["title"].as_str(),
        agent.get("rawInput"),
        &[],
        &[],
        false,
    );
    assert_eq!(anorm.name, "subagent");
    assert_eq!(anorm.kind, "subagent");
    assert_eq!(anorm.title, "Explore: Inspect ACP parser");

    let kill = json!({
        "title": "Kill Process",
        "kind": "execute",
        "rawInput": { "shell_id": "bash_1" },
        "_meta": { "claudeCode": { "toolName": "KillShell" } }
    });
    let kn = extract_raw_tool_name(&kill);
    let knorm = normalize_tool_call(
        kn.as_deref(),
        kill["kind"].as_str(),
        kill["title"].as_str(),
        kill.get("rawInput"),
        &[],
        &[],
        false,
    );
    assert_eq!(knorm.name, "kill_shell");
    assert_eq!(knorm.kind, "other");
    assert_eq!(knorm.title, "bash_1");
    assert!(is_non_shell_tool(&knorm.name, &knorm.kind));
}

#[test]
fn normalizes_codex_acp_shell_array_mcp_and_file_change() {
    let cmd = json!({
        "title": "Running command",
        "kind": "execute",
        "rawInput": { "command": ["/bin/bash", "-lc", "rg foo src/"], "cwd": "/repo" }
    });
    let cnorm = normalize_tool_call(
        extract_raw_tool_name(&cmd).as_deref(),
        cmd["kind"].as_str(),
        cmd["title"].as_str(),
        cmd.get("rawInput"),
        &[],
        &[],
        false,
    );
    assert_eq!(cnorm.name, "run_command");
    assert_eq!(cnorm.kind, "execute");
    assert_eq!(cnorm.title, "rg foo src/");

    let mcp = json!({
        "title": "context7: get-library-docs",
        "kind": "execute",
        "rawInput": { "server": "context7", "tool": "get-library-docs", "arguments": { "query": "ratatui" } },
        "_meta": { "is_mcp_tool_call": true }
    });
    let mnorm = normalize_tool_call(
        extract_raw_tool_name(&mcp).as_deref(),
        mcp["kind"].as_str(),
        mcp["title"].as_str(),
        mcp.get("rawInput"),
        &[],
        &[],
        true,
    );
    assert_eq!(mnorm.name, "context7/get-library-docs");
    assert_eq!(mnorm.kind, "mcp");
    assert_eq!(mnorm.title, "context7/get-library-docs · ratatui");
    assert!(is_non_shell_tool(&mnorm.name, &mnorm.kind));

    let diffs = vec![ToolDiff {
        path: "/repo/src/lib.rs".into(),
        old_text: "a".into(),
        new_text: "b".into(),
    }];
    let enorm = normalize_tool_call(
        None,
        Some("edit"),
        Some("Editing files"),
        None,
        &[],
        &diffs,
        false,
    );
    assert_eq!(enorm.name, "edit_file");
    assert_eq!(enorm.kind, "edit");
    assert_eq!(enorm.title, "/repo/src/lib.rs");
}

#[test]
fn renders_codex_and_claude_tools_semantically_without_raw_tool_or_fake_shell() {
    theme::init(ThemePreset::CatppuccinMocha, true);
    let mut app = App::new(None, "/repo".into(), None, false, false);
    app.connecting = false;
    app.transcript.session_id = Some("s-acp".into());
    app.transcript
        .push_user("测试 Codex 与 Claude 工具渲染".into(), Vec::new());

    let updates = [
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c_mcp",
            "title": "context7: query-docs",
            "kind": "execute",
            "status": "completed",
            "rawInput": { "server": "context7", "tool": "query-docs", "arguments": { "query": "acp" } },
            "_meta": { "is_mcp_tool_call": true }
        }),
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c_cmd",
            "title": "Running command",
            "kind": "execute",
            "status": "completed",
            "rawInput": { "command": ["/bin/zsh", "-lc", "cargo check"] }
        }),
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c_kill",
            "title": "Kill Process",
            "kind": "execute",
            "status": "completed",
            "rawInput": { "shell_id": "bash_9" },
            "_meta": { "claudeCode": { "toolName": "KillShell" } }
        }),
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c_agent",
            "title": "Agent",
            "kind": "other",
            "status": "completed",
            "rawInput": { "subagent_type": "Explore", "description": "Audit protocol" },
            "_meta": { "claudeCode": { "toolName": "Agent" } }
        }),
    ];
    for raw in updates {
        let update = parse_session_update(&raw).expect("update should parse");
        app.handle_acp_event(AcpEvent::Update {
            session_id: "s-acp".into(),
            update,
        });
    }

    let mut term = Terminal::new(TestBackend::new(110, 24)).unwrap();
    app.tool_labels = crate::ui::rows::ToolLabelStyle::Zh;
    term.draw(|f| app.render(f)).unwrap();
    let zh = screen_text(&term);
    assert!(zh.contains("MCP · context7/query-docs · acp"), "zh:\n{zh}");
    assert!(!zh.contains("$ context7"), "MCP must not show $ prompt:\n{zh}");
    assert!(zh.contains("执行 · $ cargo check"), "zh shell:\n{zh}");
    assert!(zh.contains("终止进程 · bash_9"), "zh kill:\n{zh}");
    assert!(!zh.contains("$ Kill Process"), "KillShell must not show $ prompt:\n{zh}");
    assert!(zh.contains("✓ 子代理 · Explore: Audit protocol"), "zh agent:\n{zh}");

    app.submit_text("/tools en".into());
    term.draw(|f| app.render(f)).unwrap();
    let en = screen_text(&term);
    assert!(en.contains("Called MCP · context7/query-docs · acp"), "en:\n{en}");
    assert!(en.contains("Ran · $ cargo check"), "en shell:\n{en}");
    assert!(en.contains("Stopped · bash_9"), "en kill:\n{en}");
    assert!(en.contains("✓ Delegated · Explore: Audit protocol"), "en agent:\n{en}");
}
