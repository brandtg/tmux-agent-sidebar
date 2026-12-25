use crate::event::{AgentEvent, AgentEventKind, BackgroundTask, EventAdapter, WorktreeInfo};
use crate::tmux::CLAUDE_AGENT;
use serde_json::Value;

use super::{EventBase, HookRegistration, json_str};

/// Parse optional worktree object from hook payload.
/// Returns None if the "worktree" field is missing or not an object.
fn parse_worktree(input: &Value) -> Option<WorktreeInfo> {
    let obj = input.get("worktree")?;
    if !obj.is_object() {
        return None;
    }
    let name = json_str(obj, "name");
    let path = json_str(obj, "path");
    let branch = json_str(obj, "branch");
    let original = json_str(obj, "originalRepoDir");
    if name.is_empty() && path.is_empty() && branch.is_empty() && original.is_empty() {
        return None;
    }
    Some(WorktreeInfo {
        name: name.into(),
        path: path.into(),
        branch: branch.into(),
        original_repo_dir: original.into(),
    })
}

use super::optional_str;

fn parse_json_field(input: &Value, field: &str) -> Value {
    input
        .get(field)
        .and_then(|v| {
            if let Some(s) = v.as_str() {
                serde_json::from_str(s).ok()
            } else if v.is_object() {
                Some(v.clone())
            } else {
                None
            }
        })
        .unwrap_or(Value::Null)
}

/// Claude Code 2.1.x `Stop` payloads carry `background_tasks`: the
/// background work still registered when the main conversation ended
/// its response (`[{id, type, status, description, command?, agent_type?}]`
/// — shells, subagents, monitors, workflows). Entries missing both
/// decided fields are skipped; a malformed or absent array reads as
/// "no tasks reported" (the pre-2.1.x shape), which keeps the plain
/// idle path.
fn parse_background_tasks(input: &Value) -> Vec<BackgroundTask> {
    input
        .get("background_tasks")
        .and_then(Value::as_array)
        .map(|tasks| {
            tasks
                .iter()
                .filter_map(|task| {
                    let task_type = json_str(task, "type");
                    let status = json_str(task, "status");
                    if task_type.is_empty() && status.is_empty() {
                        return None;
                    }
                    Some(BackgroundTask {
                        task_type: task_type.into(),
                        status: status.into(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub struct ClaudeAdapter;

/// Claude payloads are the richest of the three adapters: they carry a
/// `permission_mode`, an optional `worktree` object, and an `agent_id` for
/// subagent/teammate contexts. All of that per-payload divergence is captured
/// here once; the parse arms below only extract their event-specific fields.
fn base(input: &Value) -> EventBase {
    EventBase::new(input, CLAUDE_AGENT)
        .with_permission_mode(input)
        .with_worktree(parse_worktree(input))
        .with_agent_id(optional_str(input, "agent_id"))
}

impl ClaudeAdapter {
    /// Single source of truth for Claude Code hook wiring. Each entry pairs
    /// a real Claude Code trigger (verified against the official hooks
    /// reference at code.claude.com/docs/en/hooks) with the internal
    /// `AgentEventKind` the sidebar produces. Drift against `parse()` is
    /// caught by `hook_registrations_match_parse_arms` below.
    ///
    /// Note: `PreToolUse` maps to `AgentEventKind::ToolStart` and
    /// `PostToolUse` maps to `AgentEventKind::ActivityLog` — the two entries
    /// where the upstream trigger and the internal kind have different names.
    /// `PermissionRequest` / `Elicitation` map to `Notification` under their
    /// own CLI event names (`HookRegistration::cli_event_name`), and
    /// `PostToolUseFailure` maps to `ToolFailure`.
    pub const HOOK_REGISTRATIONS: &'static [HookRegistration] = &[
        HookRegistration {
            trigger: "SessionStart",
            matcher: None,
            kind: AgentEventKind::SessionStart,
        },
        HookRegistration {
            trigger: "SessionEnd",
            matcher: None,
            kind: AgentEventKind::SessionEnd,
        },
        HookRegistration {
            trigger: "UserPromptSubmit",
            matcher: None,
            kind: AgentEventKind::UserPromptSubmit,
        },
        HookRegistration {
            trigger: "Notification",
            matcher: None,
            kind: AgentEventKind::Notification,
        },
        // MCP elicitation dialogs (form/URL prompts from an MCP server
        // mid-tool-call). Fires well before the upstream `Notification`
        // with type `elicitation_dialog` would, and the wait reason is
        // already a known permission-class reason.
        HookRegistration {
            trigger: "Elicitation",
            matcher: None,
            kind: AgentEventKind::Notification,
        },
        HookRegistration {
            trigger: "Stop",
            matcher: None,
            kind: AgentEventKind::Stop,
        },
        HookRegistration {
            trigger: "StopFailure",
            matcher: None,
            kind: AgentEventKind::StopFailure,
        },
        HookRegistration {
            trigger: "PermissionDenied",
            matcher: None,
            kind: AgentEventKind::PermissionDenied,
        },
        // Fires the moment Claude is about to ask for a permission
        // decision — upstream's `Notification` with type
        // `permission_prompt` only fires after the prompt has waited
        // ~6s, so this is the early "needs you" signal.
        HookRegistration {
            trigger: "PermissionRequest",
            matcher: None,
            kind: AgentEventKind::Notification,
        },
        HookRegistration {
            trigger: "CwdChanged",
            matcher: None,
            kind: AgentEventKind::CwdChanged,
        },
        HookRegistration {
            trigger: "SubagentStart",
            matcher: None,
            kind: AgentEventKind::SubagentStart,
        },
        HookRegistration {
            trigger: "SubagentStop",
            matcher: None,
            kind: AgentEventKind::SubagentStop,
        },
        HookRegistration {
            trigger: "PreToolUse",
            matcher: None,
            kind: AgentEventKind::ToolStart,
        },
        HookRegistration {
            trigger: "PostToolUse",
            matcher: None,
            kind: AgentEventKind::ActivityLog,
        },
        // A tool call failed mid-turn. Feed-only visibility: failed calls
        // are invisible to `PostToolUse` (success-only), but the turn
        // continues, so this must not flip status.
        HookRegistration {
            trigger: "PostToolUseFailure",
            matcher: None,
            kind: AgentEventKind::ToolFailure,
        },
        HookRegistration {
            trigger: "TaskCreated",
            matcher: None,
            kind: AgentEventKind::TaskCreated,
        },
        HookRegistration {
            trigger: "TaskCompleted",
            matcher: None,
            kind: AgentEventKind::TaskCompleted,
        },
        HookRegistration {
            trigger: "TeammateIdle",
            matcher: None,
            kind: AgentEventKind::TeammateIdle,
        },
    ];
}

impl EventAdapter for ClaudeAdapter {
    fn parse(&self, event_name: &str, input: &Value) -> Option<AgentEvent> {
        match event_name {
            "session-start" => Some(base(input).session_start(json_str(input, "source").into())),
            "session-end" => {
                // Upstream Claude Code sends `"reason"` (`"logout"`,
                // `"bypass_permissions_disabled"`, etc.); keep `"end_reason"`
                // as a legacy fallback.
                let reason = json_str(input, "reason");
                let end_reason = if !reason.is_empty() {
                    reason
                } else {
                    json_str(input, "end_reason")
                };
                Some(AgentEvent::SessionEnd {
                    end_reason: end_reason.into(),
                    agent_id: optional_str(input, "agent_id"),
                    session_id: optional_str(input, "session_id"),
                })
            }
            "user-prompt-submit" => {
                Some(base(input).user_prompt_submit(json_str(input, "prompt").into()))
            }
            "notification" => {
                let wait_reason = json_str(input, "notification_type");
                let meta_only = wait_reason == "idle_prompt";
                Some(base(input).notification(wait_reason.into(), meta_only))
            }
            // `PermissionRequest` / `Elicitation` triggers resolve to the
            // Notification handler under their own CLI event names (see
            // `HookRegistration::cli_event_name`): their payloads carry no
            // `notification_type`, so the wait reason is forced here.
            "permission-request" => {
                Some(base(input).notification("permission_prompt".into(), false))
            }
            "elicitation" => Some(base(input).notification("elicitation_dialog".into(), false)),
            "stop" => Some(base(input).stop(
                json_str(input, "last_assistant_message").into(),
                None,
                parse_background_tasks(input),
            )),
            "stop-failure" => {
                // Upstream fields: error_type (category), error_message (detail)
                // Legacy fields: error, error_details
                let error_type = json_str(input, "error_type");
                let error_legacy = json_str(input, "error");
                let error_message = json_str(input, "error_message");
                let error_details = json_str(input, "error_details");
                let error = if !error_type.is_empty() {
                    error_type
                } else if !error_legacy.is_empty() {
                    error_legacy
                } else if !error_message.is_empty() {
                    error_message
                } else {
                    error_details
                };
                Some(base(input).stop_failure(error.into()))
            }
            "permission-denied" => Some(base(input).permission_denied()),
            "cwd-changed" => {
                // Upstream Claude Code sends `"new_cwd"` on CwdChanged; fall
                // back to `"cwd"` when absent.
                let new_cwd = json_str(input, "new_cwd");
                let event_base = if !new_cwd.is_empty() {
                    base(input).with_cwd(new_cwd.into())
                } else {
                    base(input)
                };
                Some(event_base.cwd_changed())
            }
            "subagent-start" => {
                let agent_type = json_str(input, "agent_type");
                if agent_type.is_empty() {
                    return None;
                }
                Some(AgentEvent::SubagentStart {
                    agent_type: agent_type.into(),
                    agent_id: optional_str(input, "agent_id"),
                    // Claude's payload has no separate child-session field:
                    // `agent_id` is the child's identity and its drain key.
                    child_session_id: None,
                    session_id: optional_str(input, "session_id"),
                })
            }
            "subagent-stop" => {
                // `agent_type` may be empty: Claude Code fires
                // SubagentStop for its own internal agents (prompt
                // suggestions, `/btw` side questions) with the type set
                // to the session's agent name — or to `""` when there is
                // none. The drain key is `agent_id`, and the handler
                // never reads the type: dropping the event whole would
                // strand the liveness entry whenever a start recorded it
                // under a different type. A stop with no tracked entry
                // drains as a no-op.
                let agent_type = json_str(input, "agent_type");
                Some(AgentEvent::SubagentStop {
                    agent_type: agent_type.into(),
                    agent_id: optional_str(input, "agent_id"),
                    child_session_id: None,
                    last_message: json_str(input, "last_assistant_message").into(),
                    transcript_path: json_str(input, "agent_transcript_path").into(),
                    session_id: optional_str(input, "session_id"),
                })
            }
            "tool-start" => Some(base(input).tool_start(json_str(input, "tool_name").into())),
            "tool-failure" => {
                let tool_name = json_str(input, "tool_name");
                if tool_name.is_empty() {
                    return None;
                }
                Some(base(input).tool_failure(tool_name.into(), json_str(input, "error").into()))
            }
            "activity-log" => {
                let tool_name = json_str(input, "tool_name");
                if tool_name.is_empty() {
                    return None;
                }
                Some(AgentEvent::ActivityLog {
                    tool_name: tool_name.into(),
                    tool_input: parse_json_field(input, "tool_input"),
                    tool_response: parse_json_field(input, "tool_response"),
                    session_id: optional_str(input, "session_id"),
                })
            }
            "task-created" => Some(AgentEvent::TaskCreated {
                task_id: json_str(input, "task_id").into(),
                task_subject: json_str(input, "task_subject").into(),
                session_id: optional_str(input, "session_id"),
            }),
            "task-completed" => Some(AgentEvent::TaskCompleted {
                task_id: json_str(input, "task_id").into(),
                task_subject: json_str(input, "task_subject").into(),
                session_id: optional_str(input, "session_id"),
            }),
            "teammate-idle" => Some(AgentEvent::TeammateIdle {
                teammate_name: json_str(input, "teammate_name").into(),
                team_name: json_str(input, "team_name").into(),
                idle_reason: json_str(input, "idle_reason").into(),
                session_id: optional_str(input, "session_id"),
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
