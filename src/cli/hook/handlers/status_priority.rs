//! Central resolver for the sidebar's pane status priority. Hook handlers
//! consult these helpers rather than hard-coding the precedence, so the
//! ordering lives in exactly one place.
//!
//! Priority (highest → lowest):
//!
//! ```text
//! running > permission > background > waiting > idle
//! ```
//!
//! Non-obvious rule: `permission`-class wait reasons must stay as `waiting`
//! even when a background shell is alive — the user still has to act on
//! the prompt, so a live bg shell does not lower the signal.

/// Wait reasons that demand direct user action and must stay visible as
/// `waiting` even with a live background shell.
pub(in crate::cli::hook) fn is_permission_wait_reason(wait_reason: &str) -> bool {
    matches!(
        wait_reason,
        "permission"
            | "permission_prompt"
            | "permission_denied"
            | "elicitation_dialog"
            | "question"
    )
}

/// Wait reasons whose agent does not clear the wait from a tool result.
/// OpenCode emits an explicit reply event (`permission.replied`, and 2.1.x
/// `form.replied` / `form.cancelled` for the question tool and MCP
/// elicitation forms — `elicitation_dialog` is a form ask that is not the
/// question tool); Antigravity's waiting state is maintained and
/// cleared by the sidebar's approval-prompt scan worker. While one of
/// these is pending the pane must stay `waiting`: a concurrent tool
/// result is not the resume signal and must not flip it back to
/// `running`. Claude has no reply event — its `PostToolUse` is the
/// resume signal — so its reasons are absent here and its
/// activity-log transitions are unchanged.
pub(in crate::cli::hook) fn is_pending_action_wait_reason(wait_reason: &str) -> bool {
    matches!(
        wait_reason,
        "permission" | "question" | "elicitation_dialog"
    )
}

/// Status `Stop` should land in.
pub(in crate::cli::hook) fn resolve_stop_status(bg_shell_live: bool) -> &'static str {
    if bg_shell_live { "background" } else { "idle" }
}

/// Whether this event belongs to a session that is taking the pane over
/// from a different, already-recorded session — a session adoption in
/// progress.
///
/// Claude's post-turn guards (`on_tool_start`, `handle_activity_log`)
/// refuse to promote an `idle`/`background` pane from a tool event,
/// because the CLI's own background machinery (away-summary generators)
/// fires dangling tool calls right after `Stop` and promoting them glued
/// finished panes solid green. Those calls carry the pane's own session
/// id — the one `@pane_session_id` already records. A tool event whose
/// session id DIFFERS from the recorded binding is the opposite case: a
/// new session has taken over the pane's work (a `continued-in`
/// handoff re-keys the conversation to a fresh session id mid-pane, and
/// a `/resume` switch lands a new binding), and its tool calls are real
/// turns that never re-open with `UserPromptSubmit`. Those must promote,
/// or the freshly adopted session renders as idle while it works.
///
/// An empty binding counts as a takeover: a pane with no recorded
/// session has nothing whose finished state a dangling call could
/// belong to.
pub(in crate::cli::hook) fn session_takeover(event_session: Option<&str>, bound: &str) -> bool {
    match event_session {
        Some(sid) => !sid.is_empty() && sid != bound,
        None => false,
    }
}

/// Whether the pane's `idle` state came from `SessionStart` (`source=compact`)
/// rather than from `Stop`. Auto-compact fires `SessionStart(compact)` in the
/// middle of a turn — `on_session_start` parks the pane at `idle` with
/// `session_resumed_compact` — and the interrupted turn then continues its
/// tool calls under the SAME session id with no `UserPromptSubmit` to
/// re-open it. Without this exemption the post-turn dangling-call guard
/// mistakes those real calls for post-`Stop` background churn and holds the
/// pane at `idle` ("resumed (compact)") while it works. A genuine post-`Stop`
/// pane never carries the reason (`on_stop` → `clear_run_state` unsets
/// `@pane_wait_reason`), so dangling calls after `Stop` stay blocked.
pub(in crate::cli::hook) fn is_compact_resume_wait_reason(wait_reason: &str) -> bool {
    wait_reason == "session_resumed_compact"
}

/// Status `Notification` should land in.
pub(in crate::cli::hook) fn resolve_notification_status(
    wait_reason: &str,
    bg_shell_live: bool,
) -> &'static str {
    if bg_shell_live && !is_permission_wait_reason(wait_reason) {
        "background"
    } else {
        "waiting"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_permission_wait_reason_allowlist() {
        assert!(is_permission_wait_reason("permission"));
        assert!(is_permission_wait_reason("permission_prompt"));
        assert!(is_permission_wait_reason("permission_denied"));
        assert!(is_permission_wait_reason("elicitation_dialog"));
        assert!(is_permission_wait_reason("question"));

        assert!(!is_permission_wait_reason("auth_success"));
        assert!(!is_permission_wait_reason("rate_limit"));
        assert!(!is_permission_wait_reason("session_resumed"));
        assert!(!is_permission_wait_reason("teammate_idle:alice"));
        assert!(!is_permission_wait_reason(""));
    }

    #[test]
    fn is_pending_action_wait_reason_allowlist() {
        assert!(is_pending_action_wait_reason("permission"));
        assert!(is_pending_action_wait_reason("question"));
        // OpenCode 2.1.x form asks that are not the question tool (MCP
        // elicitation, provider auth) clear via an explicit form reply.
        assert!(is_pending_action_wait_reason("elicitation_dialog"));

        // Claude's reasons clear via PostToolUse, not a reply event, so
        // they must not be sticky.
        assert!(!is_pending_action_wait_reason("permission_prompt"));
        assert!(!is_pending_action_wait_reason("permission_denied"));
        assert!(!is_pending_action_wait_reason("auth_success"));
        assert!(!is_pending_action_wait_reason(""));
    }

    #[test]
    fn resolve_stop_status_prefers_background_when_bg_shell_live() {
        assert_eq!(resolve_stop_status(true), "background");
        assert_eq!(resolve_stop_status(false), "idle");
    }

    #[test]
    fn resolve_notification_status_permission_always_waiting() {
        // Permission class survives regardless of bg shell state.
        assert_eq!(resolve_notification_status("permission", true), "waiting");
        assert_eq!(resolve_notification_status("permission", false), "waiting");
        assert_eq!(
            resolve_notification_status("permission_prompt", true),
            "waiting"
        );
    }

    #[test]
    fn resolve_notification_status_soft_reason_downgrades_to_background_when_bg_live() {
        assert_eq!(
            resolve_notification_status("auth_success", true),
            "background"
        );
        assert_eq!(
            resolve_notification_status("rate_limit", true),
            "background"
        );
        assert_eq!(resolve_notification_status("", true), "background");
    }

    #[test]
    fn resolve_notification_status_soft_reason_without_bg_stays_waiting() {
        assert_eq!(
            resolve_notification_status("auth_success", false),
            "waiting"
        );
        assert_eq!(resolve_notification_status("", false), "waiting");
    }

    #[test]
    fn session_takeover_requires_a_nonempty_new_session() {
        assert!(session_takeover(Some("new-session"), "old-session"));
        // An empty binding is a takeover too: nothing is recorded yet.
        assert!(session_takeover(Some("new-session"), ""));
        // The pane's own session is not a takeover.
        assert!(!session_takeover(Some("same"), "same"));
        // Missing or empty session ids carry no evidence either way.
        assert!(!session_takeover(None, "old-session"));
        assert!(!session_takeover(Some(""), "old-session"));
    }

    #[test]
    fn is_compact_resume_wait_reason_matches_only_compact_marker() {
        assert!(is_compact_resume_wait_reason("session_resumed_compact"));
        assert!(!is_compact_resume_wait_reason("session_resumed"));
        assert!(!is_compact_resume_wait_reason("permission_prompt"));
        assert!(!is_compact_resume_wait_reason(""));
    }
}
