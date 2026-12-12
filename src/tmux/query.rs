use std::collections::HashSet;
use std::path::Path;

use crate::process::{ProcessSnapshot, command_basename, process_matches_agent, strip_exe_suffix};

use super::commands::run_tmux;
use super::options::{
    PANE_ACCEPT_MSGS, PANE_AGENT, PANE_ATTENTION, PANE_BG_CMD, PANE_BG_PID, PANE_CWD, PANE_FLAGGED,
    PANE_LAST_CMD, PANE_LAST_EXIT, PANE_LAUNCH_CWD, PANE_MSG_LAST, PANE_MSG_QUEUED,
    PANE_MSG_UNREAD, PANE_NAME, PANE_PAIR_THREAD, PANE_PAIR_WITH, PANE_PENDING_SESSION_END,
    PANE_PENDING_WORKTREE_REMOVE, PANE_PERMISSION_MODE, PANE_PROMPT, PANE_PROMPT_SOURCE, PANE_ROLE,
    PANE_SESSION_ID, PANE_SESSION_TITLE, PANE_STARTED_AT, PANE_STATUS, PANE_STOP_PENDING,
    PANE_SUBAGENT_ROUTES, PANE_SUBAGENT_SESSIONS, PANE_SUBAGENTS, PANE_WAIT_REASON,
    PANE_WORKTREE_BRANCH, PANE_WORKTREE_NAME, PaneOptionWrite, apply_pane_options,
};
use super::types::{
    AgentType, CODEX_AGENT, OtherPane, PaneAttention, PaneInfo, PaneStatus, PermissionMode,
    SessionInfo, WindowInfo, WindowStatus, WorktreeMetadata,
};
use crate::worktree::SPAWNED_OPTION;

// Field indices in `tmux list-panes -F` output. Keep in lock-step with
// the `pane_format()` field list. When adding a new field, update both
// this module and the format string together.
mod session_line_field {
    pub const SESSION_NAME: usize = 0;
    pub const WINDOW_ID: usize = 1;
    pub const WINDOW_INDEX: usize = 2;
    pub const WINDOW_NAME: usize = 3;
    pub const WINDOW_ACTIVE: usize = 4;
    pub const AUTOMATIC_RENAME: usize = 5;
    /// Index where the per-pane field suffix consumed by `parse_pane_line` begins.
    pub const PANE_LINE_OFFSET: usize = 6;
    /// Minimum number of fields a valid `pane_format()` line must contain.
    pub const MIN_FIELDS: usize = 36;
}

// Indices into the pane-line suffix that `parse_pane_line` operates on.
// Each value = (absolute index in the full format string) - 6, because
// `build_session_hierarchy` strips the leading 6 window-level fields
// before joining the remainder back into `pane_line`.
pub(super) mod pane_line_field {
    pub const PANE_ACTIVE: usize = 0; // absolute 6
    pub const PANE_STATUS: usize = 1; // absolute 7  (@pane_status)
    pub const PANE_ATTENTION: usize = 2; // absolute 8  (@pane_attention)
    pub const AGENT: usize = 3; // absolute 9  (@pane_agent)
    pub const PANE_CURRENT_PATH: usize = 5; // absolute 11 (pane_current_path)
    pub const PANE_CURRENT_COMMAND: usize = 6; // absolute 12
    pub const PANE_ROLE: usize = 7; // absolute 13 (@pane_role)
    pub const PANE_ID: usize = 8; // absolute 14
    pub const PROMPT: usize = 9; // absolute 15 (@pane_prompt)
    pub const PROMPT_SOURCE: usize = 10; // absolute 16 (@pane_prompt_source)
    pub const STARTED_AT: usize = 11; // absolute 17 (@pane_started_at)
    pub const WAIT_REASON: usize = 12; // absolute 18 (@pane_wait_reason)
    pub const PANE_PID: usize = 13; // absolute 19
    pub const SUBAGENTS: usize = 14; // absolute 20 (@pane_subagents)
    pub const PANE_CWD: usize = 15; // absolute 21 (@pane_cwd)
    pub const PERMISSION_MODE: usize = 16; // absolute 22 (@pane_permission_mode)
    pub const WORKTREE_NAME: usize = 17; // absolute 23 (@pane_worktree_name)
    pub const WORKTREE_BRANCH: usize = 18; // absolute 24 (@pane_worktree_branch)
    pub const SESSION_ID: usize = 19; // absolute 25 (@pane_session_id)
    pub const SIDEBAR_SPAWNED: usize = 20; // absolute 26 (@agent-sidebar-spawned)
    pub const BG_CMD: usize = 21; // absolute 27 (@pane_bg_cmd)
    pub const SESSION_TITLE: usize = 22; // absolute 28 (@pane_session_title)
    pub const LAUNCH_CWD: usize = 23; // absolute 29 (@pane_launch_cwd)
    pub const LAST_CMD: usize = 24; // absolute 30 (@pane_last_cmd)
    pub const LAST_EXIT: usize = 25; // absolute 31 (@pane_last_exit)
    pub const BG_PID: usize = 26; // absolute 32 (@pane_bg_pid)
    pub const SESSION_ATTACHED: usize = 27; // absolute 33 (session_attached)
    pub const PANE_TITLE: usize = 28; // absolute 34 (#{pane_title})
    pub const FLAGGED: usize = 29; // absolute 35 (@sidebar_flagged)
    pub const MSG_UNREAD: usize = 30; // absolute 36 (@pane_msg_unread)
    pub const MSG_QUEUED: usize = 31; // absolute 37 (@pane_msg_queued)
    pub const MSG_LAST: usize = 32; // absolute 38 (@pane_msg_last)
    pub const PAIR_WITH: usize = 33; // absolute 39 (@pane_pair_with)
    /// Minimum number of fields the pane-line suffix must contain.
    /// Equals `session_line_field::MIN_FIELDS - PANE_LINE_OFFSET`.
    /// `PANE_TITLE` and `FLAGGED` sit beyond this minimum and are read
    /// leniently (`parts.get`), so older-format lines still parse — the
    /// msg fields (`MSG_UNREAD`..) follow the same pattern.
    pub const MIN_FIELDS: usize = 27;
}

/// Build the tmux `list-panes -F` format used by [`query_sessions`].
/// Every field is quoted with `#{q:...}` so embedded pipes in user content
/// survive the split.
fn pane_format() -> String {
    [
        q("session_name"),
        q("window_id"),
        q("window_index"),
        q("window_name"),
        q("window_active"),
        q("automatic-rename"),
        q("pane_active"),
        q(PANE_STATUS),
        q(PANE_ATTENTION),
        q(PANE_AGENT),
        q(PANE_NAME),
        q("pane_current_path"),
        q("pane_current_command"),
        q(PANE_ROLE),
        q("pane_id"),
        q(PANE_PROMPT),
        q(PANE_PROMPT_SOURCE),
        q(PANE_STARTED_AT),
        q(PANE_WAIT_REASON),
        q("pane_pid"),
        q(PANE_SUBAGENTS),
        q(PANE_CWD),
        q(PANE_PERMISSION_MODE),
        q(PANE_WORKTREE_NAME),
        q(PANE_WORKTREE_BRANCH),
        q(PANE_SESSION_ID),
        q(SPAWNED_OPTION),
        q(PANE_BG_CMD),
        q(PANE_SESSION_TITLE),
        q(PANE_LAUNCH_CWD),
        q(PANE_LAST_CMD),
        q(PANE_LAST_EXIT),
        q(PANE_BG_PID),
        q("session_attached"),
        q("pane_title"),
        q(PANE_FLAGGED),
        q(PANE_MSG_UNREAD),
        q(PANE_MSG_QUEUED),
        q(PANE_MSG_LAST),
        q(PANE_PAIR_WITH),
    ]
    .join("|")
}

fn q(field: &str) -> String {
    format!("#{{q:{field}}}")
}

type SessionMap = indexmap::IndexMap<String, indexmap::IndexMap<String, WindowInfo>>;

/// (window_id, pane_id, pane_pid) — the minimum info needed to later
/// retarget a permission-mode update at the right pane. The pane id (not
/// the pane's index in the window vector) is the join key: grouped
/// sessions can split a shared window's panes across two session
/// entries when the duplicate-dedup or the stale-teardown parse rejects
/// one copy, and an index recorded against one session's vector must
/// never be applied to another's.
type CodexPidEntry = (String, String, u32);

/// Everything the per-tick refresh needs from one `tmux list-panes -a` call.
///
/// Historically this data cost three tmux spawns per tick (a `display-message`
/// for the sidebar's focus state, the `list-panes -a` hierarchy, and a second
/// `list-panes` for the sidebar's window to resolve the focused pane). All
/// three answers are derivable from the single raw `list-panes -a` output, so
/// they are extracted here.
#[derive(Debug, Default)]
pub(crate) struct TmuxSnapshot {
    pub sessions: Vec<SessionInfo>,
    pub process_snapshot: Option<ProcessSnapshot>,
    /// `pane_active` of the sidebar pane itself.
    pub sidebar_pane_active: bool,
    /// `window_active` of the window containing the sidebar pane.
    pub sidebar_window_active: bool,
    /// `session_attached` of the session containing the sidebar pane.
    /// A detached session still reports its current window as
    /// `window_active`, so "the user is looking" needs both flags —
    /// without the attached check the focused pane's attention flag is
    /// consumed while no client exists to look at it.
    pub sidebar_session_attached: bool,
    /// Every pane sharing the sidebar's window, including the sidebar pane
    /// and non-agent panes: `(pane_id, pane_active, pane_current_path)`.
    /// Consumed by the pure [`pick_active_pane`] logic to resolve the
    /// focused pane without a second tmux spawn.
    pub sidebar_window_panes: Vec<SidebarWindowPane>,
    /// Non-agent, non-sidebar panes across every window. Consumed by
    /// `group_other_windows_by_repo` to build the opt-in windows section.
    pub other_panes: Vec<OtherPane>,
}

/// Query all sessions, windows, and panes in a single `tmux list-panes -a` call
/// (plus one optional `ps` call for process-backed agent checks), instead of
/// N+1 subprocess invocations.
///
/// A failed tmux invocation returns `None` so callers can distinguish "the
/// query could not be answered" from "tmux answered: zero panes" — treating
/// the two alike would let one transient failure wipe tracked pane state.
pub fn query_sessions() -> Vec<SessionInfo> {
    query_session_snapshot("%0")
        .map(|snapshot| snapshot.sessions)
        .unwrap_or_default()
}

pub(crate) fn query_session_snapshot(sidebar_pane: &str) -> Option<TmuxSnapshot> {
    let all_panes_output = fetch_pane_listing()?;
    Some(build_session_snapshot(&all_panes_output, sidebar_pane))
}

/// The raw `list-panes -a` listing, unparsed. This is the one tmux spawn
/// per refresh tick; the snapshot worker runs it off the render thread so
/// a keystroke never queues behind the subprocess, and the caller parses
/// with [`build_session_snapshot`] wherever the work lands.
pub(crate) fn fetch_pane_listing() -> Option<String> {
    let pane_format = pane_format();
    run_tmux(&["list-panes", "-a", "-F", &pane_format])
}

/// Parse raw `list-panes` output into the session hierarchy, the process
/// snapshot, and the sidebar-centric fields (own focus flags + the pane list
/// of the sidebar's window) used to resolve the focused pane. The `ps`
/// scan runs here (the synchronous path).
pub(crate) fn build_session_snapshot(all_panes_output: &str, sidebar_pane: &str) -> TmuxSnapshot {
    let process_snapshot = process_snapshot_for_panes(all_panes_output);
    build_session_snapshot_with(all_panes_output, sidebar_pane, process_snapshot)
}

/// [`build_session_snapshot`] with a caller-supplied process snapshot. The
/// snapshot worker runs the `ps` scan next to the `list-panes` spawn and
/// ships both halves to the render thread, which folds them together here —
/// the scan itself never blocks the TUI (audit 2026-11-16 J1).
pub(crate) fn build_session_snapshot_with(
    all_panes_output: &str,
    sidebar_pane: &str,
    process_snapshot: Option<ProcessSnapshot>,
) -> TmuxSnapshot {
    let (
        sidebar_pane_active,
        sidebar_window_active,
        sidebar_session_attached,
        sidebar_window_panes,
    ) = extract_sidebar_window_info(all_panes_output, sidebar_pane);
    let other_panes = collect_other_panes(all_panes_output, process_snapshot.as_ref());
    let (mut sessions_map, codex_pids) =
        build_session_hierarchy(all_panes_output, process_snapshot.as_ref());
    if !codex_pids.is_empty()
        && let Some(snapshot) = &process_snapshot
    {
        resolve_codex_permission_modes(&mut sessions_map, &codex_pids, snapshot);
    }
    TmuxSnapshot {
        sessions: finalize_sessions(sessions_map),
        process_snapshot,
        sidebar_pane_active,
        sidebar_window_active,
        sidebar_session_attached,
        sidebar_window_panes,
        other_panes,
    }
}

/// Extract every pane that is neither the sidebar nor an agent. A pane is
/// an agent when `@pane_agent` resolves, or (fallback) when its foreground
/// command is an agent binary. The sidebar's own pane is skipped by role;
/// non-agent siblings in the sidebar's window (a shell or editor split
/// beside it) are kept, so a window the user jumps into still lists its
/// other panes.
///
/// `process_snapshot` upgrades the pane's status classification: a shell
/// foreground with a script running beneath it is promoted to `Task`
/// (see [`classify_pane_status`]).
fn collect_other_panes(
    all_panes_output: &str,
    process_snapshot: Option<&ProcessSnapshot>,
) -> Vec<OtherPane> {
    let mut out = Vec::new();
    // Grouped sessions (`new-session -t`) list the same pane once per
    // session in `-a` output — same pane id, same pid. Keep the first
    // occurrence so the windows section does not duplicate non-agent
    // rows for them (audit B-53), mirroring the dedup
    // `build_session_hierarchy` applies to the agent hierarchy.
    let mut seen_pids: HashSet<u32> = HashSet::new();
    for line in all_panes_output.lines() {
        let parts = split_tmux_fields(line, '|');
        if parts.len() < session_line_field::MIN_FIELDS {
            continue;
        }
        let window_id = parts[session_line_field::WINDOW_ID].as_str();
        let pane_fields = &parts[session_line_field::PANE_LINE_OFFSET..];
        if pane_fields[pane_line_field::PANE_ROLE] == "sidebar" {
            continue;
        }
        let agent_field = &pane_fields[pane_line_field::AGENT];
        let command = &pane_fields[pane_line_field::PANE_CURRENT_COMMAND];
        if AgentType::from_label(agent_field).is_some()
            || AgentType::from_label(command).is_some()
            || AgentType::from_label(strip_exe_suffix(command)).is_some()
            || detect_shimmed_agent(pane_fields, process_snapshot).is_some()
        {
            continue;
        }
        let pane_pid: Option<u32> = pane_fields[pane_line_field::PANE_PID].parse().ok();
        if let Some(pid) = pane_pid
            && pid != 0
            && !seen_pids.insert(pid)
        {
            continue;
        }
        let path = pane_fields[pane_line_field::PANE_CURRENT_PATH].clone();
        let (resolved_command, command_args) = match (pane_pid, process_snapshot) {
            (Some(pid), Some(snapshot)) => snapshot.resolve_pane_command(pid, command, &path),
            _ => (
                strip_exe_suffix(command_basename(command)).to_string(),
                None,
            ),
        };
        let session_attached = pane_fields
            .get(pane_line_field::SESSION_ATTACHED)
            .map(|s| s.as_str() != "0")
            .unwrap_or(true);
        let attention = PaneAttention::from_label(&pane_fields[pane_line_field::PANE_ATTENTION]);
        out.push(OtherPane {
            session_name: parts[session_line_field::SESSION_NAME].clone(),
            session_attached,
            window_id: window_id.to_string(),
            window_index: parts[session_line_field::WINDOW_INDEX].parse().unwrap_or(0),
            window_name: parts[session_line_field::WINDOW_NAME].clone(),
            window_active: parts[session_line_field::WINDOW_ACTIVE] == "1",
            pane_id: pane_fields[pane_line_field::PANE_ID].clone(),
            pane_active: pane_fields[pane_line_field::PANE_ACTIVE] == "1",
            attention,
            path,
            command: resolved_command,
            command_args,
            pane_pid,
            status: classify_pane_status(command, pane_pid, process_snapshot),
            last_cmd: {
                let raw = pane_fields[pane_line_field::LAST_CMD].as_str();
                if raw.is_empty() {
                    None
                } else {
                    Some(raw.to_string())
                }
            },
            last_exit: pane_fields[pane_line_field::LAST_EXIT].parse().ok(),
            pane_title: pane_fields
                .get(pane_line_field::PANE_TITLE)
                .cloned()
                .unwrap_or_default(),
            flagged: pane_fields
                .get(pane_line_field::FLAGGED)
                .is_some_and(|v| v == "1"),
        });
    }
    out
}

/// `(pane_id, pane_active, pane_current_path)` for each pane in the
/// sidebar's window.
type SidebarWindowPane = (String, bool, String);

/// Pull the sidebar's focus flags and its window's pane list out of the raw
/// `list-panes -a` output. The sidebar pane itself carries `@pane_role=sidebar`
/// and is therefore absent from the parsed hierarchy, but its raw line (and
/// every sibling pane's raw line) is present here — one pass over lines we
/// have already paid for replaces two extra tmux spawns per tick.
///
/// When the sidebar pane cannot be found (pane killed mid-query), the
/// fallbacks mirror the old standalone queries: both flags false and an empty
/// pane list, i.e. "not focused" and "no focused pane".
fn extract_sidebar_window_info(
    all_panes_output: &str,
    sidebar_pane: &str,
) -> (bool, bool, bool, Vec<SidebarWindowPane>) {
    struct RawPane {
        window_id: String,
        pane_id: String,
        pane_active: bool,
        path: String,
    }

    let mut sidebar_pane_active = false;
    let mut sidebar_window_active = false;
    let mut sidebar_session_attached = false;
    let mut sidebar_window_id: Option<String> = None;
    let mut panes: Vec<RawPane> = Vec::new();

    for line in all_panes_output.lines() {
        let parts = split_tmux_fields(line, '|');
        if parts.len() < session_line_field::MIN_FIELDS {
            continue;
        }
        let window_id = parts[session_line_field::WINDOW_ID].as_str();
        let pane_fields = &parts[session_line_field::PANE_LINE_OFFSET..];
        let pane_id = pane_fields[pane_line_field::PANE_ID].as_str();
        let pane_active = pane_fields[pane_line_field::PANE_ACTIVE] == "1";
        let path = pane_fields[pane_line_field::PANE_CURRENT_PATH].to_string();

        // Grouped sessions can repeat the same pane line; the values are
        // identical, so the first match wins.
        if pane_id == sidebar_pane && sidebar_window_id.is_none() {
            // `pane_active` is window-scoped and PERSISTS: every window
            // reports its last-selected pane as active even when the
            // session's current window is elsewhere. "The user is in the
            // sidebar" requires the pane to be its window's active pane
            // AND that window to be the session's current one — otherwise
            // a sidebar whose user jumped away keeps reporting focused
            // and renders its selection background while nobody is
            // looking at it.
            sidebar_pane_active = pane_active && parts[session_line_field::WINDOW_ACTIVE] == "1";
            sidebar_window_active = parts[session_line_field::WINDOW_ACTIVE] == "1";
            // Lenient default (true) matches `collect_other_panes`'s
            // `session_attached` read: an over-short legacy record must
            // not read as "detached" and freeze attention consumption.
            sidebar_session_attached = pane_fields
                .get(pane_line_field::SESSION_ATTACHED)
                .map(|s| s.as_str() != "0")
                .unwrap_or(true);
            sidebar_window_id = Some(window_id.to_string());
        }
        panes.push(RawPane {
            window_id: window_id.to_string(),
            pane_id: pane_id.to_string(),
            pane_active,
            path,
        });
    }

    let out = match &sidebar_window_id {
        Some(window_id) => panes
            .into_iter()
            .filter(|pane| &pane.window_id == window_id)
            .map(|pane| (pane.pane_id, pane.pane_active, pane.path))
            .collect(),
        None => Vec::new(),
    };
    (
        sidebar_pane_active,
        sidebar_window_active,
        sidebar_session_attached,
        out,
    )
}

/// The debug-trace line for a `list-panes` record shorter than the
/// pane-line contract. With every field `#{q:...}`-quoted the expansion
/// always yields the full field count, so an over-short record is almost
/// always a newline inside a pane field (audit 2026-11-26 L-tmux-1):
/// `#{q:…}` escapes `|`, quotes, and braces but not newlines, so
/// `lines()` splits the record and both halves fail the field minimum —
/// the pane vanishes from the sidebar silently. Split out from
/// [`trace_over_short_record`] so the format is unit-testable without
/// touching the debug log.
fn over_short_record_message(line: &str) -> String {
    const PREFIX_CHARS: usize = 160;
    let fields = line.split('|').count();
    let preview: String = line.chars().take(PREFIX_CHARS).collect();
    format!(
        "list-panes: over-short record ({fields} fields, need {}): {preview}",
        session_line_field::MIN_FIELDS
    )
}

fn trace_over_short_record(line: &str) {
    crate::debug::log(&over_short_record_message(line));
}

/// Parse the raw `tmux list-panes` output into an indexed session→window→pane
/// hierarchy. Also returns every Codex pane's pid so the caller can resolve
/// permission modes in a single `ps` pass.
fn build_session_hierarchy(
    all_panes_output: &str,
    process_snapshot: Option<&ProcessSnapshot>,
) -> (SessionMap, Vec<CodexPidEntry>) {
    let mut sessions_map: SessionMap = indexmap::IndexMap::new();
    let mut codex_pids: Vec<CodexPidEntry> = Vec::new();
    let mut seen_pids: HashSet<u32> = HashSet::new();

    for line in all_panes_output.lines() {
        let parts = split_tmux_fields(line, '|');
        if parts.len() < session_line_field::MIN_FIELDS {
            trace_over_short_record(line);
            continue;
        }

        let session_name = parts[session_line_field::SESSION_NAME].as_str();
        let window_id = parts[session_line_field::WINDOW_ID].as_str();
        // Pass the unescaped pane fields directly instead of re-joining
        // with `|` and re-splitting, which would turn any literal pipe
        // inside a pane field (cwd, prompt, branch) back into a field
        // separator and shift every downstream index.
        let pane_fields = &parts[session_line_field::PANE_LINE_OFFSET..];

        // Deduplicate panes shared across grouped sessions:
        // same pane_pid may appear in multiple sessions, keep only
        // the first occurrence. pane_pid is at index 13 in pane_fields.
        if let Some(pid_str) = pane_fields.get(pane_line_field::PANE_PID)
            && let Ok(pid) = pid_str.parse::<u32>()
            && pid != 0
            && !seen_pids.insert(pid)
        {
            continue;
        }

        let sessions_entry = sessions_map.entry(session_name.to_string()).or_default();

        let window = sessions_entry
            .entry(window_id.to_string())
            .or_insert_with(|| WindowInfo {
                window_id: window_id.to_string(),
                window_name: parts[session_line_field::WINDOW_NAME].to_string(),
                window_active: parts[session_line_field::WINDOW_ACTIVE] == "1",
                auto_rename: parts[session_line_field::AUTOMATIC_RENAME] == "1",
                panes: Vec::new(),
            });

        let Some(mut pane) = parse_pane_fields_with_processes(pane_fields, process_snapshot) else {
            continue;
        };
        // Window position for the session → window → pane row order
        // (agents and the non-agent panes of their window render
        // together). The prefix fields are parsed here rather than in
        // `parse_pane_fields_with_processes`, which also receives the
        // pane suffix alone from the test wrapper.
        pane.tmux_session = session_name.to_string();
        pane.window_index = parts[session_line_field::WINDOW_INDEX].parse().unwrap_or(0);
        pane.window_name = parts[session_line_field::WINDOW_NAME].clone();
        if pane.agent == AgentType::Codex
            && let Some(pid) = pane.pane_pid
        {
            codex_pids.push((window_id.to_string(), pane.pane_id.clone(), pid));
        }
        window.panes.push(pane);
    }

    (sessions_map, codex_pids)
}

/// Fan out Codex permission mode updates to every Codex pane across every
/// window using the same single process snapshot used for shell-fallback checks.
fn resolve_codex_permission_modes(
    sessions_map: &mut SessionMap,
    codex_pids: &[CodexPidEntry],
    process_snapshot: &ProcessSnapshot,
) {
    for windows in sessions_map.values_mut() {
        for (window_id, window) in windows.iter_mut() {
            let window_pids: Vec<(&str, u32)> = codex_pids
                .iter()
                .filter(|(wid, _, _)| wid == window_id)
                .map(|(_, pane_id, pid)| (pane_id.as_str(), *pid))
                .collect();
            if window_pids.is_empty() {
                continue;
            }
            apply_codex_permission_modes(&mut window.panes, &window_pids, process_snapshot);
        }
    }
}

/// Flatten the session→window hierarchy into a `Vec<SessionInfo>`, dropping
/// any windows whose `parse_pane_line` filtering left them empty, and any
/// sessions whose windows are all empty as a result.
fn finalize_sessions(sessions_map: SessionMap) -> Vec<SessionInfo> {
    let mut sessions = Vec::new();
    for (session_name, windows) in sessions_map {
        let windows: Vec<WindowInfo> = windows
            .into_values()
            .filter(|w| !w.panes.is_empty())
            .collect();
        if !windows.is_empty() {
            sessions.push(SessionInfo {
                session_name,
                windows,
            });
        }
    }
    sessions
}

/// Parse a single pane line from `tmux list-panes -F`.
/// Returns None if the line has too few fields, is a sidebar, or has no agent.
/// Thin wrapper used by the unit tests, which still construct a raw
/// `|`-joined fixture line. Production callers go through
/// `parse_pane_fields_with_processes` directly to avoid re-joining and re-splitting
/// fields that may themselves contain literal `|` characters (cwd,
/// prompt, branch) — see `build_session_hierarchy`.
#[cfg(test)]
pub(crate) fn parse_pane_line(line: &str) -> Option<PaneInfo> {
    let parts = split_tmux_fields(line, '|');
    parse_pane_fields_with_processes(&parts, None)
}

fn parse_pane_fields_with_processes(
    parts: &[String],
    process_snapshot: Option<&ProcessSnapshot>,
) -> Option<PaneInfo> {
    if parts.len() < pane_line_field::MIN_FIELDS {
        return None;
    }

    if parts[pane_line_field::PANE_ROLE] == "sidebar" {
        return None;
    }

    let current_command = parts[pane_line_field::PANE_CURRENT_COMMAND].as_str();
    let (agent, status) = match AgentType::from_label(&parts[pane_line_field::AGENT]) {
        Some(agent) => (
            agent,
            PaneStatus::from_label(&parts[pane_line_field::PANE_STATUS]),
        ),
        None => {
            // No hook has claimed this pane yet. OpenCode fires no event
            // when a session is resumed (session.created only fires for
            // new sessions), so a resumed pane used to stay invisible
            // until the first message. Fall back to the pane's foreground
            // command so the row appears right away; hooks refine the
            // state once they fire, and the row drops out on its own
            // when the agent exits and the command reverts to the shell.
            let agent = AgentType::from_label(current_command)
                // macOS: the opencode TUI's foreground process is the bun
                // binary `opencode.exe`, not the agent label. Retry the
                // label without the suffix before giving up — the row must
                // appear from the pane command alone (the shimmed walk
                // below stays deliberately Hermes-scoped).
                .or_else(|| AgentType::from_label(strip_exe_suffix(current_command)))
                .or_else(|| detect_shimmed_agent(parts, process_snapshot))?;
            let raw_status = &parts[pane_line_field::PANE_STATUS];
            let status = if raw_status.is_empty() {
                PaneStatus::Idle
            } else {
                PaneStatus::from_label(raw_status)
            };
            (agent, status)
        }
    };
    let pane_pid: Option<u32> = parts[pane_line_field::PANE_PID].parse().ok();

    // Codex / OpenCode / Hermes / Antigravity panes can leave stale tmux
    // metadata behind after the agent exits and the pane falls back to the
    // user's shell. None of them expose a reliable "process exit" hook for
    // every path — Codex has no such hook, OpenCode runs under Bun where
    // `process.on("exit")` does not fire our handlers, Hermes'
    // `on_session_finalize` only covers graceful exits (not crashes or
    // killed panes), and Antigravity's `Stop` marks the end of a turn, not
    // the process — so the Rust polling side must own teardown: wipe
    // pane options + activity log the first poll after the agent is
    // gone. Subsequent polls short-circuit at the `AgentType::from_label`
    // check above once `@pane_agent` has been cleared. Claude is excluded
    // because its SessionEnd hook drives cleanup instead.
    if matches!(
        agent,
        AgentType::Codex | AgentType::OpenCode | AgentType::Hermes | AgentType::Antigravity
    ) && is_shell_command(current_command)
    {
        // Wipe only on positive evidence the agent is gone: a parsed
        // pane pid plus a snapshot whose process tree lacks the agent.
        // A missing snapshot (`ps` spawn failure, 5s timeout under load)
        // or an unparsable pid is "unknown", not "dead" — treating it as
        // dead wiped all `@pane_*` options plus the activity log of a
        // live agent on a single missed observation. Mirrors the
        // REQUIRED_DEAD_SCANS streak in `apply_process_snapshot`, which
        // owns the repeated-dead case at the TUI level.
        let agent_dead = match (pane_pid, process_snapshot) {
            (Some(pid), Some(snapshot)) => !snapshot.tree_has_agent(&[pid], &agent),
            _ => false,
        };
        if agent_dead {
            clear_agent_pane_state(&parts[pane_line_field::PANE_ID]);
            return None;
        }
    }

    // Prefer @pane_cwd (set by hook from agent's cwd) over pane_current_path
    let pane_cwd = &parts[pane_line_field::PANE_CWD];
    let path = if !pane_cwd.is_empty() {
        pane_cwd.to_string()
    } else {
        parts[pane_line_field::PANE_CURRENT_PATH].to_string()
    };
    let launch_cwd = parts[pane_line_field::LAUNCH_CWD].to_string();

    // Claude and Codex: read permission_mode from the hook-set tmux
    // variable. Codex's hooks report the active approval mode too (B-26) —
    // discarding it made every hook-reported `--yolo` / full-auto pane fall
    // back to the process scan below (which misses npx/node-wrapped panes)
    // or lose the badge entirely. OpenCode/Hermes/Antigravity: no
    // permission_mode in hooks, keep the default.
    let permission_mode = if agent == AgentType::Claude || agent == AgentType::Codex {
        PermissionMode::from_label(&parts[pane_line_field::PERMISSION_MODE])
    } else {
        PermissionMode::Default
    };

    let prompt_source = &parts[pane_line_field::PROMPT_SOURCE];
    let prompt_is_response = prompt_source == "response";

    // Sanitize prompt: replace pipes/newlines, filter system-injected messages, truncate
    let prompt = sanitize_prompt(&parts[pane_line_field::PROMPT]);

    let session_id = if parts[pane_line_field::SESSION_ID].is_empty() {
        None
    } else {
        Some(parts[pane_line_field::SESSION_ID].to_string())
    };

    Some(PaneInfo {
        pane_active: parts[pane_line_field::PANE_ACTIVE] == "1",
        status,
        attention: PaneAttention::from_label(&parts[pane_line_field::PANE_ATTENTION]),
        agent,
        path,
        launch_cwd,
        current_command: parts[pane_line_field::PANE_CURRENT_COMMAND].to_string(),
        pane_id: parts[pane_line_field::PANE_ID].to_string(),
        prompt,
        prompt_is_response,
        started_at: parts[pane_line_field::STARTED_AT].parse().ok(),
        wait_reason: parts[pane_line_field::WAIT_REASON].to_string(),
        permission_mode,
        subagents: parse_subagents(&parts[pane_line_field::SUBAGENTS]),
        pane_pid,
        worktree: WorktreeMetadata {
            name: parts[pane_line_field::WORKTREE_NAME].to_string(),
            branch: parts[pane_line_field::WORKTREE_BRANCH].to_string(),
        },
        session_id,
        // `@pane_session_title` (opencode) lands here directly; Claude's
        // `/rename` labels are applied later from the polled name map.
        session_name: parts[pane_line_field::SESSION_TITLE].to_string(),
        // `build_session_hierarchy` overwrites these with the line's
        // prefix fields; the defaults keep the test wrapper path
        // (suffix-only lines) working.
        tmux_session: String::new(),
        window_index: 0,
        window_name: String::new(),
        sidebar_spawned: parts[pane_line_field::SIDEBAR_SPAWNED] == "1",
        bg_shell_cmd: {
            let raw = &parts[pane_line_field::BG_CMD];
            if raw.is_empty() {
                None
            } else {
                Some(raw.to_string())
            }
        },
        bg_shell_pid: parts[pane_line_field::BG_PID].parse().ok(),
        // Trailing optional field: older-format lines (and the test
        // wrapper's suffix-only fixtures) may stop before it.
        pane_title: parts
            .get(pane_line_field::PANE_TITLE)
            .cloned()
            .unwrap_or_default(),
        // Same lenient read: the flag was appended after `pane_title`,
        // so short lines (older fixtures) parse as unflagged.
        flagged: parts
            .get(pane_line_field::FLAGGED)
            .is_some_and(|v| v == "1"),
        // The msg fields follow the same tail-optional pattern: u32
        // parse failure (or a missing field) reads as 0, the queued
        // marker as false, the strings as empty.
        msg_unread: parts
            .get(pane_line_field::MSG_UNREAD)
            .and_then(|v| v.parse().ok())
            .unwrap_or(0),
        msg_queued: parts
            .get(pane_line_field::MSG_QUEUED)
            .is_some_and(|v| v == "1"),
        msg_last: parts
            .get(pane_line_field::MSG_LAST)
            .cloned()
            .unwrap_or_default(),
        pair_with: parts
            .get(pane_line_field::PAIR_WITH)
            .cloned()
            .unwrap_or_default(),
    })
}

/// Detect an agent whose pane command hides its name behind a generic
/// runtime shim. Hermes' official launcher is a Python wrapper
/// (`python3 -I -c …`) that renames its process (`comm` = `hermes`), so
/// tmux's `pane_current_command` stays `python3` and the argv0 fallback
/// above can never match. Walk the pane's process tree instead, using the
/// same comm/argv matching as the stale-state sweep (which also recognizes
/// the launcher's `python3 -I -c` shape on macOS, where the rename is
/// impossible and `comm` stays `python3`).
///
/// Deliberately scoped to Hermes: claude, codex, and opencode all surface
/// their name as argv0, so extending the walk to them would only add
/// false-positive rows (e.g. transient `npx claude --version` runs) for
/// agents that don't need it.
fn detect_shimmed_agent(
    parts: &[String],
    process_snapshot: Option<&ProcessSnapshot>,
) -> Option<AgentType> {
    let pid: u32 = parts[pane_line_field::PANE_PID].parse().ok()?;
    let snapshot = process_snapshot?;
    let agent = AgentType::Hermes;
    snapshot.tree_has_agent(&[pid], &agent).then_some(agent)
}

/// Keys `clear_agent_pane_state` unsets when an agent drops back to
/// the shell. Hoisted to module level (it was a function-local const)
/// so the `agent_pane_meta_keys_are_all_cleared_on_shell_drop` parity
/// test can pin it: a key added to `AGENT_PANE_META_KEYS` must land
/// here too or the test fails, turning the "keep the sweeps in sync"
/// duty from a comment into a gate. Deliberately absent: the four
/// notification keys (`PANE_NOTIFICATION_RUN_ID` +
/// `PANE_OS_NOTIFY_*`) — see the `AGENT_PANE_META_KEYS` doc for the
/// sweep split.
pub(crate) const CLEAR_AGENT_PANE_KEYS: &[&str] = &[
    PANE_AGENT,
    PANE_PROMPT,
    PANE_PROMPT_SOURCE,
    PANE_BG_CMD,
    PANE_BG_PID,
    PANE_SUBAGENTS,
    PANE_SUBAGENT_ROUTES,
    PANE_SUBAGENT_SESSIONS,
    PANE_STOP_PENDING,
    PANE_CWD,
    PANE_LAUNCH_CWD,
    PANE_PERMISSION_MODE,
    PANE_WORKTREE_NAME,
    PANE_WORKTREE_BRANCH,
    PANE_SESSION_ID,
    PANE_SESSION_TITLE,
    PANE_PENDING_SESSION_END,
    PANE_PENDING_WORKTREE_REMOVE,
    PANE_STARTED_AT,
    PANE_WAIT_REASON,
    PANE_ATTENTION,
    PANE_STATUS,
    PANE_MSG_UNREAD,
    PANE_MSG_QUEUED,
    PANE_MSG_LAST,
    PANE_PAIR_WITH,
    PANE_PAIR_THREAD,
    PANE_ACCEPT_MSGS,
];

/// Wipe all agent-tracked tmux pane options and the activity log file for
/// `pane_id`. Triggered by `parse_pane_fields` when it detects a Codex,
/// OpenCode, or Hermes pane that has dropped back to the user's shell,
/// since none of these fire a reliable process-exit hook on every exit
/// path. Claude panes are never routed here because Claude has its own
/// SessionEnd hook. The set of keys mirrors `clear_all_meta` +
/// `clear_run_state` + status/attention clears in
/// `src/cli/hook/context.rs`; keep them in sync when a new `@pane_*` key
/// is added.
fn clear_agent_pane_state(pane_id: &str) {
    // One tmux client process for the whole teardown (audit 2026-11-16
    // J4): the unsets fire from `parse_pane_fields` on the render thread
    // while a confirmed-dead pane is parsed, and nineteen sequential
    // spawns each paid their own round trip there — 19 × per-spawn
    // latency on the UI thread, with a wedged tmux pushing the ceiling
    // toward a minute.
    let writes: Vec<PaneOptionWrite> = CLEAR_AGENT_PANE_KEYS
        .iter()
        .map(|key| PaneOptionWrite::Unset { key })
        .collect();
    apply_pane_options(pane_id, &writes);
    let log_path = crate::activity::log_file_path(pane_id);
    let _ = std::fs::remove_file(log_path);
    // The mailbox dies with the pane as well: messages to an agent that
    // dropped to shell are dead, and a stale file would keep surfacing
    // in `msg list` and the inbox popup. (The partner's `@pane_pair_with`
    // is cleared by the sidebar's dead-pane sweep, which reads the dead
    // pane's pointer before unsetting it — this hook-side teardown does
    // not pay that read.)
    let _ = std::fs::remove_file(crate::msg::mailbox_path_in(
        &crate::paths::runtime_dir(),
        pane_id,
    ));
}

/// Basenames that read as "a shell owns this pane". Shared by the
/// foreground-command classification and the process-tree scan
/// ([`ProcessSnapshot::tree_has_non_shell`]).
const SHELL_COMMANDS: &[&str] = &[
    "ash",
    "bash",
    "csh",
    "dash",
    "elvish",
    "fish",
    "ksh",
    "mksh",
    "nu",
    "oksh",
    "pdksh",
    "posh",
    "powershell",
    "powershell.exe",
    "pwsh",
    "sh",
    "tcsh",
    "xonsh",
    "zsh",
];

/// Basename-level shell check for ps `comm=` values, where the name is
/// already an executable basename (no path, no arguments).
pub(crate) fn is_shell_basename(name: &str) -> bool {
    let base = command_basename(name).to_ascii_lowercase();
    SHELL_COMMANDS.contains(&base.as_str())
}

pub(crate) fn is_shell_command(command: &str) -> bool {
    let Some(token) = command.split_whitespace().next() else {
        return false;
    };
    let executable = Path::new(token)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(token)
        .to_ascii_lowercase();

    SHELL_COMMANDS.contains(&executable.as_str())
}

/// Classify a non-agent pane's foreground command. Shells are idle;
/// known interactive programs are busy-but-steady; everything else is a
/// "task" and pulses. The allowlist is a tuning knob — keep it small.
pub fn classify_window_status(command: &str) -> WindowStatus {
    if is_shell_command(command) {
        return WindowStatus::Idle;
    }
    let base = command_basename(command);
    if INTERACTIVE_COMMANDS.contains(&base) {
        return WindowStatus::Busy;
    }
    WindowStatus::Task
}

/// [`classify_window_status`] backed by the process tree. A script run
/// (`bash deploy.sh`) has a shell as its foreground process, so the
/// command-only classification reads it `Idle` — indistinguishable from
/// an idle prompt. When a ps snapshot is available and the pane's
/// process tree contains any non-shell descendant (the script doing
/// work), the pane is promoted to `Task` so it gets the pulsing triangle
/// and, on exit, the completion flash. Without a snapshot (ps failure)
/// the plain classification stands.
pub(crate) fn classify_pane_status(
    command: &str,
    pane_pid: Option<u32>,
    process_snapshot: Option<&ProcessSnapshot>,
) -> WindowStatus {
    let base = classify_window_status(command);
    if base != WindowStatus::Idle || !is_shell_command(command) {
        return base;
    }
    let promoted = pane_pid
        .zip(process_snapshot)
        .is_some_and(|(pid, snapshot)| snapshot.tree_has_non_shell(&[pid]));
    if promoted {
        WindowStatus::Task
    } else {
        WindowStatus::Idle
    }
}

/// Foreground programs that should read as "busy" without pulsing: an
/// editor or a pager is open, not a task running to completion. Kept
/// deliberately short; anything ambiguous falls through to `Task`.
const INTERACTIVE_COMMANDS: &[&str] = &[
    "vim", "nvim", "vi", "emacs", "nano", "less", "more", "man", "htop", "top", "btop", "ssh",
    "mosh", "fzf", "lazygit", "python", "python3", "node", "irb", "psql", "sqlite3",
];

/// Detect Codex permission mode from process args (--full-auto, --yolo, etc.)
fn detect_codex_permission_mode(args: &str) -> PermissionMode {
    if args.contains("dangerously-bypass-approvals-and-sandbox") || args.contains("--yolo") {
        return PermissionMode::BypassPermissions;
    }
    if args.contains("--full-auto") {
        return PermissionMode::Auto;
    }
    PermissionMode::Default
}

pub(crate) fn process_snapshot_for_panes(all_panes_output: &str) -> Option<ProcessSnapshot> {
    // One split pass over the listing instead of two (audit 2026-11-19
    // C6): arming needs "some pane's tree is load-bearing" OR "some
    // non-agent pane exists", and each used to re-split every line. Both
    // predicates are existential, so the first satisfying line decides.
    all_panes_output
        .lines()
        .any(|line| {
            split_session_line(line).is_some_and(|parts| {
                pane_line_needs_process_snapshot(&parts) || pane_line_is_other_pane(&parts)
            })
        })
        .then(ProcessSnapshot::scan)
        .flatten()
}

/// Split one raw `list-panes` line, rejecting lines shorter than the
/// pane-line contract.
fn split_session_line(line: &str) -> Option<Vec<String>> {
    let parts = split_tmux_fields(line, '|');
    if parts.len() < session_line_field::MIN_FIELDS {
        None
    } else {
        Some(parts)
    }
}

fn pane_line_is_other_pane(parts: &[String]) -> bool {
    let pane_fields = &parts[session_line_field::PANE_LINE_OFFSET..];
    if pane_fields[pane_line_field::PANE_ROLE] == "sidebar" {
        return false;
    }
    let agent_field = &pane_fields[pane_line_field::AGENT];
    let command = &pane_fields[pane_line_field::PANE_CURRENT_COMMAND];
    AgentType::from_label(agent_field).is_none()
        && AgentType::from_label(command).is_none()
        && AgentType::from_label(strip_exe_suffix(command)).is_none()
}

/// Batched arming predicate — production uses the single combined pass in
/// [`process_snapshot_for_panes`]; this per-predicate form is kept for the
/// tests that pin each arming rule.
#[cfg(test)]
fn pane_output_has_other_panes(all_panes_output: &str) -> bool {
    all_panes_output
        .lines()
        .any(|line| split_session_line(line).is_some_and(|parts| pane_line_is_other_pane(&parts)))
}

fn pane_line_needs_process_snapshot(parts: &[String]) -> bool {
    let pane_fields = &parts[session_line_field::PANE_LINE_OFFSET..];
    if AgentType::from_label(&pane_fields[pane_line_field::AGENT])
        .is_some_and(|agent| matches!(agent, AgentType::Codex | AgentType::OpenCode))
    {
        return true;
    }
    // A shell-foreground pane also needs the tree: `bash deploy.sh`
    // and an idle prompt both read as "bash" from the command alone,
    // and only the descendants tell them apart.
    if is_shell_command(&pane_fields[pane_line_field::PANE_CURRENT_COMMAND]) {
        return true;
    }
    // An unregistered pane behind a runtime shim needs the tree too:
    // hermes' launcher execs `python3 -I -c …`, so the pane reads as
    // `python3` until the first hook fires, and only the descendants
    // (comm renamed to `hermes`) can identify it. Without this the row
    // stays invisible until the user sends the first message.
    AgentType::from_label(&pane_fields[pane_line_field::AGENT]).is_none()
        && is_runtime_shim_command(&pane_fields[pane_line_field::PANE_CURRENT_COMMAND])
        ||
        // A pane running a background shell needs the tree too: the
        // dead-bg-shell sweep consumes the snapshot to tell a finished
        // background command from a live one. A window whose only
        // qualifying pane is this one would otherwise ship no snapshot
        // at all, pushing the full `ps` onto the render thread's
        // fallback every tick (audit 2026-11-19 A1).
        !pane_fields[pane_line_field::BG_CMD].is_empty()
}

/// Batched arming predicate — see [`pane_output_has_other_panes`].
#[cfg(test)]
fn pane_output_needs_process_snapshot(all_panes_output: &str) -> bool {
    all_panes_output.lines().any(|line| {
        split_session_line(line).is_some_and(|parts| pane_line_needs_process_snapshot(&parts))
    })
}

/// Foreground commands that can hide an agent behind a generic runtime
/// name. Hermes launches as `python3 -I -c …` and renames its `comm` to
/// `hermes`, but tmux's `pane_current_command` keeps reporting the
/// interpreter — so the shim detection ([`detect_shimmed_agent`], which
/// needs a process snapshot) must be armed for python-foreground panes.
/// Scoped to the interpreter names the hermes launcher can produce; other
/// runtimes surface their agent name as argv0 and never need the walk.
fn is_runtime_shim_command(command: &str) -> bool {
    let Some(token) = command.split_whitespace().next() else {
        return false;
    };
    let executable = Path::new(token)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(token)
        .to_ascii_lowercase();
    executable == "python" || executable == "python3" || executable.starts_with("python3.")
}

fn apply_codex_permission_modes(
    panes: &mut [PaneInfo],
    pids_to_check: &[(&str, u32)],
    process_snapshot: &ProcessSnapshot,
) {
    for (pane_id, pid) in pids_to_check {
        // The hook-reported mode (read in `parse_pane_fields_with_processes`)
        // is authoritative: the process scan is only a fallback for panes
        // whose hooks never wrote `@pane_permission_mode`.
        if panes
            .iter()
            .find(|pane| &pane.pane_id == pane_id)
            .is_some_and(|pane| pane.permission_mode != PermissionMode::Default)
        {
            continue;
        }
        let descendants = process_snapshot.descendants(&[*pid]);
        for descendant in descendants {
            let Some(info) = process_snapshot.info_by_pid.get(&descendant) else {
                continue;
            };
            // Match the agent strictly (comm basename or argv), not by
            // `comm` basename alone: npx/node-wrapped Codex runs under a
            // generic runtime name and lost its --yolo badge here.
            if !process_matches_agent(info, CODEX_AGENT) {
                continue;
            }
            if let Some(pane) = panes.iter_mut().find(|pane| &pane.pane_id == pane_id) {
                pane.permission_mode = detect_codex_permission_mode(&info.args);
                if pane.permission_mode != PermissionMode::Default {
                    break;
                }
            }
        }
    }
}

/// Sanitize prompt text from tmux variable so it's safe for display.
fn sanitize_prompt(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    // Filter known system-injected messages. Avoid the old broad angle-bracket
    // check so legitimate prompts containing comparisons or code snippets
    // still render.
    if raw.contains("<task-notification>")
        || raw.contains("<system-reminder>")
        || raw.contains("<task-status>")
    {
        return String::new();
    }
    if raw.chars().count() > 200 {
        raw.chars().take(200).collect()
    } else {
        raw.to_string()
    }
}

/// Parse subagent list from tmux variable.
/// Format: comma-separated "type" entries, e.g. "Explore,Explore,Plan"
/// Parse the comma-separated `@pane_subagents` value into display strings.
///
/// Each entry is either `agent_type` (legacy) or `agent_type:agent_id`
/// (current). When an `agent_id` is present, the entry is rendered as
/// `"agent_type #<id-prefix>"` where `<id-prefix>` is the first 4 characters
/// of the id — stable per instance, so the UI label does not shift when
/// sibling subagents stop. The `#` embedding is recognized by the `#`-based
/// numbering branch in `subagent_rows`, which keeps it verbatim.
fn parse_subagents(raw: &str) -> Vec<String> {
    const ID_PREFIX_LEN: usize = 4;
    if raw.is_empty() {
        return vec![];
    }
    raw.split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|entry| match entry.split_once(':') {
            Some((ty, id)) if !id.is_empty() => {
                let prefix: String = id.chars().take(ID_PREFIX_LEN).collect();
                format!("{} #{}", ty, prefix)
            }
            _ => entry.to_string(),
        })
        .collect()
}

/// Split a tmux format line while honoring tmux `#{q:...}` backslash escapes.
fn split_tmux_fields(line: &str, delimiter: char) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut escaped = false;

    for ch in line.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }

        if ch == '\\' {
            escaped = true;
            continue;
        }

        if ch == delimiter {
            fields.push(current);
            current = String::new();
            continue;
        }

        current.push(ch);
    }

    if escaped {
        current.push('\\');
    }

    fields.push(current);
    fields
}

#[cfg(test)]
mod tests {
    use super::super::options::test_mock;
    use super::*;

    #[test]
    fn agent_pane_meta_keys_are_all_cleared_on_shell_drop() {
        // Every key the dead-pane sweep can leave behind must also be
        // cleared when an agent drops back to the shell — except the
        // four notification keys, which `clear_agent_pane_state`
        // deliberately omits (see the AGENT_PANE_META_KEYS doc). A new
        // meta key fails here until it lands in CLEAR_AGENT_PANE_KEYS
        // or is consciously exempted.
        let exempt = [
            crate::tmux::options::PANE_NOTIFICATION_RUN_ID,
            crate::tmux::options::PANE_OS_NOTIFY_PERMISSION_REQUIRED,
            crate::tmux::options::PANE_OS_NOTIFY_TASK_COMPLETED,
            crate::tmux::options::PANE_OS_NOTIFY_TASK_FAILED,
        ];
        for key in crate::tmux::options::AGENT_PANE_META_KEYS {
            if exempt.contains(key) {
                continue;
            }
            assert!(
                CLEAR_AGENT_PANE_KEYS.contains(key),
                "{key} is in AGENT_PANE_META_KEYS but clear_agent_pane_state never clears it"
            );
        }
    }

    #[test]
    fn detect_codex_permission_mode_variants() {
        assert_eq!(
            detect_codex_permission_mode("codex"),
            PermissionMode::Default
        );
        assert_eq!(
            detect_codex_permission_mode("codex --full-auto"),
            PermissionMode::Auto
        );
        assert_eq!(
            detect_codex_permission_mode("codex --dangerously-bypass-approvals-and-sandbox"),
            PermissionMode::BypassPermissions
        );
        assert_eq!(
            detect_codex_permission_mode("codex --full-auto --yolo"),
            PermissionMode::BypassPermissions
        );
    }

    fn test_pane_codex(id: &str) -> PaneInfo {
        PaneInfo {
            pane_id: id.into(),
            pane_active: false,
            status: PaneStatus::Idle,
            attention: PaneAttention::None,
            agent: AgentType::Codex,
            path: "/tmp".into(),
            launch_cwd: String::new(),
            current_command: String::new(),
            prompt: String::new(),
            prompt_is_response: false,
            started_at: None,
            wait_reason: String::new(),
            permission_mode: PermissionMode::Default,
            subagents: vec![],
            pane_pid: None,
            worktree: WorktreeMetadata::default(),
            session_id: None,
            session_name: String::new(),
            tmux_session: String::new(),
            window_index: 0,
            window_name: String::new(),
            sidebar_spawned: false,
            bg_shell_cmd: None,
            bg_shell_pid: None,
            pane_title: String::new(),
            flagged: false,
            msg_unread: 0,
            msg_queued: false,
            msg_last: String::new(),
            pair_with: String::new(),
        }
    }

    #[test]
    fn apply_codex_permission_modes_from_ps() {
        let mut panes = vec![test_pane_codex("%1")];
        let pids = vec![("%1", 101)];
        let ps_out = "101 1 bash /bin/bash\n102 101 codex /bin/codex --full-auto\n";
        let snapshot = ProcessSnapshot::from_ps_output(ps_out);

        apply_codex_permission_modes(&mut panes, &pids, &snapshot);
        assert_eq!(panes[0].permission_mode, PermissionMode::Auto);
    }

    #[test]
    fn apply_codex_permission_modes_follows_shell_wrappers() {
        let mut panes = vec![test_pane_codex("%1")];
        let pids = vec![("%1", 101)];
        let ps_out = "101 1 bash /bin/bash\n102 101 sh -c wrapper\n103 102 codex /usr/local/bin/codex --yolo\n";
        let snapshot = ProcessSnapshot::from_ps_output(ps_out);

        apply_codex_permission_modes(&mut panes, &pids, &snapshot);
        assert_eq!(panes[0].permission_mode, PermissionMode::BypassPermissions);
    }

    #[test]
    fn apply_codex_permission_modes_matches_path_comm() {
        let mut panes = vec![test_pane_codex("%1")];
        let pids = vec![("%1", 101)];
        let ps_out = "101 1 /bin/zsh /bin/zsh\n102 101 /opt/homebrew/bin/codex /opt/homebrew/bin/codex --full-auto\n";
        let snapshot = ProcessSnapshot::from_ps_output(ps_out);

        apply_codex_permission_modes(&mut panes, &pids, &snapshot);
        assert_eq!(panes[0].permission_mode, PermissionMode::Auto);
    }

    #[test]
    fn apply_codex_permission_modes_unknown_pane_id_is_a_no_op() {
        // The pane id is the join key: an id that is not in this window's
        // pane list (e.g. recorded for a sibling session's copy of a
        // shared window) must never badge a different pane by position.
        let mut panes = vec![test_pane_codex("%1")];
        let pids = vec![("%9", 101)];
        let ps_out = "101 1 bash /bin/bash\n102 101 codex /bin/codex --full-auto\n";
        let snapshot = ProcessSnapshot::from_ps_output(ps_out);

        apply_codex_permission_modes(&mut panes, &pids, &snapshot);
        assert_eq!(panes[0].permission_mode, PermissionMode::Default);
    }

    #[test]
    fn resolve_codex_permission_modes_keys_badges_by_pane_id_across_grouped_sessions() {
        // Grouped sessions share windows, and the pid-dedup (plus the
        // stale-teardown parse) can split a shared window's panes across
        // two session entries. The fan-out used to record the pane's
        // INDEX in one session's vector and apply it to whichever
        // session it iterated — badge two entries against the same
        // index and the wrong pane's mode wins. The pane id is the join
        // key: each pane keeps the mode detected in its own process
        // tree, regardless of which session entry holds it.
        let mut sessions_map: SessionMap = indexmap::IndexMap::new();
        let beta = sessions_map.entry("beta".to_string()).or_default();
        beta.insert(
            "@1".to_string(),
            WindowInfo {
                window_id: "@1".into(),
                window_name: "shared".into(),
                window_active: false,
                auto_rename: false,
                panes: vec![test_pane_codex("%2")],
            },
        );
        let alpha = sessions_map.entry("alpha".to_string()).or_default();
        alpha.insert(
            "@1".to_string(),
            WindowInfo {
                window_id: "@1".into(),
                window_name: "shared".into(),
                window_active: true,
                auto_rename: false,
                panes: vec![test_pane_codex("%1")],
            },
        );
        let codex_pids = vec![
            ("@1".to_string(), "%2".to_string(), 200),
            ("@1".to_string(), "%1".to_string(), 100),
        ];
        let ps_out = "200 1 zsh /bin/zsh\n201 200 codex /usr/bin/codex --full-auto\n\
                      100 1 zsh /bin/zsh\n101 100 codex /usr/bin/codex --yolo\n";
        let snapshot = ProcessSnapshot::from_ps_output(ps_out);

        resolve_codex_permission_modes(&mut sessions_map, &codex_pids, &snapshot);

        assert_eq!(
            sessions_map["beta"]["@1"].panes[0].permission_mode,
            PermissionMode::Auto,
            "pane %2 must be badged from its own process tree (200)"
        );
        assert_eq!(
            sessions_map["alpha"]["@1"].panes[0].permission_mode,
            PermissionMode::BypassPermissions,
            "pane %1 must be badged from its own process tree (100)"
        );
    }

    #[test]
    fn parse_ps_processes_preserves_spaced_args() {
        let snapshot = ProcessSnapshot::from_ps_output(
            "100 1 codex /Applications/Codex App/bin/codex --full-auto\n101 100 sh sh -c wrapper\n",
        );

        assert_eq!(snapshot.children_of.get(&1).cloned(), Some(vec![100]));
        let info = snapshot.info_by_pid.get(&100).expect("process info");
        assert_eq!(info.comm, "codex");
        assert_eq!(info.args, "/Applications/Codex App/bin/codex --full-auto");
    }

    #[test]
    fn process_tree_has_agent_matches_descendant_process_name() {
        let snapshot = ProcessSnapshot::from_ps_output(
            "100 1 fish fish -c opencode\n101 100 opencode opencode\n",
        );

        assert!(snapshot.tree_has_agent(&[100], &AgentType::OpenCode));
        assert!(!snapshot.tree_has_agent(&[100], &AgentType::Codex));
    }

    // ─── sanitize_prompt tests ──────────────────────────────────────

    #[test]
    fn sanitize_prompt_filters_system_injected() {
        assert_eq!(
            sanitize_prompt("<system-reminder>noise</system-reminder>"),
            ""
        );
        assert_eq!(
            sanitize_prompt("hello <task-notification>abc</task-notification> world"),
            ""
        );
    }

    #[test]
    fn sanitize_prompt_passes_normal_text() {
        assert_eq!(sanitize_prompt("fix the bug"), "fix the bug");
    }

    #[test]
    fn sanitize_prompt_keeps_legitimate_angle_brackets() {
        assert_eq!(sanitize_prompt("1 < 2 and 3 > 1"), "1 < 2 and 3 > 1");
    }

    #[test]
    fn sanitize_prompt_truncates_long_text() {
        let long = "a".repeat(300);
        let result = sanitize_prompt(&long);
        assert_eq!(result.chars().count(), 200);
    }

    #[test]
    fn sanitize_prompt_empty() {
        assert_eq!(sanitize_prompt(""), "");
    }

    // ─── parse_subagents tests ──────────────────────────────────────

    #[test]
    fn parse_subagents_empty() {
        assert_eq!(parse_subagents(""), Vec::<String>::new());
    }

    #[test]
    fn parse_subagents_single() {
        assert_eq!(parse_subagents("Explore"), vec!["Explore"]);
    }

    #[test]
    fn parse_subagents_multiple() {
        assert_eq!(
            parse_subagents("Explore,Plan,Bash"),
            vec!["Explore", "Plan", "Bash"]
        );
    }

    #[test]
    fn parse_subagents_duplicates() {
        assert_eq!(
            parse_subagents("Explore,Explore,Plan"),
            vec!["Explore", "Explore", "Plan"]
        );
    }

    #[test]
    fn parse_subagents_renders_id_prefix() {
        // Current format: `type:id`. The id prefix is used as a stable
        // `#<prefix>` label so surviving siblings do not renumber when
        // another subagent stops.
        assert_eq!(
            parse_subagents("Explore:sub123456,Plan:abc987654"),
            vec!["Explore #sub1", "Plan #abc9"]
        );
    }

    #[test]
    fn parse_subagents_id_prefix_distinguishes_parallel_same_type() {
        // Two subagents of the same type get distinct labels from their ids,
        // which is the whole point of id-based tagging.
        assert_eq!(
            parse_subagents("Explore:aaaa1111,Explore:bbbb2222"),
            vec!["Explore #aaaa", "Explore #bbbb"]
        );
    }

    #[test]
    fn parse_subagents_id_shorter_than_prefix_len_uses_full_id() {
        // Short ids (e.g. test fixtures like "s1") render in full rather
        // than being padded or truncated to nothing.
        assert_eq!(parse_subagents("Plan:s1"), vec!["Plan #s1"]);
    }

    #[test]
    fn parse_subagents_legacy_without_id_renders_type_only() {
        // Stale entry written before id tracking (or by an older build)
        // falls back to the bare type name.
        assert_eq!(
            parse_subagents("Explore,Plan:sub-999"),
            vec!["Explore", "Plan #sub-"]
        );
    }

    // ─── parse_pane_line tests ──────────────────────────────────────

    fn make_pane_line(fields: &[&str]) -> String {
        fields.join("|")
    }

    fn full_fields() -> Vec<&'static str> {
        vec![
            "1",                  // 0: pane_active
            "running",            // 1: @pane_status
            "",                   // 2: @pane_attention
            "claude",             // 3: @pane_agent
            "my-agent",           // 4: @pane_name
            "/home/user/project", // 5: pane_current_path
            "fish",               // 6: pane_current_command
            "",                   // 7: @pane_role
            "%1",                 // 8: pane_id
            "fix the bug",        // 9: @pane_prompt
            "user",               // 10: @pane_prompt_source
            "1700000000",         // 11: @pane_started_at
            "",                   // 12: @pane_wait_reason
            "12345",              // 13: pane_pid
            "Explore,Plan",       // 14: @pane_subagents
            "/custom/cwd",        // 15: @pane_cwd
            "auto",               // 16: @pane_permission_mode
            "",                   // 17: @pane_worktree_name
            "",                   // 18: @pane_worktree_branch
            "",                   // 19: @pane_session_id
            "",                   // 20: @agent-sidebar-spawned
            "",                   // 21: @pane_bg_cmd
            "",                   // 22: @pane_session_title
            "",                   // 23: @pane_launch_cwd
            "",                   // 24: @pane_last_cmd
            "",                   // 25: @pane_last_exit
            "",                   // 26: @pane_bg_pid
            "",                   // 27: @pane_msg_unread
            "",                   // 28: @pane_msg_queued
            "",                   // 29: @pane_msg_last
            "",                   // 30: @pane_pair_with
        ]
    }

    fn process_snapshot(ps_out: &str) -> ProcessSnapshot {
        ProcessSnapshot::from_ps_output(ps_out)
    }

    fn field_strings(fields: &[&str]) -> Vec<String> {
        fields.iter().map(|field| (*field).to_string()).collect()
    }

    #[test]
    fn parse_pane_line_full_fields() {
        let line = make_pane_line(&full_fields());
        let pane = parse_pane_line(&line).expect("should parse 24 fields");
        assert!(pane.pane_active);
        assert_eq!(pane.status, PaneStatus::Running);
        assert_eq!(pane.agent, AgentType::Claude);
        assert_eq!(pane.path, "/custom/cwd"); // pane_cwd preferred
        assert_eq!(pane.current_command, "fish");
        assert_eq!(pane.pane_id, "%1");
        assert_eq!(pane.prompt, "fix the bug");
        assert!(!pane.prompt_is_response);
        assert_eq!(pane.started_at, Some(1700000000));
        assert_eq!(pane.pane_pid, Some(12345));
        assert_eq!(pane.subagents, vec!["Explore", "Plan"]);
        assert_eq!(pane.permission_mode, PermissionMode::Auto);
    }

    #[test]
    fn parse_pane_line_bootstraps_unregistered_agent_pane() {
        // Resumed OpenCode sessions fire no hook until the first message,
        // so @pane_agent is unset while the TUI runs. The foreground
        // command keeps the row visible, with Idle as the truthful status.
        let mut fields = full_fields();
        fields[3] = ""; // @pane_agent unset
        fields[1] = ""; // @pane_status unset
        fields[6] = "opencode"; // pane_current_command
        let pane =
            parse_pane_line(&make_pane_line(&fields)).expect("opencode command should parse");
        assert_eq!(pane.agent, AgentType::OpenCode);
        assert_eq!(pane.status, PaneStatus::Idle);
        assert_eq!(pane.permission_mode, PermissionMode::Default);
    }

    #[test]
    fn parse_pane_line_bootstraps_macos_opencode_exe_pane() {
        // macOS: the opencode TUI's foreground process is the bundled bun
        // binary `opencode.exe` (the `.exe` ships on every platform), so
        // pane_current_command never equals the bare label there. Without
        // this the pane parses as None and the row vanishes entirely —
        // the "opencode not showing up on mac" regression.
        let mut fields = full_fields();
        fields[3] = ""; // @pane_agent unset
        fields[1] = ""; // @pane_status unset
        fields[6] = "opencode.exe"; // pane_current_command
        let pane =
            parse_pane_line(&make_pane_line(&fields)).expect("opencode.exe command should parse");
        assert_eq!(pane.agent, AgentType::OpenCode);
        assert_eq!(pane.status, PaneStatus::Idle);
    }

    #[test]
    fn parse_pane_line_bootstraps_unregistered_claude_pane() {
        let mut fields = full_fields();
        fields[3] = "";
        fields[6] = "claude";
        let pane = parse_pane_line(&make_pane_line(&fields)).expect("claude command should parse");
        assert_eq!(pane.agent, AgentType::Claude);
    }

    #[test]
    fn parse_pane_line_bootstraps_unregistered_hermes_pane() {
        // Hermes launches as `python3 -I -c …` with the process comm
        // renamed to `hermes`; tmux's pane_current_command keeps reading
        // `python3`, so the argv0 fallback can never match. The process
        // tree is the only pre-hook identification, and it needs the
        // snapshot that `pane_output_needs_process_snapshot` arms for
        // shim-foreground panes — without it the row stayed invisible
        // until the first message fired a hook.
        let mut fields = full_fields();
        fields[3] = ""; // @pane_agent unset
        fields[1] = ""; // @pane_status unset
        fields[pane_line_field::PANE_CURRENT_COMMAND] = "python3";
        let fields = field_strings(&fields);
        let snapshot =
            process_snapshot("12345 1 zsh zsh\n100 12345 hermes python3 -I -c import hermes\n");

        let pane = parse_pane_fields_with_processes(&fields, Some(&snapshot))
            .expect("hermes should parse");
        assert_eq!(pane.agent, AgentType::Hermes);
        assert_eq!(pane.status, PaneStatus::Idle);
        assert_eq!(pane.permission_mode, PermissionMode::Default);
    }

    #[test]
    fn pane_output_needs_process_snapshot_arms_for_python_shim_panes() {
        let line = |agent: &str, command: &str| {
            let mut fields = full_fields();
            fields[pane_line_field::AGENT] = agent;
            fields[pane_line_field::PANE_CURRENT_COMMAND] = command;
            // Prefix the 6 window-level fields the raw list-panes line
            // carries ahead of the pane-line suffix.
            let mut segments: Vec<&str> = vec!["main", "@5", "1", "editor", "0", "1"];
            segments.extend(&fields);
            segments.join("|")
        };
        // Unregistered python3 foreground: the hermes launcher shim.
        assert!(pane_output_needs_process_snapshot(&line("", "python3")));
        assert!(pane_output_needs_process_snapshot(&line(
            "",
            "/usr/bin/python3.13 -I -c x"
        )));
        assert!(pane_output_needs_process_snapshot(&line(
            "",
            "python script.py"
        )));
        // Registered hermes pane: no tree needed for detection.
        assert!(!pane_output_needs_process_snapshot(&line(
            "hermes", "python3"
        )));
        // Unregistered non-shim foreground (htop): no tree needed.
        assert!(!pane_output_needs_process_snapshot(&line("", "htop")));
        // Shell foreground is armed by the existing rule.
        assert!(pane_output_needs_process_snapshot(&line("", "zsh")));
    }

    #[test]
    fn pane_output_needs_process_snapshot_arms_for_bg_shell_panes() {
        // Audit 2026-11-19 A1: the dead-bg-shell sweep runs whenever any
        // pane carries @pane_bg_cmd, so the worker must ship a snapshot
        // for that window — otherwise the render thread falls back to a
        // full `ps` every tick. A claude pane (no other arming rule
        // applies) with a background shell is the failing shape.
        let line = |agent: &str, command: &str, bg_cmd: &str| {
            let mut fields = full_fields();
            fields[pane_line_field::AGENT] = agent;
            fields[pane_line_field::PANE_CURRENT_COMMAND] = command;
            fields[pane_line_field::BG_CMD] = bg_cmd;
            let mut segments: Vec<&str> = vec!["main", "@5", "1", "editor", "0", "1"];
            segments.extend(&fields);
            segments.join("|")
        };
        assert!(
            pane_output_needs_process_snapshot(&line("claude", "claude", "cargo build")),
            "a bg-shell pane arms the scan even when no other rule does"
        );
        assert!(!pane_output_needs_process_snapshot(&line(
            "claude", "claude", ""
        )));
    }

    #[test]
    fn pane_output_has_other_panes_detects_non_agent_windows() {
        let line = |agent: &str, role: &str, command: &str| {
            let mut fields = full_fields();
            fields[pane_line_field::AGENT] = agent;
            fields[pane_line_field::PANE_ROLE] = role;
            fields[pane_line_field::PANE_CURRENT_COMMAND] = command;
            let mut segments: Vec<&str> = vec!["main", "@5", "1", "editor", "0", "1"];
            segments.extend(&fields);
            segments.join("|")
        };
        // Non-agent pane running make
        assert!(pane_output_has_other_panes(&line("", "", "make")));
        // Sidebar pane is skipped
        assert!(!pane_output_has_other_panes(&line(
            "",
            "sidebar",
            "tmux-agent-sidebar"
        )));
        // Claude agent pane is skipped
        assert!(!pane_output_has_other_panes(&line("claude", "", "claude")));
    }

    #[test]
    fn parse_pane_line_still_skips_unregistered_shell_panes() {
        let mut fields = full_fields();
        fields[3] = ""; // @pane_agent unset
        fields[6] = "fish"; // plain shell — not an agent binary
        assert!(parse_pane_line(&make_pane_line(&fields)).is_none());
    }

    #[test]
    fn parse_pane_line_registered_pane_keeps_hook_status() {
        // A hook-registered pane keeps its hook-written status even when
        // the fallback path exists — bootstrap only applies when
        // @pane_agent is missing. The shell-wrapped command needs a live
        // process in the snapshot or the stale-teardown sweep clears it.
        let _guard = test_mock::install();
        let pane = "%OPENCODE_STATUS";
        test_mock::set(pane, PANE_AGENT, "opencode");

        let mut fields = full_fields();
        fields[pane_line_field::PANE_ID] = pane;
        fields[1] = "running";
        fields[pane_line_field::AGENT] = "opencode";
        fields[pane_line_field::PANE_CURRENT_COMMAND] = "fish";
        fields[pane_line_field::PANE_PID] = "100";
        let fields = field_strings(&fields);
        let snapshot = process_snapshot("100 1 fish fish -c opencode\n101 100 opencode opencode\n");

        let pane_info =
            parse_pane_fields_with_processes(&fields, Some(&snapshot)).expect("should parse");
        assert_eq!(pane_info.agent, AgentType::OpenCode);
        assert_eq!(pane_info.status, PaneStatus::Running);
    }

    #[test]
    fn parse_pane_line_sidebar_spawned_field() {
        let mut fields = full_fields();
        fields[20] = "1";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert!(pane.sidebar_spawned);

        fields[20] = "";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert!(!pane.sidebar_spawned);

        fields[20] = "0";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert!(
            !pane.sidebar_spawned,
            "any value other than `1` is treated as false"
        );
    }

    #[test]
    fn parse_pane_line_response_prompt_source() {
        let mut fields = full_fields();
        fields[10] = "response"; // @pane_prompt_source
        let line = make_pane_line(&fields);
        let pane = parse_pane_line(&line).unwrap();
        assert!(pane.prompt_is_response);
    }

    #[test]
    fn parse_pane_line_reads_attention_field() {
        let mut fields = full_fields();
        fields[2] = ""; // @pane_attention unset
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert_eq!(pane.attention, PaneAttention::None);

        fields[2] = "notification";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert_eq!(pane.attention, PaneAttention::Notification);

        fields[2] = "done";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert_eq!(pane.attention, PaneAttention::Done);
    }

    #[test]
    fn parse_pane_line_rejects_fewer_than_min_fields() {
        // Only 15 fields — should be rejected
        let fields_15 =
            "1|running||claude|name|/path|fish||%1|prompt|1700000000||12345|Explore|/cwd";
        assert!(
            parse_pane_line(fields_15).is_none(),
            "15 fields should be rejected"
        );

        // 22 fields — still rejected (need 26 including @pane_session_title,
        // @pane_launch_cwd, @pane_last_cmd and @pane_last_exit).
        let fields_22 =
            "1|running||claude|name|/path|fish||%1|prompt|1700000000||12345|Explore|/cwd|auto|||||";
        assert!(
            parse_pane_line(fields_22).is_none(),
            "22 fields should be rejected"
        );

        // 25 fields — still rejected.
        let fields_25 = "1|running||claude|name|/path|fish||%1|prompt|user|1700000000||12345|Explore|/cwd|auto||||||||";
        assert!(
            parse_pane_line(fields_25).is_none(),
            "25 fields should be rejected"
        );
    }

    #[test]
    fn collect_other_panes_reads_last_cmd_and_exit() {
        // `full_fields` is the 26-field pane-line suffix; prefix it with
        // the 6 window-level fields `collect_other_panes` expects.
        let mut fields = full_fields();
        fields[pane_line_field::PANE_ROLE] = ""; // not the sidebar
        fields[pane_line_field::AGENT] = ""; // @pane_agent unset
        fields[pane_line_field::PANE_CURRENT_COMMAND] = "zsh"; // plain shell
        fields[pane_line_field::LAST_CMD] = "cargo";
        fields[pane_line_field::LAST_EXIT] = "0";
        let mut segments: Vec<&str> = vec!["main", "@5", "1", "editor", "0", "1"];
        segments.extend(&fields);
        let line = segments.join("|");

        let panes = collect_other_panes(&line, None);
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0].pane_id, "%1");
        assert_eq!(panes[0].last_cmd.as_deref(), Some("cargo"));
        assert_eq!(panes[0].last_exit, Some(0));
    }

    #[test]
    fn parse_pane_line_reads_launch_cwd_field() {
        let mut fields = full_fields();
        fields[pane_line_field::LAUNCH_CWD] = "/launch/dir";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert_eq!(
            pane.launch_cwd, "/launch/dir",
            "@pane_launch_cwd should surface as the grouping anchor"
        );

        let pane = parse_pane_line(&make_pane_line(&full_fields())).unwrap();
        assert!(pane.launch_cwd.is_empty(), "unset anchor parses as empty");
    }

    #[test]
    fn parse_pane_line_reads_bg_cmd_field() {
        let mut fields = full_fields();
        fields[pane_line_field::BG_CMD] = "cargo build --release";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert_eq!(
            pane.bg_shell_cmd.as_deref(),
            Some("cargo build --release"),
            "bg_shell_cmd should surface the @pane_bg_cmd value"
        );

        fields[pane_line_field::BG_CMD] = "";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert!(
            pane.bg_shell_cmd.is_none(),
            "empty @pane_bg_cmd should parse as None"
        );
    }

    #[test]
    fn parse_pane_line_reads_session_title_field() {
        let mut fields = full_fields();
        fields[pane_line_field::SESSION_TITLE] = "Fix the login flow";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert_eq!(
            pane.session_name, "Fix the login flow",
            "@pane_session_title should surface as the row title"
        );

        fields[pane_line_field::SESSION_TITLE] = "";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert!(pane.session_name.is_empty());
    }

    // ─── pane_title ─────────────────────────────────────────────────

    #[test]
    fn parse_pane_line_reads_pane_title_field() {
        // pane_title is the LAST format field. A remote side publishing a
        // terminal title through ssh must surface verbatim — #{q:}
        // quoting already keeps spaces and pipes intact through the split.
        let mut fields = full_fields();
        fields.resize(pane_line_field::PANE_TITLE + 1, "");
        fields[pane_line_field::PANE_TITLE] = "✳ React.framework codesign errSecInternalComponent";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert_eq!(
            pane.pane_title, "✳ React.framework codesign errSecInternalComponent",
            "remote pane title should surface as parsed"
        );

        // Embedded delimiters survive the existing backslash unescaping.
        let mut fields = full_fields();
        fields.resize(pane_line_field::PANE_TITLE + 1, "");
        fields[pane_line_field::PANE_TITLE] = "user@host: ~/a\\|b";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert_eq!(pane.pane_title, "user@host: ~/a|b");
    }

    #[test]
    fn parse_pane_line_tolerates_missing_pane_title_field() {
        // An old-style fixture line without the trailing pane_title (the
        // MIN_FIELDS contract) must still parse, reading an empty title.
        let pane = parse_pane_line(&make_pane_line(&full_fields())).unwrap();
        assert!(pane.pane_title.is_empty());
    }

    // ─── flagged ────────────────────────────────────────────────────

    #[test]
    fn parse_pane_line_reads_flagged_field() {
        let mut fields = full_fields();
        fields.resize(pane_line_field::FLAGGED + 1, "");
        fields[pane_line_field::FLAGGED] = "1";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert!(pane.flagged, "@sidebar_flagged=1 should surface as flagged");

        fields[pane_line_field::FLAGGED] = "0";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert!(!pane.flagged, "explicit 0 parses as unflagged");

        fields[pane_line_field::FLAGGED] = "";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert!(!pane.flagged, "empty value parses as unflagged");
    }

    #[test]
    fn parse_pane_line_tolerates_missing_flagged_field() {
        // Older-format fixtures stop before the appended flag field;
        // the lenient read defaults to unflagged instead of failing.
        let pane = parse_pane_line(&make_pane_line(&full_fields())).unwrap();
        assert!(!pane.flagged);
    }

    // ─── msg fields ─────────────────────────────────────────────────

    #[test]
    fn parse_pane_line_reads_msg_fields() {
        // A full 40-field line (6 window-level prefix + 34 pane fields):
        // what tmux emits for the current pane_format.
        let mut fields = full_fields();
        fields.resize(pane_line_field::PAIR_WITH + 1, "");
        fields[pane_line_field::MSG_UNREAD] = "2";
        fields[pane_line_field::MSG_QUEUED] = "1";
        fields[pane_line_field::MSG_LAST] = "m9";
        fields[pane_line_field::PAIR_WITH] = "%7";
        let mut segments: Vec<&str> = vec!["main", "@5", "1", "editor", "0", "1"];
        segments.extend(&fields);
        let line = segments.join("|");
        assert_eq!(
            line.split('|').count(),
            40,
            "fixture must be the full 40-field shape"
        );

        let (sessions_map, _) = build_session_hierarchy(&line, None);
        let sessions = finalize_sessions(sessions_map);
        let pane = &sessions[0].windows[0].panes[0];
        assert_eq!(pane.msg_unread, 2);
        assert!(pane.msg_queued);
        assert_eq!(pane.msg_last, "m9");
        assert_eq!(pane.pair_with, "%7");

        // The suffix-only path (parse_pane_line) reads the same fields.
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert_eq!(pane.msg_unread, 2);
        assert_eq!(pane.pair_with, "%7");
    }

    #[test]
    fn parse_pane_line_msg_fields_default_when_missing() {
        // full_fields stops after @pane_pair_with's predecessor fields —
        // msg_queued/msg_last/pair_with are beyond it and read leniently.
        let pane = parse_pane_line(&make_pane_line(&full_fields())).unwrap();
        assert_eq!(pane.msg_unread, 0);
        assert!(!pane.msg_queued);
        assert!(pane.msg_last.is_empty());
        assert!(pane.pair_with.is_empty());
    }

    #[test]
    fn parse_pane_line_msg_unread_tolerates_garbage() {
        // A non-numeric unread count parses as 0 rather than dropping
        // the whole pane.
        let mut fields = full_fields();
        fields.resize(pane_line_field::MSG_UNREAD + 1, "");
        fields[pane_line_field::MSG_UNREAD] = "garbage";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        assert_eq!(pane.msg_unread, 0);
    }

    #[test]
    fn session_min_fields_boundary() {
        // The absolute guard sits at 36: a 35-field line is dropped
        // wholesale, a 36-field line parses (its trailing msg fields
        // read leniently). This is the boundary between "tmux said
        // something" and "the line is garbage".
        let mut fields: Vec<&str> = vec![""; 35];
        fields[0] = "primary";
        fields[1] = "@7";
        fields[9] = "claude";
        fields[14] = "%4";
        let (sessions_map, _) = build_session_hierarchy(&fields.join("|"), None);
        assert!(
            finalize_sessions(sessions_map).is_empty(),
            "35 fields must be rejected"
        );

        let mut fields: Vec<&str> = vec![""; 36];
        fields[0] = "primary";
        fields[1] = "@7";
        fields[9] = "claude";
        fields[14] = "%4";
        let (sessions_map, _) = build_session_hierarchy(&fields.join("|"), None);
        let sessions = finalize_sessions(sessions_map);
        assert_eq!(sessions[0].windows[0].panes[0].pane_id, "%4");
    }

    #[test]
    fn collect_other_panes_carries_flagged() {
        let mut fields = full_fields();
        fields[pane_line_field::PANE_ROLE] = ""; // not the sidebar
        fields[pane_line_field::AGENT] = ""; // @pane_agent unset
        fields[pane_line_field::PANE_CURRENT_COMMAND] = "zsh"; // plain shell
        fields.resize(pane_line_field::FLAGGED + 1, "");
        fields[pane_line_field::FLAGGED] = "1";
        let mut segments: Vec<&str> = vec!["main", "@5", "1", "editor", "0", "1"];
        segments.extend(&fields);
        let line = segments.join("|");

        let panes = collect_other_panes(&line, None);
        assert_eq!(panes.len(), 1);
        assert!(
            panes[0].flagged,
            "the OtherPane copy must carry the flag for the window row"
        );
    }

    #[test]
    fn collect_other_panes_carries_pane_title() {
        let mut fields = full_fields();
        fields[pane_line_field::PANE_ROLE] = ""; // not the sidebar
        fields[pane_line_field::AGENT] = ""; // @pane_agent unset
        fields[pane_line_field::PANE_CURRENT_COMMAND] = "ssh"; // plain ssh card
        fields.resize(pane_line_field::MSG_UNREAD + 1, "");
        fields[pane_line_field::PANE_TITLE] = "✳ remote session";
        let mut segments: Vec<&str> = vec!["main", "@5", "1", "editor", "0", "1"];
        segments.extend(&fields);
        let line = segments.join("|");

        let panes = collect_other_panes(&line, None);
        assert_eq!(panes.len(), 1);
        assert_eq!(
            panes[0].pane_title, "✳ remote session",
            "the OtherPane copy must carry the raw pane title"
        );
    }

    #[test]
    fn parse_pane_line_rejects_sidebar_role() {
        let mut fields = full_fields();
        fields[7] = "sidebar";
        let line = make_pane_line(&fields);
        assert!(
            parse_pane_line(&line).is_none(),
            "sidebar role should be filtered out"
        );
    }

    #[test]
    fn parse_pane_line_rejects_unknown_agent() {
        let mut fields = full_fields();
        fields[3] = ""; // no agent type
        let line = make_pane_line(&fields);
        assert!(
            parse_pane_line(&line).is_none(),
            "empty agent should be rejected"
        );
    }

    #[test]
    fn parse_pane_line_falls_back_to_pane_current_path() {
        let mut fields = full_fields();
        fields[15] = ""; // empty pane_cwd
        let line = make_pane_line(&fields);
        let pane = parse_pane_line(&line).unwrap();
        assert_eq!(
            pane.path, "/home/user/project",
            "should fall back to pane_current_path when pane_cwd is empty"
        );
    }

    #[test]
    fn parse_pane_line_preserves_pipe_in_path() {
        let mut fields = full_fields();
        fields[5] = "/home/user/a\\|b";
        fields[15] = "";
        let line = make_pane_line(&fields);
        let pane = parse_pane_line(&line).unwrap();
        assert_eq!(pane.path, "/home/user/a|b");
    }

    #[test]
    fn split_tmux_fields_unescapes_delimiter() {
        let fields = split_tmux_fields("one|two\\|still-two|three", '|');
        assert_eq!(fields, vec!["one", "two|still-two", "three"]);
    }

    #[test]
    fn parse_pane_line_codex_reads_permission_mode_field() {
        // Codex hooks report the active approval mode in
        // `@pane_permission_mode` like Claude's do (B-26); discarding it
        // made every hook-reported --yolo / full-auto pane lose its badge.
        let mut fields = full_fields();
        fields[3] = "codex";
        fields[6] = "node";
        fields[16] = "auto";
        let line = make_pane_line(&fields);
        let pane = parse_pane_line(&line).unwrap();
        assert_eq!(
            pane.permission_mode,
            PermissionMode::Auto,
            "codex should read permission_mode from the tmux variable"
        );
        // An unset variable still reads Default (the process-scan fallback
        // fills those in later).
        fields[16] = "";
        let line = make_pane_line(&fields);
        let pane = parse_pane_line(&line).unwrap();
        assert_eq!(pane.permission_mode, PermissionMode::Default);
    }

    #[test]
    fn apply_codex_permission_modes_keeps_hook_reported_mode() {
        // The hook-reported mode is authoritative: the process-scan
        // fallback must not override a pane whose
        // `@pane_permission_mode` already says Auto.
        let mut fields = full_fields();
        fields[3] = "codex";
        fields[6] = "node";
        fields[16] = "auto";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        let mut panes = vec![pane];
        // A process whose argv carries --yolo would override the Auto
        // badge with BypassPermissions if the scan ran.
        let snapshot = process_snapshot(
            " 999  12345 node npx codex --dangerously-bypass-approvals-and-sandbox\n",
        );
        apply_codex_permission_modes(&mut panes, &[("%1", 12345)], &snapshot);
        assert_eq!(panes[0].permission_mode, PermissionMode::Auto);
    }

    #[test]
    fn apply_codex_permission_modes_fills_default_panes_from_process_scan() {
        // A Codex pane whose hooks never wrote the variable (Default) is
        // still resolved by the process scan, including through
        // npx/node wrappers (process_matches_agent, not comm basename).
        let mut fields = full_fields();
        fields[3] = "codex";
        fields[6] = "node";
        fields[16] = "";
        let pane = parse_pane_line(&make_pane_line(&fields)).unwrap();
        let mut panes = vec![pane];
        let snapshot = process_snapshot(
            " 999  12345 node npx codex --dangerously-bypass-approvals-and-sandbox\n",
        );
        apply_codex_permission_modes(&mut panes, &[("%1", 12345)], &snapshot);
        assert_eq!(panes[0].permission_mode, PermissionMode::BypassPermissions);
    }

    #[test]
    fn parse_pane_line_rejects_stale_codex_shell_pane() {
        let mut fields = full_fields();
        fields[3] = "codex";
        fields[6] = "zsh";
        let fields = field_strings(&fields);
        // A present snapshot whose tree lacks the agent is the only
        // positive death signal; a missing one must not wipe.
        let snapshot = process_snapshot("12345 1 zsh zsh\n");
        assert!(
            parse_pane_fields_with_processes(&fields, Some(&snapshot)).is_none(),
            "codex metadata on a shell pane should be treated as stale"
        );
    }

    #[test]
    fn parse_pane_line_rejects_stale_codex_shell_pane_with_path_and_args() {
        let mut fields = full_fields();
        fields[3] = "codex";
        fields[6] = "/usr/local/bin/PwSh -l";
        let fields = field_strings(&fields);
        let snapshot = process_snapshot("12345 1 pwsh pwsh -l\n");
        assert!(
            parse_pane_fields_with_processes(&fields, Some(&snapshot)).is_none(),
            "shell detection should handle paths, args, and case differences"
        );
    }

    #[test]
    fn parse_pane_line_does_not_wipe_claude_on_shell_command() {
        // Claude owns its own SessionEnd hook, so Rust must NOT sweep its
        // pane state even when `current_command` is a shell — otherwise
        // we race with the hook and lose legitimate prompt/status.
        let _guard = test_mock::install();
        let pane = "%CLAUDE_SHELL";
        test_mock::set(pane, PANE_AGENT, "claude");
        test_mock::set(pane, PANE_PROMPT, "keep me");
        test_mock::set(pane, PANE_STATUS, "running");

        let mut fields = full_fields();
        fields[pane_line_field::PANE_ID] = pane;
        fields[pane_line_field::AGENT] = "claude";
        fields[pane_line_field::PANE_CURRENT_COMMAND] = "bash";
        let _ = parse_pane_line(&make_pane_line(&fields));

        assert!(test_mock::contains(pane, PANE_AGENT));
        assert!(test_mock::contains(pane, PANE_PROMPT));
        assert_eq!(
            test_mock::get(pane, PANE_PROMPT).as_deref(),
            Some("keep me"),
            "claude prompt must survive — SessionEnd hook is the clear path",
        );
    }

    #[test]
    fn parse_pane_fields_keeps_opencode_shell_pane_when_process_is_alive() {
        let _guard = test_mock::install();
        let pane = "%OPENCODE_LIVE";
        test_mock::set(pane, PANE_AGENT, "opencode");
        test_mock::set(pane, PANE_PROMPT, "keep me");

        let mut fields = full_fields();
        fields[pane_line_field::PANE_ID] = pane;
        fields[pane_line_field::AGENT] = "opencode";
        fields[pane_line_field::PANE_CURRENT_COMMAND] = "fish";
        fields[pane_line_field::PANE_PID] = "100";
        let fields = field_strings(&fields);
        let snapshot = process_snapshot("100 1 fish fish -c opencode\n101 100 opencode opencode\n");

        let pane_info = parse_pane_fields_with_processes(&fields, Some(&snapshot))
            .expect("live OpenCode child process should keep pane visible");

        assert_eq!(pane_info.agent, AgentType::OpenCode);
        assert!(test_mock::contains(pane, PANE_AGENT));
        assert_eq!(
            test_mock::get(pane, PANE_PROMPT).as_deref(),
            Some("keep me"),
            "live OpenCode panes must not be swept just because tmux reports a shell"
        );
    }

    #[test]
    fn parse_pane_fields_keeps_codex_shell_pane_when_process_is_alive() {
        let _guard = test_mock::install();
        let pane = "%CODEX_LIVE";
        test_mock::set(pane, PANE_AGENT, "codex");
        test_mock::set(pane, PANE_PROMPT, "keep me");

        let mut fields = full_fields();
        fields[pane_line_field::PANE_ID] = pane;
        fields[pane_line_field::AGENT] = "codex";
        fields[pane_line_field::PANE_CURRENT_COMMAND] = "zsh";
        fields[pane_line_field::PANE_PID] = "200";
        let fields = field_strings(&fields);
        let snapshot = process_snapshot(
            "200 1 zsh zsh -c codex\n201 200 codex /opt/homebrew/bin/codex --full-auto\n",
        );

        let pane_info = parse_pane_fields_with_processes(&fields, Some(&snapshot))
            .expect("live Codex child process should keep pane visible");

        assert_eq!(pane_info.agent, AgentType::Codex);
        assert!(test_mock::contains(pane, PANE_AGENT));
        assert_eq!(
            test_mock::get(pane, PANE_PROMPT).as_deref(),
            Some("keep me"),
            "live Codex panes must not be swept just because tmux reports a shell"
        );
    }

    #[test]
    fn parse_pane_fields_keeps_stale_pane_when_snapshot_is_missing() {
        // Regression: a failed `ps` scan (None snapshot) is "unknown",
        // not "dead". Forcing `agent_still_alive = false` on a missing
        // snapshot wiped all `@pane_*` options plus the activity log of
        // a live Codex/OpenCode/Hermes pane on a single missed
        // observation; the pane must survive until a real scan says dead.
        let _guard = test_mock::install();
        let pane = "%CODEX_NO_SCAN";
        test_mock::set(pane, PANE_AGENT, "codex");
        test_mock::set(pane, PANE_PROMPT, "keep me");
        let log = crate::activity::log_file_path(pane);
        let _ = std::fs::create_dir_all(log.parent().unwrap());
        std::fs::write(&log, "1234|Bash|pytest\n").unwrap();

        let mut fields = full_fields();
        fields[pane_line_field::PANE_ID] = pane;
        fields[pane_line_field::AGENT] = "codex";
        fields[pane_line_field::PANE_CURRENT_COMMAND] = "zsh";
        let fields = field_strings(&fields);

        let pane_info = parse_pane_fields_with_processes(&fields, None)
            .expect("a missing process snapshot must not wipe the pane");
        assert_eq!(pane_info.agent, AgentType::Codex);
        assert!(test_mock::contains(pane, PANE_AGENT));
        assert_eq!(
            test_mock::get(pane, PANE_PROMPT).as_deref(),
            Some("keep me"),
            "stale-state teardown must wait for a present snapshot, not a failed scan"
        );
        assert!(log.exists(), "activity log must survive a missing snapshot");

        // Cleanup: the log was never removed (that is the point).
        std::fs::remove_file(&log).ok();
    }

    #[test]
    fn parse_pane_line_wipes_stale_state_for_codex_shell_pane() {
        // Codex shares the same shell-fallback sweep path as OpenCode —
        // neither fires a reliable process-exit hook, so the Rust poller
        // must clear @pane_* keys and the activity log when the pane
        // reverts to a shell. Mirrors the OpenCode regression test below.
        let _guard = test_mock::install();
        let pane = "%CODEX_STALE";
        test_mock::set(pane, PANE_AGENT, "codex");
        test_mock::set(pane, PANE_PROMPT, "previous codex prompt");
        test_mock::set(pane, PANE_PROMPT_SOURCE, "user");
        test_mock::set(pane, PANE_STATUS, "waiting");
        test_mock::set(pane, PANE_STARTED_AT, "1700000000");
        test_mock::set(pane, PANE_CWD, "/repo/codex");
        test_mock::set(pane, PANE_WAIT_REASON, "permission");
        let log = crate::activity::log_file_path(pane);
        let _ = std::fs::create_dir_all(log.parent().unwrap());
        std::fs::write(&log, "1234|Bash|pytest\n").unwrap();

        let mut fields = full_fields();
        fields[pane_line_field::PANE_ID] = pane;
        fields[pane_line_field::AGENT] = "codex";
        fields[pane_line_field::PANE_CURRENT_COMMAND] = "zsh";
        let fields = field_strings(&fields);
        let snapshot = process_snapshot("12345 1 zsh zsh\n");

        assert!(parse_pane_fields_with_processes(&fields, Some(&snapshot)).is_none());
        for key in &[
            PANE_AGENT,
            PANE_PROMPT,
            PANE_PROMPT_SOURCE,
            PANE_STATUS,
            PANE_STARTED_AT,
            PANE_CWD,
            PANE_WAIT_REASON,
        ] {
            assert!(
                !test_mock::contains(pane, key),
                "{key} must be cleared when a codex pane falls back to shell"
            );
        }
        assert!(
            !log.exists(),
            "codex activity log must be removed once the agent process is gone"
        );
    }

    #[test]
    fn parse_pane_line_wipes_stale_state_for_opencode_shell_pane() {
        // When an OpenCode pane falls back to the user's shell, the Rust
        // polling side owns teardown because OpenCode has no reliable
        // process-exit hook. The detector must unset every @pane_* key it
        // seeded and remove the activity log so the next launch starts
        // from a clean slate without flashing stale prompt/status.
        let _guard = test_mock::install();
        let pane = "%OPENCODE_STALE";
        test_mock::set(pane, PANE_AGENT, "opencode");
        test_mock::set(pane, PANE_PROMPT, "previous run");
        test_mock::set(pane, PANE_PROMPT_SOURCE, "user");
        test_mock::set(pane, PANE_STATUS, "running");
        test_mock::set(pane, PANE_STARTED_AT, "1700000000");
        test_mock::set(pane, PANE_CWD, "/repo");
        test_mock::set(pane, PANE_SESSION_ID, "ses-1");
        let log = crate::activity::log_file_path(pane);
        let _ = std::fs::create_dir_all(log.parent().unwrap());
        std::fs::write(&log, "1234|Bash|ls\n").unwrap();

        let mut fields = full_fields();
        fields[pane_line_field::PANE_ID] = pane;
        fields[pane_line_field::AGENT] = "opencode";
        fields[pane_line_field::PANE_CURRENT_COMMAND] = "fish";
        let fields = field_strings(&fields);
        let snapshot = process_snapshot("12345 1 fish fish\n");

        assert!(parse_pane_fields_with_processes(&fields, Some(&snapshot)).is_none());
        for key in &[
            PANE_AGENT,
            PANE_PROMPT,
            PANE_PROMPT_SOURCE,
            PANE_STATUS,
            PANE_STARTED_AT,
            PANE_CWD,
            PANE_SESSION_ID,
        ] {
            assert!(
                !test_mock::contains(pane, key),
                "{key} must be cleared after shell fallback sweep"
            );
        }
        assert!(
            !log.exists(),
            "activity log must be removed when the agent process is gone"
        );
    }

    // ─── finalize_sessions ─────────────────────────────────────────

    #[test]
    fn finalize_sessions_drops_windows_with_no_panes() {
        // Regression: build_session_hierarchy() creates a WindowInfo as
        // soon as it sees a tmux row, but parse_pane_line() may then
        // reject every pane in that window (sidebar / shell / unknown).
        // finalize_sessions must filter out the resulting empty windows
        // so downstream code never has to special-case them.
        let mut sessions_map: SessionMap = indexmap::IndexMap::new();
        let entry = sessions_map.entry("main".to_string()).or_default();
        entry.insert(
            "@1".to_string(),
            WindowInfo {
                window_id: "@1".into(),
                window_name: "with-pane".into(),
                window_active: true,
                auto_rename: false,
                panes: vec![PaneInfo {
                    pane_id: "%1".into(),
                    pane_active: true,
                    status: PaneStatus::Running,
                    attention: PaneAttention::None,
                    agent: AgentType::Claude,
                    path: "/repo".into(),
                    launch_cwd: String::new(),
                    current_command: String::new(),
                    prompt: String::new(),
                    prompt_is_response: false,
                    started_at: None,
                    wait_reason: String::new(),
                    permission_mode: PermissionMode::Default,
                    subagents: vec![],
                    pane_pid: None,
                    worktree: WorktreeMetadata::default(),
                    session_id: None,
                    session_name: String::new(),
                    tmux_session: String::new(),
                    window_index: 0,
                    window_name: String::new(),
                    sidebar_spawned: false,
                    bg_shell_cmd: None,
                    bg_shell_pid: None,
                    pane_title: String::new(),
                    flagged: false,
                    msg_unread: 0,
                    msg_queued: false,
                    msg_last: String::new(),
                    pair_with: String::new(),
                }],
            },
        );
        entry.insert(
            "@2".to_string(),
            WindowInfo {
                window_id: "@2".into(),
                window_name: "empty".into(),
                window_active: false,
                auto_rename: false,
                panes: vec![],
            },
        );

        let sessions = finalize_sessions(sessions_map);

        assert_eq!(sessions.len(), 1, "session should survive");
        assert_eq!(
            sessions[0].windows.len(),
            1,
            "empty window must be filtered out"
        );
        assert_eq!(sessions[0].windows[0].window_id, "@1");
    }

    #[test]
    fn finalize_sessions_drops_session_when_all_windows_are_empty() {
        let mut sessions_map: SessionMap = indexmap::IndexMap::new();
        let entry = sessions_map.entry("dead".to_string()).or_default();
        entry.insert(
            "@9".to_string(),
            WindowInfo {
                window_id: "@9".into(),
                window_name: "ghost".into(),
                window_active: false,
                auto_rename: false,
                panes: vec![],
            },
        );

        let sessions = finalize_sessions(sessions_map);

        assert!(sessions.is_empty(), "session with no panes must be dropped");
    }

    // ─── build_session_hierarchy dedup ─────────────────────────────

    /// Construct a minimal valid pane line for `build_session_hierarchy`
    /// with the given session name and pane_pid. All other fields are
    /// empty/defaults — enough to survive parsing as an opencode pane.
    fn make_full_pane_line(session_name: &str, pane_pid: u32) -> String {
        // Field layout (pane_format):
        // 0:session_name|1:window_id|2:window_index|3:window_name|
        // 4:window_active|5:automatic-rename|6:pane_active|7:@pane_status|
        // 8:@pane_attention|9:@pane_agent|10:@pane_name|
        // 11:pane_current_path|12:pane_current_command|13:@pane_role|
        // 14:pane_id|15:@pane_prompt|16:@pane_prompt_source|
        // 17:@pane_started_at|18:@pane_wait_reason|19:pane_pid|
        // 20:@pane_subagents|21:@pane_cwd|22:@pane_permission_mode|
        // 23:@pane_worktree_name|24:@pane_worktree_branch|
        // 25:@pane_session_id|26:@agent-sidebar-spawned|27:@pane_bg_cmd|
        // 28:@pane_session_title|29:@pane_launch_cwd|30:@pane_last_cmd|
        // 31:@pane_last_exit|32:@pane_bg_pid|33:session_attached|
        // 34:#{pane_title}|35:@sidebar_flagged|36:@pane_msg_unread|
        // 37:@pane_msg_queued|38:@pane_msg_last|39:@pane_pair_with
        // 37 total fields (session MIN_FIELDS = 36)
        let mut fields: Vec<&str> = vec![""; 37];
        fields[0] = session_name;
        fields[1] = "@0"; // window_id
        fields[3] = "win"; // window_name
        fields[4] = "1"; // window_active
        fields[9] = "opencode"; // @pane_agent
        fields[11] = "/tmp"; // pane_current_path
        fields[14] = "%0"; // pane_id
        fields[21] = "/tmp"; // @pane_cwd
        let pid_str = pane_pid.to_string();
        fields[19] = &pid_str; // pane_pid
        fields.join("|")
    }

    #[test]
    fn build_session_hierarchy_dedups_nonzero_pane_pid_only() {
        // Two rows with same non-zero pane_pid: only the first is retained.
        let line_a = make_full_pane_line("primary", 42);
        let line_b = make_full_pane_line("grouped", 42);
        // Two more rows with pane_pid = 0: both retained (no dedup on zero).
        let line_c = make_full_pane_line("primary", 0);
        let line_d = make_full_pane_line("grouped", 0);

        let input = format!("{line_a}\n{line_b}\n{line_c}\n{line_d}");
        let (sessions_map, _) = build_session_hierarchy(&input, None);
        let sessions = finalize_sessions(sessions_map);

        // Should produce two sessions: "primary" and "grouped"
        assert_eq!(sessions.len(), 2);

        let primary = sessions
            .iter()
            .find(|s| s.session_name == "primary")
            .unwrap();
        let grouped = sessions
            .iter()
            .find(|s| s.session_name == "grouped")
            .unwrap();

        // primary: non-zero pane (42) + zero pane (0) — both retained
        assert_eq!(
            primary.windows[0].panes.len(),
            2,
            "primary session should have both pane 42 and pane 0"
        );

        // grouped: panes with pane_pid 42 and 42 are duplicates,
        // so 42 is skipped. Only pane 0 is retained (no dedup on zero).
        assert_eq!(
            grouped.windows[0].panes.len(),
            1,
            "grouped session should only have pane 0 (pane 42 was deduped)"
        );
        assert_eq!(
            grouped.windows[0].panes[0].pane_pid,
            Some(0),
            "retained pane should be the zero-pid one"
        );
    }

    // ─── over-short records (newline inside a field) ────────────────

    #[test]
    fn build_session_hierarchy_drops_records_split_by_a_newline_field() {
        // L-tmux-1: `#{q:…}` escapes `|` and quotes but not newlines, so
        // a real newline inside `pane_current_path` splits the record at
        // Rust's `lines()` and both halves fail the field minimum — the
        // pane vanishes from the sidebar. Pinned: the drop is total, and
        // the trace message (below) is what makes it diagnosable.
        let line = make_full_pane_line("primary", 42);
        let mut fields: Vec<String> = line.split('|').map(str::to_string).collect();
        fields[11] = "/tmp/evil\npath".to_string();
        let input = fields.join("|");

        let (sessions_map, _) = build_session_hierarchy(&input, None);
        let sessions = finalize_sessions(sessions_map);
        assert!(
            sessions.is_empty(),
            "a newline inside a field must not fabricate panes"
        );
    }

    #[test]
    fn over_short_record_message_reports_field_counts_and_preview() {
        let message = over_short_record_message("primary|@0|win|1");
        assert!(
            message.starts_with("list-panes: over-short record (4 fields, need "),
            "message must name the field count: {message}"
        );
        assert!(
            message.ends_with(": primary|@0|win|1"),
            "message must carry the record preview: {message}"
        );
        // A long record is preview-truncated.
        let long = "x|".repeat(200);
        let message = over_short_record_message(&long);
        assert!(
            message.chars().count() < 400,
            "preview must be truncated: {}",
            message.chars().count()
        );
    }

    // ─── failure vs zero-panes ──────────────────────────────────────

    #[test]
    fn build_session_hierarchy_records_window_position() {
        // Agent panes carry their tmux session and window index so the
        // rendered rows can order session → window → pane alongside the
        // non-agent rows of the same window.
        let mut fields: Vec<&str> = vec![""; 37];
        fields[0] = "primary";
        fields[1] = "@7"; // window_id
        fields[2] = "3"; // window_index
        fields[9] = "opencode"; // @pane_agent
        fields[11] = "/tmp"; // pane_current_path
        fields[14] = "%4"; // pane_id
        fields[19] = "77"; // pane_pid
        fields[21] = "/tmp"; // @pane_cwd
        let (sessions_map, _) = build_session_hierarchy(&fields.join("|"), None);
        let sessions = finalize_sessions(sessions_map);

        let pane = &sessions[0].windows[0].panes[0];
        assert_eq!(pane.pane_id, "%4");
        assert_eq!(pane.tmux_session, "primary");
        assert_eq!(pane.window_index, 3);
    }

    #[test]
    fn query_sessions_failure_is_not_zero_panes() {
        // A failed `list-panes` call (server restarting, socket hiccup)
        // must surface as `None` so the refresh loop can hold its last
        // known-good snapshot instead of treating it as "no panes exist".
        let _tmux_down = crate::tmux::test_fail_tmux::install();

        assert!(query_session_snapshot("%99").is_none());
    }

    #[test]
    fn build_sessions_from_empty_output_is_success_with_zero_panes() {
        // Empty output from a successful call is the legitimate
        // "tmux answered: zero panes" case and must stay distinguishable
        // from the failure case above.
        let snapshot = build_session_snapshot("", "%99");

        assert!(snapshot.sessions.is_empty());
        assert!(snapshot.process_snapshot.is_none());
        assert!(!snapshot.sidebar_pane_active);
        assert!(!snapshot.sidebar_window_active);
        assert!(snapshot.sidebar_window_panes.is_empty());
        assert!(snapshot.other_panes.is_empty());
    }

    #[test]
    fn snapshot_extracts_sidebar_window_panes() {
        // The sidebar pane (%99, role sidebar) shares @1 with %1 (active,
        // agent pane) and %2 (inactive); @2 belongs to another window and
        // must not leak into the sidebar-window pane list.
        let line = |window: &str,
                    window_active: &str,
                    pane: &str,
                    active: &str,
                    pid: &str,
                    role: &str,
                    path: &str| {
            format!(
                "main|{window}|1|win|{window_active}|1|{active}|running||claude|@pane_name|{path}|zsh|{role}|{pane}|prompt|src|100|wait|{pid}|sub|cwd|default|wt|wtb|sid|0|bg|title|/launch|||||||"
            )
        };
        let output = [
            line("@1", "1", "%99", "1", "11", "sidebar", "/w"),
            line("@1", "1", "%1", "1", "12", "", "/agent"),
            line("@1", "1", "%2", "0", "13", "", "/other"),
            line("@2", "0", "%3", "1", "14", "", "/elsewhere"),
        ]
        .join("\n");

        let snapshot = build_session_snapshot(&output, "%99");

        assert!(snapshot.sidebar_pane_active);
        assert!(snapshot.sidebar_window_active);
        assert_eq!(
            snapshot.sidebar_window_panes,
            vec![
                ("%99".to_string(), true, "/w".to_string()),
                ("%1".to_string(), true, "/agent".to_string()),
                ("%2".to_string(), false, "/other".to_string()),
            ]
        );
    }

    #[test]
    fn sidebar_pane_active_requires_its_window_to_be_current() {
        // `pane_active` is window-scoped and persists: the sidebar pane
        // of a background window still reports active=1 after the user
        // jumped away. The focus claim must additionally require the
        // window to be the session's current one, or the abandoned
        // sidebar keeps rendering its selection background.
        let line = |window: &str,
                    window_active: &str,
                    pane: &str,
                    active: &str,
                    role: &str,
                    path: &str| {
            format!(
                "main|{window}|1|win|{window_active}|1|{active}|running||claude|@pane_name|{path}|zsh|{role}|{pane}|prompt|src|100|wait|{pane}|sub|cwd|default|wt|wtb|sid|0|bg|title|/launch|||||||"
            )
        };

        // The user jumped to another window: the sidebar pane is still its
        // window's last-active pane, but the window is not current.
        let output = [line("@1", "0", "%99", "1", "sidebar", "/w")].join("\n");
        let snapshot = build_session_snapshot(&output, "%99");
        assert!(
            !snapshot.sidebar_pane_active,
            "a background window's sidebar pane is not focused"
        );
        assert!(!snapshot.sidebar_window_active);

        // Back to current: same pane_active, but now the window is the
        // session's active one — the user hopped into the sidebar.
        let output = [line("@1", "1", "%99", "1", "sidebar", "/w")].join("\n");
        let snapshot = build_session_snapshot(&output, "%99");
        assert!(snapshot.sidebar_pane_active);
    }

    #[test]
    fn snapshot_missing_sidebar_pane_yields_empty_window_panes() {
        let line = "main|@1|1|win|1|1|1|running||claude|@pane_name|/agent|zsh||%1|prompt|src|100|wait|12|sub|cwd|default|wt|wtb|sid|0|bg|title|/launch|||||||";
        let snapshot = build_session_snapshot(line, "%99");
        assert!(!snapshot.sidebar_pane_active);
        assert!(!snapshot.sidebar_window_active);
        assert!(snapshot.sidebar_window_panes.is_empty());
        // Session parsing is unaffected by the sidebar lookup.
        assert_eq!(snapshot.sessions.len(), 1);
    }

    #[test]
    fn snapshot_reads_the_sidebar_session_attached_flag() {
        // The attached flag rides the sidebar pane's own line
        // (`session_attached`, the field after `@pane_bg_pid`). A
        // detached session still reports `window_active=1` — the
        // detached focus hole in `mark_focused_pane_seen` is closed by
        // reading this flag alongside it. Over-short legacy lines stay
        // lenient (true): an old format must not read as detached.
        let line = |attached: &str| {
            format!(
                "main|@1|1|win|1|1|1|running||claude|@pane_name|/w|zsh|sidebar|%99|prompt|src|100|wait|11|sub|cwd|default|wt|wtb|sid|0|bg|title|/launch||||{attached}||||||"
            )
        };

        let snapshot = build_session_snapshot(&line("1"), "%99");
        assert!(snapshot.sidebar_session_attached);
        assert!(snapshot.sidebar_window_active);

        let snapshot = build_session_snapshot(&line("0"), "%99");
        assert!(!snapshot.sidebar_session_attached);
        assert!(
            snapshot.sidebar_window_active,
            "detachment does not change the session's current window"
        );

        // Legacy line without the field: lenient default.
        let legacy = "main|@1|1|win|1|1|1|running||claude|@pane_name|/w|zsh|sidebar|%99|prompt|src|100|wait|11|sub|cwd|default|wt|wtb|sid|0|bg|title|/launch|||||||";
        let snapshot = build_session_snapshot(legacy, "%99");
        assert!(snapshot.sidebar_session_attached);
    }

    // ─── collect_other_panes ────────────────────────────────────────

    /// Build a 30-field `list-panes` line for a non-agent pane.
    #[allow(clippy::too_many_arguments)]
    fn other_pane_line(
        window_id: &str,
        window_active: &str,
        pane_id: &str,
        pane_active: &str,
        command: &str,
        path: &str,
    ) -> String {
        format!(
            "main|{window_id}|1|editor|{window_active}|1|{pane_active}|running|||@pane_name|{path}|{command}||{pane_id}|prompt|src|100|wait|12345|sub|cwd|default|wt|wtb|sid|0|bg|title|/launch|||||||"
        )
    }

    #[test]
    fn collect_other_panes_keeps_shell_pane_and_skips_agent() {
        let shell = other_pane_line("@5", "0", "%7", "0", "zsh", "/repo/tests");
        let agent = other_pane_line("@6", "0", "%8", "0", "claude", "/repo");
        let output = format!("{shell}\n{agent}\n");

        let panes = collect_other_panes(&output, None);

        assert_eq!(panes.len(), 1, "only the shell pane is an 'other' pane");
        assert_eq!(panes[0].pane_id, "%7");
        assert_eq!(panes[0].window_id, "@5");
        assert_eq!(panes[0].window_name, "editor");
        assert_eq!(panes[0].command, "zsh");
        assert_eq!(panes[0].path, "/repo/tests");
        assert_eq!(panes[0].pane_pid, Some(12345));
    }

    #[test]
    fn collect_other_panes_dedupes_grouped_session_duplicates() {
        // Audit B-53: grouped sessions (`new-session -t`) list the same
        // pane once per session in `-a` output — same pane, same pid.
        // Keep the first occurrence so the windows section does not
        // duplicate non-agent rows, mirroring the dedup
        // `build_session_hierarchy` applies to the agent hierarchy.
        let shell = other_pane_line("@5", "0", "%7", "0", "zsh", "/repo/tests");
        let twin = format!(
            "work|{}",
            shell.strip_prefix("main|").expect("session prefix")
        );
        let output = format!("{shell}\n{twin}\n");

        let panes = collect_other_panes(&output, None);

        assert_eq!(panes.len(), 1, "the grouped-session twin dedups away");
        assert_eq!(panes[0].session_name, "main", "the first occurrence wins");
    }

    #[test]
    fn collect_other_panes_skips_sidebar_pane() {
        // The sidebar's own pane is excluded by role, but a non-agent
        // sibling in the same window is kept — a window the user jumps
        // into must still list its other panes.
        let sidebar = "main|@5|1|editor|1|1|1|running|||@pane_name|/repo|zsh|sidebar|%9|prompt|src|100|wait|12345|sub|cwd|default|wt|wtb|sid|0|bg|title|/launch|||||||";
        let sibling = other_pane_line("@5", "1", "%7", "1", "zsh", "/repo");

        let panes = collect_other_panes(&format!("{sidebar}\n{sibling}"), None);

        assert_eq!(panes.len(), 1, "sidebar pane must be excluded");
        assert_eq!(panes[0].pane_id, "%7");
    }

    #[test]
    fn collect_other_panes_promotes_script_run_with_snapshot() {
        // The fixture pane runs pid 12345; a script interpreter with a
        // real child beneath it promotes the row to Task at parse time.
        let shell = other_pane_line("@5", "0", "%7", "0", "bash", "/repo/tests");
        let ps_out = "12345 1 bash bash deploy.sh\n12346 12345 sleep sleep 300\n";
        let snapshot = ProcessSnapshot::from_ps_output(ps_out);

        let panes = collect_other_panes(&shell, Some(&snapshot));

        assert_eq!(panes[0].status, WindowStatus::Task);

        // Without tree backing, the same pane classifies as idle shell.
        let panes = collect_other_panes(&shell, None);
        assert_eq!(panes[0].status, WindowStatus::Idle);
    }

    #[test]
    fn collect_other_panes_excludes_unhooked_exe_and_shimmed_agents() {
        // An unhooked macOS `opencode.exe` pane and an unhooked shimmed
        // Hermes (`python3` running `hermes`) pane are promoted to agent rows
        // by `parse_pane_fields_with_processes`, so they must not also appear
        // as non-agent `OtherPane` rows.
        let opencode_exe = other_pane_line("@5", "0", "%10", "0", "opencode.exe", "/repo");
        let hermes_shim = other_pane_line("@5", "1", "%11", "0", "python3", "/repo");
        let regular_python = other_pane_line("@5", "2", "%12", "0", "python3", "/repo");
        // Give `%11` and `%12` distinct PIDs so only `%11` resolves as Hermes.
        let hermes_shim = hermes_shim.replace("|12345|", "|20001|");
        let regular_python = regular_python.replace("|12345|", "|20002|");
        let listing = format!("{opencode_exe}\n{hermes_shim}\n{regular_python}");
        let ps_out = "\
20001 1 zsh -zsh\n\
20010 20001 python3 /opt/hermes/venv/bin/python3 /opt/hermes/venv/bin/hermes\n\
20002 1 zsh -zsh\n\
20020 20002 python3 /usr/bin/python3 server.py\n";
        let snapshot = ProcessSnapshot::from_ps_output(ps_out);

        let others = collect_other_panes(&listing, Some(&snapshot));
        let other_ids: Vec<&str> = others.iter().map(|p| p.pane_id.as_str()).collect();
        assert_eq!(
            other_ids,
            vec!["%12"],
            "unhooked opencode.exe and shimmed hermes must be excluded from other_panes",
        );

        // `pane_output_has_other_panes` must also recognize `.exe`-suffixed
        // agent commands so a server with only `opencode.exe` does not arm
        // an unnecessary `ps` scan.
        assert!(
            !pane_output_has_other_panes(&opencode_exe),
            "opencode.exe must not count as an other-pane",
        );
    }

    // ─── classify_window_status ─────────────────────────────────────

    #[test]
    fn classify_window_status_shell_is_idle() {
        assert_eq!(classify_window_status("zsh"), WindowStatus::Idle);
        assert_eq!(classify_window_status("/bin/bash"), WindowStatus::Idle);
        assert_eq!(classify_window_status("fish -l"), WindowStatus::Idle);
    }

    #[test]
    fn classify_window_status_interactive_is_busy() {
        assert_eq!(classify_window_status("vim"), WindowStatus::Busy);
        assert_eq!(classify_window_status("/usr/bin/nvim"), WindowStatus::Busy);
        assert_eq!(classify_window_status("less"), WindowStatus::Busy);
    }

    #[test]
    fn classify_window_status_program_is_task() {
        assert_eq!(classify_window_status("cargo"), WindowStatus::Task);
        assert_eq!(
            classify_window_status("/usr/local/bin/npm run test"),
            WindowStatus::Task
        );
        assert_eq!(classify_window_status("pytest"), WindowStatus::Task);
    }

    // ─── classify_pane_status ───────────────────────────────────────

    #[test]
    fn classify_pane_status_promotes_script_run_to_task() {
        // `bash deploy.sh` reads as "bash" from the command alone; the
        // non-shell descendant (the script's work) promotes it to Task.
        let snapshot = ProcessSnapshot::from_ps_output(
            "100 1 zsh zsh\n101 100 bash bash deploy.sh\n102 101 sleep sleep 300\n",
        );

        assert_eq!(
            classify_pane_status("bash", Some(100), Some(&snapshot)),
            WindowStatus::Task
        );
    }

    #[test]
    fn classify_pane_status_keeps_idle_shell_idle() {
        let snapshot = ProcessSnapshot::from_ps_output("100 1 zsh zsh\n");

        assert_eq!(
            classify_pane_status("zsh", Some(100), Some(&snapshot)),
            WindowStatus::Idle
        );
    }

    #[test]
    fn classify_pane_status_without_snapshot_stays_idle() {
        // ps failure must degrade to the plain classification, not
        // guesswork.
        assert_eq!(
            classify_pane_status("bash", Some(100), None),
            WindowStatus::Idle
        );
    }

    #[test]
    fn classify_pane_status_leaves_non_shell_foregrounds_alone() {
        let snapshot = ProcessSnapshot::from_ps_output("100 1 zsh zsh\n101 100 vim vim\n");

        assert_eq!(
            classify_pane_status("vim", Some(100), Some(&snapshot)),
            WindowStatus::Busy
        );
    }
}
