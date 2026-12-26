use serde_json::{Map, Value};

use crate::event::{AgentEvent, EventAdapter};
use crate::tmux::OPENCODE_AGENT;
use crate::tool_name::CanonicalTool;

use super::{EventBase, json_str, json_value_or_null, optional_str};

pub struct OpenCodeAdapter;

/// OpenCode payloads carry neither a `permission_mode` nor worktree/agent
/// context, so the base stays at its defaults (empty mode, `None`s).
fn base(input: &Value) -> EventBase {
    EventBase::new(input, OPENCODE_AGENT)
}

/// OpenCode tool IDs are lowercase (`bash`, `read`, …) but the internal
/// label extractor in `src/cli/label.rs` keys off Claude-style PascalCase
/// names. Normalise here so the activity log and its strategy table share
/// a single vocabulary across agents.
///
/// 2.0.x renamed the shell tool to `shell` (1.x and some providers still
/// say `bash`) — both map to the canonical Bash so its `command` label
/// strategy fires.
fn normalize_tool_name(raw: &str) -> String {
    let canonical = match raw {
        "bash" | "shell" => CanonicalTool::Bash,
        "read" => CanonicalTool::Read,
        "write" => CanonicalTool::Write,
        "edit" | "multiedit" => CanonicalTool::Edit,
        "glob" => CanonicalTool::Glob,
        "grep" => CanonicalTool::Grep,
        "webfetch" => CanonicalTool::WebFetch,
        "websearch" => CanonicalTool::WebSearch,
        "task" => CanonicalTool::Agent,
        "skill" => CanonicalTool::Skill,
        "lsp" => CanonicalTool::Lsp,
        "todowrite" => CanonicalTool::TodoWrite,
        other => return other.to_string(),
    };
    canonical.as_str().to_string()
}

/// Translate OpenCode's tool argument keys into the snake_case keys the
/// Claude-style label extractor expects. 1.x used camelCase (`filePath`);
/// 2.0.x renamed it to `path`. Keys are added alongside the originals
/// rather than replacing them so downstream consumers that want the raw
/// payload still see it.
fn normalize_tool_input(tool_name: &str, input: Value) -> Value {
    let Value::Object(mut map) = input else {
        return input;
    };
    let rewrites: &[(&str, &str)] = match tool_name {
        "Read" | "Write" | "Edit" => &[("filePath", "file_path"), ("path", "file_path")],
        _ => &[],
    };
    copy_keys(&mut map, rewrites);
    Value::Object(map)
}

fn copy_keys(map: &mut Map<String, Value>, pairs: &[(&str, &str)]) {
    for (src, dst) in pairs {
        if map.contains_key(*dst) {
            continue;
        }
        if let Some(value) = map.get(*src).cloned() {
            map.insert((*dst).to_string(), value);
        }
    }
}

impl EventAdapter for OpenCodeAdapter {
    fn parse(&self, event_name: &str, input: &Value) -> Option<AgentEvent> {
        match event_name {
            "session-start" => Some(base(input).session_start(json_str(input, "source").into())),
            "session-title" => Some(base(input).session_title(json_str(input, "title").into())),
            "user-prompt-submit" => {
                Some(base(input).user_prompt_submit(json_str(input, "prompt").into()))
            }
            "notification" => {
                Some(base(input).notification(json_str(input, "wait_reason").into(), false))
            }
            "stop" => {
                Some(base(input).stop(json_str(input, "last_message").into(), None, Vec::new()))
            }
            "stop-failure" => Some(base(input).stop_failure(json_str(input, "error").into())),
            "activity-log" => {
                let raw_name = json_str(input, "tool_name");
                if raw_name.is_empty() {
                    return None;
                }
                let tool_name = normalize_tool_name(raw_name);
                let tool_input =
                    normalize_tool_input(&tool_name, json_value_or_null(input, "tool_input"));
                Some(AgentEvent::ActivityLog {
                    tool_name,
                    tool_input,
                    tool_response: json_value_or_null(input, "tool_response"),
                    session_id: optional_str(input, "session_id"),
                })
            }
            // Subagent tree rows. OpenCode has no upstream SubagentStart /
            // SubagentStop hook: the plugin bridge derives them from child
            // sessions (`parentID`) and child turns, and forwards them as
            // these CLI-only events with the root main session id and the
            // child's `agent` name as the display type.
            "subagent-start" => {
                let agent_type = json_str(input, "agent_type");
                if agent_type.is_empty() {
                    return None;
                }
                Some(AgentEvent::SubagentStart {
                    agent_type: agent_type.to_string(),
                    agent_id: optional_str(input, "agent_id"),
                    child_session_id: optional_str(input, "child_session_id"),
                    session_id: optional_str(input, "session_id"),
                })
            }
            "subagent-stop" => {
                let agent_type = json_str(input, "agent_type");
                if agent_type.is_empty() {
                    return None;
                }
                Some(AgentEvent::SubagentStop {
                    agent_type: agent_type.to_string(),
                    agent_id: optional_str(input, "agent_id"),
                    child_session_id: optional_str(input, "child_session_id"),
                    last_message: json_str(input, "last_message").to_string(),
                    transcript_path: String::new(),
                    session_id: optional_str(input, "session_id"),
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn session_start() {
        let adapter = OpenCodeAdapter;
        let event = adapter
            .parse(
                "session-start",
                &json!({"cwd": "/tmp", "session_id": "ses-1", "source": "startup"}),
            )
            .unwrap();
        assert_eq!(
            event,
            AgentEvent::SessionStart {
                agent: OPENCODE_AGENT.into(),
                cwd: "/tmp".into(),
                permission_mode: "".into(),
                source: "startup".into(),
                worktree: None,
                agent_id: None,
                session_id: Some("ses-1".into()),
            }
        );
    }

    #[test]
    fn session_title() {
        let adapter = OpenCodeAdapter;
        let event = adapter
            .parse(
                "session-title",
                &json!({
                    "cwd": "/tmp",
                    "session_id": "ses-1",
                    "title": "Fix the login flow"
                }),
            )
            .unwrap();
        assert_eq!(
            event,
            AgentEvent::SessionTitle {
                agent: OPENCODE_AGENT.into(),
                cwd: "/tmp".into(),
                session_id: Some("ses-1".into()),
                title: "Fix the login flow".into(),
            }
        );
    }

    #[test]
    fn user_prompt_submit() {
        let adapter = OpenCodeAdapter;
        let event = adapter
            .parse(
                "user-prompt-submit",
                &json!({"cwd": "/tmp", "prompt": "hello"}),
            )
            .unwrap();
        assert_eq!(
            event,
            AgentEvent::UserPromptSubmit {
                agent: OPENCODE_AGENT.into(),
                cwd: "/tmp".into(),
                permission_mode: "".into(),
                prompt: "hello".into(),
                worktree: None,
                agent_id: None,
                session_id: None,
            }
        );
    }

    #[test]
    fn activity_log_normalizes_lowercase_bash() {
        let adapter = OpenCodeAdapter;
        let event = adapter
            .parse(
                "activity-log",
                &json!({
                    "tool_name": "bash",
                    "tool_input": {"command": "ls"},
                    "tool_response": {"stdout": "file.txt"}
                }),
            )
            .unwrap();
        match event {
            AgentEvent::ActivityLog {
                tool_name,
                tool_input,
                tool_response,
                ..
            } => {
                assert_eq!(tool_name, "Bash");
                assert_eq!(tool_input["command"], "ls");
                assert_eq!(tool_response["stdout"], "file.txt");
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn activity_log_preserves_bash_background_flag() {
        let adapter = OpenCodeAdapter;
        let event = adapter
            .parse(
                "activity-log",
                &json!({
                    "tool_name": "bash",
                    "tool_input": {
                        "command": "npm run dev",
                        "runInBackground": true
                    }
                }),
            )
            .unwrap();
        match event {
            AgentEvent::ActivityLog {
                tool_name,
                tool_input,
                ..
            } => {
                assert_eq!(tool_name, "Bash");
                assert_eq!(tool_input["command"], "npm run dev");
                assert_eq!(tool_input["runInBackground"], true);
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn activity_log_normalizes_read_filepath_key() {
        let adapter = OpenCodeAdapter;
        let event = adapter
            .parse(
                "activity-log",
                &json!({
                    "tool_name": "read",
                    "tool_input": {"filePath": "/home/user/src/main.rs"}
                }),
            )
            .unwrap();
        match event {
            AgentEvent::ActivityLog {
                tool_name,
                tool_input,
                ..
            } => {
                assert_eq!(tool_name, "Read");
                assert_eq!(tool_input["file_path"], "/home/user/src/main.rs");
                assert_eq!(tool_input["filePath"], "/home/user/src/main.rs");
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    // 2.0.x renamed the shell tool to `shell` and dropped `filePath` for
    // `path`. Without both mappings the activity rows degrade to bare tool
    // names with no command/file label.
    #[test]
    fn activity_log_normalizes_v2_shell_tool() {
        let adapter = OpenCodeAdapter;
        let event = adapter
            .parse(
                "activity-log",
                &json!({
                    "tool_name": "shell",
                    "tool_input": {"command": "cargo build --release"}
                }),
            )
            .unwrap();
        match event {
            AgentEvent::ActivityLog { tool_name, .. } => {
                assert_eq!(tool_name, "Bash");
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn activity_log_normalizes_v2_path_key() {
        let adapter = OpenCodeAdapter;
        let event = adapter
            .parse(
                "activity-log",
                &json!({
                    "tool_name": "edit",
                    "tool_input": {"path": "/home/user/src/main.rs", "oldString": "a", "newString": "b"}
                }),
            )
            .unwrap();
        match event {
            AgentEvent::ActivityLog {
                tool_name,
                tool_input,
                ..
            } => {
                assert_eq!(tool_name, "Edit");
                assert_eq!(tool_input["file_path"], "/home/user/src/main.rs");
                assert_eq!(tool_input["path"], "/home/user/src/main.rs");
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn activity_log_unknown_tool_passes_through() {
        let adapter = OpenCodeAdapter;
        let event = adapter
            .parse(
                "activity-log",
                &json!({
                    "tool_name": "custom-mcp-tool",
                    "tool_input": {"foo": "bar"}
                }),
            )
            .unwrap();
        match event {
            AgentEvent::ActivityLog { tool_name, .. } => {
                assert_eq!(tool_name, "custom-mcp-tool");
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn activity_log_multiedit_maps_to_edit() {
        let adapter = OpenCodeAdapter;
        let event = adapter
            .parse(
                "activity-log",
                &json!({
                    "tool_name": "multiedit",
                    "tool_input": {"filePath": "/a/b.rs"}
                }),
            )
            .unwrap();
        match event {
            AgentEvent::ActivityLog {
                tool_name,
                tool_input,
                ..
            } => {
                assert_eq!(tool_name, "Edit");
                assert_eq!(tool_input["file_path"], "/a/b.rs");
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn stop_failure() {
        let adapter = OpenCodeAdapter;
        let event = adapter
            .parse(
                "stop-failure",
                &json!({"cwd": "/tmp", "error": "boom", "session_id": "ses-1"}),
            )
            .unwrap();
        assert_eq!(
            event,
            AgentEvent::StopFailure {
                agent: OPENCODE_AGENT.into(),
                cwd: "/tmp".into(),
                permission_mode: "".into(),
                error: "boom".into(),
                worktree: None,
                agent_id: None,
                session_id: Some("ses-1".into()),
            }
        );
    }

    #[test]
    fn subagent_start_maps_bridge_payload() {
        let event = OpenCodeAdapter
            .parse(
                "subagent-start",
                &json!({
                    "session_id": "ses-main",
                    "agent_type": "explore",
                    "agent_id": "abc123",
                    "child_session_id": "ses_abc123"
                }),
            )
            .unwrap();
        assert_eq!(
            event,
            AgentEvent::SubagentStart {
                agent_type: "explore".into(),
                agent_id: Some("abc123".into()),
                child_session_id: Some("ses_abc123".into()),
                session_id: Some("ses-main".into()),
            }
        );
    }

    #[test]
    fn subagent_stop_maps_bridge_payload() {
        let event = OpenCodeAdapter
            .parse(
                "subagent-stop",
                &json!({
                    "session_id": "ses-main",
                    "agent_type": "explore",
                    "agent_id": "abc123",
                    "child_session_id": "ses_abc123"
                }),
            )
            .unwrap();
        assert_eq!(
            event,
            AgentEvent::SubagentStop {
                agent_type: "explore".into(),
                agent_id: Some("abc123".into()),
                child_session_id: Some("ses_abc123".into()),
                last_message: "".into(),
                transcript_path: "".into(),
                session_id: Some("ses-main".into()),
            }
        );
    }

    #[test]
    fn subagent_events_require_a_type() {
        for name in ["subagent-start", "subagent-stop"] {
            assert!(
                OpenCodeAdapter
                    .parse(name, &json!({"agent_id": "abc"}))
                    .is_none(),
                "{name}"
            );
        }
    }
}
