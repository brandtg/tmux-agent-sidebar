use std::collections::HashSet;
use std::time::Duration;

use crate::activity::{self, TaskProgress};
use crate::cli::sanitize_tmux_value;
use crate::process::{ProcessSnapshot, command_basename};
use crate::state::pane_runtime::WindowFinished;
use crate::tmux::{
    self, AgentType, PaneAttention, PaneStatus, SessionInfo, TmuxSnapshot, WindowStatus,
};

use super::{AppState, PaneRuntimeMap};

/// Minimum flash duration for finished non-agent task indicators: a
/// tracked task that finished keeps its hollow-triangle flash for this
/// long even while its pane is focused, so the transition is actually
/// visible. Pane-focus ticks consume the flag after this grace —
/// without it, a finish that lands while the user is looking at the
/// pane is erased one second later and the row reads idle with no
/// indication anything happened.
pub(crate) const ATTENTION_MIN_FLASH_SECS: u64 = 5;

/// Minimum observed runtime before a finished non-agent task earns the
/// completion flash. Roughly the time after which the user would have
/// looked away to work on something else — commands quicker than this
/// (`ls`, `git status`, a failed build retry) complete while the user is
/// still looking at the pane, so a flash would be noise for every
/// little command. Observation time only: a task already running when
/// the sidebar starts is timed from the first observation and may
/// undercount, in which case its finish is treated like a quick
/// command and stays silent.
pub(crate) const TASK_MIN_RUN_SECS: u64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskProgressDecision {
    Clear,
    Show,
    Dismiss { total: usize },
    Skip,
}

/// A per-pane task-progress update computed in the first pass of
/// `refresh_task_progress`, applied back to `pane_states` in the second pass.
struct PaneTaskUpdate {
    pane_id: String,
    progress: Option<TaskProgress>,
    dismissed_total: Option<usize>,
    inactive_since: Option<u64>,
    log_mtime: Option<std::time::SystemTime>,
}

pub(crate) fn classify_task_progress(
    progress: &TaskProgress,
    dismissed_total: Option<usize>,
) -> TaskProgressDecision {
    if progress.is_empty() {
        return TaskProgressDecision::Clear;
    }
    if progress.all_completed() {
        if dismissed_total == Some(progress.total()) {
            TaskProgressDecision::Skip
        } else {
            TaskProgressDecision::Dismiss {
                total: progress.total(),
            }
        }
    } else {
        TaskProgressDecision::Show
    }
}

/// Debounce inactive→dismiss transitions to avoid flicker.
///
/// The agent status can briefly drop to idle during normal operation
/// (e.g. when Claude Code processes a system prompt or between tool
/// calls). Without a grace period, the 1-second refresh cycle can catch
/// that transient idle state and immediately hide the task progress bar,
/// causing a visible flicker. Each pane's first inactive tick starts a
/// timer; only after [`INACTIVE_GRACE_SECS`] has elapsed does an
/// unfinished bar get dismissed, and returning to Running/Waiting resets
/// the timer.
///
/// `progress == None` means no cached progress (the empty-log case —
/// identical to what `classify_task_progress` sees for an empty parse).
pub(crate) fn classify_progress_with_grace(
    progress: Option<&TaskProgress>,
    agent_active: bool,
    inactive_since: Option<u64>,
    dismissed_total: Option<usize>,
    now: u64,
) -> TaskProgressDecision {
    const INACTIVE_GRACE_SECS: u64 = 3;

    let grace_active = !agent_active;
    let grace_expired = grace_active
        .then(|| inactive_since.unwrap_or(now))
        .is_some_and(|since| now.saturating_sub(since) >= INACTIVE_GRACE_SECS);
    let empty = progress.is_none_or(|p| p.is_empty());
    if grace_expired && !empty && !progress.is_some_and(|p| p.all_completed()) {
        return TaskProgressDecision::Dismiss {
            total: progress.map(|p| p.total()).unwrap_or(0),
        };
    }
    match progress {
        Some(p) => classify_task_progress(p, dismissed_total),
        None => TaskProgressDecision::Clear,
    }
}

/// The next `inactive_since` stamp for one tick: armed when the agent is
/// idle (first inactive tick starts the clock), cleared when active.
fn grace_inactive_since(agent_active: bool, inactive_since: Option<u64>, now: u64) -> Option<u64> {
    if agent_active {
        None
    } else {
        Some(inactive_since.unwrap_or(now))
    }
}

impl AppState {
    pub(crate) fn refresh_now(&mut self) {
        self.now = crate::time::now_epoch_secs();
    }

    pub fn apply_session_snapshot(
        &mut self,
        sessions: Vec<SessionInfo>,
        other_panes: Vec<crate::tmux::OtherPane>,
        sidebar_window_panes: Vec<(String, bool, String)>,
        fetched_at: std::time::Instant,
    ) {
        // Git info comes exclusively from the resolver worker
        // (`git_info_poll_loop`): the event loop feeds it this snapshot's
        // grouping anchors right after the fold, and the reply lands on
        // `git_info_rx` a tick later. The first frames therefore render
        // `PaneGitInfo::default()` and group per anchor path until the
        // worker's first reply re-keys the groups to repo roots. The
        // startup priming this replaced resolved every distinct pane cwd
        // inline on the render thread — several serial git spawns per
        // path, each up to the 5 s subprocess deadline under a hung repo
        // (observed ~20 s for one FIFO-backed `.git`) — so one stale
        // NFS/autofs cwd among the pane directories froze the first
        // frame for tens of seconds (audit 2026-11-25 H-state-1).
        self.repo_groups = match self.global.group_by {
            crate::state::GroupBy::Repo => {
                crate::group::group_panes_by_repo(&sessions, &self.git_info_cache)
            }
            crate::state::GroupBy::Session => crate::group::group_panes_by_session(
                &sessions,
                &other_panes,
                &self.git_info_cache,
                self.global.show_windows,
            ),
        };
        self.other_windows = match self.global.group_by {
            crate::state::GroupBy::Repo => {
                crate::group::group_other_windows_by_repo(&other_panes, &self.git_info_cache)
            }
            crate::state::GroupBy::Session => {
                crate::group::group_other_windows_by_session(&other_panes, &self.git_info_cache)
            }
        };
        self.update_attention_stamps();
        self.refresh_window_tasks(&other_panes);
        self.prune_pane_states_to_current_panes();
        // Session names before the target rebuild: the fresh parse
        // carries an empty `session_name` on every pane, and the
        // rebuild's `/` search matching includes that field — building
        // the targets first let a search matching a polled session
        // title omit rows the renderer still drew, desynchronizing
        // `pane_row_targets` from the rendered rows for a tick
        // (audit B-14: Enter/clicks/jumps then acted on the wrong pane
        // or nothing at all).
        self.refresh_session_names();
        self.rebuild_row_targets();
        // Shared-state owner: persist a stale repo-filter reset the
        // rebuild recorded locally (audit 2026-11-21 F-2).
        self.global.flush_pending_repo_filter_reset();
        self.find_focused_pane_from(&sidebar_window_panes, fetched_at);
        self.mark_active_window_panes_seen();
        // Proxy focus reads the snapshot that just landed. A listing
        // captured before an optimistic focus write is stale by
        // definition — recomputing the proxy from it would flash the
        // active indicator straight back to the row the user jumped
        // away from (audit B-31), the same contract `find_focused_pane_from`
        // applies to `focused_pane_id`.
        let focus_stale = self
            .focus_state
            .focus_written_at
            .is_some_and(|written_at| fetched_at < written_at);
        if !focus_stale {
            let own_session =
                sidebar_own_session_name(&sessions, &self.tmux_pane, &sidebar_window_panes);
            self.resolve_proxy_focus(own_session.as_deref());
        }
        self.window_has_no_other_panes =
            !self.popup_mode && window_has_only_own_pane(&sidebar_window_panes, &self.tmux_pane);
        self.track_own_pane_cwd(&sidebar_window_panes);
    }

    /// Resolve and record the directory the TUI's own pane should report
    /// as its working directory, so the sidebar pane never drives the tmux
    /// window's auto-generated name. Pure: the host side effect lives in
    /// [`Self::apply_own_pane_cwd`], called by the app layer after each
    /// applied snapshot.
    ///
    /// tmux's `automatic-rename` derives the window name from the *active*
    /// pane — with the common `#{b:pane_current_path}` rename format, from
    /// the active pane's directory. The sidebar pane is a full pane of the
    /// window, so the moment the user focuses it (scrolling, clicking), the
    /// window is renamed after the sidebar pane's own directory: the
    /// directory the `toggle` keybinding happened to capture at open time,
    /// which drifts from the window's real work the moment any pane cds.
    /// The window title then reads as a directory nobody is working in.
    ///
    /// The fix mirrors the real panes: a pane's reported
    /// `pane_current_path` is the foreground process's cwd (tmux 3.8 does
    /// not honor OSC 7), so chdir-ing this process to the window's real
    /// pane directory makes the sidebar pane report — and therefore
    /// auto-name after — exactly what the window's real panes report.
    /// Focusing the sidebar then renames the window to the same directory
    /// the last real pane produced: as if the sidebar pane were not there.
    ///
    /// Target selection ([`own_pane_cwd_target`]): the currently active
    /// real pane's path wins (that pane is what the window name is already
    /// derived from); with none active, the last recorded path is kept —
    /// the window name must not swing to some other pane's directory just
    /// because the user stepped into the sidebar. The first real pane's
    /// path seeds the mirror before any real pane has been seen active.
    /// Popup mode records nothing: a popup has no pane, so there is no
    /// window name to protect and the pinned `TMUX_PANE` belongs to a
    /// real pane.
    fn track_own_pane_cwd(&mut self, panes: &[(String, bool, String)]) {
        if self.popup_mode {
            return;
        }
        let target = if let Some(path) = own_pane_cwd_target(panes, &self.tmux_pane) {
            // A real pane is active: follow it — that pane is what the
            // window's auto-name is already derived from, so mirroring it
            // keeps the name identical when the user steps into the
            // sidebar.
            path.to_string()
        } else {
            // Nothing active (the user is in the sidebar, or every
            // sibling just closed): hold the last recorded directory
            // rather than swinging to an arbitrary sibling, seeding from
            // the window's first real pane before any real pane has been
            // seen active.
            match self
                .own_pane_cwd
                .as_deref()
                .or_else(|| own_pane_cwd_seed(panes, &self.tmux_pane))
            {
                Some(path) => path.to_string(),
                None => return,
            }
        };
        self.own_pane_cwd = Some(target);
    }

    /// Chdir the TUI process to the directory recorded by
    /// [`Self::track_own_pane_cwd`] — the host half of the own-pane cwd
    /// mirror. Kept out of the snapshot apply so tests can exercise the
    /// resolution logic without mutating the process-wide working
    /// directory; called by the app layer after each applied snapshot.
    /// Re-applying the same target every tick is a no-op syscall and
    /// keeps the mirror idempotent. The TUI spawns every child with
    /// explicit absolute paths, so nothing else depends on this cwd.
    pub(crate) fn apply_own_pane_cwd(&self) {
        if let Some(target) = self.own_pane_cwd.as_deref()
            && std::env::set_current_dir(target).is_err()
        {
            // Directory vanished (worktree removed, unmounted): the
            // process keeps its previous cwd and the failure is logged;
            // the target is retried on the next tick, and a pane sitting
            // in a recreated directory self-heals.
            crate::debug::log(&format!("own-pane cwd sync to {target} failed"));
        }
    }

    /// Same "seen" contract as [`Self::mark_focused_pane_seen`], extended
    /// to non-agent window panes: a tracked finished task waits for the
    /// user's eye and is dropped once its pane has focus — but not before
    /// the minimum-flash grace ([`ATTENTION_MIN_FLASH_SECS`]), so the
    /// flash is actually rendered when the task ends under the user's
    /// gaze. Goes through the resolved seen-pane id like the agent
    /// path — that id is plain `pane_active` from tmux, so a window pane
    /// the user jumped to clears here too.
    ///
    /// The double guard at the top is what keeps the per-tick path
    /// spawn-free for plain shells (audit B-16): with no tracked finish
    /// *and* no attention flag there is nothing to consume, and without
    /// the early return every focused shell/editor paid up to three
    /// synchronous `tmux set -pu` spawns per tick (the two call sites in
    /// [`Self::mark_active_window_panes_seen`] plus
    /// [`Self::mark_focused_pane_seen`]). It also dampens the
    /// multi-sidebar flash race: a sidebar whose `window_finished` is
    /// `None` for a pane its process never tracked now only unsets when
    /// its own snapshot still shows the flag set, instead of blindly
    /// re-unsetting a flag another sidebar had just set and cancelling
    /// its 5s grace in under a second.
    fn mark_window_finished_seen(&mut self, pane_id: &str) {
        let Some(attention) = self
            .other_windows
            .values()
            .flatten()
            .find(|w| w.pane_id == pane_id)
            .map(|w| w.attention)
        else {
            return; // not a non-agent window pane: nothing to consume
        };
        let has_finished = self
            .pane_states
            .get(pane_id)
            .is_some_and(|runtime| runtime.window_finished.is_some());
        if attention == PaneAttention::None && !has_finished {
            return;
        }
        let now = self.now;
        if let Some(runtime) = self.pane_states.get_mut(pane_id) {
            let fresh = runtime.window_finished.as_ref().is_some_and(|finished| {
                now.saturating_sub(finished.finished_at) < ATTENTION_MIN_FLASH_SECS
            });
            if !fresh {
                runtime.window_finished = None;
                tmux::unset_pane_option(pane_id, tmux::PANE_ATTENTION);
                // Mirror the agent path's in-memory clear: without it the
                // row_collector still renders the row as Done and
                // jump_to_next_attention can select the already-consumed
                // row for one snapshot round-trip (audit 2026-11-19 A4).
                if let Some(window) = self
                    .other_windows
                    .values_mut()
                    .flat_map(|windows| windows.iter_mut())
                    .find(|w| w.pane_id == pane_id)
                {
                    window.attention = crate::tmux::PaneAttention::None;
                }
            }
        }
    }

    /// Check all window panes and consume the finished flag for any pane
    /// that currently holds user focus (`session_attached && window_active && pane_active`),
    /// subject to the minimum-flash grace ([`ATTENTION_MIN_FLASH_SECS`]).
    ///
    /// Unlike agent panes (which share the window with their sidebar),
    /// a window pane may live in another window or session. A sidebar
    /// observes all panes across all windows via `list-panes -a`, so
    /// it can tell when any window pane is currently active on screen.
    pub(crate) fn mark_active_window_panes_seen(&mut self) {
        let mut focused_ids: Vec<String> = self
            .other_windows
            .values()
            .flat_map(|windows| windows.iter())
            .filter(|w| w.session_attached && w.window_active && w.pane_active)
            .map(|w| w.pane_id.clone())
            .collect();

        let seen_pane_id = if self.popup_mode {
            Some(self.tmux_pane.clone())
        } else if self.focus_state.window_active && !self.focus_state.sidebar_focused {
            self.focus_state.focused_pane_id.clone()
        } else {
            None
        };
        // The seen-pane fallback usually duplicates the loop above (the
        // focused pane is one of the window panes already collected);
        // consume each pane at most once per tick (audit B-16).
        if let Some(pane_id) = seen_pane_id
            && !focused_ids.contains(&pane_id)
        {
            focused_ids.push(pane_id);
        }
        for pane_id in focused_ids {
            self.mark_window_finished_seen(&pane_id);
        }
    }

    /// Per-tick tracking of non-agent foreground tasks. While a
    /// Task-classified command runs, its basename is remembered; when the
    /// pane drops back to a shell while the task is armed, the task is
    /// confirmed finished, so the row can flash for attention — magenta
    /// (the process pulse) for exit 0 (or an unknown exit), red for a
    /// non-zero code. Two guards keep the flash high-signal:
    ///
    /// - [`TASK_MIN_RUN_SECS`]: quick commands complete while the user
    ///   is still looking at the pane and end silently;
    /// - `@pane_last_cmd`/`@pane_last_exit` (optional shell-integration
    ///   snippet): whenever integration data is present, the
    ///   confirmation requires the recorded command to match the tracked
    ///   one, skipping the one-frame shell gaps inside `a && b` chains.
    ///   Panes without the snippet confirm on the transition itself, and
    ///   their exit code is unknown (treated as success).
    ///
    /// The tracked status is the parse-time [`WindowStatus`], which is
    /// process-tree backed: a script run (`bash deploy.sh`) reads as its
    /// interpreter but arrives pre-promoted to `Task` when the pane's
    /// tree shows non-shell work. Such a task arms under the
    /// interpreter's name (`bash`), so the integration confirm also
    /// accepts a non-shell recorded command — preexec captured the typed
    /// line (`deploy.sh`), which is the script itself mid-run.
    fn refresh_window_tasks(&mut self, other_panes: &[crate::tmux::OtherPane]) {
        for pane in other_panes {
            let pane_id = pane.pane_id.clone();
            let prior_task = self
                .pane_state(&pane_id)
                .and_then(|s| s.window_task_command.clone());
            let prior_since = self.pane_state(&pane_id).and_then(|s| s.window_task_since);
            let prior_finished = self
                .pane_state(&pane_id)
                .and_then(|s| s.window_finished.clone());

            let (task_command, task_since, finished) = match pane.status {
                WindowStatus::Task => {
                    let base = match &pane.command_args {
                        Some(args) if !args.is_empty() => format!("{} {args}", pane.command),
                        _ => command_basename(&pane.command).to_string(),
                    };
                    let prior = prior_task.as_deref();
                    if prior_finished.is_some() || prior != Some(base.as_str()) {
                        if prior_finished.is_some() {
                            tmux::unset_pane_option(&pane_id, tmux::PANE_ATTENTION);
                        }
                        (Some(base), Some(self.now), None)
                    } else {
                        (prior_task, prior_since, None)
                    }
                }
                WindowStatus::Idle | WindowStatus::Busy => match prior_task {
                    None => {
                        // If tmux says @pane_attention is unset on this window pane,
                        // another sidebar (or earlier focus check) has already consumed
                        // the finish flag. Clear any retained finish state.
                        if prior_finished.is_some() && pane.attention == PaneAttention::None {
                            (None, None, None)
                        } else {
                            (None, None, prior_finished)
                        }
                    }
                    Some(task) => {
                        let integration_active =
                            pane.last_cmd.is_some() || pane.last_exit.is_some();
                        let confirmed = if integration_active {
                            match pane.last_cmd.as_deref() {
                                Some(last) if last == task.as_str() || task.starts_with(last) => {
                                    true
                                }
                                // A script task tracks under the interpreter
                                // name (`bash`); preexec recorded the typed
                                // line, so any non-shell last command is the
                                // script mid-run, not a chain gap.
                                Some(last) => {
                                    let task_base = task.split_whitespace().next().unwrap_or(&task);
                                    crate::tmux::is_shell_basename(task_base)
                                        && !crate::tmux::is_shell_basename(last)
                                }
                                None => false,
                            }
                        } else {
                            true
                        };
                        let ran_long_enough = prior_since.is_some_and(|since| {
                            self.now.saturating_sub(since) >= TASK_MIN_RUN_SECS
                        });
                        if confirmed && ran_long_enough {
                            tmux::set_pane_option(&pane_id, tmux::PANE_ATTENTION, "done");
                            (
                                None,
                                None,
                                Some(WindowFinished {
                                    command: task,
                                    exit_code: pane.last_exit,
                                    finished_at: self.now,
                                }),
                            )
                        } else if confirmed {
                            // A quick command finished while the user was
                            // still looking at the pane — no flash is
                            // warranted, so the task ends silently and
                            // the row drops back to its plain status.
                            (None, None, None)
                        } else {
                            // The last recorded command is not the tracked
                            // task: a chained command's preexec fired between
                            // the two polls. Drop the stale tracking; a later
                            // poll catches the real completion (or the user's
                            // next task re-arms).
                            (None, None, None)
                        }
                    }
                },
            };

            if task_command
                == self
                    .pane_state(&pane_id)
                    .and_then(|s| s.window_task_command.clone())
                && task_since == self.pane_state(&pane_id).and_then(|s| s.window_task_since)
                && finished
                    == self
                        .pane_state(&pane_id)
                        .and_then(|s| s.window_finished.clone())
            {
                continue;
            }
            let runtime = self.pane_state_mut(&pane_id);
            runtime.window_task_command = task_command;
            runtime.window_task_since = task_since;
            runtime.window_finished = finished;
        }
    }

    /// Stamp when each agent pane's current attention flag was first
    /// observed, so [`Self::mark_focused_pane_seen`] can tell a fresh
    /// "done and unseen" pulse from one that has been on screen long
    /// enough to have been seen. Runs every snapshot, ahead of the
    /// seen-tick: the stamp must exist even on the first tick after the
    /// hook lands, and observation time (like
    /// [`Self::window_task_since`]) undercounts when the flag predates
    /// the sidebar — a stale flag is treated as always-eligible.
    /// Only `Done` is stamped: `Notification` (permission / question
    /// prompts) must surface immediately and clears on focus as before.
    fn update_attention_stamps(&mut self) {
        let now = self.now;
        let transitions: Vec<(String, PaneAttention)> = self
            .repo_groups
            .iter()
            .flat_map(|g| g.panes.iter())
            .map(|(pane, _)| (pane.pane_id.clone(), pane.attention))
            .collect();
        for (pane_id, attention) in transitions {
            let runtime = self.pane_state_mut(&pane_id);
            match attention {
                PaneAttention::Done if runtime.attention_since.is_none() => {
                    runtime.attention_since = Some(now);
                }
                PaneAttention::None => runtime.attention_since = None,
                _ => {}
            }
        }
    }

    /// Focus counts as "seen": when the user is looking at an agent
    /// pane, drop its `@pane_attention` flag (a pending notification or
    /// an unseen finished turn) so the indicator only survives while the
    /// output is genuinely unread. Skipped while the sidebar itself
    /// holds focus — reading the list is not reading the output — and
    /// the previously focused pane id is then stale by design. Also
    /// skipped while the sidebar's window is not the session's active
    /// window: `find_active_pane` resolves within the sidebar's own
    /// window, whose `pane_active` marker survives after the user moves
    /// elsewhere, so consuming the flag then would swallow notifications
    /// for a pane the user never looked at.
    ///
    /// Detachment is the same class of stale marker: `window_active` is
    /// session-scoped and survives a detached client, so "the sidebar's
    /// window is the session's current one" is true while no client
    /// exists at all. The `session_attached` flag closes that hole —
    /// without it, a finished turn's done flag was consumed by the 5s
    /// grace while the user was away (reproduced 2026-12-09: hook fires
    /// with zero clients attached, flag eaten ~6s later), and the user
    /// came back to a gray idle row instead of the unseen-finish pulse.
    /// Mirrors the `session_attached` filter
    /// `mark_active_window_panes_seen` already applies to window panes.
    ///
    /// `Done` additionally honors [`ATTENTION_MIN_FLASH_SECS`]: a turn
    /// that finishes while its pane holds the (stale-surviving)
    /// `pane_active` marker was previously consumed within one tick and
    /// its row snapped to idle with never a visible pulse. The stamp
    /// comes from [`Self::update_attention_stamps`]; once the grace has
    /// elapsed a focused pane still consumes the flag, and flags observed
    /// before the sidebar started are aged (stamp set on first sight) so
    /// they clear immediately.
    pub fn mark_focused_pane_seen(&mut self, sidebar_window_active: bool, session_attached: bool) {
        if !sidebar_window_active || !session_attached {
            return;
        }
        // Popup mode pins `TMUX_PANE` to the window's active pane and
        // forces `sidebar_focused` true (the popup holds keyboard focus),
        // so the split-mode focus resolution below would always skip and
        // attention flags would never be consumed — the ring would keep
        // flashing no matter how long the user works in the agent pane.
        // The pinned pane is still "where the user is": treat it as the
        // seen pane, with the same grace rules as a focused split pane.
        let seen_pane_id = if self.popup_mode {
            Some(self.tmux_pane.clone())
        } else {
            if self.focus_state.sidebar_focused {
                return;
            }
            self.focus_state.focused_pane_id.clone()
        };
        let Some(pane_id) = seen_pane_id else {
            return;
        };
        self.mark_window_finished_seen(&pane_id);
        let Some(pane) = self.pane_by_id(&pane_id) else {
            return;
        };
        let pane_unread = pane.msg_unread;
        let pane_attention = pane.attention;
        // Unread inter-agent messages clear on the same focus event as
        // the attention flag — the user is looking at the pane, which is
        // the read receipt. Independent of the attention early-return
        // below: a delivered message leaves the pane Idle with attention
        // None, and the badge must still clear.
        if pane_unread > 0 {
            tmux::apply_pane_options(
                &pane_id,
                &[tmux::PaneOptionWrite::Unset {
                    key: tmux::PANE_MSG_UNREAD,
                }],
            );
            if let Some(pane) = self
                .repo_groups
                .iter_mut()
                .flat_map(|g| g.panes.iter_mut())
                .map(|(pane, _)| pane)
                .find(|pane| pane.pane_id == pane_id)
            {
                pane.msg_unread = 0;
            }
            // Benign race: a courier delivery landing in the same
            // instant re-bumps @pane_msg_unread, and this unset clobbers
            // the increment — the badge undercounts by one until the
            // next delivery. Acceptable by design: the user is focused
            // on the pane, which is exactly the "seen" condition the
            // count exists to measure.
        }
        if pane_attention == PaneAttention::None {
            return;
        }
        if pane_attention == PaneAttention::Done {
            let now = self.now;
            let stamped = self
                .pane_states
                .get(&pane_id)
                .and_then(|state| state.attention_since);
            let fresh =
                stamped.is_some_and(|since| now.saturating_sub(since) < ATTENTION_MIN_FLASH_SECS);
            if fresh {
                return;
            }
        }
        tmux::unset_pane_option(&pane_id, tmux::PANE_ATTENTION);
        if let Some(pane) = self
            .repo_groups
            .iter_mut()
            .flat_map(|g| g.panes.iter_mut())
            .map(|(pane, _)| pane)
            .find(|pane| pane.pane_id == pane_id)
        {
            pane.attention = PaneAttention::None;
        }
    }

    fn clear_dead_agent_metadata(pane_id: &str) {
        // One batched tmux client for the whole teardown: the old loop
        // paid one spawn per key — 16 serial round trips on the render
        // thread per confirmed-dead pane (audit B-22). The key set is
        // the canonical `AGENT_PANE_META_KEYS`, which also covers the
        // session title, background-shell pid, pending-event markers,
        // and notification dedup stamps the old list leaked — a leaked
        // `@pane_session_title` permanently masked future titles and a
        // leaked `@pane_bg_pid` broke `discover_bg_shells` for the next
        // agent session in the same pane.
        //
        // The partner id must be read before this pane's own options
        // are unset — the dead pane's `@pane_pair_with` is the only
        // place it is recorded.
        let partner = tmux::get_pane_option_value(pane_id, tmux::PANE_PAIR_WITH);
        let writes: Vec<tmux::PaneOptionWrite> = tmux::AGENT_PANE_META_KEYS
            .iter()
            .map(|key| tmux::PaneOptionWrite::Unset { key })
            .collect();
        tmux::apply_pane_options(pane_id, &writes);

        let _ = std::fs::remove_file(activity::log_file_path(pane_id));
        // The mailbox dies with the pane too: messages to an agent that
        // is gone are dead, and a stale file would keep surfacing in
        // `msg list` and the inbox popup.
        let _ = std::fs::remove_file(crate::msg::mailbox_path_in(
            &crate::paths::runtime_dir(),
            pane_id,
        ));
        // Best-effort partner clear: the surviving side must not keep a
        // pair glyph pointing at a dead pane. Empty/unset reads as
        // unpaired; a failed write to an already-gone partner is fine.
        if !partner.trim().is_empty() {
            tmux::apply_pane_options(
                partner.trim(),
                &[
                    tmux::PaneOptionWrite::Unset {
                        key: tmux::PANE_PAIR_WITH,
                    },
                    tmux::PaneOptionWrite::Unset {
                        key: tmux::PANE_PAIR_THREAD,
                    },
                ],
            );
        }
    }

    fn refresh_activity_data(&mut self) {
        self.refresh_task_progress();
    }

    /// Fast refresh: tmux state + activity log (called synchronously at
    /// startup and on the explicit `s` regroup; the per-tick path fetches
    /// on the snapshot worker instead). Returns whether the sidebar's
    /// window is the active tmux window.
    ///
    /// Costs exactly one tmux spawn (`list-panes -a`): the sidebar's own
    /// focus flags and its window's pane list — historically two extra
    /// spawns — are extracted from the same output. Git resolution and the
    /// periodic ps/lsof scan run on worker threads; see `app/workers.rs`.
    pub fn refresh(&mut self) -> bool {
        self.refresh_now();
        // The TODO list is shared through a file, not tmux: reload when
        // another sidebar instance changed it (one stat per tick).
        self.todos
            .refresh_if_changed(self.global.todo_hide_completed);
        // Stamped before the spawn — same contract as the worker's
        // `fetched_at` (see [`Self::apply_snapshot`]).
        let fetched_at = std::time::Instant::now();
        let Some(snapshot) = tmux::query_session_snapshot(&self.tmux_pane) else {
            // A failed `list-panes` call is not evidence that no panes
            // exist. Applying an empty snapshot here would prune every
            // pane's runtime state, and `rebuild_row_targets` would reset
            // the repo filter to All and persist that reset in a tmux
            // global option — surviving restarts and propagating to every
            // sidebar instance. Hold the last known-good snapshot instead
            // and retry on the next tick.
            return self.focus_state.window_active;
        };
        let window_active = self.apply_snapshot(snapshot, fetched_at);
        // The project checklist rides the startup path too, resolved
        // against the just-applied snapshot so the first frame already
        // shows the focused project's file.
        let project_dir = self.resolve_project_dir();
        self.project_todos
            .refresh(project_dir, self.global.todo_hide_completed);
        window_active
    }

    /// The apply half of [`Self::refresh`] for the async snapshot worker:
    /// fold an already-fetched `list-panes -a` listing — and its worker-side
    /// process snapshot — into state. The spawns run off the render thread
    /// (a keystroke must never queue behind a subprocess, and the `ps` scan
    /// blocked input for tens of ms on every apply before it moved into the
    /// worker); the remaining parse is string work, safe to run where
    /// `AppState` lives. Returns whether the sidebar's window is the active
    /// tmux window.
    pub(crate) fn apply_session_refresh(
        &mut self,
        all_panes_output: &str,
        process_snapshot: Option<ProcessSnapshot>,
        fetched_at: std::time::Instant,
    ) -> bool {
        let snapshot =
            tmux::build_session_snapshot_with(all_panes_output, &self.tmux_pane, process_snapshot);
        self.apply_snapshot(snapshot, fetched_at)
    }

    /// Fold a parsed snapshot into state; the shared tail of
    /// [`Self::refresh`] and [`Self::apply_session_refresh`].
    ///
    /// `fetched_at` is when the listing was captured. Focus state is
    /// written optimistically by the input path (a jump names its target
    /// and drops the sidebar-focus flag the same frame); a listing that
    /// was captured *before* that write is stale by definition and must
    /// not touch focus state — otherwise the pre-jump world (the old
    /// active pane, the sidebar still focused) replays for one snapshot
    /// round-trip and the selection highlight visibly jumps back to the
    /// row the user just left.
    fn apply_snapshot(&mut self, snapshot: TmuxSnapshot, fetched_at: std::time::Instant) -> bool {
        // Inside a popup `TMUX_PANE` is the window's active pane at
        // popup-open time, not the sidebar itself, and the popup always
        // holds keyboard focus while open — so the snapshot's focus
        // report is not meaningful here. Reporting inactive would trip
        // the per-tick global-option reload in the event loop after two
        // ticks, so both are forced true in popup mode.
        let focus_stale = self
            .focus_state
            .focus_written_at
            .is_some_and(|written_at| fetched_at < written_at);
        if self.popup_mode {
            self.focus_state.sidebar_focused = true;
            self.focus_state.window_active = true;
        } else if !focus_stale {
            self.focus_state.sidebar_focused = snapshot.sidebar_pane_active;
            self.focus_state.window_active = snapshot.sidebar_window_active;
        }
        let window_active = self.focus_state.window_active;
        let session_attached = snapshot.sidebar_session_attached;
        let TmuxSnapshot {
            mut sessions,
            other_panes,
            mut process_snapshot,
            sidebar_window_panes,
            ..
        } = snapshot;
        self.sweep_dead_bg_shells_if_due(&mut sessions, &mut process_snapshot);
        self.queue_port_scan_if_due(&sessions, &other_panes);
        self.queue_approval_scan_if_due(&sessions);
        self.queue_courier_drain_if_due(&sessions);
        // Chyron diff: capture the pre-refresh pane conditions and
        // compare them against the fresh parse before either side is
        // consumed — `repo_groups` (the old state) is replaced inside
        // `apply_session_snapshot`, and `sessions` is moved into it.
        let chyron_old = self.chyron_baseline();
        self.observe_chyron_transitions(&chyron_old, &sessions);
        self.apply_session_snapshot(sessions, other_panes, sidebar_window_panes, fetched_at);
        self.mark_focused_pane_seen(window_active, session_attached);
        // `apply_session_snapshot` rebuilds `repo_groups` from a fresh tmux
        // query, and every freshly parsed `PaneInfo` carries an empty
        // `session_name`. Guarding the re-application on a change flag
        // therefore labelled each pane for exactly one frame and lost the
        // label on the next tick -- the optimisation was protecting state
        // the rebuild had already destroyed. The lookup is a pure in-memory
        // `HashMap` hit (the filesystem scan lives in `session_poll_loop`),
        // so re-apply unconditionally.
        self.refresh_session_names();
        self.refresh_activity_data();
        window_active
    }

    /// Apply the current `session_id → name` map to each pane so the
    /// sidebar can render session labels (Claude `/rename`, Hermes
    /// auto-titles). The map itself is refreshed off-thread by
    /// `session_poll_loop` in `main.rs`; this function only consumes the
    /// cached snapshot.
    ///
    /// A pane whose `session_name` is already non-empty carries a
    /// hook-provided title (`@pane_session_title`, e.g. opencode) that
    /// the tmux parse filled in; it outranks the map, so it is left
    /// untouched.
    fn refresh_session_names(&mut self) {
        let worktree_titles = self.global.worktree_titles;
        for group in &mut self.repo_groups {
            for (pane, _) in &mut group.panes {
                if !pane.session_name.is_empty() {
                    continue;
                }
                let name = pane
                    .session_id
                    .as_ref()
                    .filter(|sid| !(worktree_titles && self.sessions.derived.contains(*sid)))
                    .and_then(|sid| self.sessions.names.get(sid));
                if let Some(name) = name {
                    pane.session_name.clone_from(name);
                } else if worktree_titles && !pane.worktree.name.is_empty() {
                    pane.session_name.clone_from(&pane.worktree.name);
                } else {
                    pane.session_name.clear();
                }
            }
        }
    }

    /// Due-check for the periodic ps/lsof scan. The scan itself no longer
    /// runs here — it used to stall the render thread for up to the
    /// subprocess timeout every 10 seconds. Instead the scan targets are
    /// stashed in `pending_port_scan`; the event loop hands them to the
    /// port-scan worker and results come back through
    /// [`AppState::apply_process_snapshot`].
    pub(crate) fn queue_port_scan_if_due(
        &mut self,
        sessions: &[SessionInfo],
        other_panes: &[crate::tmux::OtherPane],
    ) {
        const PORT_REFRESH_INTERVAL: Duration = Duration::from_secs(10);

        if self.timers.port_scan_initialized
            && self.timers.last_port_refresh.elapsed() < PORT_REFRESH_INTERVAL
        {
            return;
        }
        self.timers.port_scan_initialized = true;
        self.timers.last_port_refresh = std::time::Instant::now();
        // Pane pid is None only in degenerate cases (pid parse failure).
        // Such panes are still queued so the scan reports them as missed,
        // matching the old inline scanner where they could never appear in
        // the live set and decayed through the dead-scan streak.
        let mut targets: Vec<crate::port::PaneScanTarget> = sessions
            .iter()
            .flat_map(|session| session.windows.iter())
            .flat_map(|window| window.panes.iter())
            .map(|pane| crate::port::PaneScanTarget {
                pane_id: pane.pane_id.clone(),
                pane_pid: pane.pane_pid,
                agent: pane.agent.clone(),
                kind: crate::port::PaneKind::Agent,
            })
            .collect();
        // Non-agent window panes are scanned too so their listening ports
        // and foreground command show up. They are marked `Window` so the
        // dead-scan sweep never tears them down. Built from the fresh
        // parse in hand — `self.other_windows` is the previous snapshot
        // at this point (it is replaced further down), so a just-appeared
        // pane was invisible to the scan for a full interval and a
        // just-died one got a pointless target (audit 2026-11-19 A5).
        for pane in other_panes {
            targets.push(crate::port::PaneScanTarget {
                pane_id: pane.pane_id.clone(),
                pane_pid: pane.pane_pid,
                agent: crate::tmux::AgentType::Unknown,
                kind: crate::port::PaneKind::Window,
            });
        }
        self.pending_port_scan = Some(targets);
    }

    pub(crate) fn take_pending_port_scan(&mut self) -> Option<Vec<crate::port::PaneScanTarget>> {
        self.pending_port_scan.take()
    }

    /// Due-check for the Antigravity approval-prompt capture scan. Antigravity
    /// has no hook for "waiting on a permission decision", so the approval
    /// worker capture-scans these panes to maintain the waiting state (see
    /// `approval_scan_loop`). Both `running` and `waiting` Antigravity panes
    /// are queued: hook events no longer clear a sticky agy wait (see
    /// `handle_activity_log`'s pending-action guard), and the worker's
    /// flagged set dies with the process — a sidebar restart mid-prompt
    /// would otherwise strand the pane yellow until its next Stop.
    /// Re-scanning a waiting pane is idempotent (prompt still visible →
    /// re-flag, gone → clear), and queueing it keeps a batch flowing while
    /// only waiting panes exist, so the worker never starves on `recv`.
    /// Idle/error panes have no turn in flight to prompt on.
    ///
    /// Each target carries its snapshot-time status (`true` = waiting):
    /// the worker's heal path only clears panes that were waiting here,
    /// so it needs no per-pane `show -v` probe to re-derive what this
    /// parse already knew (audit 2026-11-25 M-state-4).
    pub(crate) fn queue_approval_scan_if_due(&mut self, sessions: &[SessionInfo]) {
        const APPROVAL_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

        if self.timers.approval_scan_initialized
            && self.timers.last_approval_scan.elapsed() < APPROVAL_REFRESH_INTERVAL
        {
            return;
        }
        self.timers.approval_scan_initialized = true;
        self.timers.last_approval_scan = std::time::Instant::now();
        let targets: Vec<(String, bool)> = sessions
            .iter()
            .flat_map(|session| session.windows.iter())
            .flat_map(|window| window.panes.iter())
            .filter(|pane| pane.agent == crate::tmux::AgentType::Antigravity)
            .filter(|pane| {
                matches!(
                    pane.status,
                    crate::tmux::PaneStatus::Running | crate::tmux::PaneStatus::Waiting
                )
            })
            .map(|pane| {
                (
                    pane.pane_id.clone(),
                    pane.status == crate::tmux::PaneStatus::Waiting,
                )
            })
            .collect();
        crate::debug::log(&format!(
            "approval-scan: queued {} antigravity running/waiting pane(s)",
            targets.len()
        ));
        if targets.is_empty() {
            return; // keep the debug trace free of per-tick noise
        }
        self.pending_approval_scan = Some(targets);
    }

    pub(crate) fn take_pending_approval_scan(&mut self) -> Option<Vec<(String, bool)>> {
        self.pending_approval_scan.take()
    }

    /// Queue the courier worker's drain targets: every pane whose
    /// snapshot shows `@pane_msg_queued` (the msg CLI left held messages)
    /// and an idle status — an idle pane is the delivery window the
    /// ladder wants. Timer-gated at the approval scan's cadence so a pane
    /// that keeps holding (shell in the foreground, dialog up) does not
    /// re-arm a ladder poll every tick.
    pub(crate) fn queue_courier_drain_if_due(&mut self, sessions: &[SessionInfo]) {
        const COURIER_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
        if self.timers.courier_scan_initialized
            && self.timers.last_courier_scan.elapsed() < COURIER_REFRESH_INTERVAL
        {
            return;
        }
        self.timers.courier_scan_initialized = true;
        self.timers.last_courier_scan = std::time::Instant::now();
        let targets: Vec<String> = sessions
            .iter()
            .flat_map(|session| session.windows.iter())
            .flat_map(|window| window.panes.iter())
            .filter(|pane| pane.msg_queued)
            .filter(|pane| pane.status == crate::tmux::PaneStatus::Idle)
            .map(|pane| pane.pane_id.clone())
            .collect();
        if targets.is_empty() {
            return; // keep the debug trace free of per-tick noise
        }
        crate::debug::log(&format!(
            "courier: queued {} idle pane(s) with queued messages",
            targets.len()
        ));
        self.pending_courier_drain = Some(targets);
    }

    pub(crate) fn take_pending_courier_drain(&mut self) -> Option<Vec<String>> {
        self.pending_courier_drain.take()
    }

    /// Apply a completed worker scan: refresh per-pane ports/commands for
    /// every pane the scan actually examined, advance dead-scan streaks,
    /// and tear down panes confirmed dead. Runs on the event loop when the
    /// result arrives, shortly after `queue_port_scan_if_due` fired.
    pub(crate) fn apply_process_snapshot(&mut self, scanned: crate::port::PaneProcessSnapshot) {
        for pane_id in &scanned.scanned_panes {
            let pane_state = self.pane_state_mut(pane_id);
            match scanned.ports_by_pane.get(pane_id) {
                // Ports confirmed by this sweep: publish them and clear
                // the stickiness counter.
                Some(ports) if !ports.is_empty() => {
                    pane_state.ports = ports.clone();
                    pane_state.port_miss_streak = 0;
                }
                // No ports confirmed this sweep. One miss only holds the
                // previous badge — it is not evidence the listener died:
                // the sweep's `ps` runs before its `lsof`, so a dev
                // server that (re)binds in between is invisible to the
                // tree mapping for exactly one sweep. Only back-to-back
                // confirmed misses (`REQUIRED_PORT_MISSES`) clear it. A
                // failed lsof probe is not a miss at all: its empty set
                // carries no evidence either way, so the streak holds
                // until a probe succeeds (audit 2026-11-19 A2 — a probe
                // timing out twice under load used to clear live
                // badges).
                _ if scanned.lsof_ok => {
                    pane_state.port_miss_streak = pane_state.port_miss_streak.saturating_add(1);
                    if pane_state.port_miss_streak >= REQUIRED_PORT_MISSES {
                        pane_state.ports.clear();
                    }
                }
                // Probe failure: hold the badge and the streak as-is.
                _ => {}
            }
            pane_state.command = scanned.command_by_pane.get(pane_id).cloned();
        }
        // Wipe only after two consecutive scans missed the agent. A
        // single scan can fail to see a live agent (ps timing,
        // wrapper shim), and wiping on the first miss used to delete
        // 14 `@pane_*` options plus the activity log every 10s while
        // the agent was still running. Mirrors the guard
        // `parse_pane_fields_with_processes` applies to Codex and
        // OpenCode panes before their stale-state teardown.
        let dead_panes = advance_dead_scan_streaks(
            &mut self.pane_states,
            &scanned.scanned_agent_panes,
            &scanned.live_agent_panes,
        );
        for pane_id in dead_panes {
            Self::clear_dead_agent_metadata(&pane_id);
            self.clear_pane_state(&pane_id);
        }
    }

    pub(crate) fn refresh_task_progress(&mut self) {
        let mut updates: Vec<PaneTaskUpdate> = Vec::new();
        for group in &self.repo_groups {
            for (pane, _) in &group.panes {
                let prior_state = self.pane_state(&pane.pane_id).cloned().unwrap_or_default();
                let current_mtime = activity::log_mtime(&pane.pane_id);
                let agent_active = pane.status.is_active();
                let log_unchanged =
                    current_mtime.is_some() && current_mtime == prior_state.task_progress_log_mtime;
                if log_unchanged {
                    // The mtime is unchanged, so re-reading the file would
                    // parse to exactly what the previous tick parsed —
                    // skip the (full-file) re-read and decide from the
                    // cache. The inactive-grace path still fires below: a
                    // long-stalled bar is dismissed on the timer even
                    // though the log itself stops changing. Previously
                    // only *active* panes skipped the re-read, so every
                    // idle agent re-read and re-parsed its whole (capped)
                    // log every tick — file I/O × N idle panes × 1/s for
                    // no new information (audit 2026-11-16 J6).
                    let decision = match prior_state.task_progress.as_ref() {
                        // The cached progress is authoritative for an
                        // unchanged file: run the grace/classify decision
                        // against it.
                        Some(_) => classify_progress_with_grace(
                            prior_state.task_progress.as_ref(),
                            agent_active,
                            prior_state.inactive_since,
                            prior_state.task_dismissed_total,
                            self.now,
                        ),
                        // No cached progress means the previous tick
                        // cleared or dismissed the bar. An unchanged file
                        // cannot change that outcome: a re-parse returns
                        // Clear for an empty log, Skip for an
                        // already-dismissed completed log, or re-Dismiss
                        // under an expired grace timer — every branch
                        // leaves progress `None` and the dismissal record
                        // intact, so keep the bookkeeping as-is.
                        None => TaskProgressDecision::Skip,
                    };
                    let next_progress = match decision {
                        TaskProgressDecision::Clear => None,
                        TaskProgressDecision::Show | TaskProgressDecision::Skip => {
                            prior_state.task_progress.clone()
                        }
                        TaskProgressDecision::Dismiss { .. } => None,
                    };
                    let next_dismissed_total = match decision {
                        TaskProgressDecision::Clear | TaskProgressDecision::Show => None,
                        TaskProgressDecision::Dismiss { total } => Some(total),
                        TaskProgressDecision::Skip => prior_state.task_dismissed_total,
                    };
                    updates.push(PaneTaskUpdate {
                        pane_id: pane.pane_id.clone(),
                        progress: next_progress,
                        dismissed_total: next_dismissed_total,
                        inactive_since: grace_inactive_since(
                            agent_active,
                            prior_state.inactive_since,
                            self.now,
                        ),
                        log_mtime: current_mtime,
                    });
                    continue;
                }
                // Read all entries for task progress (not limited to display max)
                // so that TaskCreate entries aren't lost when subagents flood the log
                let entries = activity::read_activity_log(&pane.pane_id, 0);
                let progress = activity::parse_task_progress(&entries);
                let decision = classify_progress_with_grace(
                    Some(&progress),
                    agent_active,
                    prior_state.inactive_since,
                    prior_state.task_dismissed_total,
                    self.now,
                );
                let next_progress = match decision {
                    TaskProgressDecision::Clear => None,
                    TaskProgressDecision::Show => Some(progress),
                    TaskProgressDecision::Dismiss { .. } => None,
                    TaskProgressDecision::Skip => prior_state.task_progress.clone(),
                };
                let next_dismissed_total = match decision {
                    TaskProgressDecision::Clear | TaskProgressDecision::Show => None,
                    TaskProgressDecision::Dismiss { total } => Some(total),
                    TaskProgressDecision::Skip => prior_state.task_dismissed_total,
                };
                updates.push(PaneTaskUpdate {
                    pane_id: pane.pane_id.clone(),
                    progress: next_progress,
                    dismissed_total: next_dismissed_total,
                    inactive_since: grace_inactive_since(
                        agent_active,
                        prior_state.inactive_since,
                        self.now,
                    ),
                    log_mtime: current_mtime,
                });
            }
        }
        for update in updates {
            let pane_state = self.pane_state_mut(&update.pane_id);
            pane_state.inactive_since = update.inactive_since;
            pane_state.task_dismissed_total = update.dismissed_total;
            pane_state.task_progress = update.progress;
            pane_state.task_progress_log_mtime = update.log_mtime;
        }
    }

    /// Run the background-shell liveness sweep at most once per
    /// `BG_SHELL_SWEEP_INTERVAL`. The first call always runs so the
    /// initial pane state is accurate. The process snapshot arrives
    /// pre-armed by the snapshot worker when the event loop saw the
    /// sweep coming (audit B-22); a `None` snapshot here — the sweep
    /// turned due after the request was built — falls back to an
    /// inline scan.
    fn sweep_dead_bg_shells_if_due(
        &mut self,
        sessions: &mut [SessionInfo],
        process_snapshot: &mut Option<ProcessSnapshot>,
    ) {
        let should_run = self.bg_shell_sweep_due();
        if !should_run {
            return;
        }
        sweep_dead_bg_shells(sessions, process_snapshot);
        self.timers.last_bg_shell_sweep = Some(std::time::Instant::now());
    }

    /// Whether the periodic background-shell liveness sweep is due. The
    /// event loop arms the snapshot worker's process scan with this so
    /// the sweep's `ps` never runs inline on the render thread
    /// (audit B-22).
    pub(crate) fn bg_shell_sweep_due(&self) -> bool {
        self.timers
            .last_bg_shell_sweep
            .is_none_or(|last| last.elapsed() >= BG_SHELL_SWEEP_INTERVAL)
    }

    /// Whether any pane gives the background-shell sweep work: a tracked
    /// shell to liveness-check, or a Claude pane whose process tree may
    /// hide an untracked spawn. Gates the worker-side scan arming so
    /// sessions without Claude panes never pay the `ps` (audit B-22).
    /// A session that gains its first Claude pane between this check and
    /// the fold still sweeps — the fold's inline fallback covers it.
    pub(crate) fn has_bg_shell_work(&self) -> bool {
        self.repo_groups.iter().any(|group| {
            group.panes.iter().any(|(pane, _)| {
                pane.bg_shell_cmd.is_some()
                    || (pane.agent == crate::tmux::AgentType::Claude && pane.pane_pid.is_some())
            })
        })
    }
}

/// Cadence of the background-shell liveness sweep (dead-shell clears
/// plus Claude spawn discovery).
const BG_SHELL_SWEEP_INTERVAL: Duration = Duration::from_secs(5);

/// Consecutive dead scans required before the port-scan sweep tears down
/// a pane's tmux metadata and activity log. Scans run every
/// `PORT_REFRESH_INTERVAL`, so this is ~20s of confirmed absence; one
/// missed scan only starts the streak.
const REQUIRED_DEAD_SCANS: u32 = 2;

/// Consecutive port-scan sweeps that must fail to reconfirm a pane's
/// listening ports before the badge clears. One unconfirmed sweep holds
/// the previous badge (a dev server rebinding between the sweep's `ps`
/// and `lsof` probes, or a transient lsof failure, must not blink the
/// badge for a full refresh interval); two in a row — ~20s, mirroring
/// [`REQUIRED_DEAD_SCANS`] — prove the listener is gone.
const REQUIRED_PORT_MISSES: u32 = 2;

/// Advance every scanned pane's dead-scan streak against this scan's live
/// set and return the pane ids whose streak reached [`REQUIRED_DEAD_SCANS`].
/// A pane found alive has its streak reset to zero, so only back-to-back
/// misses confirm the death. Panes the scan did not examine (queued after
/// the scan request) are left untouched so a fresh pane is never punished
/// for a scan that never saw it.
fn advance_dead_scan_streaks(
    pane_states: &mut PaneRuntimeMap,
    scanned_panes: &HashSet<String>,
    live_agent_panes: &HashSet<String>,
) -> Vec<String> {
    let mut confirmed_dead = Vec::new();
    for pane_id in scanned_panes {
        let state = pane_states.entry_mut(pane_id);
        if live_agent_panes.contains(pane_id) {
            state.dead_scan_streak = 0;
        } else {
            state.dead_scan_streak = state.dead_scan_streak.saturating_add(1);
            if state.dead_scan_streak >= REQUIRED_DEAD_SCANS {
                confirmed_dead.push(pane_id.clone());
            }
        }
    }
    confirmed_dead
}

pub(crate) fn sweep_dead_bg_shells(
    sessions: &mut [SessionInfo],
    process_snapshot: &mut Option<ProcessSnapshot>,
) {
    // Discovery needs a scan too: a pane whose spawn event was missed is
    // indistinguishable from one with no shells until the process tree is
    // examined. The sweep is rate-limited (BG_SHELL_SWEEP_INTERVAL), so
    // the scan fires at most every few seconds.
    let has_work = sessions
        .iter()
        .flat_map(|s| s.windows.iter())
        .flat_map(|w| w.panes.iter())
        .any(|p| {
            p.bg_shell_cmd.is_some() || (p.agent == AgentType::Claude && p.pane_pid.is_some())
        });
    if !has_work {
        return;
    }
    if process_snapshot.is_none() {
        *process_snapshot = ProcessSnapshot::scan();
    }
    if let Some(snapshot) = process_snapshot.as_ref() {
        clear_dead_bg_shells(sessions, snapshot);
        discover_bg_shells(sessions, snapshot);
    }
}

pub(crate) fn clear_dead_bg_shells(
    sessions: &mut [SessionInfo],
    process_snapshot: &ProcessSnapshot,
) {
    for session in sessions.iter_mut() {
        for window in &mut session.windows {
            for pane in &mut window.panes {
                let Some(cmd) = pane.bg_shell_cmd.as_deref() else {
                    continue;
                };
                let alive = match pane.bg_shell_pid {
                    // PID captured at spawn: liveness is a plain presence
                    // check in the full-ps snapshot. This survives the
                    // shell rewriting the command before exec — quote
                    // stripping, `$(cat …)` substitution, arg reordering,
                    // `bash -lic` wrappers — none of which the string
                    // match below can see through (a Hermes orchestrator
                    // spawn like `opencode run … "$(cat prompt.md)"` is
                    // stored raw but runs expanded, so the substring never
                    // matches and the pane was downgraded mid-run). The
                    // snapshot is a fresh full `ps` scan each tick, so a
                    // dead PID drops out and the sweep clears. Known
                    // tradeoff: PID reuse by an unrelated process keeps
                    // the pane `background` until that process exits —
                    // rarer than the rewrite false-negative, and benign.
                    Some(pid) => process_snapshot.info_by_pid.contains_key(&pid),
                    None => {
                        // No PID (e.g. Claude's `run_in_background`,
                        // whose payload only carries a shell id): fall
                        // back to matching the stored command against
                        // ps lines in the pane's tree. A placeholder has
                        // no verifiable process — and with no pid there
                        // is no other evidence either way — so it sweeps
                        // as dead: skipping it pinned such panes in
                        // `background` forever, since nothing could ever
                        // clear the marker (audit B-51). A tracked pid
                        // still governs its own placeholder (arm above).
                        if cmd == tmux::BG_CMD_PLACEHOLDER {
                            false
                        } else {
                            let Some(pane_pid) = pane.pane_pid else {
                                continue;
                            };
                            process_snapshot
                                .command_lines_for_tree(&[pane_pid])
                                .iter()
                                .map(|line| sanitize_tmux_value(line))
                                .any(|line| ps_line_matches_cmd(&line, cmd))
                        }
                    }
                };
                if alive {
                    continue;
                }
                let mut writes = vec![
                    tmux::PaneOptionWrite::Unset {
                        key: tmux::PANE_BG_CMD,
                    },
                    tmux::PaneOptionWrite::Unset {
                        key: tmux::PANE_BG_PID,
                    },
                ];
                // Re-read the live status before downgrading to idle: the
                // snapshot is one tick old, so a new turn or approval wait
                // may have started since the listing ran. Also clear the
                // run clock and wait reason so an idle pane does not keep
                // ticking forever after its background shell exits.
                let should_downgrade = pane.status == PaneStatus::Background
                    && tmux::get_pane_options(&pane.pane_id, &[tmux::PANE_STATUS])
                        .is_some_and(|vals| vals[0] == "background");
                if should_downgrade {
                    writes.push(tmux::PaneOptionWrite::Set {
                        key: tmux::PANE_STATUS,
                        value: "idle",
                    });
                    writes.push(tmux::PaneOptionWrite::Unset {
                        key: tmux::PANE_STARTED_AT,
                    });
                    writes.push(tmux::PaneOptionWrite::Unset {
                        key: tmux::PANE_WAIT_REASON,
                    });
                    pane.status = PaneStatus::Idle;
                    pane.started_at = None;
                    pane.wait_reason.clear();
                }
                tmux::apply_pane_options(&pane.pane_id, &writes);
                pane.bg_shell_cmd = None;
                pane.bg_shell_pid = None;
            }
        }
    }
}

/// Discover Claude background shells the hook stream never reported.
///
/// `@pane_bg_cmd` is written by the bg spawn's `PostToolUse`, so any
/// missed event strands a live shell invisibly: the pane renders idle
/// while dev servers keep running. Causes include hook-routing gaps
/// (a continuation handoff that dropped events before the ancestry
/// fallback existed), a crashed hook process, or a binary upgrade
/// mid-spawn. The pane's process tree is ground truth: a Claude shell
/// tool spawns `zsh -c source …/.claude/shell-snapshots/snapshot-… &&
/// eval '<command>'`, a shape no other process in the agent's tree
/// has. When such a process is alive but untracked, adopt it.
///
/// Guardrails:
/// - Claude only. The snapshot marker is Claude-specific, and other
///   agents' shell spawns must never be adopted by a Claude rule.
/// - Tracked commands are never overwritten — discovery only fills
///   panes whose `@pane_bg_cmd` is empty, and clears a stale
///   `@pane_bg_pid` a previous session in the same pane leaked (a
///   dead pid would govern the next sweep's liveness check against
///   the wrong process, audit B-53).
/// - Status is promoted only from `idle` → `background`, and only
///   after re-reading the live `@pane_status`: the listing is one
///   tick old, and a new turn or approval wait may have started since
///   it ran. A `waiting` pane may have a live permission prompt that
///   outranks any shell, and `running` may be mid-foreground-command
///   (a foreground tool call's shell has the same snapshot shape
///   while it executes).
/// - Both writes (and the pid clear) land in one batched tmux client.
fn discover_bg_shells(sessions: &mut [SessionInfo], process_snapshot: &ProcessSnapshot) {
    for session in sessions.iter_mut() {
        for window in &mut session.windows {
            for pane in &mut window.panes {
                if pane.bg_shell_cmd.is_some() || pane.agent != AgentType::Claude {
                    continue;
                }
                // A running pane may be mid-foreground-command: the
                // executing tool call's shell has the same snapshot
                // shape, and adopting it would show a phantom bg
                // command for the tool's whole duration.
                if pane.status == PaneStatus::Running {
                    continue;
                }
                let Some(pane_pid) = pane.pane_pid else {
                    continue;
                };
                let Some(cmd) = process_snapshot
                    .command_lines_for_tree(&[pane_pid])
                    .iter()
                    .find_map(|line| claude_bg_command_from_ps_line(line))
                else {
                    continue;
                };
                // The snapshot is one tick old: re-read the live status
                // before promoting, the same guard `clear_dead_bg_shells`
                // applies before downgrading. An unset option reads as
                // never-claimed (idle).
                let promote = pane.status == PaneStatus::Idle
                    && tmux::get_pane_options(&pane.pane_id, &[tmux::PANE_STATUS])
                        .is_some_and(|vals| vals[0].is_empty() || vals[0] == "idle");
                let stored = tmux::sanitize_option_value(&cmd);
                let mut writes = vec![
                    tmux::PaneOptionWrite::Set {
                        key: tmux::PANE_BG_CMD,
                        value: stored.as_str(),
                    },
                    tmux::PaneOptionWrite::Unset {
                        key: tmux::PANE_BG_PID,
                    },
                ];
                if promote {
                    writes.push(tmux::PaneOptionWrite::Set {
                        key: tmux::PANE_STATUS,
                        value: "background",
                    });
                }
                tmux::apply_pane_options(&pane.pane_id, &writes);
                pane.bg_shell_cmd = Some(stored);
                pane.bg_shell_pid = None;
                // A shell alive while the pane sits idle means the spawn
                // event was missed after the turn ended — the truthful
                // status is background (green row + the command hint).
                if promote {
                    pane.status = PaneStatus::Background;
                }
            }
        }
    }
}

/// The marker inside every Claude shell-tool process's argv: the tool
/// sources a snapshot script from `~/.claude/shell-snapshots/` before
/// eval-ing the actual command.
const CLAUDE_SHELL_SNAPSHOT_MARKER: &str = ".claude/shell-snapshots/snapshot-";

/// The argv fragment that precedes the actual command in a Claude shell
/// tool process (`… && eval '<command>' < /dev/null && …`).
const CLAUDE_SHELL_EVAL_PREFIX: &str = "eval '";

/// Extract the command a Claude shell-tool process is running, from its
/// `ps` args line. Returns `None` for anything that is not a Claude
/// shell tool (no snapshot marker, no eval body).
///
/// The eval body runs from the first `eval '` to the line's LAST single
/// quote: the snapshot preamble before it contains quotes (e.g.
/// `unalias 'which'`), but the tail after the body (` < /dev/null &&
/// pwd -P >| /tmp/claude-…-cwd`) has none. A literal quote inside the
/// command arrives shell-escaped (`'\''`) and is kept verbatim — the
/// result is display text and a liveness-match key, never re-parsed.
fn claude_bg_command_from_ps_line(line: &str) -> Option<String> {
    if !line.contains(CLAUDE_SHELL_SNAPSHOT_MARKER) {
        return None;
    }
    let start = line.find(CLAUDE_SHELL_EVAL_PREFIX)? + CLAUDE_SHELL_EVAL_PREFIX.len();
    let end = line.rfind('\'')?;
    if end < start {
        return None;
    }
    let cmd = &line[start..end];
    if cmd.trim().is_empty() {
        return None;
    }
    Some(cmd.to_string())
}

/// Token-boundary substring match against a ps `command=` line that has
/// already been run through [`sanitize_tmux_value`]. Callers must pre-
/// normalize so the match sees the same `|`/`\n` → space canonicalization
/// applied when `@pane_bg_cmd` was stored; otherwise a piped bg command
/// (`tail -f log | grep X`) would miss on its first sweep.
///
/// Boundary rule treats `-`, `_`, `.` as part of the token (alongside
/// alphanumerics) so that a stored `"cargo-watch"` does not falsely
/// match `"cargo-watch-bin"` in ps. `/` is a boundary so a bare cmd
/// still matches when ps emits the full path (`/usr/local/bin/cargo-watch`).
fn ps_line_matches_cmd(normalized_line: &str, cmd: &str) -> bool {
    if cmd.is_empty() {
        return false;
    }
    let bytes = normalized_line.as_bytes();
    normalized_line.match_indices(cmd).any(|(idx, _)| {
        let end = idx + cmd.len();
        let before_ok = idx == 0 || !is_cmd_token_byte(bytes[idx - 1]);
        let after_ok = end == bytes.len() || !is_cmd_token_byte(bytes[end]);
        before_ok && after_ok
    })
}

/// The tmux session holding the sidebar's own pane — used to scope proxy
/// focus to the sidebar's own client (audit B-31). The sidebar pane
/// itself is skipped at parse time (`@pane_role=sidebar`), but its
/// window's sibling panes are all present in the parsed hierarchy, so
/// the session containing any of the sidebar window's pane ids is the
/// sidebar's own. `None` when the parse shows no such sibling (a window
/// holding only the sidebar drops out of the hierarchy) — proxy focus
/// then stands down for the tick.
fn sidebar_own_session_name(
    sessions: &[SessionInfo],
    own_pane: &str,
    sidebar_window_panes: &[(String, bool, String)],
) -> Option<String> {
    let window_panes: HashSet<&str> = sidebar_window_panes
        .iter()
        .map(|(pane_id, _, _)| pane_id.as_str())
        .collect();
    for session in sessions {
        for window in &session.windows {
            for pane in &window.panes {
                if pane.pane_id != own_pane && window_panes.contains(pane.pane_id.as_str()) {
                    return Some(session.session_name.clone());
                }
            }
        }
    }
    None
}

/// True when `panes` — every pane sharing the sidebar's window, captured
/// in one `list-panes` pass — lists no pane besides `own_pane`. Output
/// missing `own_pane` (including an empty list from a query that raced
/// the sidebar pane's own removal) returns `false`: the self-close path
/// must fire only on positive evidence that this instance is the
/// window's last pane, never on a snapshot that simply failed to see it.
fn window_has_only_own_pane(panes: &[(String, bool, String)], own_pane: &str) -> bool {
    let mut saw_own_pane = false;
    for (pane_id, _, _) in panes {
        if pane_id == own_pane {
            saw_own_pane = true;
        } else {
            return false;
        }
    }
    saw_own_pane
}

/// The directory [`Self::track_own_pane_cwd`] should mirror this tick when
/// a real pane is active: the active pane's path, from the sidebar's own
/// window's pane list `(pane_id, pane_active, path)`.
///
/// The active pane is what tmux's automatic-rename derives the window name
/// from, so its path is the one to mirror. The sidebar's own pane never
/// qualifies (its path is the pollution this sync exists to remove), and
/// panes whose path failed to parse are skipped. `None` when nothing is
/// active — the caller then holds its last directory, seeded by
/// [`own_pane_cwd_seed`].
fn own_pane_cwd_target<'a>(panes: &'a [(String, bool, String)], own_pane: &str) -> Option<&'a str> {
    let real = |pane: &&(String, bool, String)| pane.0 != own_pane && !pane.2.is_empty();
    panes
        .iter()
        .find(|pane| pane.1 && real(pane))
        .map(|pane| pane.2.as_str())
}

/// Seed directory for [`Self::track_own_pane_cwd`]: the window's first
/// real pane with a parsed path, in tmux encounter order. Used only before
/// any real pane has been seen active (e.g. the first tick after an
/// auto-created sidebar took focus); afterwards the caller holds the last
/// mirrored directory instead.
fn own_pane_cwd_seed<'a>(panes: &'a [(String, bool, String)], own_pane: &str) -> Option<&'a str> {
    let real = |pane: &&(String, bool, String)| pane.0 != own_pane && !pane.2.is_empty();
    panes.iter().find(real).map(|pane| pane.2.as_str())
}

fn is_cmd_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmux::{
        AgentType, PaneAttention, PaneInfo, PaneStatus, PermissionMode, SessionInfo, WindowInfo,
        WorktreeMetadata,
    };

    fn test_pane(id: &str) -> PaneInfo {
        PaneInfo {
            pane_id: id.into(),
            pane_active: false,
            status: PaneStatus::Running,
            attention: PaneAttention::None,
            agent: AgentType::Claude,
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

    fn test_session(panes: Vec<PaneInfo>) -> Vec<SessionInfo> {
        vec![SessionInfo {
            session_name: "main".into(),
            windows: vec![WindowInfo {
                window_id: "@0".into(),
                window_name: "test".into(),
                window_active: true,
                auto_rename: false,
                panes,
            }],
        }]
    }

    // ─── discover_bg_shells ─────────────────────────────────────────

    fn pane_untracked(id: &str, status: PaneStatus) -> PaneInfo {
        let mut p = test_pane(id);
        p.status = status;
        p.pane_pid = Some(100);
        p
    }

    /// A realistic Claude shell-tool ps line (snapshot preamble, eval
    /// body, `< /dev/null` tail), shaped like the live process tree of a
    /// pane running background dev servers.
    const SNAPSHOT_LINE: &str = concat!(
        "/bin/zsh -c source /home/u/.claude/shell-snapshots/snapshot-zsh-1795564272117-yz4dy6.sh ",
        "2>/dev/null || true && { \\builtin unalias -- 'which'; } >/dev/null 2>&1 || true && eval 'mkdir -p /tmp/qa && PORT=3003 npm run dev > /tmp/qa/server.log 2>&1' < /dev/null && pwd -P >| /tmp/claude-8c8a-cwd",
    );

    #[test]
    fn claude_bg_command_extracts_the_eval_body() {
        let cmd = claude_bg_command_from_ps_line(SNAPSHOT_LINE).expect("snapshot line");
        assert_eq!(
            cmd,
            "mkdir -p /tmp/qa && PORT=3003 npm run dev > /tmp/qa/server.log 2>&1"
        );
    }

    #[test]
    fn claude_bg_command_rejects_non_claude_and_non_command_lines() {
        // A plain foreground process in the tree (e.g. the dev server
        // itself) is not a shell tool.
        assert_eq!(
            claude_bg_command_from_ps_line("node /repo/node_modules/.bin/tsx watch src/server.ts"),
            None
        );
        // A snapshot-sourcing process with no eval body (defensive: the
        // tool always evals, but a truncated ps line must not parse).
        assert_eq!(
            claude_bg_command_from_ps_line(
                "/bin/zsh -c source /home/u/.claude/shell-snapshots/snapshot-zsh-1.sh"
            ),
            None
        );
        // Empty eval body.
        assert_eq!(
            claude_bg_command_from_ps_line(
                "/bin/zsh -c source /home/u/.claude/shell-snapshots/snapshot-zsh-1.sh && eval '' < /dev/null"
            ),
            None
        );
    }

    #[test]
    fn claude_bg_command_tolerates_shell_escaped_quotes_in_the_body() {
        // A command containing a literal quote arrives as `'\''`; the
        // last quote on the line still closes the eval.
        let line = "/bin/zsh -c source /home/u/.claude/shell-snapshots/snapshot-zsh-1.sh 2>/dev/null || true && eval 'echo it'\\''s alive' < /dev/null && pwd -P >| /tmp/claude-x-cwd";
        let cmd = claude_bg_command_from_ps_line(line).expect("escaped-quote line");
        assert!(cmd.starts_with("echo it"), "got {cmd:?}");
        assert!(cmd.ends_with("s alive"), "got {cmd:?}");
    }

    #[test]
    fn discover_bg_shells_adopts_an_untracked_claude_shell_from_idle() {
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_DISCOVER";
        let ps_out =
            format!("100 1 zsh /bin/zsh\n200 100 claude claude\n300 200 zsh {SNAPSHOT_LINE}\n");
        let snapshot = process_snapshot(&ps_out);

        let mut sessions = test_session(vec![pane_untracked(pane_id, PaneStatus::Idle)]);
        discover_bg_shells(&mut sessions, &snapshot);

        let pane = &sessions[0].windows[0].panes[0];
        assert_eq!(
            pane.bg_shell_cmd.as_deref(),
            Some("mkdir -p /tmp/qa && PORT=3003 npm run dev > /tmp/qa/server.log 2>&1"),
            "the untracked snapshot shell must be adopted"
        );
        assert_eq!(pane.status, PaneStatus::Background, "idle must promote");
        assert_eq!(
            tmux::test_mock::get(pane_id, tmux::PANE_BG_CMD).as_deref(),
            Some("mkdir -p /tmp/qa && PORT=3003 npm run dev > /tmp/qa/server.log 2>&1")
        );
        assert_eq!(
            tmux::test_mock::get(pane_id, tmux::PANE_STATUS).as_deref(),
            Some("background")
        );
    }

    #[test]
    fn discover_bg_shells_respects_a_live_running_status() {
        // Audit B-53: the listing is one tick old — a turn that started
        // since it ran must not be promoted to background. The live
        // `@pane_status` governs the promotion; the command is still
        // adopted so the next Stop routes to background.
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_DISCOVER_RACE";
        tmux::test_mock::set(pane_id, tmux::PANE_STATUS, "running");
        let ps_out =
            format!("100 1 zsh /bin/zsh\n200 100 claude claude\n300 200 zsh {SNAPSHOT_LINE}\n");
        let snapshot = process_snapshot(&ps_out);

        let mut sessions = test_session(vec![pane_untracked(pane_id, PaneStatus::Idle)]);
        discover_bg_shells(&mut sessions, &snapshot);

        let pane = &sessions[0].windows[0].panes[0];
        assert!(
            pane.bg_shell_cmd.is_some(),
            "the untracked shell is still adopted"
        );
        assert_eq!(
            pane.status,
            PaneStatus::Idle,
            "a live running status must not be promoted"
        );
        assert_eq!(
            tmux::test_mock::get(pane_id, tmux::PANE_STATUS).as_deref(),
            Some("running")
        );
    }

    #[test]
    fn discover_bg_shells_clears_a_stale_bg_pid() {
        // Audit B-53: a pid leaked by a previous session in the same
        // pane would govern the next sweep's liveness check against the
        // wrong process; discovery adopts with no pid and must clear it.
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_STALE_PID";
        tmux::test_mock::set(pane_id, tmux::PANE_BG_PID, "424242");
        let ps_out =
            format!("100 1 zsh /bin/zsh\n200 100 claude claude\n300 200 zsh {SNAPSHOT_LINE}\n");
        let snapshot = process_snapshot(&ps_out);

        let mut sessions = test_session(vec![pane_untracked(pane_id, PaneStatus::Idle)]);
        discover_bg_shells(&mut sessions, &snapshot);

        let pane = &sessions[0].windows[0].panes[0];
        assert!(pane.bg_shell_cmd.is_some());
        assert_eq!(pane.bg_shell_pid, None);
        assert!(!tmux::test_mock::contains(pane_id, tmux::PANE_BG_PID));
    }

    #[test]
    fn discover_bg_shells_never_touches_a_running_pane() {
        // A foreground tool call's shell has the same snapshot shape
        // while it executes; a running pane must not adopt it.
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_DISCOVER_RUNNING";
        let ps_out =
            format!("100 1 zsh /bin/zsh\n200 100 claude claude\n300 200 zsh {SNAPSHOT_LINE}\n");
        let snapshot = process_snapshot(&ps_out);

        let mut sessions = test_session(vec![pane_untracked(pane_id, PaneStatus::Running)]);
        discover_bg_shells(&mut sessions, &snapshot);

        let pane = &sessions[0].windows[0].panes[0];
        assert!(pane.bg_shell_cmd.is_none());
        assert_eq!(pane.status, PaneStatus::Running);
        assert!(!tmux::test_mock::contains(pane_id, tmux::PANE_BG_CMD));
    }

    #[test]
    fn discover_bg_shells_writes_cmd_but_keeps_a_waiting_prompt() {
        // A permission prompt outranks any bg shell: record the shell
        // (the next Stop routes to background) but never flip the
        // status away from waiting.
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_DISCOVER_WAITING";
        let ps_out =
            format!("100 1 zsh /bin/zsh\n200 100 claude claude\n300 200 zsh {SNAPSHOT_LINE}\n");
        let snapshot = process_snapshot(&ps_out);

        let mut sessions = test_session(vec![pane_untracked(pane_id, PaneStatus::Waiting)]);
        discover_bg_shells(&mut sessions, &snapshot);

        let pane = &sessions[0].windows[0].panes[0];
        assert!(pane.bg_shell_cmd.is_some());
        assert_eq!(pane.status, PaneStatus::Waiting);
        assert!(
            !tmux::test_mock::contains(pane_id, tmux::PANE_STATUS),
            "a waiting pane's status must never be rewritten by discovery"
        );
    }

    #[test]
    fn discover_bg_shells_skips_tracked_and_non_claude_panes() {
        let _guard = tmux::test_mock::install();
        let ps_out =
            format!("100 1 zsh /bin/zsh\n200 100 claude claude\n300 200 zsh {SNAPSHOT_LINE}\n");
        let snapshot = process_snapshot(&ps_out);

        // Already tracked: untouched (bg_cmd keeps its own value).
        let tracked = pane_with_bg("%BG_TRACKED", "sleep 300", PaneStatus::Idle);
        // Non-claude agent: never adopted, even with a snapshot-shaped
        // line in the tree (belt and suspenders — the marker is
        // claude-specific anyway).
        let mut other = pane_untracked("%BG_OTHER_AGENT", PaneStatus::Idle);
        other.agent = AgentType::Codex;
        // No pane pid: nothing to scan.
        let mut no_pid = pane_untracked("%BG_NO_PID", PaneStatus::Idle);
        no_pid.pane_pid = None;

        let mut sessions = test_session(vec![tracked, other, no_pid]);
        discover_bg_shells(&mut sessions, &snapshot);

        assert_eq!(
            sessions[0].windows[0].panes[0].bg_shell_cmd.as_deref(),
            Some("sleep 300"),
            "a tracked command must survive discovery"
        );
        assert!(sessions[0].windows[0].panes[1].bg_shell_cmd.is_none());
        assert!(sessions[0].windows[0].panes[2].bg_shell_cmd.is_none());
    }

    #[test]
    fn sweep_discovers_when_no_pane_tracks_a_shell() {
        // The old sweep early-returned when no pane had @pane_bg_cmd;
        // discovery needs the scan in exactly that state.
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_SWEEP_DISCOVER";
        let ps_out =
            format!("100 1 zsh /bin/zsh\n200 100 claude claude\n300 200 zsh {SNAPSHOT_LINE}\n");
        // Pre-seeded snapshot: a None snapshot would trigger a real ps
        // scan that cannot know about synthetic test panes.
        let mut snapshot = Some(process_snapshot(&ps_out));

        let mut sessions = test_session(vec![pane_untracked(pane_id, PaneStatus::Idle)]);
        sweep_dead_bg_shells(&mut sessions, &mut snapshot);

        assert!(sessions[0].windows[0].panes[0].bg_shell_cmd.is_some());
    }

    #[test]
    fn sweep_skips_the_scan_without_claude_panes_or_tracked_shells() {
        let mut snapshot: Option<ProcessSnapshot> = None;
        let mut sessions = test_session(vec![pane_untracked("%BG_SWEEP_SKIP", PaneStatus::Idle)]);
        sessions[0].windows[0].panes[0].agent = AgentType::Codex;
        sessions[0].windows[0].panes[0].pane_pid = None;

        sweep_dead_bg_shells(&mut sessions, &mut snapshot);
        assert!(snapshot.is_none(), "nothing to do, no scan");
    }

    // ─── clear_dead_bg_shells ───────────────────────────────────────

    fn pane_with_bg(id: &str, cmd: &str, status: PaneStatus) -> PaneInfo {
        let mut p = test_pane(id);
        p.bg_shell_cmd = Some(cmd.into());
        p.status = status;
        p.pane_pid = Some(100);
        p
    }

    fn process_snapshot(ps_out: &str) -> ProcessSnapshot {
        ProcessSnapshot::from_ps_output(ps_out)
    }

    #[test]
    fn clear_dead_bg_shells_retains_shell_present_in_ps_output() {
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_ALIVE";
        tmux::test_mock::set(pane_id, tmux::PANE_BG_CMD, "sleep 300");

        let mut sessions = test_session(vec![pane_with_bg(
            pane_id,
            "sleep 300",
            PaneStatus::Background,
        )]);
        let snapshot = process_snapshot("100 1 zsh /bin/zsh -c eval 'sleep 300' < /dev/null\n");

        clear_dead_bg_shells(&mut sessions, &snapshot);

        assert_eq!(
            sessions[0].windows[0].panes[0].bg_shell_cmd.as_deref(),
            Some("sleep 300"),
            "a matching ps line must leave the marker intact",
        );
        assert!(tmux::test_mock::contains(pane_id, tmux::PANE_BG_CMD));
    }

    #[test]
    fn clear_dead_bg_shells_ignores_matching_command_in_other_pane_tree() {
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_OTHER_PANE";
        tmux::test_mock::set(pane_id, tmux::PANE_BG_CMD, "sleep 300");
        tmux::test_mock::set(pane_id, tmux::PANE_STATUS, "background");

        let mut sessions = test_session(vec![pane_with_bg(
            pane_id,
            "sleep 300",
            PaneStatus::Background,
        )]);
        let snapshot = process_snapshot("100 1 zsh /bin/zsh\n200 1 zsh /bin/zsh -c 'sleep 300'\n");

        clear_dead_bg_shells(&mut sessions, &snapshot);

        let pane = &sessions[0].windows[0].panes[0];
        assert!(
            pane.bg_shell_cmd.is_none(),
            "a matching command outside the pane process tree must not keep the marker alive",
        );
        assert_eq!(pane.status, PaneStatus::Idle);
    }

    #[test]
    fn clear_dead_bg_shells_clears_when_shell_missing_and_downgrades_background() {
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_DEAD";
        tmux::test_mock::set(pane_id, tmux::PANE_BG_CMD, "sleep 300");
        tmux::test_mock::set(pane_id, tmux::PANE_STATUS, "background");

        let mut sessions = test_session(vec![pane_with_bg(
            pane_id,
            "sleep 300",
            PaneStatus::Background,
        )]);
        // ps output contains nothing matching "sleep 300".
        let snapshot = process_snapshot("100 1 zsh /bin/zsh\n200 1 ssh /usr/bin/ssh host\n");

        clear_dead_bg_shells(&mut sessions, &snapshot);

        let pane = &sessions[0].windows[0].panes[0];
        assert!(
            pane.bg_shell_cmd.is_none(),
            "local pane copy must be cleared so this tick's render reflects it",
        );
        assert_eq!(
            pane.status,
            PaneStatus::Idle,
            "background with a dead shell must downgrade to idle",
        );
        assert!(!tmux::test_mock::contains(pane_id, tmux::PANE_BG_CMD));
        assert_eq!(
            tmux::test_mock::get(pane_id, tmux::PANE_STATUS).as_deref(),
            Some("idle"),
        );
    }

    #[test]
    fn clear_dead_bg_shells_does_not_touch_non_background_status() {
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_STALE_RUNNING";
        tmux::test_mock::set(pane_id, tmux::PANE_STATUS, "running");
        tmux::test_mock::set(pane_id, tmux::PANE_BG_CMD, "npm run dev");

        let mut sessions = test_session(vec![pane_with_bg(
            pane_id,
            "npm run dev",
            PaneStatus::Running,
        )]);
        let snapshot = process_snapshot("100 1 zsh /bin/zsh\n");

        clear_dead_bg_shells(&mut sessions, &snapshot);

        let pane = &sessions[0].windows[0].panes[0];
        assert!(pane.bg_shell_cmd.is_none());
        assert_eq!(
            pane.status,
            PaneStatus::Running,
            "non-background status must be left alone",
        );
        assert_eq!(
            tmux::test_mock::get(pane_id, tmux::PANE_STATUS).as_deref(),
            Some("running"),
        );
    }

    #[test]
    fn clear_dead_bg_shells_sweeps_a_pidless_placeholder_as_dead() {
        // Audit B-51: a placeholder command with no tracked pid has no
        // verifiable process — skipping it kept such panes permanently
        // in `background`, because nothing could ever clear the marker.
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_PLACEHOLDER";
        tmux::test_mock::set(pane_id, tmux::PANE_BG_CMD, tmux::BG_CMD_PLACEHOLDER);
        tmux::test_mock::set(pane_id, tmux::PANE_STATUS, "background");

        let mut sessions = test_session(vec![pane_with_bg(
            pane_id,
            tmux::BG_CMD_PLACEHOLDER,
            PaneStatus::Background,
        )]);
        let snapshot = process_snapshot("");

        clear_dead_bg_shells(&mut sessions, &snapshot);

        let pane = &sessions[0].windows[0].panes[0];
        assert!(
            pane.bg_shell_cmd.is_none(),
            "an unverifiable placeholder sweeps as dead instead of pinning background forever",
        );
        assert!(!tmux::test_mock::contains(pane_id, tmux::PANE_BG_CMD));
        assert_eq!(pane.status, PaneStatus::Idle);
        assert_eq!(
            tmux::test_mock::get(pane_id, tmux::PANE_STATUS).as_deref(),
            Some("idle"),
        );
    }

    #[test]
    fn clear_dead_bg_shells_treats_prefix_collision_as_dead() {
        // Regression: a naive `str::contains` match kept the marker
        // alive forever when a shorter stored cmd was a prefix of a
        // live longer cmd.
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_PREFIX_COLLIDE";
        tmux::test_mock::set(pane_id, tmux::PANE_BG_CMD, "sleep 3");
        let mut sessions = test_session(vec![pane_with_bg(
            pane_id,
            "sleep 3",
            PaneStatus::Background,
        )]);
        let snapshot = process_snapshot("100 1 zsh /bin/zsh -c 'sleep 30' < /dev/null\n");

        clear_dead_bg_shells(&mut sessions, &snapshot);

        assert!(
            sessions[0].windows[0].panes[0].bg_shell_cmd.is_none(),
            "the marker for `sleep 3` must clear when only `sleep 30` is running",
        );
    }

    #[test]
    fn clear_dead_bg_shells_no_op_when_no_pane_has_bg_marker() {
        let _guard = tmux::test_mock::install();
        let mut sessions = test_session(vec![test_pane("%1")]);
        let snapshot = process_snapshot("100 1 zsh /bin/zsh\n");

        clear_dead_bg_shells(&mut sessions, &snapshot);

        assert!(sessions[0].windows[0].panes[0].bg_shell_cmd.is_none());
    }

    fn pane_with_bg_pid(id: &str, cmd: &str, pid: Option<u32>, status: PaneStatus) -> PaneInfo {
        let mut p = pane_with_bg(id, cmd, status);
        p.bg_shell_pid = pid;
        p
    }

    #[test]
    fn clear_dead_bg_shells_retains_spawn_by_pid_despite_arg_rewrite() {
        // Regression (Hermes orchestrator spawns): the stored command is
        // the raw string with quotes and $(cat …); the shell execs the
        // expanded form, so the ps line never contains the raw text and
        // the old string match downgraded a live pane within seconds.
        // With a PID tracked, liveness is a snapshot presence check.
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_PID_ALIVE";
        tmux::test_mock::set(
            pane_id,
            tmux::PANE_BG_CMD,
            "opencode run --title \"m13\" \"$(cat prompt.md)\" 2>&1",
        );
        tmux::test_mock::set(pane_id, tmux::PANE_BG_PID, "1126098");

        let mut sessions = test_session(vec![pane_with_bg_pid(
            pane_id,
            "opencode run --title \"m13\" \"$(cat prompt.md)\" 2>&1",
            Some(1126098),
            PaneStatus::Background,
        )]);
        // The expanded ps args share no verbatim substring with the raw
        // command beyond tokens, and the tree seed pid is absent — only
        // the PID check can keep this alive.
        let snapshot = process_snapshot(
            "1126098 1 opencode opencode run --title m13-run2 --model spark/x # M13 run 2 of 2 — day/night shading\n",
        );

        clear_dead_bg_shells(&mut sessions, &snapshot);

        assert_eq!(
            sessions[0].windows[0].panes[0].bg_shell_cmd.as_deref(),
            Some("opencode run --title \"m13\" \"$(cat prompt.md)\" 2>&1"),
            "a live PID must keep the marker regardless of arg rewriting",
        );
        assert!(tmux::test_mock::contains(pane_id, tmux::PANE_BG_CMD));
        assert!(tmux::test_mock::contains(pane_id, tmux::PANE_BG_PID));
    }

    #[test]
    fn clear_dead_bg_shells_clears_when_tracked_pid_is_gone() {
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_PID_DEAD";
        tmux::test_mock::set(pane_id, tmux::PANE_BG_CMD, "npm run dev");
        tmux::test_mock::set(pane_id, tmux::PANE_BG_PID, "9999");
        tmux::test_mock::set(pane_id, tmux::PANE_STATUS, "background");

        let mut sessions = test_session(vec![pane_with_bg_pid(
            pane_id,
            "npm run dev",
            Some(9999),
            PaneStatus::Background,
        )]);
        // PID 9999 exited; the pane tree still runs an identical-looking
        // command, but the tracked process is what matters.
        let snapshot = process_snapshot("100 1 zsh /bin/zsh -c 'npm run dev' < /dev/null\n");

        clear_dead_bg_shells(&mut sessions, &snapshot);

        let pane = &sessions[0].windows[0].panes[0];
        assert!(pane.bg_shell_cmd.is_none());
        assert_eq!(pane.bg_shell_pid, None);
        assert_eq!(pane.status, PaneStatus::Idle);
        assert!(!tmux::test_mock::contains(pane_id, tmux::PANE_BG_CMD));
        assert!(!tmux::test_mock::contains(pane_id, tmux::PANE_BG_PID));
    }

    #[test]
    fn clear_dead_bg_shells_pid_governs_placeholder_cmd() {
        // A placeholder command was previously unverifiable and skipped;
        // with a PID the sweep can now prove it dead.
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_PID_PLACEHOLDER";
        tmux::test_mock::set(pane_id, tmux::PANE_BG_CMD, tmux::BG_CMD_PLACEHOLDER);
        tmux::test_mock::set(pane_id, tmux::PANE_BG_PID, "77");
        tmux::test_mock::set(pane_id, tmux::PANE_STATUS, "background");

        let mut sessions = test_session(vec![pane_with_bg_pid(
            pane_id,
            tmux::BG_CMD_PLACEHOLDER,
            Some(77),
            PaneStatus::Background,
        )]);
        let snapshot = process_snapshot("100 1 zsh /bin/zsh\n");

        clear_dead_bg_shells(&mut sessions, &snapshot);

        let pane = &sessions[0].windows[0].panes[0];
        assert!(pane.bg_shell_cmd.is_none());
        assert_eq!(pane.status, PaneStatus::Idle);
    }

    #[test]
    fn clear_dead_bg_shells_pid_check_needs_no_pane_pid() {
        // A detached spawn can outlive the shell that seeded the pane
        // tree (or the pane pid can be unknown); the PID check must not
        // depend on `pane_pid` the way the string fallback does.
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_PID_NO_PANE_PID";
        tmux::test_mock::set(pane_id, tmux::PANE_BG_CMD, "opencode run");

        let mut p = pane_with_bg_pid(pane_id, "opencode run", Some(500), PaneStatus::Background);
        p.pane_pid = None;
        let mut sessions = test_session(vec![p]);
        let snapshot = process_snapshot("500 1 opencode opencode run --title x\n");

        clear_dead_bg_shells(&mut sessions, &snapshot);

        assert_eq!(
            sessions[0].windows[0].panes[0].bg_shell_cmd.as_deref(),
            Some("opencode run"),
        );
    }

    #[test]
    fn clear_dead_bg_shells_clears_started_at_when_downgrading_to_idle() {
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_CLOCK_CLEAR";
        tmux::test_mock::set(pane_id, tmux::PANE_BG_CMD, "sleep 300");
        tmux::test_mock::set(pane_id, tmux::PANE_STATUS, "background");
        tmux::test_mock::set(pane_id, tmux::PANE_STARTED_AT, "1700000000");

        let mut p = pane_with_bg(pane_id, "sleep 300", PaneStatus::Background);
        p.started_at = Some(1_700_000_000);
        let mut sessions = test_session(vec![p]);
        let snapshot = process_snapshot("100 1 zsh /bin/zsh\n");

        clear_dead_bg_shells(&mut sessions, &snapshot);

        let pane = &sessions[0].windows[0].panes[0];
        assert_eq!(pane.status, PaneStatus::Idle);
        assert_eq!(
            pane.started_at, None,
            "in-memory started_at must clear when downgrading to idle",
        );
        assert!(
            !tmux::test_mock::contains(pane_id, tmux::PANE_STARTED_AT),
            "@pane_started_at must be unset so the elapsed clock stops ticking on idle",
        );
    }

    #[test]
    fn clear_dead_bg_shells_does_not_clobber_racing_live_status() {
        // Snapshot saw `background`, but before this sweep ran a new turn
        // started and flipped live `@pane_status` to `running` with a fresh
        // `@pane_started_at`. The sweep must clear the dead bg marker
        // without downgrading the live status or clearing the new clock.
        let _guard = tmux::test_mock::install();
        let pane_id = "%BG_RACE";
        tmux::test_mock::set(pane_id, tmux::PANE_BG_CMD, "sleep 300");
        tmux::test_mock::set(pane_id, tmux::PANE_STATUS, "running");
        tmux::test_mock::set(pane_id, tmux::PANE_STARTED_AT, "1700000999");

        let mut p = pane_with_bg(pane_id, "sleep 300", PaneStatus::Background);
        p.started_at = Some(1_700_000_000);
        let mut sessions = test_session(vec![p]);
        let snapshot = process_snapshot("100 1 zsh /bin/zsh\n");

        clear_dead_bg_shells(&mut sessions, &snapshot);

        assert!(!tmux::test_mock::contains(pane_id, tmux::PANE_BG_CMD));
        assert_eq!(
            tmux::test_mock::get(pane_id, tmux::PANE_STATUS).as_deref(),
            Some("running"),
            "live status updated after the snapshot must not be clobbered to idle",
        );
        assert_eq!(
            tmux::test_mock::get(pane_id, tmux::PANE_STARTED_AT).as_deref(),
            Some("1700000999"),
            "live @pane_started_at must remain intact when downgrade is skipped",
        );
    }

    // ─── ps_line_matches_cmd ────────────────────────────────────────

    #[test]
    fn ps_line_matches_cmd_empty_cmd_never_matches() {
        assert!(!ps_line_matches_cmd("anything", ""));
        assert!(!ps_line_matches_cmd("", ""));
    }

    #[test]
    fn ps_line_matches_cmd_no_occurrence_is_false() {
        assert!(!ps_line_matches_cmd("/bin/zsh", "sleep 300"));
    }

    #[test]
    fn ps_line_matches_cmd_full_line_match() {
        assert!(ps_line_matches_cmd("sleep 300", "sleep 300"));
    }

    #[test]
    fn ps_line_matches_cmd_match_at_start() {
        assert!(ps_line_matches_cmd("sleep 300 --flag", "sleep 300"));
    }

    #[test]
    fn ps_line_matches_cmd_match_at_end() {
        assert!(ps_line_matches_cmd("/bin/zsh -c sleep 300", "sleep 300"));
    }

    #[test]
    fn ps_line_matches_cmd_rejects_trailing_alnum() {
        // Stored "sleep 3" must not match a live "sleep 30" process.
        assert!(!ps_line_matches_cmd("sleep 30", "sleep 3"));
        assert!(!ps_line_matches_cmd("/bin/zsh sleep 300 end", "sleep 3"));
    }

    #[test]
    fn ps_line_matches_cmd_rejects_leading_alnum() {
        // `mysleep 300` must not match `sleep 300`.
        assert!(!ps_line_matches_cmd("mysleep 300", "sleep 300"));
    }

    #[test]
    fn ps_line_matches_cmd_accepts_non_alnum_boundary_chars() {
        // Quotes, parens, semicolons — all count as word boundaries.
        assert!(ps_line_matches_cmd(
            "/bin/zsh -c 'sleep 300' end",
            "sleep 300"
        ));
        assert!(ps_line_matches_cmd("(sleep 300);", "sleep 300"));
    }

    #[test]
    fn ps_line_matches_cmd_multibyte_adjacent_treated_as_boundary() {
        // A non-ASCII char adjacent to the match must not panic and
        // must count as a boundary (the byte is not ASCII-alnum).
        assert!(ps_line_matches_cmd("🚀sleep 300", "sleep 300"));
        assert!(ps_line_matches_cmd("sleep 300🚀", "sleep 300"));
    }

    #[test]
    fn ps_line_matches_cmd_piped_cmd_matches_ps_line_with_pipe() {
        // Regression for Bug A: `sanitize_tmux_value` replaces `|` with
        // a space before writing `@pane_bg_cmd`, so the stored value
        // never contains a pipe. ps, however, emits the raw command line
        // with `|` intact — so callers must pre-normalize ps lines through
        // the same filter before this match can see the two sides as equal.
        let raw_line = "/bin/zsh -c 'tail -f log.txt | grep ERROR'";
        let normalized = sanitize_tmux_value(raw_line);
        let stored = "tail -f log.txt   grep ERROR"; // post-sanitize
        assert!(ps_line_matches_cmd(&normalized, stored));
    }

    #[test]
    fn ps_line_matches_cmd_newline_cmd_matches_ps_line() {
        // Same story for `\n` in the original command.
        let raw_line = "/bin/zsh -c 'echo one\necho two'";
        let normalized = sanitize_tmux_value(raw_line);
        let stored = "echo one echo two";
        assert!(ps_line_matches_cmd(&normalized, stored));
    }

    #[test]
    fn ps_line_matches_cmd_rejects_hyphenated_continuation() {
        // Regression for Bug B: `cargo-watch` must not match
        // `cargo-watch-bin` — `-` is part of the token, not a boundary.
        assert!(!ps_line_matches_cmd(
            "/usr/local/bin/cargo-watch-bin",
            "cargo-watch"
        ));
        assert!(!ps_line_matches_cmd("npm-run-all-ng foo", "npm-run-all"));
    }

    #[test]
    fn ps_line_matches_cmd_rejects_dot_continuation() {
        assert!(!ps_line_matches_cmd("node app.js.bak watch", "node app.js"));
    }

    #[test]
    fn ps_line_matches_cmd_accepts_path_prefixed_cmd() {
        // `/` stays a boundary so a bare `cargo-watch` still matches
        // the full-path form ps typically emits for installed binaries.
        assert!(ps_line_matches_cmd(
            "/usr/local/bin/cargo-watch",
            "cargo-watch"
        ));
        assert!(ps_line_matches_cmd(
            "./cargo-watch --watch src",
            "cargo-watch"
        ));
    }

    #[test]
    fn ps_line_matches_cmd_multiple_occurrences_one_valid_matches() {
        // If any occurrence satisfies the boundary check, return true.
        // First occurrence is glued to `mysleep 3`, second is standalone.
        assert!(ps_line_matches_cmd(
            "mysleep 30 /bin/sh sleep 30",
            "sleep 30"
        ));
    }

    // ─── dead-scan streak gate ──────────────────────────────────────

    fn scanned(pane_ids: &[&str]) -> HashSet<String> {
        pane_ids.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn dead_pane_teardown_clears_the_full_meta_key_set() {
        // Audit B-22: the teardown previously leaked @pane_session_title,
        // @pane_bg_pid, the pending-event markers, and the notification
        // dedup stamps — all of which poison the pane's next session
        // (a leaked title masks future titles, a leaked bg pid breaks
        // shell discovery, a leaked run-id suppresses notifications).
        // The canonical AGENT_PANE_META_KEYS set must clear entirely.
        let _guard = tmux::test_mock::install();
        let pane_id = "%DEAD_FULL";
        for key in tmux::AGENT_PANE_META_KEYS {
            tmux::test_mock::set(pane_id, key, "stale");
        }
        let mut state = AppState::new("%99".into());
        // A scan that examined the pane's tree and found no live agent
        // (the dead-scan streaks key off `scanned_agent_panes`). Two in
        // a row confirm the pane.
        let scan = |agent_scanned: HashSet<String>| crate::port::PaneProcessSnapshot {
            ports_by_pane: std::collections::HashMap::new(),
            command_by_pane: std::collections::HashMap::new(),
            live_agent_panes: HashSet::new(),
            scanned_panes: agent_scanned.clone(),
            scanned_agent_panes: agent_scanned,
            lsof_ok: true,
        };
        let scanned: HashSet<String> = [pane_id.to_string()].into_iter().collect();
        state.apply_process_snapshot(scan(scanned.clone()));
        state.apply_process_snapshot(scan(scanned));

        for key in tmux::AGENT_PANE_META_KEYS {
            assert!(
                !tmux::test_mock::contains(pane_id, key),
                "{key} must be unset by the teardown"
            );
        }
        assert!(state.pane_state(pane_id).is_none());
    }

    #[test]
    fn advance_dead_scan_streaks_first_miss_does_not_confirm() {
        let mut pane_states = PaneRuntimeMap::new();

        let dead = advance_dead_scan_streaks(&mut pane_states, &scanned(&["%1"]), &HashSet::new());

        assert!(dead.is_empty(), "one missed scan must not confirm death");
        assert_eq!(pane_states.get("%1").unwrap().dead_scan_streak, 1);
    }

    #[test]
    fn advance_dead_scan_streaks_second_consecutive_miss_confirms() {
        let mut pane_states = PaneRuntimeMap::new();

        advance_dead_scan_streaks(&mut pane_states, &scanned(&["%1"]), &HashSet::new());
        let dead = advance_dead_scan_streaks(&mut pane_states, &scanned(&["%1"]), &HashSet::new());

        assert_eq!(dead, vec!["%1".to_string()]);
    }

    #[test]
    fn advance_dead_scan_streaks_live_scan_resets_streak() {
        let mut pane_states = PaneRuntimeMap::new();
        let live: HashSet<String> = HashSet::from(["%1".to_string()]);

        advance_dead_scan_streaks(&mut pane_states, &scanned(&["%1"]), &HashSet::new());
        advance_dead_scan_streaks(&mut pane_states, &scanned(&["%1"]), &live);
        let dead = advance_dead_scan_streaks(&mut pane_states, &scanned(&["%1"]), &HashSet::new());

        assert!(
            dead.is_empty(),
            "a live scan in between must reset the streak"
        );
        assert_eq!(pane_states.get("%1").unwrap().dead_scan_streak, 1);
    }

    #[test]
    fn advance_dead_scan_streaks_leaves_unscanned_panes_untouched() {
        // A pane queued after the scan request was built was never
        // examined by that scan; punishing it with a miss would let a
        // brand-new pane decay toward teardown.
        let mut pane_states = PaneRuntimeMap::new();

        advance_dead_scan_streaks(&mut pane_states, &scanned(&["%1"]), &HashSet::new());

        assert!(pane_states.get("%2").is_none());
    }

    // ─── apply_process_snapshot port stickiness ─────────────────────

    /// A completed scan over `scanned` panes with `ports_by_pane` as the
    /// confirmed port sets (empty map with `lsof_ok` true: the probe ran
    /// and found nothing — a confirmed miss; `lsof_ok` false: the probe
    /// itself failed and the port set carries no evidence).
    fn port_snapshot(
        scanned: &[&str],
        ports_by_pane: std::collections::HashMap<String, Vec<u16>>,
        lsof_ok: bool,
    ) -> crate::port::PaneProcessSnapshot {
        crate::port::PaneProcessSnapshot {
            ports_by_pane,
            command_by_pane: std::collections::HashMap::new(),
            live_agent_panes: HashSet::new(),
            scanned_panes: scanned.iter().map(|id| id.to_string()).collect(),
            scanned_agent_panes: HashSet::new(),
            lsof_ok,
        }
    }

    #[test]
    fn apply_process_snapshot_publishes_confirmed_ports() {
        let mut state = AppState::new("%99".into());
        let ports = std::collections::HashMap::from([("%1".to_string(), vec![3000, 5173])]);

        state.apply_process_snapshot(port_snapshot(&["%1"], ports, true));

        assert_eq!(state.pane_state("%1").unwrap().ports, vec![3000, 5173]);
        assert_eq!(state.pane_state("%1").unwrap().port_miss_streak, 0);
    }

    #[test]
    fn apply_process_snapshot_holds_ports_through_one_miss() {
        // The rebind race: a dev server that restarts between the sweep's
        // `ps` and `lsof` probes is invisible for exactly one sweep. The
        // badge must not blink for a full refresh interval because of it.
        let mut state = AppState::new("%99".into());
        let ports = std::collections::HashMap::from([("%1".to_string(), vec![3000])]);
        state.apply_process_snapshot(port_snapshot(&["%1"], ports, true));

        state.apply_process_snapshot(port_snapshot(
            &["%1"],
            std::collections::HashMap::new(),
            true,
        ));

        assert_eq!(
            state.pane_state("%1").unwrap().ports,
            vec![3000],
            "one unconfirmed sweep must hold the previous badge"
        );
        assert_eq!(state.pane_state("%1").unwrap().port_miss_streak, 1);
    }

    #[test]
    fn apply_process_snapshot_clears_ports_after_two_consecutive_misses() {
        let mut state = AppState::new("%99".into());
        let ports = std::collections::HashMap::from([("%1".to_string(), vec![3000])]);
        state.apply_process_snapshot(port_snapshot(&["%1"], ports, true));

        state.apply_process_snapshot(port_snapshot(
            &["%1"],
            std::collections::HashMap::new(),
            true,
        ));
        state.apply_process_snapshot(port_snapshot(
            &["%1"],
            std::collections::HashMap::new(),
            true,
        ));

        assert!(
            state.pane_state("%1").unwrap().ports.is_empty(),
            "back-to-back misses prove the listener is gone"
        );
    }

    #[test]
    fn apply_process_snapshot_never_advances_streaks_on_a_failed_probe() {
        // Audit 2026-11-19 A2: a failed lsof probe (spawn error, 5s
        // timeout, error exit) produces the same empty port set as a
        // confirmed miss. Two failures in a row used to clear badges on
        // live dev servers; the probe's failure is now carried in
        // `lsof_ok` and neither the streak nor the badge may move.
        let mut state = AppState::new("%99".into());
        let ports = std::collections::HashMap::from([("%1".to_string(), vec![3000])]);
        state.apply_process_snapshot(port_snapshot(&["%1"], ports, true));

        state.apply_process_snapshot(port_snapshot(
            &["%1"],
            std::collections::HashMap::new(),
            false,
        ));
        state.apply_process_snapshot(port_snapshot(
            &["%1"],
            std::collections::HashMap::new(),
            false,
        ));
        state.apply_process_snapshot(port_snapshot(
            &["%1"],
            std::collections::HashMap::new(),
            false,
        ));

        assert_eq!(
            state.pane_state("%1").unwrap().ports,
            vec![3000],
            "probe failure is not evidence the listener died"
        );
        assert_eq!(state.pane_state("%1").unwrap().port_miss_streak, 0);

        // The next successful probe that finds nothing IS a miss: the
        // stickiness machinery resumes normally afterwards.
        state.apply_process_snapshot(port_snapshot(
            &["%1"],
            std::collections::HashMap::new(),
            true,
        ));
        state.apply_process_snapshot(port_snapshot(
            &["%1"],
            std::collections::HashMap::new(),
            true,
        ));
        assert!(
            state.pane_state("%1").unwrap().ports.is_empty(),
            "back-to-back confirmed misses still clear the badge"
        );
    }

    #[test]
    fn apply_process_snapshot_reconfirm_resets_the_miss_streak() {
        let mut state = AppState::new("%99".into());
        let ports = std::collections::HashMap::from([("%1".to_string(), vec![3000])]);
        let no_ports = std::collections::HashMap::new();

        state.apply_process_snapshot(port_snapshot(&["%1"], ports.clone(), true));
        state.apply_process_snapshot(port_snapshot(&["%1"], no_ports.clone(), true));
        // Confirmed again: the server came back (or the probe healed).
        state.apply_process_snapshot(port_snapshot(&["%1"], ports, true));
        // The next single miss must hold the badge again, not clear it.
        state.apply_process_snapshot(port_snapshot(&["%1"], no_ports, true));

        assert_eq!(
            state.pane_state("%1").unwrap().ports,
            vec![3000],
            "a live scan in between must reset the miss streak"
        );
    }

    #[test]
    fn apply_process_snapshot_leaves_unscanned_panes_untouched() {
        let mut state = AppState::new("%99".into());
        state.pane_state_mut("%1").ports = vec![8080];

        state.apply_process_snapshot(port_snapshot(
            &["%2"],
            std::collections::HashMap::new(),
            true,
        ));

        assert_eq!(
            state.pane_state("%1").unwrap().ports,
            vec![8080],
            "a pane the scan never examined must keep its badge"
        );
    }

    // ─── queue_approval_scan_if_due ─────────────────────────────────

    #[test]
    fn queue_approval_scan_includes_waiting_antigravity_panes() {
        // The worker's flagged set dies with the process, so a waiting
        // pane must be re-queued TUI-side: hooks no longer clear a sticky
        // agy wait, and only the worker's rescan can (prompt gone →
        // clear). A sidebar restart mid-prompt must still heal.
        let _guard = tmux::test_mock::install();
        let mut state = AppState::new("%99".into());
        let mut pane = test_pane("%AGY_WAITING");
        pane.agent = AgentType::Antigravity;
        pane.status = PaneStatus::Waiting;
        pane.wait_reason = "permission".into();

        state.queue_approval_scan_if_due(&test_session(vec![pane]));

        assert_eq!(
            state.take_pending_approval_scan(),
            Some(vec![("%AGY_WAITING".to_string(), true)]),
        );
    }

    #[test]
    fn queue_approval_scan_skips_idle_antigravity_and_waiting_other_agents() {
        let _guard = tmux::test_mock::install();
        let mut state = AppState::new("%99".into());
        let mut agy_idle = test_pane("%AGY_IDLE");
        agy_idle.agent = AgentType::Antigravity;
        agy_idle.status = PaneStatus::Idle;
        let mut claude_waiting = test_pane("%CLAUDE_WAITING");
        claude_waiting.agent = AgentType::Claude;
        claude_waiting.status = PaneStatus::Waiting;
        claude_waiting.wait_reason = "permission".into();

        state.queue_approval_scan_if_due(&test_session(vec![agy_idle, claude_waiting]));

        assert_eq!(state.take_pending_approval_scan(), None);
    }

    #[test]
    fn queue_approval_scan_carries_snapshot_status_per_pane() {
        // M-state-4: the worker's heal path keys off each pane's
        // snapshot-time status instead of a per-pane `show -v` probe, so
        // the queue must carry it — waiting panes heal, running ones
        // never do.
        let _guard = tmux::test_mock::install();
        let mut state = AppState::new("%99".into());
        let mut waiting = test_pane("%AGY_WAITING");
        waiting.agent = AgentType::Antigravity;
        waiting.status = PaneStatus::Waiting;
        waiting.wait_reason = "permission".into();
        let mut running = test_pane("%AGY_RUNNING");
        running.agent = AgentType::Antigravity;
        running.status = PaneStatus::Running;

        state.queue_approval_scan_if_due(&test_session(vec![waiting, running]));

        assert_eq!(
            state.take_pending_approval_scan(),
            Some(vec![
                ("%AGY_WAITING".to_string(), true),
                ("%AGY_RUNNING".to_string(), false),
            ]),
        );
    }

    // ─── queue_courier_drain_if_due ─────────────────────────────────

    #[test]
    fn queue_courier_drain_takes_idle_panes_with_queued_messages() {
        let _guard = tmux::test_mock::install();
        let mut state = AppState::new("%99".into());
        let mut idle_queued = test_pane("%IDLE_QUEUED");
        idle_queued.msg_queued = true;
        idle_queued.status = PaneStatus::Idle;
        let mut running_queued = test_pane("%RUNNING_QUEUED");
        running_queued.msg_queued = true;
        running_queued.status = PaneStatus::Running;
        let idle_clean = test_pane("%IDLE_CLEAN");

        state.queue_courier_drain_if_due(&test_session(vec![
            idle_queued,
            running_queued,
            idle_clean,
        ]));

        // Only the idle pane drains: a running recipient queues mid-turn
        // (spike P2) and the delivered message would flip it running
        // anyway — the next idle window drains the rest.
        assert_eq!(
            state.take_pending_courier_drain(),
            Some(vec!["%IDLE_QUEUED".to_string()]),
        );
        assert_eq!(state.take_pending_courier_drain(), None, "take clears");
    }

    #[test]
    fn queue_courier_drain_is_timer_gated() {
        let _guard = tmux::test_mock::install();
        let mut state = AppState::new("%99".into());
        let mut pane = test_pane("%IDLE_QUEUED");
        pane.msg_queued = true;
        pane.status = PaneStatus::Idle;

        state.queue_courier_drain_if_due(&test_session(vec![pane.clone()]));
        assert!(state.take_pending_courier_drain().is_some());

        // A second call inside the interval re-queues nothing (the
        // timer, not the pane set, gates it).
        state.queue_courier_drain_if_due(&test_session(vec![pane]));
        assert_eq!(state.take_pending_courier_drain(), None);
    }

    // ─── refresh_session_names ──────────────────────────────────────
    //
    // refresh_session_names no longer scans the filesystem itself; it
    // only consumes the cached `session_names` map populated by the
    // dedicated polling thread in `main.rs`. These tests pin that
    // contract: the function must apply the cached snapshot to every
    // pane and clear stale labels for panes whose session_id is no
    // longer in the map.

    fn pane_with_session(id: &str, session_id: &str) -> PaneInfo {
        let mut p = test_pane(id);
        p.session_id = Some(session_id.to_string());
        p
    }

    #[test]
    fn refresh_session_names_worktree_titles_replace_derived_names() {
        let mut in_worktree = pane_with_session("%1", "sess-a");
        in_worktree.worktree.name = "cb-feature".into();
        let renamed = {
            let mut p = pane_with_session("%2", "sess-b");
            p.worktree.name = "cb-other".into();
            p
        };
        let outside = pane_with_session("%3", "sess-c");
        let mut state = state_with_panes(vec![in_worktree, renamed, outside]);
        for (sid, name) in [
            ("sess-a", "repo-b6"),
            ("sess-b", "my-name"),
            ("sess-c", "repo-f8"),
        ] {
            state.sessions.names.insert(sid.into(), name.into());
        }
        state.sessions.derived.insert("sess-a".into());
        state.sessions.derived.insert("sess-c".into());

        let titles = |state: &AppState| -> Vec<String> {
            state.repo_groups[0]
                .panes
                .iter()
                .map(|(p, _)| p.session_name.clone())
                .collect()
        };

        state.refresh_session_names();
        assert_eq!(
            titles(&state),
            ["repo-b6", "my-name", "repo-f8"],
            "off: unchanged"
        );

        for (pane, _) in &mut state.repo_groups[0].panes {
            pane.session_name.clear();
        }
        state.global.worktree_titles = true;
        state.refresh_session_names();
        assert_eq!(titles(&state), ["cb-feature", "my-name", ""]);
    }

    fn state_with_panes(panes: Vec<PaneInfo>) -> AppState {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![crate::group::RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: panes
                .into_iter()
                .map(|p| (p, crate::group::PaneGitInfo::default()))
                .collect(),
        }];
        state
    }

    #[test]
    fn refresh_session_names_applies_cached_map_to_panes() {
        let mut state = state_with_panes(vec![
            pane_with_session("%1", "sess-a"),
            pane_with_session("%2", "sess-b"),
        ]);
        state.sessions.names.insert("sess-a".into(), "alpha".into());
        state.sessions.names.insert("sess-b".into(), "beta".into());

        state.refresh_session_names();

        let names: Vec<&str> = state.repo_groups[0]
            .panes
            .iter()
            .map(|(p, _)| p.session_name.as_str())
            .collect();
        assert_eq!(names, vec!["alpha", "beta"]);
    }

    #[test]
    fn refresh_session_names_leaves_label_empty_when_session_id_missing() {
        // Pane's session_id does not appear in the cached map (e.g. the
        // session JSON file was deleted). Starting from the empty slate
        // a fresh tmux parse produces, the label must stay empty so the
        // UI does not show a name for a session that is gone.
        let mut state = state_with_panes(vec![pane_with_session("%1", "sess-gone")]);
        // session_names is empty — no entry for sess-gone.

        state.refresh_session_names();

        assert!(
            state.repo_groups[0].panes[0].0.session_name.is_empty(),
            "session_name must stay empty when the cache has no entry"
        );
    }

    #[test]
    fn refresh_session_names_preserves_hook_provided_title() {
        // A non-empty session_name after the tmux parse is a
        // hook-provided title (`@pane_session_title`, e.g. opencode).
        // The `/rename` map must not overwrite or clear it, even when
        // the map has no entry for the pane's session.
        let mut state = state_with_panes(vec![pane_with_session("%1", "ses-opencode")]);
        state.repo_groups[0].panes[0].0.session_name = "Fix the login flow".into();
        // session_names is empty — the map only covers Claude.

        state.refresh_session_names();

        assert_eq!(
            state.repo_groups[0].panes[0].0.session_name, "Fix the login flow",
            "hook-provided titles must survive the map application"
        );
    }

    #[test]
    fn snapshot_rebuild_drops_labels_so_refresh_must_reapply_unconditionally() {
        // Regression for the `/rename` label reverting to the default
        // agent name one tick after it appeared.
        //
        // `apply_session_snapshot` rebuilds `repo_groups` from a fresh
        // tmux query, and a freshly parsed `PaneInfo` always carries an
        // empty `session_name` — tmux does not know about Claude's
        // session names. So `refresh` cannot gate `refresh_session_names`
        // on any change signal: the rebuild drops the label every tick.
        // Since audit B-14 the fold applies the map itself (before the
        // target rebuild, so `/` searches match), and this pins that the
        // label is restored within the same fold.
        let mut state = state_with_panes(vec![pane_with_session("%1", "sess-a")]);
        state.sessions.names.insert("sess-a".into(), "alpha".into());
        state.refresh_session_names();
        assert_eq!(state.repo_groups[0].panes[0].0.session_name, "alpha");

        let next_sessions = test_session(vec![pane_with_session("%1", "sess-a")]);
        state.apply_session_snapshot(
            next_sessions,
            Vec::new(),
            Vec::new(),
            std::time::Instant::now(),
        );

        assert_eq!(
            state.repo_groups[0].panes[0].0.session_name, "alpha",
            "the fold re-applies the polled map the rebuild dropped",
        );

        state.refresh_session_names();

        assert_eq!(
            state.repo_groups[0].panes[0].0.session_name, "alpha",
            "an unconditional re-apply keeps the label stable",
        );
    }

    #[test]
    fn refresh_session_names_preserves_hook_title_for_pane_with_no_session_id() {
        // Hook-provided titles are self-contained: the pane's tmux
        // option was written by the same hook flow that owns the
        // session id, so a missing session_id must not strip the title.
        let mut state = state_with_panes(vec![test_pane("%1")]);
        state.repo_groups[0].panes[0].0.session_name = "stray".into();
        state.sessions.names.insert("sess-a".into(), "alpha".into());

        state.refresh_session_names();

        assert_eq!(
            state.repo_groups[0].panes[0].0.session_name, "stray",
            "hook-provided titles must not depend on the session_id map"
        );
    }

    // ─── refresh on tmux query failure ──────────────────────────────

    #[test]
    fn refresh_preserves_state_when_tmux_query_fails() {
        // Regression: a failed `list-panes` call used to be applied as an
        // empty snapshot, pruning all per-pane runtime state and letting
        // `rebuild_row_targets` reset the repo filter to All — a reset
        // that was then persisted in a tmux global option and survived
        // restart. A transient failure must hold the previous snapshot.
        let _tmux_down = crate::tmux::test_fail_tmux::install();
        let mut state = state_with_panes(vec![test_pane("%1")]);
        state.global.repo_filter = crate::state::RepoFilter::Repo("myrepo".into());
        state.pane_state_mut("%1").ports = vec![3000];

        let _ = state.refresh();

        assert_eq!(
            state.repo_groups.len(),
            1,
            "a failed query must not prune the previous snapshot's groups"
        );
        assert_eq!(state.repo_groups[0].panes[0].0.pane_id, "%1");
        assert_eq!(
            state.global.repo_filter,
            crate::state::RepoFilter::Repo("myrepo".into()),
            "a failed query must not reset the repo filter"
        );
        assert_eq!(
            state.pane_state("%1").map(|s| s.ports.clone()),
            Some(vec![3000]),
            "a failed query must not wipe per-pane runtime state"
        );
    }

    // ─── mark_focused_pane_seen ─────────────────────────────────────

    fn pane_with_attention(id: &str, attention: PaneAttention) -> PaneInfo {
        let mut p = test_pane(id);
        p.attention = attention;
        p
    }

    #[test]
    fn mark_focused_pane_seen_clears_msg_unread() {
        // The read receipt: focusing the pane clears @pane_msg_unread
        // even when the attention flag is None — a delivered message
        // leaves the pane Idle with nothing flagged, and the badge must
        // still drop.
        let _guard = tmux::test_mock::install();
        let pane_id = "%FOCUSED_MSG";
        tmux::test_mock::set(pane_id, tmux::PANE_MSG_UNREAD, "2");
        let mut pane = pane_with_attention(pane_id, PaneAttention::None);
        pane.msg_unread = 2;
        let mut state = state_with_panes(vec![pane]);
        state.focus_state.sidebar_focused = false;
        state.focus_state.focused_pane_id = Some(pane_id.into());

        state.mark_focused_pane_seen(true, true);

        assert!(
            !tmux::test_mock::contains(pane_id, tmux::PANE_MSG_UNREAD),
            "focusing the pane must clear the unread count in tmux"
        );
        assert_eq!(
            state.repo_groups[0].panes[0].0.msg_unread, 0,
            "in-memory count must clear so the badge drops this tick"
        );
    }

    #[test]
    fn mark_focused_pane_seen_leaves_other_panes_msg_unread() {
        let _guard = tmux::test_mock::install();
        let focused = "%FOCUSED_MSG";
        let other = "%OTHER_MSG";
        let mut focused_pane = pane_with_attention(focused, PaneAttention::None);
        focused_pane.msg_unread = 1;
        let mut other_pane = pane_with_attention(other, PaneAttention::None);
        other_pane.msg_unread = 5;
        tmux::test_mock::set(focused, tmux::PANE_MSG_UNREAD, "1");
        tmux::test_mock::set(other, tmux::PANE_MSG_UNREAD, "5");
        let mut state = state_with_panes(vec![focused_pane, other_pane]);
        state.focus_state.sidebar_focused = false;
        state.focus_state.focused_pane_id = Some(focused.into());

        state.mark_focused_pane_seen(true, true);

        assert!(
            tmux::test_mock::contains(other, tmux::PANE_MSG_UNREAD),
            "only the focused pane's unread count clears"
        );
    }

    #[test]
    fn mark_focused_pane_seen_clears_done_flag_on_focus() {
        let _guard = tmux::test_mock::install();
        let pane_id = "%FOCUSED_DONE";
        tmux::test_mock::set(pane_id, tmux::PANE_ATTENTION, "done");
        let mut state = state_with_panes(vec![pane_with_attention(pane_id, PaneAttention::Done)]);
        state.focus_state.sidebar_focused = false;
        state.focus_state.focused_pane_id = Some(pane_id.into());

        state.mark_focused_pane_seen(true, true);

        assert!(
            !tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION),
            "focusing the pane must drop the done-unseen flag in tmux"
        );
        assert_eq!(
            state.repo_groups[0].panes[0].0.attention,
            PaneAttention::None,
            "in-memory flag must clear so the same tick stops pulsing"
        );
    }

    /// A finish observed mid-snapshot must survive the min-flash grace
    /// when its pane already holds focus: the stale-surviving
    /// `pane_active` marker in the sidebar's window is not an
    /// observation of the user having read the result. Without this,
    /// hook's `@pane_attention=done` landed and was consumed within one
    /// tick — the row read idle with never a visible pulse (the agent
    /// analogue of the window-pane flash grace).
    #[test]
    fn done_flag_survives_focus_within_min_flash_grace() {
        let _guard = tmux::test_mock::install();
        let pane_id = "%GRACE_DONE";
        tmux::test_mock::set(pane_id, tmux::PANE_ATTENTION, "done");
        let mut state = state_with_panes(vec![pane_with_attention(pane_id, PaneAttention::Done)]);
        state.now = 10_000;
        state.focus_state.sidebar_focused = false;
        state.focus_state.focused_pane_id = Some(pane_id.into());

        // Simulate the snapshot stamp: the sidebar observed the flag now.
        state.pane_state_mut(pane_id).attention_since = Some(state.now);

        state.mark_focused_pane_seen(true, true);

        assert!(
            tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION),
            "a fresh done flag must survive focus for the flash grace"
        );
        assert_eq!(
            state.repo_groups[0].panes[0].0.attention,
            PaneAttention::Done,
            "in-memory flag must clear so the same tick keeps pulsing"
        );
    }

    #[test]
    fn done_flag_consumed_after_grace_expires() {
        // Same setup, aged past ATTENTION_MIN_FLASH_SECS: focus consumes
        // the flag exactly like the pre-grace behavior.
        let _guard = tmux::test_mock::install();
        let pane_id = "%AGED_DONE";
        tmux::test_mock::set(pane_id, tmux::PANE_ATTENTION, "done");
        let mut state = state_with_panes(vec![pane_with_attention(pane_id, PaneAttention::Done)]);
        state.now = 10_000;
        state.focus_state.sidebar_focused = false;
        state.focus_state.focused_pane_id = Some(pane_id.into());
        state.pane_state_mut(pane_id).attention_since =
            Some(state.now.saturating_sub(ATTENTION_MIN_FLASH_SECS + 1));

        state.mark_focused_pane_seen(true, true);

        assert!(
            !tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION),
            "after the grace, focusing the pane consumes the done flag"
        );
        assert_eq!(
            state.repo_groups[0].panes[0].0.attention,
            PaneAttention::None
        );
    }

    #[test]
    fn update_attention_stamps_observes_new_done_flags_once() {
        // The stamp is taken on first observation and unset when the flag
        // clears, so a later turn's completion re-arms its own grace.
        let _guard = tmux::test_mock::install();
        let pane_id = "%STAMPED_DONE";
        let mut state = state_with_panes(vec![pane_with_attention(pane_id, PaneAttention::Done)]);
        state.now = 5_000;

        state.update_attention_stamps();
        assert_eq!(
            state.pane_state(pane_id).and_then(|s| s.attention_since),
            Some(5_000),
            "first observation stamps the flag"
        );

        state.now = 8_000;
        state.update_attention_stamps();
        assert_eq!(
            state.pane_state(pane_id).and_then(|s| s.attention_since),
            Some(5_000),
            "a still-set flag keeps its original stamp"
        );

        if let Some(pane) = state
            .repo_groups
            .iter_mut()
            .flat_map(|g| g.panes.iter_mut())
            .map(|(pane, _)| pane)
            .find(|pane| pane.pane_id == pane_id)
        {
            pane.attention = PaneAttention::None;
        }
        state.update_attention_stamps();
        assert_eq!(
            state.pane_state(pane_id).and_then(|s| s.attention_since),
            None,
            "a cleared flag resets the stamp so the next completion re-arms"
        );
    }

    #[test]
    fn update_attention_stamps_ignores_notification_flags() {
        // Notification (permission / question prompts) must clear on
        // focus immediately — the grace is scoped to the Done pulse.
        let _guard = tmux::test_mock::install();
        let pane_id = "%WAITING_UNSTAMPED";
        let mut state = state_with_panes(vec![pane_with_attention(
            pane_id,
            PaneAttention::Notification,
        )]);
        state.now = 5_000;

        state.update_attention_stamps();
        assert_eq!(
            state.pane_state(pane_id).and_then(|s| s.attention_since),
            None
        );
        state.focus_state.sidebar_focused = false;
        state.focus_state.focused_pane_id = Some(pane_id.into());
        state.mark_focused_pane_seen(true, true);
        assert!(
            !tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION),
            "notification flag clears on focus with no grace"
        );
    }

    #[test]
    fn mark_focused_pane_seen_clears_notification_flag_on_focus() {
        let _guard = tmux::test_mock::install();
        let pane_id = "%FOCUSED_WAITING";
        tmux::test_mock::set(pane_id, tmux::PANE_ATTENTION, "notification");
        let mut state = state_with_panes(vec![pane_with_attention(
            pane_id,
            PaneAttention::Notification,
        )]);
        state.focus_state.sidebar_focused = false;
        state.focus_state.focused_pane_id = Some(pane_id.into());

        state.mark_focused_pane_seen(true, true);

        assert!(!tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION));
        assert_eq!(
            state.repo_groups[0].panes[0].0.attention,
            PaneAttention::None
        );
    }

    #[test]
    fn mark_focused_pane_seen_skips_when_sidebar_holds_focus() {
        let _guard = tmux::test_mock::install();
        let pane_id = "%SIDEBAR_FOCUSED";
        tmux::test_mock::set(pane_id, tmux::PANE_ATTENTION, "done");
        let mut state = state_with_panes(vec![pane_with_attention(pane_id, PaneAttention::Done)]);
        state.focus_state.sidebar_focused = true;
        state.focus_state.focused_pane_id = Some(pane_id.into());

        state.mark_focused_pane_seen(true, true);

        assert!(
            tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION),
            "reading the sidebar list is not reading the output — flag must survive"
        );
        assert_eq!(
            state.repo_groups[0].panes[0].0.attention,
            PaneAttention::Done
        );
    }

    #[test]
    fn mark_focused_pane_seen_in_popup_mode_uses_the_pinned_pane() {
        // Popup mode pins TMUX_PANE to the window's active pane and forces
        // sidebar_focused true (the popup holds keyboard focus), so the
        // split-mode focus resolution would skip and flags would never be
        // consumed — the ring would flash forever no matter how long the
        // user works in the agent pane. The pinned pane is the seen pane.
        let _guard = tmux::test_mock::install();
        let pane_id = "%POPUP_PINNED";
        tmux::test_mock::set(pane_id, tmux::PANE_ATTENTION, "done");
        let mut state = state_with_panes(vec![pane_with_attention(pane_id, PaneAttention::Done)]);
        state.popup_mode = true;
        state.tmux_pane = pane_id.to_string();
        state.focus_state.sidebar_focused = true; // forced by refresh() in popup mode
        state.focus_state.focused_pane_id = None; // pinned pane is excluded from resolution

        state.mark_focused_pane_seen(true, true);

        assert!(
            !tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION),
            "popup mode must consume the pinned pane's done flag"
        );
        assert_eq!(
            state.repo_groups[0].panes[0].0.attention,
            PaneAttention::None
        );
    }

    #[test]
    fn mark_focused_pane_seen_in_popup_mode_honors_the_done_grace() {
        // Same popup setup, but the flag was observed just now: the
        // min-flash grace applies so the pulse is actually rendered.
        let _guard = tmux::test_mock::install();
        let pane_id = "%POPUP_GRACE";
        tmux::test_mock::set(pane_id, tmux::PANE_ATTENTION, "done");
        let mut state = state_with_panes(vec![pane_with_attention(pane_id, PaneAttention::Done)]);
        state.popup_mode = true;
        state.tmux_pane = pane_id.to_string();
        state.now = 10_000;
        state.focus_state.sidebar_focused = true;
        state.focus_state.focused_pane_id = None;
        state.pane_state_mut(pane_id).attention_since = Some(state.now);

        state.mark_focused_pane_seen(true, true);

        assert!(
            tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION),
            "a fresh done flag must survive even in popup mode"
        );
    }

    #[test]
    fn mark_focused_pane_seen_leaves_other_panes_flagged() {
        let _guard = tmux::test_mock::install();
        let flagged = "%UNSEEN_DONE";
        tmux::test_mock::set(flagged, tmux::PANE_ATTENTION, "done");
        let mut state = state_with_panes(vec![
            pane_with_attention(flagged, PaneAttention::Done),
            test_pane("%OTHER"),
        ]);
        state.focus_state.sidebar_focused = false;
        state.focus_state.focused_pane_id = Some("%OTHER".into());

        state.mark_focused_pane_seen(true, true);

        assert!(
            tmux::test_mock::contains(flagged, tmux::PANE_ATTENTION),
            "focusing a different pane must not consume this pane's done flag"
        );
        assert_eq!(
            state.repo_groups[0].panes[0].0.attention,
            PaneAttention::Done
        );
    }

    #[test]
    fn mark_focused_pane_seen_ignores_unflagged_focused_pane() {
        let _guard = tmux::test_mock::install();
        let mut state = state_with_panes(vec![test_pane("%CLEAN")]);
        state.focus_state.sidebar_focused = false;
        state.focus_state.focused_pane_id = Some("%CLEAN".into());

        state.mark_focused_pane_seen(true, true);

        assert!(!tmux::test_mock::contains("%CLEAN", tmux::PANE_ATTENTION));
    }

    #[test]
    fn mark_focused_pane_seen_skips_when_sidebar_window_inactive() {
        // Regression: `find_active_pane` resolves the active pane of the
        // sidebar's own window, and that `pane_active` marker survives
        // after the user switches to another window. Without the
        // `window_active` gate, a permission-prompt flag on that leftover
        // pane was consumed within a second while the user was elsewhere.
        let _guard = tmux::test_mock::install();
        let pane_id = "%AWAY_WINDOW";
        tmux::test_mock::set(pane_id, tmux::PANE_ATTENTION, "notification");
        let mut state = state_with_panes(vec![pane_with_attention(
            pane_id,
            PaneAttention::Notification,
        )]);
        state.focus_state.sidebar_focused = false;
        state.focus_state.focused_pane_id = Some(pane_id.into());

        state.mark_focused_pane_seen(false, true);

        assert!(
            tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION),
            "the sidebar's window is not on screen — flag must survive"
        );
        assert_eq!(
            state.repo_groups[0].panes[0].0.attention,
            PaneAttention::Notification
        );
    }

    #[test]
    fn mark_focused_pane_seen_skips_when_session_detached() {
        // Regression: `window_active` is session-scoped and survives a
        // detached client, so a session with no attached client still
        // passed the window-active gate — and the focused pane's flag
        // was eaten by the 5s grace while nobody could be looking
        // (reproduced live 2026-12-09: hook Stop fires with zero
        // clients, @pane_attention=done consumed ~6s later; the user
        // reattaches to a gray idle row instead of the unseen pulse).
        // `session_attached` mirrors the filter
        // `mark_active_window_panes_seen` applies to window panes.
        let _guard = tmux::test_mock::install();
        let pane_id = "%DETACHED_DONE";
        tmux::test_mock::set(pane_id, tmux::PANE_ATTENTION, "done");
        let mut state = state_with_panes(vec![pane_with_attention(pane_id, PaneAttention::Done)]);
        // Aged past the grace: only the detached gate may save the flag.
        state.now = 10_000;
        state.pane_state_mut(pane_id).attention_since =
            Some(state.now - crate::state::refresh::ATTENTION_MIN_FLASH_SECS - 1);
        state.focus_state.sidebar_focused = false;
        state.focus_state.focused_pane_id = Some(pane_id.into());

        state.mark_focused_pane_seen(true, false);

        assert!(
            tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION),
            "no client is attached — the flag must survive until focus"
        );
        assert_eq!(
            state.repo_groups[0].panes[0].0.attention,
            PaneAttention::Done,
            "in-memory flag must keep pulsing while detached"
        );
    }

    // ─── window_has_only_own_pane (stranded-sidebar self-close) ──────

    #[test]
    fn window_has_only_own_pane_true_when_sidebar_is_alone() {
        let panes = vec![("%9".to_string(), true, "/tmp".to_string())];
        assert!(window_has_only_own_pane(&panes, "%9"));
    }

    #[test]
    fn window_has_only_own_pane_false_with_sibling_pane() {
        let panes = vec![
            ("%9".to_string(), false, "/tmp".to_string()),
            ("%1".to_string(), true, "/tmp".to_string()),
        ];
        assert!(!window_has_only_own_pane(&panes, "%9"));
    }

    #[test]
    fn window_has_only_own_pane_false_when_own_pane_missing() {
        // A snapshot that raced the sidebar pane's own removal lists no
        // panes at all — or other panes without ours. Either way the
        // self-close must not fire: only positive evidence counts.
        assert!(!window_has_only_own_pane(&[], "%9"));
        let panes = vec![("%1".to_string(), true, "/tmp".to_string())];
        assert!(!window_has_only_own_pane(&panes, "%9"));
    }

    // ─── own-pane cwd mirror (window auto-name protection) ───────────

    #[test]
    fn own_pane_cwd_target_prefers_the_active_real_pane() {
        // The active pane is what tmux's automatic-rename derives the
        // window name from, so its path is the one to mirror.
        let panes = vec![
            ("%99".to_string(), true, "/sidebar".to_string()),
            ("%1".to_string(), true, "/repo".to_string()),
            ("%2".to_string(), false, "/other".to_string()),
        ];
        assert_eq!(own_pane_cwd_target(&panes, "%99"), Some("/repo"));
    }

    #[test]
    fn own_pane_cwd_target_skips_empty_paths() {
        // A pane whose path failed to parse must not become the mirror.
        let panes = vec![("%1".to_string(), true, String::new())];
        assert_eq!(own_pane_cwd_target(&panes, "%99"), None);
        let panes = vec![("%1".to_string(), true, String::new())];
        assert_eq!(own_pane_cwd_seed(&panes, "%99"), None);
    }

    #[test]
    fn own_pane_cwd_seed_falls_back_to_the_first_real_pane() {
        // Seed case: nothing active (the auto-created sidebar took focus
        // before any real pane was seen), so the first real pane with a
        // path seeds the mirror.
        let panes = vec![
            ("%99".to_string(), true, "/sidebar".to_string()),
            ("%1".to_string(), false, "/repo".to_string()),
        ];
        assert_eq!(own_pane_cwd_target(&panes, "%99"), None);
        assert_eq!(own_pane_cwd_seed(&panes, "%99"), Some("/repo"));
    }

    #[test]
    fn own_pane_cwd_selectors_none_without_real_panes() {
        // A stranded sidebar (window holds only itself) has nothing to
        // mirror, and a path-less window neither.
        assert_eq!(own_pane_cwd_target(&[], "%99"), None);
        assert_eq!(own_pane_cwd_seed(&[], "%99"), None);
        let panes = vec![("%99".to_string(), true, "/sidebar".to_string())];
        assert_eq!(own_pane_cwd_target(&panes, "%99"), None);
        assert_eq!(own_pane_cwd_seed(&panes, "%99"), None);
    }

    #[test]
    fn own_pane_cwd_tracks_the_active_pane_and_holds_when_the_sidebar_takes_focus() {
        let mut state = AppState::new("%99".into());
        let fetched_at = std::time::Instant::now();
        // A real pane is active: the mirror follows its directory.
        state.apply_session_snapshot(
            Vec::new(),
            Vec::new(),
            vec![
                ("%99".into(), true, "/sidebar".into()),
                ("%1".into(), true, "/repo".into()),
            ],
            fetched_at,
        );
        assert_eq!(state.own_pane_cwd.as_deref(), Some("/repo"));
        // The user steps into the sidebar (no real pane active): the
        // mirror holds the window's working directory instead of swinging
        // to an arbitrary sibling.
        state.apply_session_snapshot(
            Vec::new(),
            Vec::new(),
            vec![
                ("%99".into(), true, "/sidebar".into()),
                ("%1".into(), false, "/repo".into()),
                ("%2".into(), false, "/other".into()),
            ],
            fetched_at,
        );
        assert_eq!(state.own_pane_cwd.as_deref(), Some("/repo"));
        // Work moves to another pane: the mirror follows it.
        state.apply_session_snapshot(
            Vec::new(),
            Vec::new(),
            vec![
                ("%99".into(), true, "/sidebar".into()),
                ("%2".into(), true, "/work".into()),
            ],
            fetched_at,
        );
        assert_eq!(state.own_pane_cwd.as_deref(), Some("/work"));
    }

    #[test]
    fn own_pane_cwd_tracks_nothing_in_popup_mode() {
        // A popup has no pane of its own, so there is no window name to
        // protect — and the pinned TMUX_PANE belongs to a real pane the
        // mirror must never adopt as "the sidebar pane".
        let mut state = AppState::new("%99".into());
        state.popup_mode = true;
        state.apply_session_snapshot(
            Vec::new(),
            Vec::new(),
            vec![("%1".into(), true, "/repo".into())],
            std::time::Instant::now(),
        );
        assert!(state.own_pane_cwd.is_none());
    }

    // ─── stale snapshot vs. optimistic focus writes ──────────────────

    /// A listing captured before the jump (the pre-jump world: the old
    /// agent active, the sidebar focused) landing after the optimistic
    /// write must not rename the target — this is the selection
    /// highlight visibly jumping back to the row the user just left.
    #[test]
    fn stale_snapshot_does_not_rename_the_jump_target() {
        let mut state = AppState::new("%99".into());
        let fetched_at = std::time::Instant::now();
        state.focus_state.focused_pane_id = Some("%2".into());
        // A nanosecond after the listing: ordering must hold by
        // construction, not by the clock advancing between two
        // `Instant::now()` calls — on Apple Silicon the monotonic
        // counter ticks every ~42ns, so adjacent calls can land in the
        // same tick and an equality would read the listing as fresh.
        state.focus_state.focus_written_at = Some(fetched_at + std::time::Duration::from_nanos(1));

        state.apply_session_snapshot(
            Vec::new(),
            Vec::new(),
            vec![("%1".into(), true, "/tmp".into())],
            fetched_at,
        );

        assert_eq!(
            state.focus_state.focused_pane_id.as_deref(),
            Some("%2"),
            "the pre-jump listing is older than the optimistic write"
        );
    }

    #[test]
    fn fresh_snapshot_still_renames_the_target_after_a_jump() {
        let mut state = AppState::new("%99".into());
        state.focus_state.focused_pane_id = Some("%1".into());
        state.focus_state.focus_written_at = Some(std::time::Instant::now());
        // The listing is captured after the write: it may (and must) rule.
        let listing = vec![("%2".into(), true, "/tmp".into())];
        state.find_focused_pane_from(&listing, std::time::Instant::now());

        assert_eq!(state.focus_state.focused_pane_id.as_deref(), Some("%2"));
    }

    #[test]
    fn stale_snapshot_does_not_resurrect_the_pre_jump_focus_flag() {
        let mut state = AppState::new("%99".into());
        let fetched_at = std::time::Instant::now();
        // The jump dropped the flag and stamped the write; the stale
        // listing still claims the sidebar pane is active.
        state.focus_state.sidebar_focused = false;
        // A nanosecond after the listing: ordering must hold by
        // construction, not by the clock advancing between two
        // `Instant::now()` calls — on Apple Silicon the monotonic
        // counter ticks every ~42ns, so adjacent calls can land in the
        // same tick and an equality would read the listing as fresh.
        state.focus_state.focus_written_at = Some(fetched_at + std::time::Duration::from_nanos(1));

        let snapshot = TmuxSnapshot {
            sessions: Vec::new(),
            process_snapshot: None,
            sidebar_pane_active: true,
            sidebar_window_active: true,
            sidebar_session_attached: true,
            sidebar_window_panes: vec![("%99".into(), true, "/tmp".into())],
            other_panes: Vec::new(),
        };
        state.apply_snapshot(snapshot, fetched_at);

        assert!(
            !state.focus_state.sidebar_focused,
            "the stale claim must not re-light the selection background"
        );
    }

    #[test]
    fn apply_session_snapshot_leaves_git_resolution_to_the_worker() {
        // Audit 2026-11-25 H-state-1: the fold must not resolve git info
        // inline. The startup priming this replaced ran several serial
        // git spawns per distinct pane cwd on the render thread — tens
        // of seconds of white-screen per hung path — so the cache stays
        // empty here and the groups fall back to the anchor keys until
        // the resolver worker's first reply lands. The manifest dir is a
        // real git checkout: the old inline priming would have resolved
        // it.
        let mut state = AppState::new("%99".into());
        let mut pane = test_pane("%1");
        pane.path = env!("CARGO_MANIFEST_DIR").into();
        state.apply_session_snapshot(
            test_session(vec![pane]),
            Vec::new(),
            Vec::new(),
            std::time::Instant::now(),
        );

        assert!(
            state.git_info_cache.is_empty(),
            "the fold must not resolve git info on the render thread"
        );
        // One pane, one group — keyed by its anchor path until the
        // worker's reply re-keys it to the repo root.
        assert_eq!(state.repo_groups.len(), 1);
    }

    #[test]
    fn apply_session_snapshot_sets_stranded_flag_when_sidebar_is_last_pane() {
        let mut state = AppState::new("%99".into());

        // Window still has a sibling pane: no self-close.
        state.apply_session_snapshot(
            Vec::new(),
            Vec::new(),
            vec![
                ("%99".to_string(), false, "/tmp".to_string()),
                ("%1".to_string(), true, "/tmp".to_string()),
            ],
            std::time::Instant::now(),
        );
        assert!(!state.window_has_no_other_panes);

        // Sibling gone: the sidebar is now the window's only pane.
        state.apply_session_snapshot(
            Vec::new(),
            Vec::new(),
            vec![("%99".to_string(), true, "/tmp".to_string())],
            std::time::Instant::now(),
        );
        assert!(state.window_has_no_other_panes);
    }

    #[test]
    fn apply_session_snapshot_never_sets_stranded_flag_in_popup_mode() {
        // A popup has no pane of its own — `tmux_pane` is the anchor
        // pane captured at open time. Its window legitimately contains
        // just that one pane, which must not pop the sidebar down.
        let mut state = AppState::new("%99".into());
        state.popup_mode = true;

        state.apply_session_snapshot(
            Vec::new(),
            Vec::new(),
            vec![("%99".to_string(), true, "/tmp".to_string())],
            std::time::Instant::now(),
        );

        assert!(!state.window_has_no_other_panes);
    }

    // ─── audit 2026-11-28: fold ordering + proxy focus ──────────────

    #[test]
    fn apply_session_snapshot_matches_searches_by_polled_session_name() {
        // Audit B-14: the target rebuild's `/` search matching includes
        // `session_name`, and the fresh parse carries empty names — the
        // fold must apply the polled name map BEFORE rebuilding targets,
        // or a search matching a polled title omitted the row the
        // renderer still drew (Enter/clicks then acted on the wrong pane
        // or nothing at all).
        let mut state = state_with_panes(vec![pane_with_session("%1", "sess-a")]);
        state
            .sessions
            .names
            .insert("sess-a".into(), "renamed-alpha".into());
        state.search.query = "renamed-alpha".into();

        let next_sessions = test_session(vec![pane_with_session("%1", "sess-a")]);
        state.apply_session_snapshot(
            next_sessions,
            Vec::new(),
            Vec::new(),
            std::time::Instant::now(),
        );

        assert_eq!(
            state
                .layout
                .pane_row_targets
                .iter()
                .map(|t| t.pane_id.as_str())
                .collect::<Vec<_>>(),
            vec!["%1"],
            "the search matched the polled session title in the same fold"
        );
    }

    /// An on-screen non-agent pane in the sidebar's own window: with the
    /// agent fixture below, proxy focus has everything it needs to name
    /// `%1` as the stand-in.
    fn on_screen_other_pane(pane_id: &str) -> crate::tmux::OtherPane {
        crate::tmux::OtherPane {
            session_name: "main".into(),
            session_attached: true,
            window_id: "@0".into(),
            window_index: 0,
            window_name: "work".into(),
            window_active: true,
            pane_id: pane_id.into(),
            pane_active: true,
            attention: PaneAttention::None,
            path: "/tmp".into(),
            command: "nvim".into(),
            command_args: None,
            pane_pid: None,
            status: crate::tmux::WindowStatus::Idle,
            last_cmd: None,
            last_exit: None,
            pane_title: String::new(),
            flagged: false,
        }
    }

    fn own_session_snapshot(pane: PaneInfo) -> Vec<SessionInfo> {
        vec![SessionInfo {
            session_name: "main".into(),
            windows: vec![WindowInfo {
                window_id: "@0".into(),
                window_name: "work".into(),
                window_active: true,
                auto_rename: false,
                panes: vec![pane],
            }],
        }]
    }

    #[test]
    fn stale_snapshot_does_not_repopulate_the_proxy_focus() {
        // Audit B-31: a listing fetched before an optimistic focus write
        // must not recompute the proxy — the jump cleared it, and a
        // stale recomputation flashed the active bar straight back to
        // the row the user left.
        let mut state = AppState::new("%99".into());
        let fetched_at = std::time::Instant::now();
        state.focus_state.focused_pane_id = Some("%1".into());
        // A nanosecond after the listing (see the stale-focus tests
        // above for why plain equality is not enough).
        state.focus_state.focus_written_at = Some(fetched_at + std::time::Duration::from_nanos(1));

        let mut pane = test_pane("%1");
        pane.tmux_session = "main".into();
        pane.window_index = 0;
        state.apply_session_snapshot(
            own_session_snapshot(pane),
            vec![on_screen_other_pane("%10")],
            vec![
                ("%99".into(), false, "/tmp".into()),
                ("%1".into(), true, "/tmp".into()),
            ],
            fetched_at,
        );

        assert!(state.focus_state.proxy_focused_pane_id.is_none());
    }

    #[test]
    fn fresh_snapshot_recomputes_the_proxy_for_a_hidden_cursor() {
        // The healthy half of the B-31 gate: a fresh listing still
        // resolves the proxy, scoped to the sidebar's own session.
        let mut state = AppState::new("%99".into());
        state.focus_state.focused_pane_id = Some("%10".into());
        state.global.show_windows = false;

        let mut pane = test_pane("%1");
        pane.tmux_session = "main".into();
        pane.window_index = 0;
        // Inactive siblings: `find_focused_pane_from` must not rename
        // the focus this fixture parked on the hidden process pane.
        state.apply_session_snapshot(
            own_session_snapshot(pane),
            vec![on_screen_other_pane("%10")],
            vec![
                ("%99".into(), false, "/tmp".into()),
                ("%1".into(), false, "/tmp".into()),
            ],
            std::time::Instant::now(),
        );

        assert_eq!(
            state.focus_state.proxy_focused_pane_id.as_deref(),
            Some("%1"),
            "the own-session cursor's window names its first agent"
        );
    }

    #[test]
    fn fresh_snapshot_ignores_foreign_session_cursors() {
        // Audit B-31: another client attached to another session marks
        // its own panes active; the proxy must not adopt that cursor.
        // %1 sits in session "main"; the on-screen cursor is "work"'s.
        let mut state = AppState::new("%99".into());
        state.global.show_windows = false;
        state.focus_state.focused_pane_id = Some("%10".into());

        let mut pane = test_pane("%1");
        pane.tmux_session = "main".into();
        pane.window_index = 0;
        let mut foreign = on_screen_other_pane("%20");
        foreign.session_name = "work".into();
        state.apply_session_snapshot(
            own_session_snapshot(pane),
            vec![foreign],
            vec![
                ("%99".into(), false, "/tmp".into()),
                ("%1".into(), true, "/tmp".into()),
            ],
            std::time::Instant::now(),
        );

        assert!(state.focus_state.proxy_focused_pane_id.is_none());
    }

    // ─── mark_window_finished_seen guards (audit B-16) ──────────────

    fn window_row(pane_id: &str, attention: PaneAttention) -> crate::group::OtherWindow {
        crate::group::OtherWindow {
            window_id: "@5".into(),
            window_index: 0,
            window_name: "tests".into(),
            window_active: false,
            session_name: "main".into(),
            session_attached: true,
            attention,
            pane_id: pane_id.into(),
            pane_active: true,
            pane_pid: None,
            command: "cargo".into(),
            command_args: None,
            path: "/tmp".into(),
            git_info: crate::group::PaneGitInfo::default(),
            status: crate::tmux::WindowStatus::Idle,
            pane_title: String::new(),
            flagged: false,
        }
    }

    #[test]
    fn mark_window_finished_seen_never_spawns_for_an_untracked_shell() {
        // Audit B-16: a plain shell pane with no tracked finish and no
        // attention flag has nothing to consume — the early return must
        // keep the per-tick path spawn-free (the old code unset the
        // attention option on every call regardless).
        let _guard = tmux::test_mock::install();
        let pane_id = "%SHELL_UNTRACKED";
        let mut state = state_with_panes(vec![test_pane("%1")]);
        state.other_windows.insert(
            "repo".into(),
            vec![window_row(pane_id, PaneAttention::None)],
        );
        state.now = 10_000;

        state.mark_window_finished_seen(pane_id);

        assert!(
            !tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION),
            "nothing was set; nothing may be written"
        );
    }

    #[test]
    fn mark_window_finished_seen_leaves_another_sidebars_flash_alone() {
        // Audit B-16, the multi-sidebar race: this process never tracked
        // the finish (window_finished None) and its snapshot shows no
        // attention — a flag another sidebar just set must survive
        // instead of being unset within a second.
        let _guard = tmux::test_mock::install();
        let pane_id = "%SHELL_FOREIGN_FLASH";
        tmux::test_mock::set(pane_id, tmux::PANE_ATTENTION, "done");
        let mut state = state_with_panes(vec![test_pane("%1")]);
        state.other_windows.insert(
            "repo".into(),
            vec![window_row(pane_id, PaneAttention::None)],
        );
        state.now = 10_000;

        state.mark_window_finished_seen(pane_id);

        assert!(
            tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION),
            "the other sidebar's 5s flash must not be cancelled"
        );
    }

    #[test]
    fn mark_window_finished_seen_consumes_a_tracked_finish_past_the_grace() {
        // The consume path survives the guard: a tracked finish aged
        // past ATTENTION_MIN_FLASH_SECS clears in memory and in tmux.
        let _guard = tmux::test_mock::install();
        let pane_id = "%SHELL_CONSUMED";
        tmux::test_mock::set(pane_id, tmux::PANE_ATTENTION, "done");
        let mut state = state_with_panes(vec![test_pane("%1")]);
        state.other_windows.insert(
            "repo".into(),
            vec![window_row(pane_id, PaneAttention::Done)],
        );
        state.now = 20_000;
        state.pane_state_mut(pane_id).window_finished = Some(crate::state::WindowFinished {
            command: "cargo test".into(),
            exit_code: Some(0),
            finished_at: state.now - ATTENTION_MIN_FLASH_SECS - 1,
        });

        state.mark_window_finished_seen(pane_id);

        let runtime = state.pane_state(pane_id).unwrap();
        assert!(runtime.window_finished.is_none());
        assert!(!tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION));
        assert_eq!(
            state.other_windows["repo"][0].attention,
            PaneAttention::None,
            "the in-memory window flag clears with it"
        );
    }

    #[test]
    fn mark_window_finished_seen_holds_a_fresh_flash() {
        // Within ATTENTION_MIN_FLASH_SECS the tracked finish is still
        // flashing: focus must not consume it.
        let _guard = tmux::test_mock::install();
        let pane_id = "%SHELL_FRESH";
        tmux::test_mock::set(pane_id, tmux::PANE_ATTENTION, "done");
        let mut state = state_with_panes(vec![test_pane("%1")]);
        state.other_windows.insert(
            "repo".into(),
            vec![window_row(pane_id, PaneAttention::Done)],
        );
        state.now = 20_000;
        state.pane_state_mut(pane_id).window_finished = Some(crate::state::WindowFinished {
            command: "cargo test".into(),
            exit_code: Some(0),
            finished_at: state.now - 1,
        });

        state.mark_window_finished_seen(pane_id);

        assert!(
            state.pane_state(pane_id).unwrap().window_finished.is_some(),
            "a fresh flash survives the seen tick"
        );
        assert!(tmux::test_mock::contains(pane_id, tmux::PANE_ATTENTION));
    }
}
