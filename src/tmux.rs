mod clients;
mod commands;
mod options;
mod panes;
mod query;
mod signal;
mod types;

pub(crate) use clients::{fetch_client_listing, is_mobile_client, parse_client_listing};
pub use commands::{
    display_message, enable_tmux_ipc, kill_window, new_window, new_window_unnamed,
    pane_session_name, paste_to_pane, run_tmux, run_tmux_blocking, run_tmux_capture,
    run_tmux_capture_raw, select_pane, send_command, send_key, send_text, set_window_option,
    split_window_left, switch_to_window, switch_window,
};
pub use options::{
    AGENT_PANE_META_KEYS, BG_CMD_PLACEHOLDER, PANE_AGENT, PANE_ATTENTION, PANE_BG_CMD, PANE_BG_PID,
    PANE_CWD, PANE_FLAGGED, PANE_LAUNCH_CWD, PANE_NAME, PANE_NOTIFICATION_RUN_ID,
    PANE_OS_NOTIFY_PERMISSION_REQUIRED, PANE_OS_NOTIFY_TASK_COMPLETED, PANE_OS_NOTIFY_TASK_FAILED,
    PANE_PENDING_SESSION_END, PANE_PENDING_WORKTREE_REMOVE, PANE_PERMISSION_MODE, PANE_PROMPT,
    PANE_PROMPT_SOURCE, PANE_ROLE, PANE_SESSION_ID, PANE_SESSION_TITLE, PANE_STARTED_AT,
    PANE_STATUS, PANE_STOP_PENDING, PANE_SUBAGENT_ROUTES, PANE_SUBAGENT_SESSIONS, PANE_SUBAGENTS,
    PANE_WAIT_REASON, PANE_WORKTREE_BRANCH, PANE_WORKTREE_NAME, PaneOptionWrite, SIDEBAR_AGENTS,
    SIDEBAR_AUTO_CREATE, SIDEBAR_AUTO_HIDDEN, SIDEBAR_AUTO_HIDE, SIDEBAR_COLLAPSED_GROUPS,
    SIDEBAR_COLOR_ACCENT, SIDEBAR_COLOR_ACTIVITY_TIMESTAMP, SIDEBAR_COLOR_AGENT_ANTIGRAVITY,
    SIDEBAR_COLOR_AGENT_CLAUDE, SIDEBAR_COLOR_AGENT_CODEX, SIDEBAR_COLOR_AGENT_HERMES,
    SIDEBAR_COLOR_AGENT_OPENCODE, SIDEBAR_COLOR_BACKGROUND, SIDEBAR_COLOR_BORDER,
    SIDEBAR_COLOR_BRANCH, SIDEBAR_COLOR_COMMIT_HASH, SIDEBAR_COLOR_DIFF_ADDED,
    SIDEBAR_COLOR_DIFF_DELETED, SIDEBAR_COLOR_ERROR, SIDEBAR_COLOR_FILE_CHANGE,
    SIDEBAR_COLOR_FILTER_INACTIVE, SIDEBAR_COLOR_FLAG, SIDEBAR_COLOR_IDLE, SIDEBAR_COLOR_PORT,
    SIDEBAR_COLOR_PR_LINK, SIDEBAR_COLOR_PROCESS, SIDEBAR_COLOR_RUNNING,
    SIDEBAR_COLOR_SECTION_TITLE, SIDEBAR_COLOR_SELECTION, SIDEBAR_COLOR_SESSION,
    SIDEBAR_COLOR_SUBAGENT, SIDEBAR_COLOR_TASK_PROGRESS, SIDEBAR_COLOR_TEXT_ACTIVE,
    SIDEBAR_COLOR_TEXT_INACTIVE, SIDEBAR_COLOR_TEXT_MUTED, SIDEBAR_COLOR_WAIT_REASON,
    SIDEBAR_COLOR_WAITING, SIDEBAR_COLOR_WINDOW_HEADER, SIDEBAR_COMPACT, SIDEBAR_CURSOR,
    SIDEBAR_DEFAULT_COMPACT_VIEW, SIDEBAR_DEFAULT_PROJECT_TODOS_VISIBLE,
    SIDEBAR_DEFAULT_SHOW_WINDOWS, SIDEBAR_DEFAULT_TODO_HIDE_COMPLETED,
    SIDEBAR_DEFAULT_TODO_VISIBLE, SIDEBAR_DEFAULT_TODO_WRAP, SIDEBAR_GROUP_BY,
    SIDEBAR_ICON_BACKGROUND, SIDEBAR_ICON_DONE, SIDEBAR_ICON_ERROR, SIDEBAR_ICON_IDLE,
    SIDEBAR_ICON_RUNNING, SIDEBAR_ICON_SET, SIDEBAR_ICON_UNKNOWN, SIDEBAR_ICON_WAITING,
    SIDEBAR_LAST_WINDOW_WIDTH, SIDEBAR_MODE, SIDEBAR_NOTIFICATIONS, SIDEBAR_NOTIFICATIONS_EVENTS,
    SIDEBAR_PID, SIDEBAR_POPUP_MAX_WIDTH, SIDEBAR_POSITION, SIDEBAR_PREVIEW_LINES,
    SIDEBAR_PROJECT_TODOS_VISIBLE, SIDEBAR_REPO_FILTER, SIDEBAR_SAVED_LAYOUT,
    SIDEBAR_SESSION_WINDOWS, SIDEBAR_SHOW_WINDOWS, SIDEBAR_TODO_HIDE_COMPLETED, SIDEBAR_TODO_SCOPE,
    SIDEBAR_TODO_VISIBLE, SIDEBAR_TODO_WRAP, SIDEBAR_WIDTH, SIDEBAR_WIDTH_MAX,
    SIDEBAR_WORKTREE_TITLES, SIDEBAR_WORKTREE_WINDOWS, append_pane_option, apply_pane_options,
    get_all_global_options, get_option, get_pane_option_value, get_pane_options,
    sanitize_option_value, set_pane_option, try_get_all_global_options, unset_pane_option,
};
pub(crate) use panes::pick_active_pane;
pub use panes::{find_active_pane, focused_pane_path, get_pane_path, query_active_window_panes};
pub(crate) use query::TmuxSnapshot;
#[cfg(test)]
pub(crate) use query::classify_window_status;
pub(crate) use query::query_session_snapshot;
pub use query::query_sessions;
pub(crate) use query::{
    build_session_snapshot_with, fetch_pane_listing, is_shell_basename, is_shell_command,
    process_snapshot_for_panes,
};
pub(crate) use signal::broadcast_refresh;
pub(crate) use signal::is_sidebar_process;
pub(crate) use signal::signal_usr1;
pub use types::{
    AGY_BIN, ANTIGRAVITY_AGENT, AgentType, CLAUDE_AGENT, CODEX_AGENT, ClientInfo, HERMES_AGENT,
    OPENCODE_AGENT, OtherPane, PaneAttention, PaneInfo, PaneStatus, PermissionMode, SessionInfo,
    WindowInfo, WindowStatus, WorktreeMetadata,
};

#[cfg(test)]
pub use commands::test_fail_tmux;
#[cfg(test)]
pub use options::test_mock;
