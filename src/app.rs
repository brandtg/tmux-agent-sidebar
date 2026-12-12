//! Main application orchestration: prime the [`AppState`], spawn background
//! workers, and run the crossterm event loop. Split out from `src/main.rs` so
//! the binary entry point only handles CLI arg parsing, signal wiring, and
//! TUI session setup.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use crossterm::event::{self};
use ratatui::{Terminal, backend::CrosstermBackend};

mod input;
mod render;
mod setup;
mod workers;

/// The distinct grouping anchors (launch cwd when captured, else live
/// cwd — the same keys `group_panes_by_repo` looks up) over the current
/// snapshot's panes and window rows. The git-info worker is fed this set
/// each tick; it refreshes stale entries off-thread and returns only
/// what it refreshed.
fn grouping_anchors(state: &crate::state::AppState) -> std::collections::HashSet<String> {
    let mut anchors: std::collections::HashSet<String> = state
        .repo_groups
        .iter()
        .flat_map(|group| group.panes.iter())
        .map(|(pane, _)| pane.grouping_anchor().to_string())
        .collect();
    anchors.extend(
        state
            .other_windows
            .values()
            .flatten()
            .map(|window| window.path.clone())
            .filter(|path| !path.is_empty()),
    );
    anchors
}

/// Reconcile the fold bookkeeping after a group-by mode change observed
/// on a shared-option sync — shared by the signal-driven reload and the
/// inactive-window regain net (audit B-30), which adopt the mode the
/// same way. Group names are mode-specific (repo names vs session
/// names), so a collapse set from the previous mode must be cleared: the
/// mode changer persists the cleared set when it toggles; an observer
/// only writes when the shared option still carries the previous mode's
/// names — the changer's clear did not land and the first successful
/// observer repairs it. When tmux already holds the cleared set the sync
/// adopted it, and stamping the marker locally keeps the echo guard
/// honest without one shared write and one broadcast per observing
/// sidebar per `s` press (audit 2026-11-21 F-3).
fn reconcile_group_by_change(state: &mut crate::state::AppState) {
    if state.global.shared_collapsed_still_folded() {
        state.global.persist_cleared_collapsed_groups();
    } else {
        state.global.clear_collapsed_groups_local();
    }
    state.collapsed_cursor_group = None;
    // The fold reshapes the list and re-anchors the cursor; the debounce
    // flush persists the re-anchored index like the `s` changer path
    // does. Without the save, the shared cursor keeps an index into the
    // old list shape until the user navigates (audit 2026-11-25
    // L-state-2).
    state.global.queue_cursor_save();
}

/// Minimum gap between signal-driven refresh requests. Hook events ride
/// SIGUSR1 from every agent in every window; without a gap a burst of
/// hooks would enqueue a spawn per signal. The gap only throttles the
/// signal path — the periodic 1s tick is unaffected — and a coalesced
/// signal is latched back onto `needs_refresh` until the gap elapses.
const MIN_REFRESH_GAP: Duration = Duration::from_millis(150);

/// How often the snapshot worker re-fetches the shared global options
/// even when no signal asked it to. Signals are edge-triggered and can
/// be lost, and a sidebar in an unviewed session never trips the
/// window-inactive reload (its window stays `window_active` within its
/// own session), so without this floor a missed signal would pin the
/// sidebar to stale shared view state — group folds above all — until
/// some agent in its own session happened to fire a hook. One extra
/// `show -g` spawn per interval per sidebar.
const GLOBALS_RESYNC_INTERVAL: Duration = Duration::from_secs(5);

/// Run the TUI event loop. Returns when the loop exits — on a fatal I/O
/// error, or when the user presses `q` (`state.quit_requested`), which
/// tears down a popup via `display-popup -E` and closes the pane-mode
/// sidebar's pane.
///
/// `needs_refresh` is the process-wide SIGUSR1 flag owned by `main.rs` — the
/// signal handler must reference a static visible at signal-handler time,
/// so the static stays with the `extern "C"` handler in the binary crate and
/// we just borrow it here.
pub fn run(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    tmux_pane: String,
    needs_refresh: &'static AtomicBool,
) -> io::Result<()> {
    let mut state = setup::init_state(tmux_pane);
    // Worktree spawn/remove run on per-operation worker threads (they
    // can spend minutes in git under a hung repo); results land here
    // for the loop to apply — the same one-way-mpsc pattern as the
    // Workers feeds below. The render thread stays the sole owner of
    // AppState.
    let (popup_op_tx, popup_op_rx) = mpsc::channel();
    state.popup_op_tx = Some(popup_op_tx);
    let mut window_inactive_count: u32 = 0;

    let workers = workers::spawn(&state);
    let workers::Workers {
        snapshot_tx,
        snapshot_rx,
        session_rx,
        version_rx,
        git_info_tx,
        git_info_rx,
        port_scan_tx,
        port_scan_rx,
        approval_tx,
        approval_in_flight,
        courier_tx,
        courier_in_flight,
    } = workers;

    let mut last_refresh = std::time::Instant::now();
    let mut last_spinner = std::time::Instant::now();
    let mut last_globals_sync = std::time::Instant::now();
    // Whether something was animating at the previous spinner tick; the
    // tick after an animation ends paints its settle frame once (see the
    // spinner block below, audit B-50).
    let mut last_animating = false;
    let refresh_interval = Duration::from_secs(1);
    let spinner_interval = Duration::from_millis(200);
    let mut needs_redraw = true;
    // A request is on the wire and has not been applied yet. Refresh
    // requests coalesce onto this flag: hook events can arrive in bursts
    // (every agent in every window), and each one used to cost its own
    // synchronous tmux spawn.
    let mut snapshot_in_flight = false;
    // The git-info worker has a request it has not answered yet. With the
    // worker serial and a hung repo costing up to the 5s subprocess
    // timeout per path, unbounded request queuing would let stale replies
    // overwrite fresher state — only one request is outstanding at a time
    // (audit 2026-11-25 M-state-3).
    let mut git_info_in_flight = false;
    // Same single-in-flight coalescing for the port-scan worker so slow
    // `ps`/`lsof` subprocesses cannot build an unbounded backlog.
    let mut port_scan_in_flight = false;

    // Seed the git-info worker immediately with the startup anchors:
    // `init_state` grouped the panes with an empty `git_info_cache`, and
    // waiting for the first worker-fed snapshot tick to make the request
    // delayed branch/dirty/worktree display and the repo-root re-keying
    // by ~2s after open (audit B-15).
    {
        let anchors = grouping_anchors(&state);
        if !anchors.is_empty() && git_info_tx.send(anchors.into_iter().collect()).is_ok() {
            git_info_in_flight = true;
        }
    }

    loop {
        if needs_redraw {
            render::render_frame(terminal, &mut state)?;
            needs_redraw = false;
        }

        // Refresh request: hook-event signals (SIGUSR1) and the periodic
        // tick both land here. The tmux spawns run on the snapshot worker —
        // `list-panes -a` used to run synchronously right here, and a
        // keystroke arriving mid-spawn queued behind the subprocess, which
        // is what made typing in the sidebar feel laggy. The raw listing is
        // parsed and applied further down when it comes back. Signal-driven
        // requests also keep a minimum gap so a hook storm cannot turn into
        // a spawn storm.
        let signal_pending = needs_refresh.swap(false, Ordering::Relaxed);
        let since_refresh = last_refresh.elapsed();
        // Shared-option safety net: signals are edge-triggered and can be
        // lost (a burst landing while a request is in flight, a transient
        // `show -g` failure), and the window-inactive net below cannot
        // fire for a sidebar in an unviewed *session* — its window is
        // that session's active window, so `window_active` never reads
        // false. Re-fetching the shared options on a fixed interval keeps
        // every instance converging no matter which signal went missing.
        let globals_due = last_globals_sync.elapsed() >= GLOBALS_RESYNC_INTERVAL;
        // A key handler asked for an immediate snapshot (`s` regroup): it
        // outranks the minimum gap (a direct user action, not a hook
        // storm) and stays latched while a request is already in flight.
        let forced = state.snapshot_now;
        let refresh_due = forced
            || (signal_pending && since_refresh >= MIN_REFRESH_GAP)
            || since_refresh >= refresh_interval
            || globals_due;
        if refresh_due && !snapshot_in_flight {
            state.snapshot_now = false;
            state.refresh_now();
            state
                .todos
                .refresh_if_changed(state.global.todo_hide_completed);
            // The project TODO section follows the focused pane's repo:
            // re-discover when focus moves between projects, otherwise
            // one `stat` per tick catches agent/editor writes.
            let project_dir = state.resolve_project_dir();
            state
                .project_todos
                .refresh(project_dir, state.global.todo_hide_completed);
            state.sync_project_todos_visibility();
            // The TODO file converges every tick; the panel's shared
            // visibility now rides the same unconditional pass instead of
            // waiting for a reload-branch tick (audit 2026-11-21 F-8).
            // Pure comparison against the cached `global.todo_visible` —
            // the value itself still lands through the shared-option
            // adoption (signal-driven, or the 5 s floor when a signal is
            // lost); a per-tick get-option spawn was considered and
            // rejected as the cost the floor exists to avoid.
            state.sync_todo_visibility();
            let request = workers::SnapshotRequest {
                include_globals: signal_pending || globals_due,
                // Arm the bg-shell sweep's `ps` in the worker when the
                // sweep is due: Claude-only sessions get no parse-armed
                // snapshot, and the fold's inline fallback used to
                // ps-scan on the render thread every 5s (audit B-22).
                include_bg_scan: state.bg_shell_sweep_due() && state.has_bg_shell_work(),
            };
            // Re-latch the signal whenever this iteration did not hand a
            // request to the worker (send failure). Silently consuming it
            // here was the bug that pinned a sidebar to stale folds: with
            // no periodic globals fetch to fall back on, one dropped
            // signal meant never syncing again.
            if snapshot_tx.send(request).is_ok() {
                snapshot_in_flight = true;
            } else {
                if signal_pending {
                    needs_refresh.store(true, Ordering::Relaxed);
                }
                state.snapshot_now = forced;
            }
            last_refresh = std::time::Instant::now();
        } else if signal_pending {
            // Coalesced (inside the minimum gap) or deferred (a request
            // is still in flight): latch the signal back so the next
            // wake fires it instead of dropping the only reload trigger.
            needs_refresh.store(true, Ordering::Relaxed);
        }

        let refresh_timeout = refresh_interval.saturating_sub(last_refresh.elapsed());
        let spinner_timeout = spinner_interval.saturating_sub(last_spinner.elapsed());
        // The 16ms clamp exists so in-flight async work — worker replies,
        // queued scans, debounced shared writes, popup-op results — is
        // picked up within a frame of landing. With nothing pending,
        // idling at the timer cadence (≤ the spinner interval) instead of
        // waking 62.5×/s for empty polls is the point of the gate
        // (audit B-50).
        let async_work_pending = needs_refresh.load(Ordering::Relaxed)
            || snapshot_in_flight
            || git_info_in_flight
            || port_scan_in_flight
            || approval_in_flight.load(Ordering::Acquire)
            || state.popup_op_active.is_some()
            || state.pending_port_scan.is_some()
            || state.pending_approval_scan.is_some()
            || state.global.has_pending_cursor_save()
            || state.global.has_pending_collapsed_save()
            || state.global.has_pending_repo_filter_reset();
        let timeout = if async_work_pending {
            refresh_timeout
                .min(spinner_timeout)
                .min(Duration::from_millis(16))
        } else {
            refresh_timeout.min(spinner_timeout)
        };
        if event::poll(timeout)? {
            loop {
                let ev = event::read()?;
                if input::handle_event(ev, &mut state) {
                    needs_redraw = true;
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
        if state.quit_requested {
            // Pane-mode sidebars close by process exit, so the layout
            // restore must be scheduled from a server-side job that
            // outlives the pane (see toggle::schedule_restore_after_pane_exit).
            // Popup mode never snapshots a layout and the helper no-ops
            // on a missing snapshot, but skipping it here keeps popup
            // teardown free of tmux round-trips.
            if !state.popup_mode {
                crate::cli::toggle::schedule_restore_after_pane_exit(&state.tmux_pane);
            }
            // The debounce flushes below run after this check, so shared
            // writes queued in the last 120 ms would die with the process
            // and the other sidebars would revert them. Force both queues
            // once before exiting; ZERO bypasses the debounce window
            // (audit 2026-11-25 L-state-1). A failed write is not retried
            // — the process is exiting — and the next sidebar's sync
            // reconciles.
            state.global.flush_pending_cursor_save(Duration::ZERO);
            state.global.flush_pending_collapsed_save(Duration::ZERO);
            break Ok(());
        }

        if last_spinner.elapsed() >= spinner_interval {
            let animating = state.has_active_animation();
            if animating {
                // Wrap at the least common multiple of the pulse tables'
                // lengths, so every consumer's `% len` cycle is seamless
                // (wrapping at SPINNER_PULSE.len() double-blinked the
                // 6-step done pulse — audit B-49).
                state.spinner_frame = (state.spinner_frame + 1) % crate::SPINNER_FRAME_PERIOD;
                needs_redraw = true;
            } else if last_animating {
                // An animation (spinner, chyron, flash, working modal)
                // just ended: paint its settle frame once — the state it
                // came to rest in. Without this the last animated frame
                // lingered for up to a full refresh tick (audit B-50).
                needs_redraw = true;
            }
            last_spinner = std::time::Instant::now();
            last_animating = animating;
        }

        // Snapshot apply: the worker's raw listing landed — fold it into
        // state and run the per-refresh follow-ups (auto-close, focus
        // selection, worker feeds, shared-option reload). The same work
        // the synchronous refresh used to do inline, minus the spawn.
        if let Ok(raw) = snapshot_rx.try_recv() {
            snapshot_in_flight = false;
            let previous_sidebar_focused = state.focus_state.sidebar_focused;
            // Reload shared global options (compact, filters) when the
            // tick was signal-driven or on the periodic resync — the
            // request asked the worker to fetch them, because a broadcast
            // from another sidebar has to land on *inactive* instances
            // too (those are exactly the stale ones). When globals rode a
            // failed `show -g` (`globals_requested` without a map) the
            // reload runs directly instead of being silently skipped: the
            // signal that asked for this sync must not die here.
            // The shared cursor is deliberately NOT adopted here: an index
            // written against another window's list is meaningless in this
            // one, and while the sidebar is focused it would drag the
            // visible selection highlight onto an unrelated agent.
            // Adoption runs *ahead* of the snapshot fold (audit
            // 2026-11-21 F-6): adopting afterwards meant the fold's
            // `rebuild_row_targets` grouped and filtered with last-tick's
            // options and a second rebuild on the same tick existed
            // purely to undo it. (The inactive-window regain net lives
            // below, after the fold reports the transition — audit B-30.)
            let reloaded = raw.globals_requested || raw.global_options.is_some();
            if reloaded {
                let previous_group_by = state.global.group_by;
                match &raw.global_options {
                    Some(opts) => {
                        // Audit B-21: a snapshot whose fetch predates this
                        // sidebar's own shared write carries the
                        // pre-toggle values — adopting it would visibly
                        // revert a just-pressed `c`/`w`/`t`/`H`/`s` until
                        // the next resync. Skip the stale map; the local
                        // value is newer, and the resync floor keeps
                        // running so the next sync converges.
                        let stale = state
                            .global
                            .globals_written_at
                            .is_some_and(|written_at| raw.fetched_at < written_at);
                        if !stale {
                            state.global.apply_shared_options_without_cursor(opts);
                            // The clock restarts only on a sync that actually
                            // delivered (and adopted) a map. The None arm below is the
                            // failed-`show -g` path: restarting the 5 s floor
                            // there means the very event that proves the
                            // fetch is broken buys itself the full silence,
                            // so leave it running and let the next tick retry
                            // immediately (audit 2026-11-21 F-7).
                            last_globals_sync = std::time::Instant::now();
                        }
                    }
                    // The direct read gets the honest failure signal
                    // from `try_get_all_global_options`: only a tmux that
                    // actually answered restarts the floor.
                    None => {
                        if state.global.reload_shared_options_without_cursor() {
                            last_globals_sync = std::time::Instant::now();
                        }
                    }
                }
                // Group names are mode-specific (repo names vs session
                // names). A collapse set from the previous mode would
                // otherwise hide an unrelated group that happens to share
                // a name, so start the new mode fully expanded. The mode
                // changer persists the cleared set when it toggles; an
                // observer only writes when the shared option still
                // carries the previous mode's names — the changer's clear
                // did not land and the first successful observer repairs
                // it. When tmux already holds the cleared set the sync
                // adopted it, and stamping the marker locally keeps the
                // echo guard honest without one shared write and one
                // broadcast per observing sidebar per `s` press (audit
                // 2026-11-21 F-3).
                if state.global.group_by != previous_group_by {
                    reconcile_group_by_change(&mut state);
                }
            }
            // Whether this tick's snapshot was applied (the fold ran and
            // rebuilt the targets). Captured before the match below
            // consumes `panes_output`.
            let folded = raw.panes_output.is_some();
            let is_window_active = match raw.panes_output {
                Some(output) => {
                    state.apply_session_refresh(&output, raw.process_snapshot, raw.fetched_at)
                }
                // A failed `list-panes` call is not evidence that no panes
                // exist (the sync twin holds the same line): apply nothing,
                // keep the last known-good snapshot, retry next tick.
                None => state.focus_state.window_active,
            };
            // Keep the TUI pane's reported cwd on the window's real panes'
            // directory so the sidebar pane never drives tmux's
            // automatic-rename (see `track_own_pane_cwd`). No-op until the
            // first snapshot resolves a target.
            state.apply_own_pane_cwd();
            // A sidebar whose window has no panes left besides itself
            // would render as a full-window sidebar. The `auto-close`
            // hook cannot always repair that (its pane-exited
            // `#{window_id}` expands against the wrong window when the
            // exiting pane is removed before the hook's format runs, and
            // the last-window guard preserves a shared session), so the
            // instance closes itself the same way `q` does: exit the
            // process, which closes the pane and — when it was the last
            // one — the window with it. Sidebars in other windows and
            // sessions are never touched. The `quit_requested` check at
            // the top of the loop runs the normal teardown.
            if state.window_has_no_other_panes {
                state.quit_requested = true;
            }
            // The sidebar pane becoming the active pane (user jumped into
            // the sidebar) is the one transition this loop acts on: select
            // the agent matching the tmux context instead of re-anchoring
            // at the top. Popup mode forces `sidebar_focused` true from its
            // startup refresh on, so its context selection happens in
            // `setup::init_state` and this never fires there.
            let sidebar_gained_focus =
                !previous_sidebar_focused && state.focus_state.sidebar_focused;
            // Hand the queued port scan (if due) to its worker, coalescing
            // onto one in-flight request so slow `ps`/`lsof` subprocesses
            // cannot pile up stale work on the channel.
            if let Some(targets) = state.take_pending_port_scan()
                && !port_scan_in_flight
                && port_scan_tx.send(targets).is_ok()
            {
                port_scan_in_flight = true;
            }
            // Hand the queued approval scan (if due) to its worker, which
            // writes the waiting state onto the pane options directly.
            // Coalesce onto one in-flight batch (M-agy-4) so slow captures
            // cannot pile up stale work on the channel.
            if let Some(pane_ids) = state.take_pending_approval_scan()
                && !approval_in_flight.swap(true, Ordering::AcqRel)
                && approval_tx.send(pane_ids).is_err()
            {
                approval_in_flight.store(false, Ordering::Release);
            }
            // Hand the queued courier drain (if due) to its worker, which
            // runs the delivery ladder and updates the mailboxes + pane
            // options directly. Same coalescing shape as the approval
            // scan: a ladder can poll for up to 8s, so at most one batch
            // in flight.
            if let Some(pane_ids) = state.take_pending_courier_drain()
                && !courier_in_flight.swap(true, Ordering::AcqRel)
                && courier_tx.send(pane_ids).is_err()
            {
                courier_in_flight.store(false, Ordering::Release);
            }
            // Keep the git-info resolver fed with the current grouping
            // anchors (launch cwd when captured, else live cwd — the same
            // keys group_panes_by_repo looks up); it refreshes stale
            // entries off-thread and returns only what it refreshed, which
            // this side merges. The first snapshot's anchors are the
            // worker's initial request — startup git priming runs here,
            // off the render thread, and the first frames render default
            // git info until the reply lands (audit 2026-11-25 H-state-1).
            // Requests coalesce onto one outstanding at a time (see
            // `git_info_in_flight`), and the state cache prunes against
            // the same anchor set the worker retains with — with
            // merge-only replies, a dropped anchor would otherwise live
            // here forever (audit 2026-11-25 M-state-3).
            let anchors = grouping_anchors(&state);
            state
                .git_info_cache
                .retain(|path, _| anchors.contains(path));
            if !anchors.is_empty()
                && !git_info_in_flight
                && git_info_tx.send(anchors.into_iter().collect()).is_ok()
            {
                git_info_in_flight = true;
            }
            needs_redraw = true;
            if reloaded {
                // The fold rebuilt the targets with the options adopted
                // at the head of this block; only a tick whose snapshot
                // failed to apply (no fold) still needs the rebuild here
                // — and its repo-filter flush (audit 2026-11-21 F-2)
                // pairs with that rebuild.
                if !folded {
                    state.rebuild_row_targets();
                    state.global.flush_pending_repo_filter_reset();
                }
                // The hide-completed setting may have changed in another
                // sidebar; keep the TODO selection on a visible item. The
                // panel's shared visibility may have changed too (another
                // sidebar opened or closed it), so adopt that first.
                state.sync_todo_visibility();
                state.sync_project_todos_visibility();
                state
                    .todos
                    .clamp_selection(state.global.todo_hide_completed);
                // While the sidebar pane is unfocused nobody is navigating
                // the list, so a search — a transient navigation aid
                // scoped to the sidebar's focus — ends here, and the next
                // arrival shows the full list instead of a stale filter.
                // The cursor row and the scroll offset are deliberately
                // left alone: the user's last selection and viewport are
                // what they expect to come back to. The highlight is
                // focus-gated (a preserved cursor renders nothing while
                // unfocused), the auto-scroll only follows the selection
                // while focused, and the context selection below
                // reconciles the cursor on arrival. Parking the offset at
                // the top here used to make the viewport jump back down
                // to the preserved cursor on refocus when the context
                // pane was unknown (audit 2026-11-16). An open search is
                // the one thing that moves the cursor here — and it moves
                // it back to the pre-`/` position the search had
                // displaced (audit 2026-11-21 F-5). TODO panel focus
                // deliberately does NOT end on blur, unlike the search:
                // the panel is a mode the user parked in, not a transient
                // aid, and returning restores it (docs/state-management.md,
                // `focus_state.focus`; audit 2026-11-21 F-8).
                if !state.focus_state.sidebar_focused {
                    state.cancel_search();
                }
            }
            if sidebar_gained_focus {
                // Focus normally arrives via the after-select-pane/window
                // hook, so this rides the same tick as the refresh that
                // observed it; the periodic tick is the safety net for a
                // missed signal. Runs after `rebuild_row_targets` so the
                // row index matches the filtered list this frame renders,
                // and `compute_scroll_offset` keeps the row in view. When
                // the context pane is unknown or filtered out, the cursor
                // and viewport simply stay where the user left them —
                // never reset to row 0, never scrolled.
                state.select_focused_context_row();
            }
            if is_window_active && window_inactive_count >= 2 {
                // The sidebar's window just regained visibility after ≥2
                // inactive ticks (audit B-30): shared options may have
                // changed while nobody was watching, and any broadcast
                // signal from that stretch was this instance's only
                // reload trigger. Reload directly — the in-flight
                // snapshot did not carry globals — and re-fold the
                // targets with the adopted values; this runs after the
                // fold by construction (the transition is only knowable
                // once `apply_session_refresh` has reported the active
                // window), so the one-tick-late adoption is the safety
                // net's accepted cost.
                let previous_group_by = state.global.group_by;
                if state.global.reload_shared_options_without_cursor() {
                    last_globals_sync = std::time::Instant::now();
                    if state.global.group_by != previous_group_by {
                        reconcile_group_by_change(&mut state);
                        // `rebuild_row_targets` below only re-plans rows
                        // over the previous mode's `repo_groups` /
                        // `other_windows` buckets — regrouping is the
                        // fold's job (see the `s` handler). Latch a
                        // forced snapshot so the next fold re-buckets
                        // with the adopted mode instead of leaving
                        // mixed-mode group headers and dropped window
                        // rows on screen for up to a refresh tick.
                        state.snapshot_now = true;
                    }
                    state.rebuild_row_targets();
                    state.global.flush_pending_repo_filter_reset();
                    state.sync_todo_visibility();
                    state.sync_project_todos_visibility();
                    state
                        .todos
                        .clamp_selection(state.global.todo_hide_completed);
                }
            }
            if is_window_active {
                window_inactive_count = 0;
            } else {
                window_inactive_count = window_inactive_count.saturating_add(1);
            }
        }

        if let Ok(scanned) = session_rx.try_recv() {
            state.sessions.names = scanned.names;
            state.sessions.derived = scanned.derived;
            needs_redraw = true;
        }

        if let Ok(notice) = version_rx.try_recv() {
            state.version_notice = Some(notice);
            needs_redraw = true;
        }

        if let Ok(git_info) = git_info_rx.try_recv() {
            git_info_in_flight = false;
            // Merge-only: the worker sends just the entries it refreshed
            // this pass (audit 2026-11-25 M-state-3) — a wholesale
            // overwrite used to clone the full cache twice per tick.
            // A path's FIRST resolve re-keys the repo groups (it grouped
            // under its raw anchor basename until then): request a
            // snapshot immediately so the fold re-groups with the warm
            // cache — the startup re-key used to land ~2s after open
            // (audit B-15). Warm TTL refreshes ride the next periodic
            // fold like they always have.
            let mut cold_resolve = false;
            for (path, info) in git_info {
                if state.git_info_cache.insert(path, info).is_none() {
                    cold_resolve = true;
                }
            }
            if cold_resolve {
                // The groups are keyed to real repo roots now: the
                // startup hold on the stale-filter reset is done (a
                // filter that still matches nothing is genuinely stale).
                state.global.release_repo_filter_reset_hold();
                state.snapshot_now = true;
            }
            needs_redraw = true;
        }

        while let Ok(maybe_scanned) = port_scan_rx.try_recv() {
            port_scan_in_flight = false;
            if let Some(scanned) = maybe_scanned {
                state.apply_process_snapshot(scanned);
                needs_redraw = true;
            }
        }

        while let Ok(result) = popup_op_rx.try_recv() {
            state.apply_popup_op_result(result);
            needs_redraw = true;
        }

        state
            .global
            .flush_pending_cursor_save(std::time::Duration::from_millis(120));
        // Folds ride the same debounce-and-retry queue as the cursor: a
        // transient tmux failure keeps the pending marker and the next
        // tick retries, instead of the fold silently reverting on the
        // next sync (audit 2026-11-21 F-4).
        state
            .global
            .flush_pending_collapsed_save(std::time::Duration::from_millis(120));
    }
}
