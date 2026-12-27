mod attention;
mod run;
mod session;
mod status_priority;
mod subagent;

pub(super) use attention::{on_notification, on_permission_denied, on_teammate_idle};
pub(super) use run::{
    on_stop, on_stop_failure, on_task_completed, on_tool_failure, on_tool_start,
    on_user_prompt_submit,
};
pub(super) use session::{on_session_end, on_session_start, on_session_title};
pub(super) use status_priority::{
    is_compact_resume_wait_reason, is_pending_action_wait_reason, session_takeover,
};
pub(super) use subagent::{on_subagent_start, on_subagent_stop};

// The per-pane identity lock is shared outside `handlers`: the
// session-binding read-modify-write in `context::location` holds the
// same flock as `on_session_title`'s check+write (audit 2026-11-16).
pub(in crate::cli::hook) use subagent::with_subagent_lock;
