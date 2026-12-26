use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::event::{AgentEvent, AgentEventKind, EventAdapter};
use crate::tmux::ANTIGRAVITY_AGENT;
use crate::tool_name::CanonicalTool;

use super::{EventBase, HookRegistration, json_str, json_value_or_null, optional_str};

pub struct AntigravityAdapter;

/// How much of the transcript tail is read per hook fire. Turn steps are one
/// JSON line each and tool outputs dominate the file, so this covers any
/// realistic prompt-to-Stop distance while bounding the per-event I/O.
const TRANSCRIPT_TAIL_BYTES: u64 = 512 * 1024;

/// Antigravity payloads carry a `workspacePaths` array (first entry is the
/// workspace root) and a `conversationId` instead of Claude-style `cwd` /
/// `session_id` — verified against real CLI 1.4.2 payloads. There is no
/// `permission_mode` or worktree object.
///
/// A subagent runs as its own conversation sharing the parent's
/// `$TMUX_PANE`: its payloads carry the child's `conversationId` while
/// `rootConversationId` names the parent conversation (verified against agy
/// 1.6.2). Expose the child id as `agent_id` so the hook dispatch gate drops
/// the child's mid-turn events (prompts, and any arm still producing a
/// parent-state variant) before they can idle or re-key the parent pane,
/// and route the event through the root conversation id so pane-less
/// resolution still finds the parent's pane binding. The child's
/// `session-start`/`stop` arms turn into `SubagentStart`/`SubagentStop`
/// (see `parse`), which the dedicated subagent handlers consume to drive
/// the sidebar's subagent tree.
fn base(input: &Value) -> EventBase {
    let child = subagent_conversation_id(input);
    EventBase::new(input, ANTIGRAVITY_AGENT)
        .with_cwd(first_workspace_path(input))
        .with_session_id(conversation_session_id(input))
        .with_agent_id(child)
}

/// The child conversation id when the payload came from a subagent
/// conversation; `None` for a top-level conversation. A top-level agy
/// payload sets `rootConversationId` equal to its own `conversationId`
/// (older payloads may omit it), while a nested conversation reports the
/// top-level id in `rootConversationId` and may also carry
/// `parentConversationId`.
fn subagent_conversation_id(input: &Value) -> Option<String> {
    let conversation = json_str(input, "conversationId");
    let root = json_str(input, "rootConversationId");
    let parent = json_str(input, "parentConversationId");
    let is_child = !parent.is_empty()
        || (!root.is_empty() && !conversation.is_empty() && root != conversation);
    if !is_child {
        return None;
    }
    if !conversation.is_empty() {
        Some(conversation.to_string())
    } else if !parent.is_empty() {
        Some(parent.to_string())
    } else {
        None
    }
}

/// The conversation id pane resolution should use. Subagent events belong to
/// the root conversation that owns the pane, so use `rootConversationId`
/// (falling back to `parentConversationId`) for them; top-level events keep
/// using `conversationId`.
fn conversation_session_id(input: &Value) -> Option<String> {
    if let Some(child) = subagent_conversation_id(input) {
        return optional_str(input, "rootConversationId")
            .or_else(|| optional_str(input, "parentConversationId"))
            .or(Some(child));
    }
    optional_str(input, "conversationId")
}

/// Locate a conversation's brain directory under `root`. Newer agy builds
/// name it with the full conversation id; older payloads (see
/// `session_start_payload`) used a short id prefix, so accept either an
/// exact match or a directory whose name prefixes `id`.
fn find_brain_dir(root: &Path, id: &str) -> Option<PathBuf> {
    if id.is_empty() {
        return None;
    }
    let exact = root.join(id);
    if exact.is_dir() {
        return Some(exact);
    }
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.is_empty() && id.starts_with(name) && entry.path().is_dir() {
            return Some(entry.path());
        }
    }
    None
}

/// Display label for a child conversation. The hook payload carries no
/// subagent role, but the parent brain directory keeps one descriptor per
/// child at `.system_generated/subagents/<child id>.json` with
/// `subagentDescriptor.role` (e.g. "Shell Runner") and `typeName`. Read it
/// when the transcript path lets us find the parent brain; otherwise fall
/// back to a generic label so the tree still gets a stable row.
fn subagent_role_label(input: &Value) -> String {
    let child = json_str(input, "conversationId");
    let direct_parent = json_str(input, "parentConversationId");
    let parent = if direct_parent.is_empty() {
        json_str(input, "rootConversationId")
    } else {
        direct_parent
    };
    if !child.is_empty()
        && !parent.is_empty()
        && let Some(brain_root) = transcript_brain_root(input, child)
        && let Some(parent_dir) = find_brain_dir(&brain_root, parent)
    {
        let descriptor = parent_dir
            .join(".system_generated")
            .join("subagents")
            .join(format!("{child}.json"));
        if let Ok(text) = std::fs::read_to_string(descriptor)
            && let Ok(value) = serde_json::from_str::<Value>(&text)
            && let Some(details) = value.get("subagentDescriptor")
        {
            for key in ["role", "typeName"] {
                if let Some(label) = details.get(key).and_then(Value::as_str)
                    && !label.is_empty()
                {
                    return label.to_string();
                }
            }
        }
    }
    "Subagent".to_string()
}

/// The brain root (`~/.gemini/antigravity-cli/brain`) derived from the
/// child's transcript path, whose directory chain contains the child's own
/// brain directory.
fn transcript_brain_root(input: &Value, child: &str) -> Option<PathBuf> {
    let raw = json_str(input, "transcriptPath");
    if raw.is_empty() {
        return None;
    }
    let expanded = expand_tilde(raw);
    let path = Path::new(&expanded);
    let child_dir = path.ancestors().find(|ancestor| {
        let Some(name) = ancestor.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        !name.is_empty() && (name == child || child.starts_with(name))
    })?;
    child_dir.parent().map(Path::to_path_buf)
}

/// Antigravity mounts workspaces as a list; the first one anchors repo
/// grouping the way a single `cwd` does for the other agents.
fn first_workspace_path(input: &Value) -> String {
    input
        .get("workspacePaths")
        .and_then(|v| v.as_array())
        .and_then(|paths| paths.first())
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

impl AntigravityAdapter {
    /// Single source of truth for Antigravity CLI hook wiring. Verified
    /// against the official hook docs (antigravity.google/docs/hooks/) and
    /// real `agy` 1.4.2 payloads: the supported trigger set is
    /// `SessionStart`, `PreToolUse`, `PostToolUse`, `PreInvocation`,
    /// `PostInvocation`, `Stop`.
    ///
    /// Caveats:
    /// - `PreInvocation` fires before *every* model call in a turn, not
    ///   just the first, and carries no prompt text. It still maps to
    ///   `user-prompt-submit`: the prompt is recovered from the tail of the
    ///   transcript the payload points at (see `transcript_prompt`), and an
    ///   empty prompt degrades to a status-only update.
    /// - `PreToolUse` / `PostInvocation` are supported upstream but not
    ///   wired: PreToolUse's payload cannot distinguish an approval
    ///   prompt from an auto-approved call, and PostInvocation adds
    ///   nothing the Stop hook does not already cover.
    /// - Hook stdout is parsed by agy as the hook response (an invalid
    ///   payload aborts the run), so unlike Codex the Stop arm must print
    ///   nothing — `response` stays `None`.
    pub const HOOK_REGISTRATIONS: &'static [HookRegistration] = &[
        HookRegistration {
            trigger: "SessionStart",
            matcher: None,
            kind: AgentEventKind::SessionStart,
        },
        HookRegistration {
            trigger: "PreInvocation",
            matcher: None,
            kind: AgentEventKind::UserPromptSubmit,
        },
        HookRegistration {
            trigger: "PostToolUse",
            matcher: None,
            kind: AgentEventKind::ActivityLog,
        },
        HookRegistration {
            trigger: "Stop",
            matcher: None,
            kind: AgentEventKind::Stop,
        },
    ];
}

/// Antigravity tool names are lowercase snake_case (`run_command`,
/// `write_to_file`, …); normalize the common ones onto the canonical
/// Claude-style vocabulary so the activity log's label strategies
/// (command/file extraction) fire. Unknown names
/// pass through unchanged, exactly like the Hermes adapter.
fn normalize_tool_name(raw: &str) -> String {
    let canonical = match raw {
        "run_command" => CanonicalTool::Bash,
        "view_file" | "read_file" => CanonicalTool::Read,
        "write_to_file" | "write_file" => CanonicalTool::Write,
        "replace_file_content" | "multi_replace_file_content" | "edit_file" => CanonicalTool::Edit,
        "find_by_name" => CanonicalTool::Glob,
        "grep_search" => CanonicalTool::Grep,
        "search_web" => CanonicalTool::WebSearch,
        "read_url_content" => CanonicalTool::WebFetch,
        "invoke_subagent" => CanonicalTool::Agent,
        "send_message" => CanonicalTool::SendMessage,
        "ask_question" => CanonicalTool::AskUserQuestion,
        other => return other.to_string(),
    };
    canonical.as_str().to_string()
}

/// Antigravity tool arguments use PascalCase keys (`CommandLine`,
/// `TargetFile`, `Path`, …); the label extractor wants Claude-style lowercase
/// keys. Canonical keys are added alongside the originals so raw-payload
/// consumers still see them (same convention as the Hermes adapter).
fn normalize_tool_input(tool_name: &str, input: Value) -> Value {
    let mut input = input;
    let Value::Object(map) = &mut input else {
        return input;
    };
    let alias = |map: &mut serde_json::Map<String, Value>, from: &str, to: &str| {
        if !map.contains_key(to)
            && let Some(value) = map.get(from).cloned()
        {
            map.insert(to.to_string(), value);
        }
    };
    match tool_name {
        "run_command" => alias(map, "CommandLine", "command"),
        "view_file" => alias(map, "AbsolutePath", "file_path"),
        "write_to_file" | "replace_file_content" | "multi_replace_file_content" => {
            alias(map, "TargetFile", "file_path");
        }
        "read_file" | "write_file" | "edit_file" => alias(map, "Path", "file_path"),
        "find_by_name" => alias(map, "Pattern", "pattern"),
        "grep_search" => alias(map, "Query", "pattern"),
        "search_web" => alias(map, "Query", "query"),
        "read_url_content" => alias(map, "Url", "url"),
        "invoke_subagent" => {
            alias(map, "Role", "description");
            alias(map, "TypeName", "description");
        }
        "send_message" => alias(map, "Recipient", "to"),
        "ask_question" => {}
        _ => {}
    }
    input
}

/// `PostToolUse` reports tool failures through a top-level `error` string;
/// surface it as an object so response-shaped consumers see the failure
/// the way Claude payloads present one.
fn tool_response(input: &Value) -> Value {
    let error = json_str(input, "error");
    if error.is_empty() {
        Value::Null
    } else {
        serde_json::json!({ "error": error })
    }
}

/// Expand a leading `~` against `$HOME`. Captured agy payloads carry
/// `~`-relative transcript paths (`~/.gemini/…`); `File::open` never
/// resolves a tilde, so without this the read misses and prompt/response
/// recovery silently degrades to "" forever.
fn expand_tilde(path: &str) -> String {
    match path.strip_prefix("~/") {
        Some(rest) => match std::env::var("HOME") {
            Ok(home) if !home.is_empty() => format!("{home}/{rest}"),
            _ => path.to_string(),
        },
        _ => path.to_string(),
    }
}

/// Read the last [`TRANSCRIPT_TAIL_BYTES`] of `path`, aligned to the first
/// complete line. Every agy hook payload carries `transcriptPath`; the
/// transcript is the only source for prompt and response text, which no
/// hook payload includes. Returns "" when the path is empty or the file is
/// missing/unreadable — callers degrade to the previous no-text behavior.
fn transcript_tail(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let Ok(mut file) = std::fs::File::open(expand_tilde(path)) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(TRANSCRIPT_TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let mut tail = String::from_utf8_lossy(&buf).into_owned();
    // Mid-file starts begin inside a line; drop the partial first line so
    // `lines()` only sees complete JSON records.
    if start > 0
        && let Some(first_newline) = tail.find('\n')
    {
        tail.drain(..=first_newline);
    }
    tail
}

/// Whether a `USER_INPUT` transcript step is an explicit user prompt rather
/// than a system/model-injected notification (timers, background task
/// completions, subagent replies). Records without a `source` field are
/// accepted for minimal fixtures.
fn is_explicit_user_input(step: &Value) -> bool {
    step.get("source")
        .and_then(|v| v.as_str())
        .is_none_or(|source| source == "USER_EXPLICIT")
}

/// Content of the last explicit user prompt step in `tail`.
///
/// Lines that fail to parse, name a different step type, come from a
/// non-user source (e.g. `SYSTEM` task/timer notifications that also land
/// as `USER_INPUT`), or carry no content are skipped — the transcript is an
/// upstream implementation detail and must degrade, never error.
fn last_user_prompt_content(tail: &str) -> Option<String> {
    let mut found = None;
    for line in tail.lines() {
        // Cheap pre-filter: one substring check per line instead of a JSON
        // parse per line on transcripts with hundreds of steps.
        if !line.contains("USER_INPUT") {
            continue;
        }
        let Ok(step) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if step.get("type").and_then(|v| v.as_str()) != Some("USER_INPUT") {
            continue;
        }
        if !is_explicit_user_input(&step) {
            continue;
        }
        let content = step.get("content").and_then(|v| v.as_str()).unwrap_or("");
        if content.is_empty() {
            continue;
        }
        found = Some(content.to_string());
    }
    found
}

/// Content of the last `PLANNER_RESPONSE` step belonging to the current
/// turn (i.e., after the newest explicit `USER_INPUT` step in `tail`).
///
/// Bounding at explicit `USER_INPUT` prevents a turn that ends without a
/// text response (`USER_CANCELED`, `MAX_INVOCATIONS`, tool-only turn, or
/// flush lag) from leaking the previous turn's assistant message into
/// `@pane_prompt` and desktop notifications, while ignoring `SYSTEM`
/// `USER_INPUT` records (timers, background task notifications) so they do
/// not erase the current turn's response (B-58).
fn last_turn_response_content(tail: &str) -> Option<String> {
    let mut found = None;
    for line in tail.lines() {
        if !line.contains("PLANNER_RESPONSE") && !line.contains("USER_INPUT") {
            continue;
        }
        let Ok(step) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match step.get("type").and_then(|v| v.as_str()) {
            Some("USER_INPUT") => {
                if is_explicit_user_input(&step) {
                    found = None;
                }
            }
            Some("PLANNER_RESPONSE") => {
                let content = step.get("content").and_then(|v| v.as_str()).unwrap_or("");
                if !content.is_empty() {
                    found = Some(content.to_string());
                }
            }
            _ => {}
        }
    }
    found
}

/// The user's prompt for the turn, from the newest `USER_INPUT` transcript
/// step. agy wraps it in a `<USER_REQUEST>` envelope followed by an
/// `<ADDITIONAL_METADATA>` block (timestamp, cwd, …) — only the envelope's
/// inner text is the prompt as typed.
fn transcript_prompt(input: &Value) -> String {
    let raw = last_user_prompt_content(&transcript_tail(json_str(input, "transcriptPath")))
        .unwrap_or_default();
    match raw.split_once("<USER_REQUEST>\n") {
        Some((_, rest)) => match rest.split_once("\n</USER_REQUEST>") {
            Some((prompt, _)) => prompt.to_string(),
            None => rest.to_string(),
        },
        None => raw,
    }
}

/// The final assistant response, from the last `PLANNER_RESPONSE` step with
/// content in the current turn. `GENERIC` steps are tool-result renderings,
/// and tool-call turns carry `tool_calls` without content — both are
/// skipped, leaving the last visible model message, which is what the
/// response preview shows.
fn transcript_response(input: &Value) -> String {
    last_turn_response_content(&transcript_tail(json_str(input, "transcriptPath")))
        .unwrap_or_default()
}

impl EventAdapter for AntigravityAdapter {
    fn parse(&self, event_name: &str, input: &Value) -> Option<AgentEvent> {
        match event_name {
            "session-start" => match subagent_conversation_id(input) {
                Some(child) => Some(AgentEvent::SubagentStart {
                    agent_type: subagent_role_label(input),
                    agent_id: Some(child),
                    child_session_id: None,
                    session_id: conversation_session_id(input),
                }),
                None => Some(base(input).session_start(String::new())),
            },
            // PreInvocation carries no prompt text; recover it from the
            // transcript — see the caveat on HOOK_REGISTRATIONS.
            "user-prompt-submit" => Some(base(input).user_prompt_submit(transcript_prompt(input))),
            "stop" => {
                // A child conversation's Stop is its subagent's end: emit
                // SubagentStop so the tree row drains instead of being
                // dropped by the dispatch gate. Still honor `fullyIdle:
                // false` (the child has background work of its own and will
                // stop again when done).
                if let Some(child) = subagent_conversation_id(input) {
                    if input.get("fullyIdle").and_then(Value::as_bool) == Some(false) {
                        return None;
                    }
                    return Some(AgentEvent::SubagentStop {
                        agent_type: subagent_role_label(input),
                        agent_id: Some(child),
                        child_session_id: None,
                        last_message: transcript_response(input),
                        transcript_path: json_str(input, "transcriptPath").to_string(),
                        session_id: conversation_session_id(input),
                    });
                }
                // Normal completions end with e.g. `model_stop` /
                // `NO_TOOL_CALL`; a turn that died from a system error
                // carries reason `ERROR` (protojson enum) / `error` and/or
                // a populated `error` field. Anything else is a completed
                // turn.
                let reason = json_str(input, "terminationReason");
                let error = json_str(input, "error");
                if reason.eq_ignore_ascii_case("error") || !error.is_empty() {
                    let detail = if error.is_empty() { reason } else { error };
                    return Some(base(input).stop_failure(detail.to_string()));
                }
                // `fullyIdle: false` means agy still has background work
                // (an `invoke_subagent` child, a background `run_command`,
                // …) and will resume this conversation once it finishes.
                // Treating this Stop as final flipped the pane to idle + done
                // while the agent was still working; the later `fullyIdle:
                // true` Stop resolves it.
                if input.get("fullyIdle").and_then(Value::as_bool) == Some(false) {
                    return None;
                }
                // The Stop payload carries no assistant message; pull the
                // final response from the transcript. agy parses hook stdout
                // as the response — nothing may be printed, so unlike Codex
                // there is no synthesized marker (response: None).
                let last_message = transcript_response(input);
                Some(base(input).stop(last_message, None, Vec::new()))
            }
            "activity-log" => {
                let tool_call = json_value_or_null(input, "toolCall");
                let raw_name = json_str(&tool_call, "name");
                if raw_name.is_empty() {
                    return None;
                }
                Some(AgentEvent::ActivityLog {
                    tool_name: normalize_tool_name(raw_name),
                    tool_input: normalize_tool_input(
                        raw_name,
                        json_value_or_null(&tool_call, "args"),
                    ),
                    tool_response: tool_response(input),
                    // Route child tool activity through the root conversation
                    // id as well; `conversationId` is the child's own id for
                    // a subagent payload.
                    session_id: conversation_session_id(input),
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

    /// Full SessionStart payload captured from agy 1.4.2 in print mode.
    fn session_start_payload() -> Value {
        json!({
            "conversationId": "ce7a82bf-3a73-463e-88b9-b7b8966e9809",
            "workspacePaths": ["/tmp/opencode/agy-probe"],
            "transcriptPath": "~/.gemini/antigravity-cli/brain/ce7a82bf/.system_generated/logs/transcript.jsonl",
            "artifactDirectoryPath": "~/.gemini/antigravity-cli/brain/ce7a82bf",
            "modelName": "gemini-3.8-flash-high"
        })
    }

    #[test]
    fn hook_registrations_match_parse_arms() {
        super::super::assert_table_drift_free(
            "antigravity",
            AntigravityAdapter::HOOK_REGISTRATIONS,
        );
    }

    #[test]
    fn expand_tilde_resolves_a_leading_home_tilde() {
        // Captured agy payloads carry `~`-relative transcript paths
        // (`~/.gemini/…`, as in `session_start_payload` above); without
        // expansion the transcript read always missed and prompt/response
        // recovery silently degraded to "".
        if std::env::var("HOME").unwrap_or_default().is_empty() {
            return;
        }
        let home = std::env::var("HOME").unwrap();
        assert_eq!(
            expand_tilde("~/.gemini/antigravity-cli/t.jsonl"),
            format!("{home}/.gemini/antigravity-cli/t.jsonl")
        );
        assert_eq!(expand_tilde("/abs/t.jsonl"), "/abs/t.jsonl");
        assert_eq!(expand_tilde(""), "");
    }

    #[test]
    fn session_start_extracts_workspace_and_conversation() {
        let event = AntigravityAdapter
            .parse("session-start", &session_start_payload())
            .unwrap();
        assert_eq!(
            event,
            AgentEvent::SessionStart {
                agent: ANTIGRAVITY_AGENT.into(),
                cwd: "/tmp/opencode/agy-probe".into(),
                permission_mode: "".into(),
                source: "".into(),
                worktree: None,
                agent_id: None,
                session_id: Some("ce7a82bf-3a73-463e-88b9-b7b8966e9809".into()),
            }
        );
    }

    #[test]
    fn session_start_missing_fields_default_to_empty() {
        let event = AntigravityAdapter
            .parse("session-start", &json!({}))
            .unwrap();
        assert_eq!(
            event,
            AgentEvent::SessionStart {
                agent: "antigravity".into(),
                cwd: "".into(),
                permission_mode: "".into(),
                source: "".into(),
                worktree: None,
                agent_id: None,
                session_id: None,
            }
        );
    }

    #[test]
    fn user_prompt_submit_has_no_prompt_text() {
        // PreInvocation fires per model invocation with no prompt text;
        // the handler treats the empty prompt as status-only.
        let event = AntigravityAdapter
            .parse(
                "user-prompt-submit",
                &json!({
                    "conversationId": "conv-1",
                    "workspacePaths": ["/tmp/w"],
                    "invocationNum": 3,
                    "initialNumSteps": 7
                }),
            )
            .unwrap();
        assert_eq!(
            event,
            AgentEvent::UserPromptSubmit {
                agent: ANTIGRAVITY_AGENT.into(),
                cwd: "/tmp/w".into(),
                permission_mode: "".into(),
                prompt: "".into(),
                worktree: None,
                agent_id: None,
                session_id: Some("conv-1".into()),
            }
        );
    }

    #[test]
    fn stop_is_a_plain_completed_turn() {
        // Real payload: normal completions carry a non-error reason and an
        // empty `error` string.
        let event = AntigravityAdapter
            .parse(
                "stop",
                &json!({
                    "executionNum": 0,
                    "terminationReason": "NO_TOOL_CALL",
                    "error": "",
                    "fullyIdle": true,
                    "conversationId": "conv-2",
                    "workspacePaths": ["/tmp/w"]
                }),
            )
            .unwrap();
        assert_eq!(
            event,
            AgentEvent::Stop {
                agent: ANTIGRAVITY_AGENT.into(),
                cwd: "/tmp/w".into(),
                permission_mode: "".into(),
                last_message: "".into(),
                // agy parses hook stdout as the response — nothing may be
                // printed, so unlike Codex there is no synthesized marker.
                response: None,
                background_tasks: vec![],
                worktree: None,
                agent_id: None,
                session_id: Some("conv-2".into()),
            }
        );
    }

    #[test]
    fn stop_with_error_termination_maps_to_stop_failure() {
        let event = AntigravityAdapter
            .parse(
                "stop",
                &json!({
                    "terminationReason": "error",
                    "error": "socket disconnect: broken pipe",
                    "conversationId": "conv-3",
                    "workspacePaths": ["/tmp/w"]
                }),
            )
            .unwrap();
        match event {
            AgentEvent::StopFailure { error, .. } => {
                assert_eq!(error, "socket disconnect: broken pipe");
            }
            other => panic!("expected StopFailure, got {:?}", other),
        }
    }

    #[test]
    fn stop_with_non_error_reason_stays_a_stop() {
        // Only the documented `error` reason (or a populated `error`
        // field) is a failure; real non-error reasons include
        // `NO_TOOL_CALL` and `model_stop`.
        for reason in ["NO_TOOL_CALL", "model_stop", "max_steps_exceeded"] {
            let event = AntigravityAdapter
                .parse("stop", &json!({"terminationReason": reason, "error": ""}))
                .unwrap();
            assert!(matches!(event, AgentEvent::Stop { .. }), "{reason}");
        }
    }

    #[test]
    fn stop_failure_not_a_separate_event_name() {
        // The Stop trigger produces both variants based on payload content;
        // there is no upstream `stop-failure` trigger.
        assert!(
            AntigravityAdapter
                .parse("stop-failure", &json!({}))
                .is_none()
        );
    }

    #[test]
    fn activity_log_normalizes_run_command() {
        // Real PostToolUse payload for run_command.
        let event = AntigravityAdapter
            .parse(
                "activity-log",
                &json!({
                    "toolCall": {
                        "name": "run_command",
                        "args": {
                            "CommandLine": "ls -la",
                            "Cwd": "/tmp/w",
                            "WaitMsBeforeAsync": 5000
                        }
                    },
                    "stepIdx": 2,
                    "error": ""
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
                assert_eq!(
                    tool_input.get("command").and_then(|v| v.as_str()),
                    Some("ls -la")
                );
                // Original keys survive alongside the canonical alias.
                assert_eq!(
                    tool_input.get("CommandLine").and_then(|v| v.as_str()),
                    Some("ls -la")
                );
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn activity_log_normalizes_file_tools() {
        let event = AntigravityAdapter
            .parse(
                "activity-log",
                &json!({
                    "toolCall": {
                        "name": "write_to_file",
                        "args": {
                            "TargetFile": "/tmp/w/probe.txt",
                            "CodeContent": "hello\n",
                            "Overwrite": true
                        }
                    },
                    "error": ""
                }),
            )
            .unwrap();
        match event {
            AgentEvent::ActivityLog {
                tool_name,
                tool_input,
                ..
            } => {
                assert_eq!(tool_name, "Write");
                assert_eq!(
                    tool_input.get("file_path").and_then(|v| v.as_str()),
                    Some("/tmp/w/probe.txt")
                );
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn activity_log_normalizes_research_tools() {
        for (raw, canonical) in [
            ("grep_search", "Grep"),
            ("search_web", "WebSearch"),
            ("read_url_content", "WebFetch"),
            ("find_by_name", "Glob"),
        ] {
            let event = AntigravityAdapter
                .parse(
                    "activity-log",
                    &json!({"toolCall": {"name": raw, "args": {}}, "error": ""}),
                )
                .unwrap();
            match event {
                AgentEvent::ActivityLog { tool_name, .. } => assert_eq!(tool_name, canonical),
                other => panic!("expected ActivityLog, got {:?}", other),
            }
        }
    }

    #[test]
    fn activity_log_unknown_tool_passes_through() {
        let event = AntigravityAdapter
            .parse(
                "activity-log",
                &json!({"toolCall": {"name": "generate_image", "args": {"Prompt": "cat"}}, "error": ""}),
            )
            .unwrap();
        match event {
            AgentEvent::ActivityLog { tool_name, .. } => assert_eq!(tool_name, "generate_image"),
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn activity_log_tool_failure_surfaces_error() {
        let event = AntigravityAdapter
            .parse(
                "activity-log",
                &json!({
                    "toolCall": {"name": "run_command", "args": {"CommandLine": "make"}},
                    "error": "exit status 1"
                }),
            )
            .unwrap();
        match event {
            AgentEvent::ActivityLog { tool_response, .. } => {
                assert_eq!(
                    tool_response.get("error").and_then(|v| v.as_str()),
                    Some("exit status 1")
                );
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn activity_log_without_tool_call_rejected() {
        assert!(
            AntigravityAdapter
                .parse("activity-log", &json!({}))
                .is_none()
        );
        assert!(
            AntigravityAdapter
                .parse("activity-log", &json!({"toolCall": {"args": {}}}))
                .is_none()
        );
    }

    #[test]
    fn user_prompt_submit_extracts_prompt_from_transcript() {
        // Fixture mirrors the real transcript_full.jsonl record shape.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript_full.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>\\nCreate e2e.txt with hello, then run ls -la\\n</USER_REQUEST>\\n<ADDITIONAL_METADATA>\\nThe current local time is 4pm\\n</ADDITIONAL_METADATA>\"}\n",
                "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"plan text\"}\n"
            ),
        )
        .unwrap();
        let event = AntigravityAdapter
            .parse(
                "user-prompt-submit",
                &json!({
                    "conversationId": "conv-1",
                    "workspacePaths": ["/tmp/w"],
                    "transcriptPath": path.to_string_lossy()
                }),
            )
            .unwrap();
        match event {
            AgentEvent::UserPromptSubmit { prompt, .. } => {
                // Envelope and metadata block are stripped; the inner text
                // is the prompt as typed.
                assert_eq!(prompt, "Create e2e.txt with hello, then run ls -la");
            }
            other => panic!("expected UserPromptSubmit, got {:?}", other),
        }
    }

    #[test]
    fn user_prompt_submit_with_unwrapped_input_uses_raw_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript_full.jsonl");
        std::fs::write(
            &path,
            "{\"type\":\"USER_INPUT\",\"content\":\"plain prompt\"}\n",
        )
        .unwrap();
        let event = AntigravityAdapter
            .parse(
                "user-prompt-submit",
                &json!({"transcriptPath": path.to_string_lossy()}),
            )
            .unwrap();
        match event {
            AgentEvent::UserPromptSubmit { prompt, .. } => assert_eq!(prompt, "plain prompt"),
            other => panic!("expected UserPromptSubmit, got {:?}", other),
        }
    }

    #[test]
    fn user_prompt_submit_takes_the_newest_user_input() {
        // A mid-turn PreInvocation must show the latest queued message, not
        // the one that started the turn.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript_full.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>\\nfirst\\n</USER_REQUEST>\"}\n",
                "{\"type\":\"PLANNER_RESPONSE\",\"content\":\"working on it\"}\n",
                "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>\\nsecond\\n</USER_REQUEST>\"}\n"
            ),
        )
        .unwrap();
        let event = AntigravityAdapter
            .parse(
                "user-prompt-submit",
                &json!({"transcriptPath": path.to_string_lossy()}),
            )
            .unwrap();
        match event {
            AgentEvent::UserPromptSubmit { prompt, .. } => assert_eq!(prompt, "second"),
            other => panic!("expected UserPromptSubmit, got {:?}", other),
        }
    }

    #[test]
    fn stop_extracts_final_response_from_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript_full.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>\\ndo it\\n</USER_REQUEST>\"}\n",
                // Tool-call turn: PLANNER_RESPONSE with no content — skipped.
                "{\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[{\"name\":\"run_command\"}]}\n",
                // Tool-result rendering: GENERIC, skipped even with content.
                "{\"type\":\"GENERIC\",\"content\":\"tool output dump\"}\n",
                "{\"type\":\"PLANNER_RESPONSE\",\"content\":\"Created e2e.txt with hello.\\n\\n### Command output\"}\n"
            ),
        )
        .unwrap();
        let event = AntigravityAdapter
            .parse(
                "stop",
                &json!({
                    "terminationReason": "NO_TOOL_CALL",
                    "error": "",
                    "fullyIdle": true,
                    "transcriptPath": path.to_string_lossy()
                }),
            )
            .unwrap();
        match event {
            AgentEvent::Stop { last_message, .. } => {
                assert_eq!(
                    last_message,
                    "Created e2e.txt with hello.\n\n### Command output"
                );
            }
            other => panic!("expected Stop, got {:?}", other),
        }
    }

    #[test]
    fn missing_transcript_degrades_to_empty_text() {
        // No transcriptPath (drift-test payloads), a missing file, and a
        // directory path all yield empty prompt/response rather than errors.
        let event = AntigravityAdapter
            .parse("user-prompt-submit", &json!({}))
            .unwrap();
        assert!(matches!(
            event,
            AgentEvent::UserPromptSubmit { prompt, .. } if prompt.is_empty()
        ));
        let event = AntigravityAdapter
            .parse(
                "user-prompt-submit",
                &json!({"transcriptPath": "/nonexistent/agy/transcript.jsonl"}),
            )
            .unwrap();
        assert!(matches!(
            event,
            AgentEvent::UserPromptSubmit { prompt, .. } if prompt.is_empty()
        ));
        let event = AntigravityAdapter
            .parse(
                "stop",
                &json!({"terminationReason": "model_stop", "error": ""}),
            )
            .unwrap();
        assert!(matches!(
            event,
            AgentEvent::Stop { last_message, .. } if last_message.is_empty()
        ));
    }

    #[test]
    fn transcript_tail_skips_partial_first_line() {
        // A tail that starts mid-record must not mis-parse the truncated
        // line: it contains the type marker but is not valid JSON, so the
        // parser skips it and the following complete line wins.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript_full.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>\\nfirst\\n</USER_REQUEST>\"}\n",
                "_INPUT\",\"content\":\"<USER_REQUEST>\\nsecond\\n</USER_REQUEST>\"}\n",
                "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>\\nthird\\n</USER_REQUEST>\"}\n"
            ),
        )
        .unwrap();
        let event = AntigravityAdapter
            .parse(
                "user-prompt-submit",
                &json!({"transcriptPath": path.to_string_lossy()}),
            )
            .unwrap();
        match event {
            AgentEvent::UserPromptSubmit { prompt, .. } => assert_eq!(prompt, "third"),
            other => panic!("expected UserPromptSubmit, got {:?}", other),
        }
    }

    #[test]
    fn pre_tool_use_and_post_invocation_not_wired() {
        // Supported upstream but deliberately not registered — see the
        // caveats on HOOK_REGISTRATIONS.
        assert!(
            AntigravityAdapter
                .parse("notification", &json!({}))
                .is_none()
        );
    }

    #[test]
    fn stop_with_uppercase_error_reason_and_empty_error_maps_to_stop_failure() {
        // H-agy-4: upstream protojson ExecutorTerminationReason enum emits
        // uppercase "ERROR" (not lowercase "error"). Even when `error` is
        // empty, the turn must land as StopFailure instead of a plain Stop.
        let event = AntigravityAdapter
            .parse(
                "stop",
                &json!({
                    "terminationReason": "ERROR",
                    "error": "",
                    "conversationId": "conv-err",
                    "workspacePaths": ["/tmp/w"]
                }),
            )
            .unwrap();
        match event {
            AgentEvent::StopFailure { error, .. } => assert_eq!(error, "ERROR"),
            other => panic!("expected StopFailure, got {:?}", other),
        }
    }

    #[test]
    fn activity_log_extracts_conversation_id_as_session_id() {
        // H-agy-5: Antigravity PostToolUse payloads use camelCase
        // `conversationId`, not snake_case `session_id`.
        let event = AntigravityAdapter
            .parse(
                "activity-log",
                &json!({
                    "conversationId": "conv-post-tool",
                    "toolCall": {"name": "run_command", "args": {"CommandLine": "ls"}}
                }),
            )
            .unwrap();
        match event {
            AgentEvent::ActivityLog { session_id, .. } => {
                assert_eq!(session_id.as_deref(), Some("conv-post-tool"));
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn activity_log_normalizes_cli_file_and_subagent_tools() {
        // M-agy-1: current agy CLI tools (`read_file`, `write_file`,
        // `edit_file` with `Path`) and `invoke_subagent` (`Role`/`TypeName`)
        // plus `search_web` (`Query`) normalize onto canonical vocabulary.
        for (raw, canonical) in [
            ("read_file", "Read"),
            ("write_file", "Write"),
            ("edit_file", "Edit"),
        ] {
            let event = AntigravityAdapter
                .parse(
                    "activity-log",
                    &json!({
                        "toolCall": {"name": raw, "args": {"Path": "/tmp/w/src/lib.rs"}},
                        "error": ""
                    }),
                )
                .unwrap();
            match event {
                AgentEvent::ActivityLog {
                    tool_name,
                    tool_input,
                    ..
                } => {
                    assert_eq!(tool_name, canonical, "{raw}");
                    assert_eq!(
                        tool_input.get("file_path").and_then(|v| v.as_str()),
                        Some("/tmp/w/src/lib.rs"),
                        "{raw}"
                    );
                }
                other => panic!("expected ActivityLog, got {:?}", other),
            }
        }

        let sub = AntigravityAdapter
            .parse(
                "activity-log",
                &json!({
                    "toolCall": {
                        "name": "invoke_subagent",
                        "args": {"Role": "Codebase Researcher", "TypeName": "research", "Prompt": "audit"}
                    }
                }),
            )
            .unwrap();
        match sub {
            AgentEvent::ActivityLog {
                tool_name,
                tool_input,
                ..
            } => {
                assert_eq!(tool_name, "Agent");
                assert_eq!(
                    tool_input.get("description").and_then(|v| v.as_str()),
                    Some("Codebase Researcher")
                );
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }

        let search = AntigravityAdapter
            .parse(
                "activity-log",
                &json!({
                    "toolCall": {"name": "search_web", "args": {"Query": "ratatui docs"}}
                }),
            )
            .unwrap();
        match search {
            AgentEvent::ActivityLog {
                tool_name,
                tool_input,
                ..
            } => {
                assert_eq!(tool_name, "WebSearch");
                assert_eq!(
                    tool_input.get("query").and_then(|v| v.as_str()),
                    Some("ratatui docs")
                );
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn stop_does_not_leak_previous_turns_response() {
        // M-agy-2: a turn that stops without emitting a text
        // PLANNER_RESPONSE (USER_CANCELED, MAX_INVOCATIONS, tool-only turn)
        // must not leak Turn 1's response into Turn 2's Stop event.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"content\":\"<USER_REQUEST>\\nturn 1\\n</USER_REQUEST>\"}\n",
                "{\"type\":\"PLANNER_RESPONSE\",\"content\":\"Turn 1 final reply\"}\n",
                "{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"content\":\"<USER_REQUEST>\\nturn 2\\n</USER_REQUEST>\"}\n",
                "{\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[{\"name\":\"run_command\"}]}\n"
            ),
        )
        .unwrap();
        let event = AntigravityAdapter
            .parse(
                "stop",
                &json!({
                    "terminationReason": "USER_CANCELED",
                    "error": "",
                    "transcriptPath": path.to_string_lossy()
                }),
            )
            .unwrap();
        match event {
            AgentEvent::Stop { last_message, .. } => {
                assert_eq!(
                    last_message, "",
                    "a turn with no text response must not reuse the prior turn's reply"
                );
            }
            other => panic!("expected Stop, got {:?}", other),
        }
    }

    #[test]
    fn stop_preserves_response_across_system_sourced_user_input() {
        // B-58: SYSTEM-sourced USER_INPUT steps (background task/timer
        // notifications) are not new user turns and must not erase the
        // current turn's PLANNER_RESPONSE.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"content\":\"<USER_REQUEST>\\nreal prompt\\n</USER_REQUEST>\"}\n",
                "{\"type\":\"PLANNER_RESPONSE\",\"content\":\"All tests pass.\"}\n",
                "{\"type\":\"USER_INPUT\",\"source\":\"SYSTEM\",\"content\":\"background timer fired\"}\n"
            ),
        )
        .unwrap();
        let event = AntigravityAdapter
            .parse(
                "stop",
                &json!({
                    "terminationReason": "NO_TOOL_CALL",
                    "error": "",
                    "transcriptPath": path.to_string_lossy()
                }),
            )
            .unwrap();
        match event {
            AgentEvent::Stop { last_message, .. } => {
                assert_eq!(last_message, "All tests pass.");
            }
            other => panic!("expected Stop, got {:?}", other),
        }
    }

    #[test]
    fn user_prompt_submit_skips_system_sourced_user_input() {
        // M-agy-2: SYSTEM-sourced USER_INPUT records (timers, background
        // task notifications, subagent messages) must not overwrite the
        // user's explicit prompt.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"content\":\"<USER_REQUEST>\\nreal user prompt\\n</USER_REQUEST>\"}\n",
                "{\"type\":\"USER_INPUT\",\"source\":\"SYSTEM\",\"content\":\"background task completed\"}\n"
            ),
        )
        .unwrap();
        let event = AntigravityAdapter
            .parse(
                "user-prompt-submit",
                &json!({"transcriptPath": path.to_string_lossy()}),
            )
            .unwrap();
        match event {
            AgentEvent::UserPromptSubmit { prompt, .. } => {
                assert_eq!(prompt, "real user prompt");
            }
            other => panic!("expected UserPromptSubmit, got {:?}", other),
        }
    }

    #[test]
    fn stop_with_fully_idle_false_is_not_a_completed_turn() {
        // A parent Stop while background work remains (subagent or async
        // command) carries `fullyIdle: false`; it must not resolve the pane
        // to idle + done. The later `fullyIdle: true` Stop owns completion.
        assert!(
            AntigravityAdapter
                .parse(
                    "stop",
                    &json!({
                        "terminationReason": "NO_TOOL_CALL",
                        "error": "",
                        "fullyIdle": false,
                        "conversationId": "conv-parent",
                        "rootConversationId": "conv-parent"
                    }),
                )
                .is_none()
        );
        // Missing `fullyIdle` (older payloads / minimal fixtures) keeps the
        // completed-turn behavior.
        assert!(matches!(
            AntigravityAdapter
                .parse("stop", &json!({"terminationReason": "NO_TOOL_CALL"}))
                .unwrap(),
            AgentEvent::Stop { .. }
        ));
        // An error termination still surfaces even while background work is
        // alive: the failure is explicit, and a later resume turn recovers.
        assert!(matches!(
            AntigravityAdapter
                .parse(
                    "stop",
                    &json!({
                        "terminationReason": "ERROR",
                        "error": "boom",
                        "fullyIdle": false
                    }),
                )
                .unwrap(),
            AgentEvent::StopFailure { .. }
        ));
    }

    #[test]
    fn subagent_conversation_events_are_tagged_for_the_parent_pane() {
        let child = "child-conv";
        let parent = "parent-conv";
        let session_start = AntigravityAdapter
            .parse(
                "session-start",
                &json!({
                    "conversationId": child,
                    "rootConversationId": parent,
                    "workspacePaths": ["/tmp/w"]
                }),
            )
            .unwrap();
        assert_eq!(
            session_start,
            AgentEvent::SubagentStart {
                agent_type: "Subagent".into(),
                agent_id: Some(child.into()),
                child_session_id: None,
                session_id: Some(parent.into()),
            }
        );

        let prompt = AntigravityAdapter
            .parse(
                "user-prompt-submit",
                &json!({
                    "conversationId": child,
                    "rootConversationId": parent,
                    "workspacePaths": ["/tmp/w"]
                }),
            )
            .unwrap();
        match prompt {
            AgentEvent::UserPromptSubmit {
                agent_id,
                session_id,
                ..
            } => {
                assert_eq!(agent_id.as_deref(), Some(child));
                assert_eq!(session_id.as_deref(), Some(parent));
            }
            other => panic!("expected UserPromptSubmit, got {:?}", other),
        }

        let stop = AntigravityAdapter
            .parse(
                "stop",
                &json!({
                    "conversationId": child,
                    "rootConversationId": parent,
                    "fullyIdle": true,
                    "terminationReason": "NO_TOOL_CALL",
                    "error": ""
                }),
            )
            .unwrap();
        assert_eq!(
            stop,
            AgentEvent::SubagentStop {
                agent_type: "Subagent".into(),
                agent_id: Some(child.into()),
                child_session_id: None,
                last_message: "".into(),
                transcript_path: "".into(),
                session_id: Some(parent.into()),
            }
        );

        // An errored child Stop still drains the tree row rather than
        // producing a parent state change.
        let errored = AntigravityAdapter
            .parse(
                "stop",
                &json!({
                    "conversationId": child,
                    "rootConversationId": parent,
                    "fullyIdle": true,
                    "terminationReason": "ERROR",
                    "error": "subagent failed"
                }),
            )
            .unwrap();
        assert!(matches!(errored, AgentEvent::SubagentStop { .. }));

        // A top-level conversation reports itself as the root: no agent_id,
        // and the conversation id is the pane session binding.
        let main = AntigravityAdapter
            .parse(
                "session-start",
                &json!({
                    "conversationId": parent,
                    "rootConversationId": parent,
                    "workspacePaths": ["/tmp/w"]
                }),
            )
            .unwrap();
        match main {
            AgentEvent::SessionStart {
                agent_id,
                session_id,
                ..
            } => {
                assert!(agent_id.is_none());
                assert_eq!(session_id.as_deref(), Some(parent));
            }
            other => panic!("expected SessionStart, got {:?}", other),
        }

        // `parentConversationId` alone is enough to identify a nested
        // conversation and supplies the root fallback when root is absent.
        let nested = AntigravityAdapter
            .parse(
                "stop",
                &json!({
                    "conversationId": "grandchild-conv",
                    "parentConversationId": child,
                    "fullyIdle": true,
                    "terminationReason": "NO_TOOL_CALL",
                    "error": ""
                }),
            )
            .unwrap();
        assert_eq!(
            nested,
            AgentEvent::SubagentStop {
                agent_type: "Subagent".into(),
                agent_id: Some("grandchild-conv".into()),
                child_session_id: None,
                last_message: "".into(),
                transcript_path: "".into(),
                session_id: Some(child.into()),
            }
        );
    }

    #[test]
    fn subagent_label_reads_the_parent_brain_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        let brain = dir.path().join("brain");
        let child = "e768da32-b8f1-4651-810b-5bcbb53857a4";
        let parent = "04151efa-2fec-4832-b520-de54f6dde094";
        let child_logs = brain.join(child).join(".system_generated/logs");
        let parent_subagents = brain.join(parent).join(".system_generated/subagents");
        std::fs::create_dir_all(&child_logs).unwrap();
        std::fs::create_dir_all(&parent_subagents).unwrap();
        std::fs::write(
            parent_subagents.join(format!("{child}.json")),
            json!({
                "conversationId": child,
                "subagentDescriptor": {"typeName": "self", "role": "Shell Runner"}
            })
            .to_string(),
        )
        .unwrap();
        let transcript = child_logs.join("transcript.jsonl");
        std::fs::write(&transcript, "").unwrap();

        let payload = json!({
            "conversationId": child,
            "rootConversationId": parent,
            "transcriptPath": transcript,
            "workspacePaths": ["/tmp/w"],
        });
        let event = AntigravityAdapter.parse("session-start", &payload).unwrap();
        match event {
            AgentEvent::SubagentStart { agent_type, .. } => {
                assert_eq!(agent_type, "Shell Runner");
            }
            other => panic!("expected SubagentStart, got {:?}", other),
        }
    }

    #[test]
    fn activity_log_routes_child_conversation_through_the_root() {
        let event = AntigravityAdapter
            .parse(
                "activity-log",
                &json!({
                    "conversationId": "child-conv",
                    "rootConversationId": "parent-conv",
                    "toolCall": {"name": "run_command", "args": {"CommandLine": "ls"}}
                }),
            )
            .unwrap();
        match event {
            AgentEvent::ActivityLog { session_id, .. } => {
                assert_eq!(
                    session_id.as_deref(),
                    Some("parent-conv"),
                    "a subagent's tool activity must route through the parent conversation id"
                );
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn unsupported_kinds_rejected() {
        for name in [
            "session-end",
            "session-title",
            "stop-failure",
            "permission-denied",
            "cwd-changed",
            "subagent-start",
            "subagent-stop",
            "task-created",
            "task-completed",
            "teammate-idle",
        ] {
            assert!(
                AntigravityAdapter.parse(name, &json!({})).is_none(),
                "{name}"
            );
        }
    }
}
