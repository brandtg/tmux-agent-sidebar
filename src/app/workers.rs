use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use crate::desktop_notification;
use crate::git_info_store::GitInfoStore;
use crate::group::{PaneGitInfo, resolve_pane_git_info};
use crate::port::{self, PaneProcessSnapshot, PaneScanTarget};
use crate::session;
use crate::tmux;
use crate::version::{self, UpdateNotice};

/// How long a cached path→git-info entry is reused before the resolver
/// re-runs `git rev-parse` for it. Bounds both the subprocess rate (one
/// spawn per path per TTL instead of per tick) and the staleness of the
/// branch label shown for panes without hook-provided worktree metadata.
const GIT_INFO_TTL: Duration = Duration::from_secs(10);

/// Re-probe interval for paths that resolved to NO git info at all — a
/// non-repo directory, or a filesystem too sick to answer. Re-probing
/// these on the normal TTL was a probe storm against a slow mount: the
/// 2026-12-12 CIFS freeze report showed four doomed git spawns per
/// weights dir per cycle, forever, because nothing remembered that the
/// answer was "not a repo". The staleness cost is invisible — a non-repo
/// path renders the same default row whether its entry is 10s or 60s old
/// — so the retry budget stretches six-fold. A path that becomes a repo
/// (git init, a cd) is picked up on the next lapsed pass; a pane that
/// moves to a new path is a new cache key and resolves immediately.
const GIT_INFO_NEGATIVE_TTL: Duration = Duration::from_secs(60);

/// Backoff for a path whose resolve spent at least one full subprocess
/// deadline ([`crate::git::GIT_TIMEOUT`]) — evidence the path's filesystem
/// is sick (hung CIFS/NFS mount, blocked index.lock). The resolver worker
/// is serial: a hung spawn costs up to the deadline plus the kill/reap and
/// drain waits, so one bad mount used to delay git info for every other
/// pane. A path that hits a deadline is skipped for this long and the
/// worker gets back to the healthy paths; the re-probe after the window
/// picks the mount up once it answers again.
const GIT_INFO_TIMEOUT_BACKOFF: Duration = Duration::from_secs(30);

/// How much of the pane tail is inspected for an approval prompt. agy
/// renders the prompt block at the bottom of the screen; restricting the
/// match to the tail keeps conversation text that merely quotes a prompt
/// line ("Run this command?") from flagging the pane.
const APPROVAL_TAIL_LINES: usize = 15;

/// Text agy renders while a tool call waits for a permission decision.
/// Verified against the agy 1.4.6 binary's UI strings (command, URL, file
/// access/creation, tool, elevation and sandbox-bypass prompts); the
/// match is start-anchored and tail-restricted so quoted prompt text in
/// conversation cannot flag the pane.
const PERMISSION_PROMPT_PATTERNS: [&str; 9] = [
    "Requesting permission for",
    "Run this command?",
    "Allow access to this URL?",
    "Allow access to this file?",
    "Allow creation of this file?",
    "Allow calling this tool?",
    "Allow administrator elevation?",
    "Allow sandbox bypass for command execution?",
    "Allow remote debugging?",
];

/// Channels and shared flags produced by [`spawn`] that the main event loop
/// drains every tick.
pub(super) struct Workers {
    /// Requests the snapshot worker: one refresh tick. The raw listing and
    /// its process snapshot come back on `snapshot_rx`; the remaining parse
    /// and apply stay on the render thread (string work, and [`AppState`]
    /// lives there — only the `ps` subprocess ships from here).
    pub snapshot_tx: mpsc::Sender<SnapshotRequest>,
    pub snapshot_rx: Receiver<SnapshotRaw>,
    pub session_rx: Receiver<session::ScannedNames>,
    pub version_rx: Receiver<UpdateNotice>,
    /// Requests the git-info resolver worker: the distinct pane working
    /// directories of the current snapshot. Results arrive on `git_info_rx`.
    pub git_info_tx: mpsc::Sender<Vec<String>>,
    pub git_info_rx: Receiver<HashMap<String, PaneGitInfo>>,
    /// Requests the port-scan worker: the panes to examine. Results arrive
    /// on `port_scan_rx`.
    pub port_scan_tx: mpsc::Sender<Vec<PaneScanTarget>>,
    pub port_scan_rx: Receiver<Option<PaneProcessSnapshot>>,
    /// Requests the approval-scan worker: the Antigravity pane ids whose
    /// status is `running` or `waiting`, each with the pane's snapshot-time
    /// status (`true` = was waiting). Fire-and-forget — the worker writes
    /// pane options directly.
    pub approval_tx: mpsc::Sender<Vec<(String, bool)>>,
    /// Coalescing flag paired with `approval_tx`: `true` while the worker
    /// owns a batch so slow `capture-pane` calls cannot pile up an
    /// unbounded backlog on the channel (M-agy-4).
    pub approval_in_flight: Arc<AtomicBool>,
}

/// One snapshot refresh request. `include_globals` asks the worker to also
/// fetch the shared global options (`show -g`) — set when the tick was
/// driven by a signal (another sidebar may have broadcast a setting
/// change) and on the periodic resync interval, so convergence never
/// depends on catching a single edge-triggered signal.
///
/// `include_bg_scan` arms a process snapshot even when the parse-level
/// predicate declines: the background-shell liveness sweep is due and the
/// pane set gives it work, so the fold would otherwise run its `ps` scan
/// inline on the render thread (audit B-22).
pub(super) struct SnapshotRequest {
    pub include_globals: bool,
    pub include_bg_scan: bool,
}

/// The raw outputs of one snapshot pass. `panes_output` is `None` when the
/// `list-panes` spawn failed — the caller holds its last-known-good state
/// and retries on the next tick (a failed call is not evidence that no
/// panes exist).
///
/// `globals_requested` echoes the request flag: the snapshot was *told*
/// to carry shared options, so `global_options == None` means the
/// `show -g` spawn failed — the event loop must reload directly rather
/// than treat the empty absence as "nothing changed".
///
/// `fetched_at` is stamped before the `list-panes` spawn: the fold on the
/// render thread compares it against optimistic focus writes (a jump) and
/// refuses to let an older-than-the-jump listing clobber the focus state.
///
/// `process_snapshot` is the `ps` scan for this listing, run here in the
/// worker right after the spawn under the same arming conditions the parse
/// used to apply (`process_snapshot_for_panes`). A full-system `ps` plus
/// tree walks used to run on the render thread on every snapshot apply —
/// 10-40 ms of blocked input per tick, 6-7×/s while an agent streams tools
/// (audit 2026-11-16 J1) — which the worker's comment about "cheap string
/// work" papered over. `None` means the scan failed or was not armed; the
/// fold treats that exactly as the inline scan returning `None`.
pub(super) struct SnapshotRaw {
    pub panes_output: Option<String>,
    /// The same tick's `list-clients` listing. `None` when the spawn
    /// failed — the caller holds its last-known-good client list and
    /// retries next tick, exactly like `panes_output`.
    pub clients_output: Option<String>,
    pub globals_requested: bool,
    pub global_options: Option<HashMap<String, String>>,
    pub fetched_at: std::time::Instant,
    pub process_snapshot: Option<crate::process::ProcessSnapshot>,
}

/// Spawn the background threads (session-name polling, version notice
/// fetch, git-info resolution, port scanning) that feed the event loop.
pub(super) fn spawn(_state: &crate::state::AppState) -> Workers {
    let (snapshot_tx, snapshot_req_rx) = mpsc::channel::<SnapshotRequest>();
    let (snapshot_res_tx, snapshot_rx) = mpsc::channel::<SnapshotRaw>();
    let (session_tx, session_rx) = mpsc::channel::<session::ScannedNames>();
    let (version_tx, version_rx) = mpsc::channel::<UpdateNotice>();
    let (git_info_tx, git_info_req_rx) = mpsc::channel::<Vec<String>>();
    let (git_info_res_tx, git_info_rx) = mpsc::channel::<HashMap<String, PaneGitInfo>>();
    let (port_scan_tx, port_scan_req_rx) = mpsc::channel::<Vec<PaneScanTarget>>();
    let (port_scan_res_tx, port_scan_rx) = mpsc::channel::<Option<PaneProcessSnapshot>>();
    let (approval_tx, approval_req_rx) = mpsc::channel::<Vec<(String, bool)>>();
    let approval_in_flight = Arc::new(AtomicBool::new(false));
    let approval_in_flight_worker = Arc::clone(&approval_in_flight);
    std::thread::spawn(move || {
        snapshot_poll_loop(&snapshot_req_rx, &snapshot_res_tx);
    });
    std::thread::spawn(move || {
        session_poll_loop(&session_tx);
    });
    std::thread::spawn(move || {
        if let Some(notice) = version::fetch_update_notice() {
            let _ = version_tx.send(notice);
        }
    });
    std::thread::spawn(move || {
        let mut store = GitInfoStore::new(
            GitInfoStore::default_path(),
            GIT_INFO_TTL,
            GIT_INFO_NEGATIVE_TTL,
        );
        git_info_poll_loop(&git_info_req_rx, &git_info_res_tx, &mut store);
    });
    std::thread::spawn(move || {
        port_scan_loop(&port_scan_req_rx, &port_scan_res_tx);
    });
    std::thread::spawn(move || {
        approval_scan_loop(&approval_req_rx, &approval_in_flight_worker);
    });

    Workers {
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
    }
}

/// Snapshot worker. The per-tick `list-panes -a` spawn (plus a `show -g`
/// when the tick was signal-driven) used to run synchronously on the
/// render thread: a keystroke arriving mid-spawn queued behind the
/// subprocess, which is what made typing in the sidebar feel laggy. The
/// spawns — including the process snapshot's full-system `ps`, which used
/// to block the render thread on every apply — happen here; the event
/// loop drains the results and parses on its own thread.
pub(super) fn snapshot_poll_loop(
    rx: &mpsc::Receiver<SnapshotRequest>,
    tx: &mpsc::Sender<SnapshotRaw>,
) {
    while let Ok(request) = rx.recv() {
        // Stamped before the spawn: the listing reflects the server state
        // as of when we asked, so anything fetched after an optimistic
        // focus write may be applied, anything older may not.
        let fetched_at = std::time::Instant::now();
        let panes_output = tmux::fetch_pane_listing();
        // The attached-client listing rides the same tick: one cheap
        // server-local query next to `list-panes`, so the mobile-client
        // warning and the Connections section stay as fresh as the pane
        // list without a second polling thread.
        let clients_output = tmux::fetch_client_listing();
        // The process snapshot is armed by exactly the conditions the
        // parse-time scan used (`process_snapshot_for_panes` inspects the
        // listing), so the fold sees the same snapshot it would have
        // scanned for itself — just scanned off the render thread. When
        // that predicate declines but the background-shell sweep is due,
        // the request arms the scan anyway: the sweep would otherwise
        // run its `ps` inline on the render thread every 5s in
        // Claude-only sessions (audit B-22).
        let process_snapshot = panes_output
            .as_ref()
            .and_then(|output| tmux::process_snapshot_for_panes(output))
            .or_else(|| {
                request
                    .include_bg_scan
                    .then(crate::process::ProcessSnapshot::scan)
                    .flatten()
            });
        let global_options = request
            .include_globals
            .then(tmux::try_get_all_global_options)
            .flatten();
        let _ = tx.send(SnapshotRaw {
            panes_output,
            clients_output,
            globals_requested: request.include_globals,
            global_options,
            fetched_at,
            process_snapshot,
        });
    }
}

/// Git-metadata resolver worker. Owns the path→[`PaneGitInfo`] cache that
/// `group_panes_by_repo` consumes: each tick the event loop sends the
/// distinct pane working directories, the worker refreshes entries that are
/// missing, older than their TTL, or past their timeout backoff (one
/// `git rev-parse` per stale path — the spawn the render thread used to pay
/// every tick) and returns only the entries it refreshed; the event loop
/// merges them into its own copy. Round-tripping the full map used to clone
/// every entry twice per tick even when nothing was stale (audit 2026-11-25
/// M-state-3). Entries for paths that dropped out of the snapshot are
/// pruned, backoffs included.
///
/// The [`GitInfoStore`] dedups the work across sidebar instances: before
/// probing a stale path, the pass consults the shared store (reloaded each
/// pass) for another instance's fresh entry, and every entry it probes is
/// recorded back into the store. See
/// `docs/followup-shared-polling-2026-12-12.md`.
pub(super) fn git_info_poll_loop(
    rx: &mpsc::Receiver<Vec<String>>,
    tx: &mpsc::Sender<HashMap<String, PaneGitInfo>>,
    store: &mut GitInfoStore,
) {
    let mut cache: HashMap<String, (PaneGitInfo, std::time::Instant)> = HashMap::new();
    let mut backoff: HashMap<String, std::time::Instant> = HashMap::new();
    while let Ok(paths) = rx.recv() {
        let now = std::time::Instant::now();
        store.reload();
        let epoch = crate::time::now_epoch_secs();
        // The pass borrows the store immutably (adopt); puts buffer here
        // and apply after, so the store's mutation stays in one place.
        let mut puts: Vec<(String, PaneGitInfo)> = Vec::new();
        let refreshed = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            now,
            |path| {
                let start = std::time::Instant::now();
                let info = resolve_pane_git_info(path);
                // A resolve that spent a full git deadline means at least one
                // probe timed out — the path's filesystem is sick; back it off
                // so the serial worker returns to the healthy panes.
                (info, start.elapsed() >= crate::git::GIT_TIMEOUT)
            },
            |path| store.fresh_entry(path, epoch),
            |path, info| puts.push((path.to_string(), info.clone())),
        );
        for (path, info) in puts {
            store.put(&path, &info, epoch);
        }
        if store.dirty() {
            store.flush(epoch);
        }
        if tx.send(refreshed).is_err() {
            return;
        }
    }
}

/// One resolver pass over the current anchor set: refreshes the entries
/// that are missing, stale, or past their backoff, and returns only what
/// it refreshed (the event loop merges). Split out of
/// [`git_info_poll_loop`] so the TTL/backoff decisions are testable
/// without real git or wall-clock waits — `resolve` is injected and
/// returns the entry plus whether the resolve hit a subprocess deadline;
/// `adopt` consults the shared cross-process store (a fresh entry from
/// any instance suppresses the local probe); `persist` records every
/// probed entry back into the store.
fn git_info_refresh_pass<R, A, P>(
    cache: &mut HashMap<String, (PaneGitInfo, std::time::Instant)>,
    backoff: &mut HashMap<String, std::time::Instant>,
    paths: &[String],
    now: std::time::Instant,
    mut resolve: R,
    mut adopt: A,
    mut persist: P,
) -> HashMap<String, PaneGitInfo>
where
    R: FnMut(&str) -> (PaneGitInfo, bool),
    A: FnMut(&str) -> Option<PaneGitInfo>,
    P: FnMut(&str, &PaneGitInfo),
{
    let wanted: HashSet<&str> = paths.iter().map(|path| path.as_str()).collect();
    cache.retain(|path, _| wanted.contains(path.as_str()));
    backoff.retain(|path, _| wanted.contains(path.as_str()));
    let mut refreshed: HashMap<String, PaneGitInfo> = HashMap::new();
    for path in paths {
        if backoff.get(path).is_some_and(|until| now < *until) {
            continue;
        }
        let ttl = if cache
            .get(path)
            .is_some_and(|(info, _)| !info.has_git_info())
        {
            GIT_INFO_NEGATIVE_TTL
        } else {
            GIT_INFO_TTL
        };
        let fresh = cache
            .get(path)
            .is_some_and(|(_, resolved_at)| now.duration_since(*resolved_at) < ttl);
        if fresh {
            continue;
        }
        // Another instance may have probed this path already: a fresh
        // shared entry suppresses the local probe (the store's contract is
        // idempotent/eventually consistent — see git_info_store).
        if let Some(info) = adopt(path) {
            cache.insert(path.clone(), (info.clone(), now));
            refreshed.insert(path.clone(), info);
            continue;
        }
        let (info, hit_deadline) = resolve(path);
        if hit_deadline {
            backoff.insert(path.clone(), now + GIT_INFO_TIMEOUT_BACKOFF);
        }
        persist(path, &info);
        cache.insert(path.clone(), (info.clone(), now));
        refreshed.insert(path.clone(), info);
    }
    refreshed
}

/// Port-scan worker. Runs the `ps` snapshot plus the `lsof` listening-port
/// probe off the render thread (the inline scan used to stall the TUI for
/// up to the subprocess timeout every 10 seconds). A failed scan sends
/// `None`; the event loop ignores it and the next due scan retries.
pub(super) fn port_scan_loop(
    rx: &mpsc::Receiver<Vec<PaneScanTarget>>,
    tx: &mpsc::Sender<Option<PaneProcessSnapshot>>,
) {
    port_scan_loop_with(rx, tx, port::scan_pane_processes);
}

fn port_scan_loop_with<F>(
    rx: &mpsc::Receiver<Vec<PaneScanTarget>>,
    tx: &mpsc::Sender<Option<PaneProcessSnapshot>>,
    mut scan: F,
) where
    F: FnMut(&[PaneScanTarget]) -> Option<PaneProcessSnapshot>,
{
    while let Ok(mut targets) = rx.recv() {
        // Drain any fresher target sets queued while the previous scan was
        // running so the worker always scans the latest pane set.
        while let Ok(newer) = rx.try_recv() {
            targets = newer;
        }
        let scanned = scan(&targets);
        if tx.send(scanned).is_err() {
            return;
        }
    }
}

/// Antigravity blocking-prompt worker.
///
/// agy has no hook for "waiting on the user" — its `PreToolUse` fires
/// before the decision is made and carries no policy state, and nothing
/// else fires while a permission prompt or question picker is open, so
/// the pane would stay solid green (running) for as long as the user
/// takes to answer. The only observable signal is the prompt agy renders
/// in the pane itself, so this worker capture-scans Antigravity panes and
/// maintains the waiting state on the pane options directly:
///
/// - prompt visible → `@pane_status=waiting`, `@pane_wait_reason=
///   permission|question` (see [`detect_prompt_reason`]),
///   `@pane_attention=notification` (the ask is attention-worthy — the
///   same contract the hook-driven agents use)
/// - prompt gone → back to `running` with the wait reason and attention
///   cleared
///
/// The worker is stateless: the TUI queues both `running` and `waiting`
/// Antigravity panes with each pane's snapshot-time status (`was_waiting`),
/// and both state transitions (`flag_waiting`, `clear_waiting`) re-check the
/// live `@pane_status` before writing so a racing `Stop`, `StopFailure`, or
/// agent exit is never clobbered back to `running` or `waiting` (H-agy-1).
/// Keeping a local `flagged` set used to resurrect panes that had already
/// stopped whenever another Antigravity pane triggered a later scan.
/// agy's own hook events leave the state alone: `handle_activity_log`
/// treats an agy permission/question wait as a pending action and refuses
/// to promote over it, since its PostToolUse churn (parallel sibling
/// completions, internal pseudo-tools) lands while a prompt is open.
/// Writes are fire-and-forget: the next `list-panes` parse reads the
/// options like any hook-written state, and `notify_sidebars_of_pane`
/// pokes the sidebar for an instant repaint.
pub(super) fn approval_scan_loop(rx: &mpsc::Receiver<Vec<(String, bool)>>, in_flight: &AtomicBool) {
    while let Ok(mut targets) = rx.recv() {
        // Coalesce any queued batches down to the freshest snapshot before
        // running capture-pane (M-agy-4).
        while let Ok(newer) = rx.try_recv() {
            targets = newer;
        }
        process_approval_batch(
            &targets,
            capture_pane_tail,
            crate::cli::notify_focus::notify_sidebars_of_pane,
            // Production settings resolver: one `tmux show -g` per batch,
            // and only when a waiting transition actually fires (see the
            // lazy resolve in `process_approval_batch`).
            desktop_notification::DesktopNotificationSettings::from_tmux,
        );
        in_flight.store(false, Ordering::Release);
    }
}

/// Pure-seam batch processor for [`approval_scan_loop`], split out so unit
/// tests can inject capture results and observe notifications without a
/// live tmux server. `settings_fn` resolves the desktop-notification
/// settings; it is called at most once per batch and only when a waiting
/// transition actually fires, so `tmux show -g` (plus the backend probe
/// when enabled) is not paid for quiet scans.
fn process_approval_batch(
    targets: &[(String, bool)],
    mut capture_fn: impl FnMut(&str) -> Option<Vec<String>>,
    mut notify_fn: impl FnMut(&str),
    mut settings_fn: impl FnMut() -> desktop_notification::DesktopNotificationSettings,
) {
    let mut settings: Option<desktop_notification::DesktopNotificationSettings> = None;
    for (pane_id, was_waiting) in targets {
        let Some(capture) = capture_fn(pane_id) else {
            // H-agy-2: a failed capture carries no evidence that a prompt
            // disappeared — hold the existing state and retry next cycle.
            crate::debug::log(&format!(
                "approval-scan: pane {pane_id} capture failed; holding state"
            ));
            continue;
        };
        let prompt_reason = detect_prompt_reason(&capture);
        crate::debug::log(&format!(
            "approval-scan: pane {pane_id} captured {} line(s), prompt={prompt_reason:?}",
            capture.len()
        ));
        match (prompt_reason, *was_waiting) {
            (Some(reason), false) => {
                if flag_waiting(pane_id, reason) {
                    // OS-notification parity with the hook-driven agents
                    // (audit B-27): the scan is the only detector agy
                    // panes have, so the waiting transition must notify
                    // like a hook-side permission ask does.
                    if settings.is_none() {
                        settings = Some(settings_fn());
                    }
                    notify_waiting(pane_id, reason, settings.as_ref().unwrap());
                    notify_fn(pane_id);
                }
            }
            (None, true) => {
                if clear_waiting(pane_id) {
                    notify_fn(pane_id);
                }
            }
            (Some(_), true) | (None, false) => {}
        }
    }
}

/// Capture the visible pane content and reduce it to the tail lines the
/// approval matcher inspects. `None` on any failure — a failed capture must
/// never flip state (the next cycle retries).
fn capture_pane_tail(pane_id: &str) -> Option<Vec<String>> {
    // Through the shared exec path: the IPC gate keeps test builds from
    // probing a live server, and failures land in the debug trace (audit
    // 2026-11-19 C3). The deadline is the shared TMUX_TIMEOUT now — this
    // runs on the approval-scan worker, so the render path never waits
    // on it. `-J` joins soft-wrapped lines into logical ones (audit
    // B-27): agy wraps long approval prompts at the pane width, and a
    // wrapped pattern's first line no longer starts the prompt block —
    // the start-anchored matcher in `detect_prompt_reason` needs the
    // joined logical line to match at all.
    let text = tmux::run_tmux_capture(&["capture-pane", "-p", "-J", "-t", pane_id]).ok()?;
    // Blank rows are dropped before slicing: capture-pane pads to the full
    // pane height, so on a mostly-empty screen the prompt block would sit
    // entirely above a tail of blank padding lines.
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(APPROVAL_TAIL_LINES);
    Some(lines[start..].iter().map(|l| l.to_string()).collect())
}

/// Classify a prompt block in the pane tail: `Some(wait_reason)` while a
/// blocking prompt is up, `None` otherwise. Permission prompts map to
/// `permission`, agent question pickers to `question` — both are in the
/// sidebar's wait-reason vocabulary (same contract as Hermes'
/// `on_human_input_request` mapping).
fn detect_prompt_reason(tail: &[String]) -> Option<&'static str> {
    for line in tail {
        let line = line.trim_start();
        if PERMISSION_PROMPT_PATTERNS
            .iter()
            .any(|pattern| line.starts_with(pattern))
        {
            return Some("permission");
        }
        if is_question_header(line) {
            return Some("question");
        }
    }
    None
}

/// `Question 1/1: …` — the numbered header of agy's question picker
/// (`ask_question`). Numbering is what distinguishes it from conversation
/// text that merely starts with "Question".
fn is_question_header(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("Question ") else {
        return false;
    };
    let Some((numbering, _)) = rest.split_once(':') else {
        return false;
    };
    let Some((current, total)) = numbering.split_once('/') else {
        return false;
    };
    !current.is_empty()
        && !total.is_empty()
        && current.chars().all(|c| c.is_ascii_digit())
        && total.chars().all(|c| c.is_ascii_digit())
}

/// Write the waiting state for a blocking prompt (`permission` or
/// `question` wait reason). Only transitions out of `running` so a racing
/// `Stop`, `StopFailure`, or pane teardown cannot be clobbered (H-agy-1).
/// Returns `true` when the transition was written.
fn flag_waiting(pane_id: &str, reason: &str) -> bool {
    let Some(reads) = tmux::get_pane_options(pane_id, &[tmux::PANE_STATUS]) else {
        return false;
    };
    if reads.first().map(String::as_str) != Some("running") {
        return false;
    }
    tmux::apply_pane_options(
        pane_id,
        &[
            tmux::PaneOptionWrite::Set {
                key: tmux::PANE_STATUS,
                value: "waiting",
            },
            tmux::PaneOptionWrite::Set {
                key: tmux::PANE_WAIT_REASON,
                value: reason,
            },
            tmux::PaneOptionWrite::Set {
                key: tmux::PANE_ATTENTION,
                value: "notification",
            },
        ],
    );
    // Feed visibility: a permission prompt or question picker is exactly
    // the "something needs you" class the Feed tab badges for. `Notify`
    // is a sidebar pseudo-tool — see `FeedKind::classify` (the same entry
    // the hook-side notification handler writes for its agents; audit
    // B-27 — the scan is the only detector agy panes have).
    crate::cli::hook::activity::write_activity_entry(pane_id, "Notify", reason);
    true
}

/// Fire the `PermissionRequired` desktop notification for a waiting
/// transition — the OS-notification parity the hook-driven agents get
/// from their own hooks (audit B-27). The run-scoped cooldown/stamp dedup
/// inside `notify_if_allowed` keeps a re-observed prompt (the scan
/// re-runs while the user takes to answer) from re-notifying.
fn notify_waiting(
    pane_id: &str,
    reason: &str,
    settings: &desktop_notification::DesktopNotificationSettings,
) {
    // Title labels, mirroring the hook-side pane-label resolution without
    // a git spawn (the scan worker must not pay one per transition).
    let agent = tmux::get_pane_option_value(pane_id, tmux::PANE_AGENT);
    let agent_label = if agent.is_empty() {
        "antigravity"
    } else {
        &agent
    };
    let title = desktop_notification::format_title(
        repo_label_from_cwd(pane_id).as_deref(),
        branch_label_from_pane(pane_id).as_deref(),
        agent_label,
    );
    let _ = desktop_notification::notify_if_allowed(
        settings,
        pane_id,
        desktop_notification::DesktopNotificationKind::PermissionRequired,
        desktop_notification::DesktopNotificationEvent::Notification,
        reason,
        &title,
        &crate::ui::text::wait_reason_label(reason),
    );
}

/// The repo label for the notification title: the basename of the pane's
/// hook-recorded cwd (`@pane_cwd`), mirroring the hook-side pane-label
/// resolution without a git spawn. `None` when the cwd is unknown.
fn repo_label_from_cwd(pane_id: &str) -> Option<String> {
    let cwd = tmux::get_pane_option_value(pane_id, tmux::PANE_CWD);
    let trimmed = cwd.trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let label = trimmed.rsplit('/').next().unwrap_or(trimmed).trim();
    if label.is_empty() {
        None
    } else {
        Some(label.to_string())
    }
}

/// The branch label for the notification title: the hook-recorded
/// worktree branch when present, otherwise no label (the hook-side
/// fallback spawns git; the scan worker must not).
fn branch_label_from_pane(pane_id: &str) -> Option<String> {
    let branch = tmux::get_pane_option_value(pane_id, tmux::PANE_WORKTREE_BRANCH);
    if branch.is_empty() {
        None
    } else {
        Some(branch)
    }
}

/// Clear the waiting state once the prompt is answered. Only transitions
/// out of `waiting` so a pane that already finished (`idle`), failed
/// (`error`), or exited (unset) is never resurrected back to `running`
/// (H-agy-1). Returns `true` when the transition was written.
fn clear_waiting(pane_id: &str) -> bool {
    let Some(reads) = tmux::get_pane_options(pane_id, &[tmux::PANE_STATUS]) else {
        return false;
    };
    if reads.first().map(String::as_str) != Some("waiting") {
        return false;
    }
    tmux::apply_pane_options(
        pane_id,
        &[
            tmux::PaneOptionWrite::Set {
                key: tmux::PANE_STATUS,
                value: "running",
            },
            tmux::PaneOptionWrite::Unset {
                key: tmux::PANE_WAIT_REASON,
            },
            // Unset, not write "clear": a non-empty unknown @pane_attention value
            // parses as attention-set (PaneAttention::from_label), so the literal
            // re-lights the flag it is trying to clear until the turn's Stop
            // (audit 2026-11-25 M-tmux-1). Hook-side set_attention unsets the
            // option for "clear" — mirror that convention.
            tmux::PaneOptionWrite::Unset {
                key: tmux::PANE_ATTENTION,
            },
        ],
    );
    true
}

/// Session name polling thread. Refreshes the `session_id → name` map every
/// 10 seconds — Claude `/rename` labels from `~/.claude/sessions/*.json` and
/// Hermes session titles from `~/.hermes/state.db` — so the main TUI thread
/// never performs blocking filesystem/subprocess I/O to refresh labels.
///
/// The per-store cache (audit B-29) keeps the last successful SQLite probe
/// result per store, so a transient `SQLITE_BUSY`/timeout blip re-serves
/// the previous titles instead of shipping an empty map that would wipe
/// every Hermes/Antigravity/OpenCode label in the sidebar.
pub(super) fn session_poll_loop(tx: &mpsc::Sender<session::ScannedNames>) {
    let mut cache = session::SessionStoreCache::new();
    loop {
        std::thread::sleep(Duration::from_secs(10));
        let names = cache.scan();
        if tx.send(names).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod git_info_worker_tests {
    use super::*;
    use std::sync::mpsc;

    fn drain(rx: &mpsc::Receiver<HashMap<String, PaneGitInfo>>) -> HashMap<String, PaneGitInfo> {
        rx.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    /// The TTL/backoff tests exercise one dimension at a time: no shared
    /// store adoption, no persistence.
    fn no_adopt(_: &str) -> Option<PaneGitInfo> {
        None
    }

    fn no_persist(_: &str, _: &PaneGitInfo) {}

    #[test]
    fn replies_carry_only_refreshed_entries_and_merge_into_a_full_cache() {
        // M-state-3: the worker used to round-trip the whole cache every
        // tick — 2N string clones plus a map rebuild per snapshot apply
        // even when nothing was stale. It must return only what it
        // refreshed; the event loop merges. The paths do not need to
        // exist: a failed git resolve still produces a (default) entry.
        let (req_tx, req_rx) = mpsc::channel::<Vec<String>>();
        let (res_tx, res_rx) = mpsc::channel::<HashMap<String, PaneGitInfo>>();
        let handle = std::thread::spawn(move || {
            let tmp = tempfile::tempdir().unwrap();
            let mut store = GitInfoStore::new(
                tmp.path().join("git-info.tsv"),
                GIT_INFO_TTL,
                GIT_INFO_NEGATIVE_TTL,
            );
            git_info_poll_loop(&req_rx, &res_tx, &mut store);
        });

        let a = "/nonexistent-phase6-gitinfo-a";
        let b = "/nonexistent-phase6-gitinfo-b";
        req_tx.send(vec![a.to_string(), b.to_string()]).unwrap();
        let first = drain(&res_rx);
        assert_eq!(first.len(), 2, "both paths are cold: both refresh");
        assert!(first.contains_key(a) && first.contains_key(b));

        // Warm cache: nothing is stale, so the reply is empty.
        req_tx.send(vec![a.to_string(), b.to_string()]).unwrap();
        let second = drain(&res_rx);
        assert!(
            second.is_empty(),
            "a warm pass must not re-send the whole cache, got {second:?}"
        );

        // A dropped anchor is pruned worker-side and never re-sent; the
        // event loop prunes its own copy against the same anchor set.
        req_tx.send(vec![a.to_string()]).unwrap();
        let third = drain(&res_rx);
        assert!(third.is_empty());
        req_tx.send(vec![a.to_string(), b.to_string()]).unwrap();
        let fourth = drain(&res_rx);
        assert_eq!(
            fourth.len(),
            1,
            "only the re-appearing path refreshes after the prune"
        );
        assert!(fourth.contains_key(b));

        drop(req_tx);
        handle.join().unwrap();
    }

    #[test]
    fn negative_results_get_a_stretched_ttl() {
        // A path that resolves to no git info (non-repo, sick mount) is
        // re-probed on the negative TTL, not the normal one: the 2026-12-12
        // CIFS freeze report's probe storm ran every 10s forever, and a
        // non-repo row renders identically at any staleness.
        let base = std::time::Instant::now();
        let mut cache = HashMap::new();
        let mut backoff = HashMap::new();
        let paths = vec!["/mnt/nas/cache/models".to_string()];
        let mut probes = 0;
        let mut resolve = |_: &str| {
            probes += 1;
            (PaneGitInfo::default(), false)
        };

        let first = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base,
            &mut resolve,
            no_adopt,
            no_persist,
        );
        assert_eq!(first.len(), 1, "the cold path resolves");
        // Past the normal TTL but inside the negative one: no re-probe.
        let second = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base + Duration::from_secs(30),
            &mut resolve,
            no_adopt,
            no_persist,
        );
        assert!(
            second.is_empty(),
            "a negative entry must not re-probe at the normal TTL"
        );
        let third = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base + Duration::from_secs(GIT_INFO_NEGATIVE_TTL.as_secs()),
            &mut resolve,
            no_adopt,
            no_persist,
        );
        assert_eq!(third.len(), 1, "re-probed once the negative TTL lapses");
        assert_eq!(probes, 2);
    }

    #[test]
    fn resolved_entries_keep_the_normal_ttl() {
        let base = std::time::Instant::now();
        let mut cache = HashMap::new();
        let mut backoff = HashMap::new();
        let paths = vec!["/repo".to_string()];
        let repo_info = PaneGitInfo {
            repo_root: Some("/repo".into()),
            branch: Some("main".into()),
            ..Default::default()
        };
        let mut resolve = |_: &str| (repo_info.clone(), false);

        let first = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base,
            &mut resolve,
            no_adopt,
            no_persist,
        );
        assert_eq!(first.len(), 1);
        let second = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base + Duration::from_secs(5),
            &mut resolve,
            no_adopt,
            no_persist,
        );
        assert!(
            second.is_empty(),
            "a resolved entry is fresh at the normal TTL"
        );
        let third = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base + Duration::from_secs(11),
            &mut resolve,
            no_adopt,
            no_persist,
        );
        assert_eq!(third.len(), 1, "re-probed after the normal TTL lapses");
    }

    #[test]
    fn a_deadline_hitting_resolve_backs_off_its_path() {
        // The serial worker must not let one sick mount delay every other
        // pane: a resolve that hit a subprocess deadline is skipped for
        // the backoff window even when its TTL has lapsed.
        let base = std::time::Instant::now();
        let mut cache = HashMap::new();
        let mut backoff = HashMap::new();
        let paths = vec!["/mnt/nas/cache/models".to_string()];
        let repo_info = PaneGitInfo {
            repo_root: Some("/repo".into()),
            ..Default::default()
        };
        let hit_deadline = std::cell::RefCell::new(true);
        let mut resolve = |_: &str| (repo_info.clone(), *hit_deadline.borrow());

        let first = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base,
            &mut resolve,
            no_adopt,
            no_persist,
        );
        assert_eq!(first.len(), 1);
        // The TTL (10s) has lapsed but the backoff (30s) holds the path.
        let second = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base + Duration::from_secs(11),
            &mut resolve,
            no_adopt,
            no_persist,
        );
        assert!(
            second.is_empty(),
            "a deadline hit must back the path off past its TTL"
        );
        // Once the window lapses the path is probed again — and this time
        // answers fast, so no new backoff is armed.
        *hit_deadline.borrow_mut() = false;
        let third = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base + Duration::from_secs(GIT_INFO_TIMEOUT_BACKOFF.as_secs()),
            &mut resolve,
            no_adopt,
            no_persist,
        );
        assert_eq!(third.len(), 1, "re-probed once the backoff lapses");
    }

    #[test]
    fn backoff_entries_are_pruned_with_their_paths() {
        // A pane that leaves the snapshot drops its backoff with its cache
        // entry, so a path that returns is probed instead of inheriting a
        // stale skip.
        let base = std::time::Instant::now();
        let mut cache = HashMap::new();
        let mut backoff = HashMap::new();
        let a = "/mnt/a".to_string();
        let paths = vec![a.clone()];
        let repo_info = PaneGitInfo {
            repo_root: Some("/repo".into()),
            ..Default::default()
        };
        let mut resolve = |_: &str| (repo_info.clone(), true);

        git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base,
            &mut resolve,
            no_adopt,
            no_persist,
        );
        assert!(
            !backoff.is_empty(),
            "sanity: the deadline hit armed a backoff"
        );
        // The path drops out of the snapshot: both maps prune it.
        let other = vec!["/mnt/b".to_string()];
        let mut ok = |_: &str| (repo_info.clone(), false);
        git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &other,
            base + Duration::from_secs(1),
            &mut ok,
            no_adopt,
            no_persist,
        );
        assert!(backoff.is_empty(), "the dropped path's backoff is pruned");
        // It returns: no stale skip — probed immediately.
        let third = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base + Duration::from_secs(2),
            &mut ok,
            no_adopt,
            no_persist,
        );
        assert_eq!(
            third.len(),
            1,
            "a returning path is probed, not skipped by a stale backoff"
        );
    }

    #[test]
    fn a_fresh_shared_entry_suppresses_the_probe() {
        // The shared store's whole point: another instance already probed
        // this path — the fresh shared entry lands in the cache without a
        // local resolve, and nothing is persisted back (the entry is
        // already in the store).
        let base = std::time::Instant::now();
        let mut cache = HashMap::new();
        let mut backoff = HashMap::new();
        let paths = vec!["/repo".to_string()];
        let shared = PaneGitInfo {
            repo_root: Some("/repo".into()),
            branch: Some("main".into()),
            ..Default::default()
        };
        let mut resolved = false;
        let mut persisted = false;
        let refreshed = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base,
            |_: &str| {
                resolved = true;
                (PaneGitInfo::default(), false)
            },
            |_: &str| Some(shared.clone()),
            |_: &str, _| {
                persisted = true;
            },
        );
        assert_eq!(refreshed.get("/repo"), Some(&shared));
        assert!(!resolved, "a shared hit must not spawn git");
        assert!(!persisted, "an adopted entry is already in the store");
        // The adopted entry seeds the local cache, so the next pass treats
        // it as fresh without consulting the store again.
        assert!(cache.contains_key("/repo"));
        let second = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base + Duration::from_secs(5),
            |_: &str| panic!("the adopted entry is fresh locally"),
            no_adopt,
            no_persist,
        );
        assert!(second.is_empty());
    }

    #[test]
    fn probed_entries_are_persisted_including_negatives() {
        // Every probed entry goes back into the store — the negative
        // results included, because their stamp is what lets the other
        // instances apply the stretched TTL.
        let base = std::time::Instant::now();
        let mut cache = HashMap::new();
        let mut backoff = HashMap::new();
        let paths = vec!["/repo".to_string(), "/nonrepo".to_string()];
        let info = PaneGitInfo {
            repo_root: Some("/repo".into()),
            ..Default::default()
        };
        let seen: std::cell::RefCell<Vec<String>> = Default::default();
        let refreshed = git_info_refresh_pass(
            &mut cache,
            &mut backoff,
            &paths,
            base,
            |p: &str| {
                seen.borrow_mut().push(format!("probe:{p}"));
                if p == "/repo" {
                    (info.clone(), false)
                } else {
                    (PaneGitInfo::default(), false)
                }
            },
            no_adopt,
            |p: &str, i: &PaneGitInfo| {
                seen.borrow_mut()
                    .push(format!("put:{p}:{}", i.has_git_info()));
            },
        );
        assert_eq!(refreshed.len(), 2);
        let seen = seen.borrow();
        assert!(seen.iter().any(|e| e == "put:/repo:true"));
        assert!(
            seen.iter().any(|e| e == "put:/nonrepo:false"),
            "negative entries persist too (the stretched TTL needs their stamp)"
        );
    }
}

#[cfg(test)]
mod approval_tests {
    use super::*;

    fn disabled_notifications() -> desktop_notification::DesktopNotificationSettings {
        desktop_notification::DesktopNotificationSettings {
            enabled: false,
            events: Default::default(),
        }
    }

    #[test]
    fn detects_the_permission_prompt_family() {
        // Real renderings captured from agy 1.4.2/1.4.6: the command prompt
        // carries a "Requesting permission for:" header, the URL prompt
        // leads with its own question line, and 1.4.6 adds file
        // access/creation prompts to the family.
        let command_prompt: Vec<String> = vec![
            "Requesting permission for:".into(),
            "   touch permission-test.txt".into(),
            "Run this command?".into(),
            "> 1. Yes, run command".into(),
            "  ↑/↓ Navigate · tab Amend".into(),
        ];
        let url_prompt: Vec<String> = vec![
            "https://example.com".into(),
            "Allow access to this URL?".into(),
            "> 1. Yes, allow access".into(),
        ];
        let file_prompt: Vec<String> = vec![
            "   /tmp/outside-probe.txt".into(),
            "Reason: outside workspace".into(),
            "Allow access to this file?".into(),
            "> 1. Yes, allow access".into(),
        ];
        assert_eq!(detect_prompt_reason(&command_prompt), Some("permission"));
        assert_eq!(detect_prompt_reason(&url_prompt), Some("permission"));
        assert_eq!(detect_prompt_reason(&file_prompt), Some("permission"));
        for line in [
            "Allow creation of this file?",
            "Allow administrator elevation?",
            "Allow sandbox bypass for command execution?",
            "Allow remote debugging?",
        ] {
            assert_eq!(
                detect_prompt_reason(&[line.to_string()]),
                Some("permission"),
                "{line}"
            );
        }
    }

    #[test]
    fn detects_the_question_picker_header() {
        // Real rendering of the ask_question picker: a "Question" title
        // line, then the numbered header with the options.
        let question: Vec<String> = vec![
            "Question".into(),
            "────────────────────────────".into(),
            "Question 1/1: Which database should we use?".into(),
            "> 1. PostgreSQL".into(),
            "  2. SQLite".into(),
            "  ↑/↓ Navigate · enter Select · esc Skip".into(),
        ];
        assert_eq!(detect_prompt_reason(&question), Some("question"));
        // Multi-question pickers number higher.
        let multi: Vec<String> = vec!["Question 2/3: Second?".into()];
        assert_eq!(detect_prompt_reason(&multi), Some("question"));
    }

    #[test]
    fn question_lookalikes_do_not_match() {
        // Conversation text that starts with "Question" without the
        // numbered header must not flag the pane.
        for line in [
            "Question: what should we do?",
            "Question 1: pick one",
            "Question 1/2 without colon",
            "The Question 1/1: is misleading",
        ] {
            assert_eq!(detect_prompt_reason(&[line.to_string()]), None, "{line}");
        }
    }

    #[test]
    fn quoted_prompt_text_is_ignored() {
        // A response that merely quotes a prompt line must not flag the
        // pane: mid-line matches don't count, and the tail restriction
        // keeps head-of-scroll quotes out of the inspected region.
        let mid_line_quote: Vec<String> = vec![
            "The agent asked: Run this command? earlier".into(),
            "done".into(),
        ];
        let indented_quote: Vec<String> = vec!["   Run this command? earlier".into()];

        // Mid-line quotes never match...
        assert_eq!(detect_prompt_reason(&mid_line_quote), None);
        // ...and a line-start quote only matches when it sits in the tail
        // region the scan actually inspects (the caller slices the tail).
        assert_eq!(detect_prompt_reason(&indented_quote), Some("permission"));
    }

    #[test]
    fn ordinary_running_panes_do_not_match() {
        let running: Vec<String> = vec![
            "❯ Read src/main.rs".into(),
            "● Explored 1 file (example.com)".into(),
            "esc to cancel            Gemini 3.8 Flash · high".into(),
        ];
        assert_eq!(detect_prompt_reason(&running), None);
    }

    #[test]
    fn clear_waiting_unsets_attention_instead_of_writing_clear() {
        // M-tmux-1 (audit 2026-11-25): a literal "clear" in
        // @pane_attention parses as attention-set
        // (PaneAttention::from_label maps any non-empty unknown value to
        // Notification), so the moment a prompt is answered the worker
        // re-lit the flag it was clearing. The option must be unset,
        // matching the hook-side set_attention convention.
        let _guard = tmux::test_mock::install();
        let pane = "%CLEAR_WAIT";
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "waiting");
        tmux::test_mock::set(pane, tmux::PANE_WAIT_REASON, "permission");
        tmux::test_mock::set(pane, tmux::PANE_ATTENTION, "notification");

        assert!(clear_waiting(pane));

        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("running")
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_WAIT_REASON),
            "the wait reason must be unset"
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_ATTENTION),
            "attention must be unset, not written as \"clear\""
        );
    }

    #[test]
    fn clear_waiting_does_not_overwrite_idle_error_or_exited_panes() {
        // H-agy-1: a Stop, StopFailure, or pane teardown racing ahead of
        // the approval scan must never be overwritten back to `running`
        // (and its `done` attention / error wait_reason must stay intact).
        let _guard = tmux::test_mock::install();

        let idle_pane = "%CLEAR_IDLE";
        tmux::test_mock::set(idle_pane, tmux::PANE_STATUS, "idle");
        tmux::test_mock::set(idle_pane, tmux::PANE_ATTENTION, "done");
        assert!(!clear_waiting(idle_pane));
        assert_eq!(
            tmux::test_mock::get(idle_pane, tmux::PANE_STATUS).as_deref(),
            Some("idle")
        );
        assert_eq!(
            tmux::test_mock::get(idle_pane, tmux::PANE_ATTENTION).as_deref(),
            Some("done")
        );

        let err_pane = "%CLEAR_ERR";
        tmux::test_mock::set(err_pane, tmux::PANE_STATUS, "error");
        tmux::test_mock::set(err_pane, tmux::PANE_WAIT_REASON, "boom");
        assert!(!clear_waiting(err_pane));
        assert_eq!(
            tmux::test_mock::get(err_pane, tmux::PANE_STATUS).as_deref(),
            Some("error")
        );
        assert_eq!(
            tmux::test_mock::get(err_pane, tmux::PANE_WAIT_REASON).as_deref(),
            Some("boom")
        );

        let shell_pane = "%CLEAR_SHELL";
        assert!(!clear_waiting(shell_pane));
        assert!(!tmux::test_mock::contains(shell_pane, tmux::PANE_STATUS));
    }

    #[test]
    fn flag_waiting_only_transitions_from_running() {
        // H-agy-1: if Stop landed between capture-pane and flag_waiting,
        // the finished pane must stay `idle` + `done`.
        let _guard = tmux::test_mock::install();

        let idle_pane = "%FLAG_IDLE";
        tmux::test_mock::set(idle_pane, tmux::PANE_STATUS, "idle");
        tmux::test_mock::set(idle_pane, tmux::PANE_ATTENTION, "done");
        assert!(!flag_waiting(idle_pane, "permission"));
        assert_eq!(
            tmux::test_mock::get(idle_pane, tmux::PANE_STATUS).as_deref(),
            Some("idle")
        );
        assert_eq!(
            tmux::test_mock::get(idle_pane, tmux::PANE_ATTENTION).as_deref(),
            Some("done")
        );

        let running_pane = "%FLAG_RUN";
        tmux::test_mock::set(running_pane, tmux::PANE_STATUS, "running");
        assert!(flag_waiting(running_pane, "permission"));
        assert_eq!(
            tmux::test_mock::get(running_pane, tmux::PANE_STATUS).as_deref(),
            Some("waiting")
        );
        assert_eq!(
            tmux::test_mock::get(running_pane, tmux::PANE_WAIT_REASON).as_deref(),
            Some("permission")
        );
        assert_eq!(
            tmux::test_mock::get(running_pane, tmux::PANE_ATTENTION).as_deref(),
            Some("notification")
        );
    }

    #[test]
    fn waiting_transition_writes_a_notify_feed_entry() {
        // Audit B-27: the approval scan's waiting transition is the same
        // "something needs you" class the hook-side notification handler
        // writes (`Notify` pseudo-tool in the Feed). Without the entry an
        // agy permission ask is invisible in the Feed tab.
        let _guard = tmux::test_mock::install();
        let pane = "%FLAG_FEED";
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "running");
        let log_path = crate::activity::log_file_path(pane);
        let _ = std::fs::remove_file(&log_path);

        let mut notified = Vec::new();
        process_approval_batch(
            &[(pane.to_string(), false)],
            |_| Some(vec!["Run this command?".into()]),
            |id| notified.push(id.to_string()),
            disabled_notifications,
        );

        let log = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(
            log.lines().any(|line| line.ends_with("|Notify|permission")),
            "the waiting transition must append a Notify feed entry, got {log:?}"
        );
        std::fs::remove_file(&log_path).ok();
    }

    #[test]
    fn failed_capture_holds_waiting_state_without_clearing() {
        // H-agy-2: capture-pane failure returns None and must never flip
        // a live waiting prompt back to running.
        let _guard = tmux::test_mock::install();
        let pane = "%CAP_FAIL";
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "waiting");
        tmux::test_mock::set(pane, tmux::PANE_WAIT_REASON, "permission");
        tmux::test_mock::set(pane, tmux::PANE_ATTENTION, "notification");

        let mut notified = Vec::new();
        process_approval_batch(
            &[(pane.to_string(), true)],
            |_| None,
            |id| notified.push(id.to_string()),
            disabled_notifications,
        );

        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("waiting"),
            "a failed capture must hold the waiting status"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_WAIT_REASON).as_deref(),
            Some("permission")
        );
        assert!(notified.is_empty());
    }

    #[test]
    fn batch_transitions_prompt_open_keep_clear_and_stop_race() {
        // End-to-end state machine checks for process_approval_batch:
        // 1. running + prompt visible -> flags waiting and notifies
        // 2. waiting + prompt still visible -> no-op (does not re-light cleared attention)
        // 3. waiting + prompt gone -> clears back to running and notifies
        // 4. waiting snapshot + racing Stop (live idle) + prompt gone -> no-op
        let _guard = tmux::test_mock::install();
        let pane = "%BATCH_FLOW";
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "running");

        let mut notified = Vec::new();
        process_approval_batch(
            &[(pane.to_string(), false)],
            |_| Some(vec!["Run this command?".into()]),
            |id| notified.push(id.to_string()),
            disabled_notifications,
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("waiting")
        );
        assert_eq!(notified, vec![pane]);

        // User focused the pane, clearing attention; prompt is still visible.
        tmux::unset_pane_option(pane, tmux::PANE_ATTENTION);
        notified.clear();
        process_approval_batch(
            &[(pane.to_string(), true)],
            |_| Some(vec!["Run this command?".into()]),
            |id| notified.push(id.to_string()),
            disabled_notifications,
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("waiting")
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_ATTENTION),
            "a still-visible prompt must not re-light cleared attention"
        );
        assert!(notified.is_empty());

        // Prompt answered: clears back to running.
        process_approval_batch(
            &[(pane.to_string(), true)],
            |_| Some(vec!["● Running command".into()]),
            |id| notified.push(id.to_string()),
            disabled_notifications,
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("running")
        );
        assert_eq!(notified, vec![pane]);

        // Racing Stop: snapshot saw waiting, but Stop already set idle+done.
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "idle");
        tmux::test_mock::set(pane, tmux::PANE_ATTENTION, "done");
        notified.clear();
        process_approval_batch(
            &[(pane.to_string(), true)],
            |_| Some(vec!["❯".into()]),
            |id| notified.push(id.to_string()),
            disabled_notifications,
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("idle"),
            "a racing Stop must not be overwritten back to running"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_ATTENTION).as_deref(),
            Some("done")
        );
        assert!(notified.is_empty());
    }

    #[test]
    fn port_scan_loop_coalesces_queued_target_sets_to_latest() {
        let (req_tx, req_rx) = mpsc::channel();
        let (res_tx, res_rx) = mpsc::channel();
        let target = |id: &str| PaneScanTarget {
            pane_id: id.into(),
            pane_pid: Some(1),
            agent: crate::tmux::AgentType::Claude,
            kind: crate::port::PaneKind::Agent,
        };
        req_tx.send(vec![target("%1")]).unwrap();
        req_tx.send(vec![target("%2")]).unwrap();
        req_tx.send(vec![target("%3")]).unwrap();
        drop(req_tx);

        let mut seen = Vec::new();
        port_scan_loop_with(&req_rx, &res_tx, |targets| {
            seen.push(
                targets
                    .iter()
                    .map(|t| t.pane_id.clone())
                    .collect::<Vec<_>>(),
            );
            None
        });

        assert_eq!(seen, vec![vec!["%3".to_string()]]);
        assert!(matches!(res_rx.try_recv(), Ok(None)));
        assert!(res_rx.try_recv().is_err());
    }
}
