use crate::debug;
use crate::event::{AgentEvent, resolve_adapter};

use super::read_stdin_json;

// `pub(crate)`: the TUI's approval-scan worker reuses the locking,
// sanitizing feed writer (audit B-27).
pub(crate) mod activity;
mod context;
mod handlers;
mod notifications;
mod resolve;

use context::sync_pane_location;
use resolve::PaneRoute;

// ─── hook subcommand ────────────────────────────────────────────────────────

pub(crate) fn cmd_hook(args: &[String]) -> i32 {
    let agent_name = args.first().map(|s| s.as_str()).unwrap_or("");
    let event_name = args.get(1).map(|s| s.as_str()).unwrap_or("");

    if agent_name.is_empty() || event_name.is_empty() {
        debug::log(&format!(
            "hook: ignored: missing agent or event (args {args:?})"
        ));
        return 0;
    }

    let Some(adapter) = resolve_adapter(agent_name) else {
        debug::log(&format!(
            "hook: ignored: unknown agent '{agent_name}' (event '{event_name}')"
        ));
        return 0;
    };

    let Some((input, input_bytes, input_valid)) = read_stdin_json() else {
        debug::log(&format!(
            "hook: {agent_name} {event_name} pane ?: stdin could not be read; dropping event"
        ));
        return 0;
    };
    if !input_valid {
        // Malformed or truncated payload: adapters must never see it —
        // an all-empty event parsed from garbage stdin would fire
        // spurious teardowns and notifications.
        debug::log(&format!(
            "hook: {agent_name} {event_name} pane ?: payload is not valid JSON ({input_bytes} bytes); dropping event"
        ));
        return 0;
    }
    let Some(event) = adapter.parse(event_name, &input) else {
        debug::log(&format!(
            "hook: {agent_name} {event_name} pane ?: adapter produced no event for {} bytes: {}",
            input_bytes,
            payload_preview(&input)
        ));
        return 0;
    };

    // Resolve the pane. `$TMUX_PANE` is the normal route; events from
    // environment-scrubbed processes (Claude's bg-pty-host continuation
    // forks and async subagent hosts) fall back to a session-id match,
    // then a process-ancestry walk — see `resolve` for the routing
    // table and the guess semantics.
    let (pane, route) = resolve::resolve_hook_pane(agent_name, event.session_id());
    if pane.is_empty() {
        debug::log(&format!(
            "hook: {agent_name} {event_name}: no pane (TMUX_PANE unset, session {:?} matched no pane); dropping event",
            event.session_id()
        ));
        return 0;
    }
    if matches!(route, PaneRoute::Guessed) {
        // A guessed route must not rewrite the target pane's identity —
        // the subagent shares the parent pane but the pane's session
        // binding belongs to the parent. Same suppression the OpenCode
        // bridge applies to its last-resort pane guess (see
        // `session_bind_allowed`).
        // SAFETY: single-threaded CLI dispatch on the process main
        // thread; no other thread exists yet, and the variable is only
        // read after this point within this process.
        unsafe {
            std::env::set_var("TMUX_AGENT_SIDEBAR_BIND_SESSION", "0");
        }
        // A guessed route lands on a pane that registered this session id
        // in its subagent route list: the event comes from a child host
        // sharing the parent pane, not the pane's own session. Its
        // session lifecycle events are not the parent's lifecycle — a
        // `SessionStart` booting the host would clobber the parent's run
        // state (idle out a turn the parent's Stop deferred to the
        // children, reset the run clock, re-stamp the notification run
        // id), and a `SessionEnd` on host exit would tear down a live
        // pane once the liveness guard has drained. Drop both; the
        // child's tool activity (PreToolUse promotion, SubagentStart/Stop
        // bookkeeping) still routes here. A pane-less event matching the
        // pane's session binding is a different route (Bound) and keeps
        // its teardown semantics — the continuation handoff's own
        // session really did end.
        if matches!(
            event,
            AgentEvent::SessionStart { .. } | AgentEvent::SessionEnd { .. }
        ) {
            debug::log(&format!(
                "hook: {agent_name} {event_name} pane {pane}: guessed subagent route — dropping the child's session lifecycle event; the parent pane's run state is not the child's to reset"
            ));
            return 0;
        }
    }

    debug::log(&format!(
        "hook: {agent_name} {event_name} pane {pane} session {:?} -> {:?}",
        event.session_id(),
        event.kind()
    ));
    let (exit, mutated) = handle_event(&pane, agent_name, event);
    // Hook-written pane options reach the sidebar on its next 1s poll.
    // State-changing events poke the sidebars in this pane's window so a
    // freshly opened agent row or a landed attention ring renders on the
    // next frame. `mutated` keeps pure no-ops off the wire (audit B-52):
    // a `TaskCreated` no-op or a short-circuited `PreToolUse` used to
    // pay a `tmux list-panes` + SIGUSR1 broadcast for nothing.
    if exit == 0 && mutated {
        super::notify_focus::notify_sidebars_of_pane(&pane);
    }
    exit
}

/// Single-line, size-capped rendering of a hook payload for the debug
/// trace. Debug logs live in the user's private runtime dir, but the
/// payload can embed prompts and file contents, so only a prefix is kept.
fn payload_preview(input: &serde_json::Value) -> String {
    const MAX_PREVIEW_BYTES: usize = 300;
    let rendered = input.to_string();
    if rendered.len() <= MAX_PREVIEW_BYTES {
        return rendered;
    }
    let mut end = MAX_PREVIEW_BYTES;
    while !rendered.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &rendered[..end])
}

// ─── event handler ──────────────────────────────────────────────────────────

/// Dispatch one event to its handler. Returns `(exit, mutated)`: `mutated`
/// says whether the handler touched pane-visible state (or the activity
/// log in a way worth a repaint), so `cmd_hook` only spends the sidebar
/// poke (`tmux list-panes` + SIGUSR1) when something actually changed
/// (audit B-52).
fn handle_event(pane: &str, agent_name: &str, event: AgentEvent) -> (i32, bool) {
    // Claude populates `agent_id` only for subagent/teammate hook payloads
    // sharing the parent's `$TMUX_PANE` (audit 2026-11-28 B-13); Antigravity
    // tags child-conversation payloads the same way (`conversationId` differs
    // from `rootConversationId`, see the adapter's `base`). Without this gate
    // a subagent's SessionStart/Stop resets the parent's run clock, clears
    // its prompt, flips a running turn to idle/error, and fires premature
    // notifications; subagent bookkeeping itself is the job of the dedicated
    // SubagentStart/SubagentStop arms below, which carry the id into
    // `@pane_subagents`.
    if event.agent_id().is_some_and(|id| !id.is_empty())
        && !matches!(
            event,
            AgentEvent::SubagentStart { .. } | AgentEvent::SubagentStop { .. }
        )
    {
        return (0, false);
    }
    match event {
        AgentEvent::SessionStart {
            agent,
            cwd,
            permission_mode,
            source,
            worktree,
            session_id,
            ..
        } => (
            handlers::on_session_start(
                pane,
                &context::make_ctx(&agent, &cwd, &permission_mode, &worktree, &session_id),
                &source,
            ),
            true,
        ),
        AgentEvent::SessionTitle {
            session_id, title, ..
        } => (
            handlers::on_session_title(pane, &title, session_id.as_deref()),
            true,
        ),
        AgentEvent::SessionEnd {
            end_reason,
            session_id,
            ..
        } => {
            // Notification settings resolve lazily at the notify site —
            // a `tmux show -g` plus the backend probe paid for nothing
            // when the handler never notified (audit 2026-11-25
            // M-hook-3). Same for every lifecycle arm below.
            (
                handlers::on_session_end(
                    pane,
                    agent_name,
                    &end_reason,
                    session_id.as_deref(),
                    None,
                ),
                true,
            )
        }
        AgentEvent::UserPromptSubmit {
            agent,
            cwd,
            permission_mode,
            prompt,
            worktree,
            session_id,
            ..
        } => (
            handlers::on_user_prompt_submit(
                pane,
                &context::make_ctx(&agent, &cwd, &permission_mode, &worktree, &session_id),
                &prompt,
            ),
            true,
        ),
        AgentEvent::Notification {
            agent,
            cwd,
            permission_mode,
            wait_reason,
            meta_only,
            worktree,
            session_id,
            ..
        } => (
            handlers::on_notification(
                pane,
                &context::make_ctx(&agent, &cwd, &permission_mode, &worktree, &session_id),
                &wait_reason,
                meta_only,
                None,
            ),
            true,
        ),
        AgentEvent::Stop {
            agent,
            cwd,
            permission_mode,
            last_message,
            response,
            background_tasks,
            worktree,
            session_id,
            ..
        } => (
            handlers::on_stop(
                pane,
                &context::make_ctx(&agent, &cwd, &permission_mode, &worktree, &session_id),
                &last_message,
                response.as_deref(),
                &background_tasks,
                None,
            ),
            true,
        ),
        AgentEvent::StopFailure {
            agent,
            cwd,
            permission_mode,
            error,
            worktree,
            session_id,
            ..
        } => (
            handlers::on_stop_failure(
                pane,
                &context::make_ctx(&agent, &cwd, &permission_mode, &worktree, &session_id),
                &error,
                None,
            ),
            true,
        ),
        AgentEvent::SubagentStart {
            agent_type,
            agent_id,
            child_session_id,
            ..
        } => {
            // No id → the event is dropped unread (see on_subagent_start):
            // a pure no-op, not worth a sidebar poke.
            let mutated = agent_id.as_deref().is_some_and(|id| !id.is_empty());
            (
                handlers::on_subagent_start(
                    pane,
                    &agent_type,
                    agent_id.as_deref(),
                    child_session_id.as_deref(),
                ),
                mutated,
            )
        }
        AgentEvent::SubagentStop {
            agent_id,
            child_session_id,
            ..
        } => {
            // Either key can drain: `agent_id` for agents whose stop payload
            // carries it, the child session id for Hermes (whose stop payload
            // never carries a subagent id). Same optimistic `mutated` rule as
            // the id-only path: a drain key present means a write is likely.
            let mutated = agent_id.as_deref().is_some_and(|id| !id.is_empty())
                || child_session_id.as_deref().is_some_and(|s| !s.is_empty());
            (
                handlers::on_subagent_stop(
                    pane,
                    agent_id.as_deref(),
                    child_session_id.as_deref(),
                    None,
                ),
                mutated,
            )
        }
        AgentEvent::ToolStart {
            agent,
            cwd,
            permission_mode,
            worktree,
            session_id,
            ..
        } => handlers::on_tool_start(
            pane,
            &context::make_ctx(&agent, &cwd, &permission_mode, &worktree, &session_id),
        ),
        AgentEvent::ToolFailure {
            tool_name, error, ..
        } => (handlers::on_tool_failure(pane, &tool_name, &error), true),
        AgentEvent::ActivityLog {
            tool_name,
            tool_input,
            tool_response,
            session_id,
        } => {
            // The activity log only appends to the log file — not worth a
            // tmux query on every tool call.
            (
                activity::handle_activity_log(
                    pane,
                    agent_name,
                    &tool_name,
                    &tool_input,
                    &tool_response,
                    session_id.as_deref(),
                ),
                false,
            )
        }
        AgentEvent::PermissionDenied {
            agent,
            cwd,
            permission_mode,
            worktree,
            session_id,
            ..
        } => (
            handlers::on_permission_denied(
                pane,
                &context::make_ctx(&agent, &cwd, &permission_mode, &worktree, &session_id),
                None,
            ),
            true,
        ),
        AgentEvent::CwdChanged {
            cwd,
            worktree,
            session_id,
            ..
        } => {
            let identity = context::read_pane_identity(pane);
            sync_pane_location(pane, &cwd, &worktree, &session_id, &identity);
            (0, true)
        }
        AgentEvent::TaskCreated { .. } => (0, false),
        AgentEvent::TaskCompleted {
            task_id,
            task_subject,
            ..
        } => {
            super::set_attention(pane, "notification");
            (
                handlers::on_task_completed(pane, agent_name, &task_id, &task_subject, None),
                true,
            )
        }
        AgentEvent::TeammateIdle {
            teammate_name,
            idle_reason,
            ..
        } => (
            handlers::on_teammate_idle(pane, &teammate_name, &idle_reason),
            true,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::antigravity::AntigravityAdapter;
    use crate::event::EventAdapter;
    use crate::tmux;
    use serde_json::json;

    #[test]
    fn antigravity_subagent_lifecycle_drives_tree_without_touching_parent_pane() {
        let _guard = tmux::test_mock::install();
        let pane = "%AGY_SUBAGENT_TREE";
        tmux::test_mock::set(pane, tmux::PANE_AGENT, "antigravity");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "running");
        tmux::test_mock::set(pane, tmux::PANE_SESSION_ID, "parent-conv");
        tmux::test_mock::set(pane, tmux::PANE_SESSION_TITLE, "Parent title");
        tmux::test_mock::set(pane, tmux::PANE_STARTED_AT, "1700000000");
        tmux::test_mock::set(pane, tmux::PANE_PROMPT, "parent prompt");
        tmux::test_mock::set(pane, tmux::PANE_CWD, "/repo");

        let child = json!({
            "conversationId": "child-conv",
            "rootConversationId": "parent-conv",
            "workspacePaths": ["/repo/child"]
        });
        let child_stop = |termination_reason: &str, error: &str| {
            json!({
                "conversationId": "child-conv",
                "rootConversationId": "parent-conv",
                "workspacePaths": ["/repo/child"],
                "fullyIdle": true,
                "terminationReason": termination_reason,
                "error": error
            })
        };

        // A child's prompt is still dropped by the parent-state gate.
        let prompt = AntigravityAdapter
            .parse("user-prompt-submit", &child)
            .unwrap();
        let (exit, mutated) = handle_event(pane, "antigravity", prompt);
        assert_eq!(exit, 0);
        assert!(!mutated, "a child prompt must stay a no-op");

        // Child start/stop drive the subagent tree (`@pane_subagents`), not
        // the parent's run state.
        for (event_name, payload) in [
            ("session-start", child.clone()),
            ("stop", child_stop("NO_TOOL_CALL", "")),
            ("session-start", child.clone()),
            ("stop", child_stop("ERROR", "subagent failed")),
        ] {
            let event = AntigravityAdapter
                .parse(event_name, &payload)
                .unwrap_or_else(|| panic!("{event_name} should parse"));
            let (exit, mutated) = handle_event(pane, "antigravity", event);
            assert_eq!(exit, 0);
            assert!(mutated, "{event_name} should update the subagent list");
        }
        assert!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENTS)
                .unwrap_or_default()
                .is_empty(),
            "the last child Stop must drain the tree entry"
        );

        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("running"),
            "a child conversation must not idle the parent pane"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SESSION_ID).as_deref(),
            Some("parent-conv"),
            "a child conversation must not re-key the parent pane"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SESSION_TITLE).as_deref(),
            Some("Parent title")
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STARTED_AT).as_deref(),
            Some("1700000000")
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_PROMPT).as_deref(),
            Some("parent prompt")
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_CWD).as_deref(),
            Some("/repo")
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_ATTENTION),
            "a child Stop must not raise the parent's done attention flag"
        );
        std::fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }
}
