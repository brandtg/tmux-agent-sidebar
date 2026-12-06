//! Pane resolution for hook events that arrive without `$TMUX_PANE`.
//!
//! The parent CLI always runs inside the tmux pane and exports
//! `TMUX_PANE`, which is how every hook event has been routed so far.
//! But Claude Code also fires hooks from processes that deliberately
//! scrub the tmux environment when spawning managed PTYs:
//!
//! - `bg-pty-host` continuation forks — the daemon process that keeps
//!   working after the foreground CLI hands the session off
//!   (`continued-in` in the transcript; observed live 2026-11-20 on a
//!   we-1684 worktree pane whose row stayed stuck in
//!   `waiting`/`agent_completed` for the whole continuation).
//! - async subagent hosts (`--agent claude --inherit-permission-mode`),
//!   spawned the same way.
//!
//! Those events used to be dropped outright ("TMUX_PANE not set"), so a
//! pane whose session continued in the background never heard from it
//! again. The fallback re-resolves the pane from the payload's session
//! id, which every Claude hook payload carries:
//!
//! Hermes has the mirror-image env trap: its shell hooks fire from the
//! profile's shared gateway daemon (the turn loop lives there), so
//! `$TMUX_PANE` is the pane that happened to launch the gateway first —
//! correct for that one TUI and wrong for every other (observed live
//! 2026-12-05: two hermes TUIs in windows 1 and 3 of one tmux session;
//! every window-3 event arrived stamped with window 1's pane). Hermes
//! events therefore try the TUI session map before the env route: each
//! TUI process exports its active session id (a scratch file the TUI
//! rewrites on every session change) next to `TMUX_PANE`, and that pair
//! is ground truth (see `hermes_session_pane`).
//!
//! 1. Exact binding: the pane whose `@pane_session_id` equals the
//!    payload's session id. Trusted — the pane claims this session.
//! 2. Subagent entry: the pane whose `@pane_subagent_routes` list
//!    contains an entry ending in `:<session id>` (registered by
//!    `SubagentStart`, which fires from the parent and does have
//!    `TMUX_PANE`; `@pane_subagents` is matched as a legacy fallback for
//!    lists written before the routing split). A guess — the child
//!    shares the parent's pane but must not rewrite its identity, so
//!    these routes run with `TMUX_AGENT_SIDEBAR_BIND_SESSION=0`, the
//!    same suppression the OpenCode bridge applies to guessed panes.
//! 3. Process ancestry: when the session id matches nothing (the
//!    `continued-in` handoff re-keys the pane's conversation to a fresh
//!    session id and never re-fires a pane-scoped hook, so no binding or
//!    route can know it), the hook's own process tree is walked for an
//!    ancestor whose environment still carries `TMUX_PANE` — the
//!    continuation daemon (`claude daemon run`) inherits it from the
//!    pane's CLI, while the hosts it spawns scrub it. The ancestor's
//!    `TMUX` socket must agree with the socket this hook process would
//!    talk to, so a hook running against a scoped server never adopts a
//!    pane from the user's live server. Claude only: the other agents'
//!    pane-less events are bridge-resolved or always carry the pane, and
//!    an unmatched opencode event must keep dropping rather than land on
//!    the server's pane.
//!
//! Zero matches or an ambiguous match (more than one pane) drops the
//! event: fail-closed, mirroring the bridge's committed-guess doctrine.

use crate::tmux;

/// How the pane for a hook event was determined. Only [`PaneRoute::Guessed`]
/// routes suppress identity writes on the target pane.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PaneRoute {
    /// `$TMUX_PANE` was set by the agent process itself.
    Env,
    /// Resolved via an exact `@pane_session_id` match.
    Bound,
    /// Resolved by walking the hook process's ancestry to a process that
    /// still carries `TMUX_PANE` — the continuation daemon inherited it
    /// from the pane's CLI. The session took over this pane's work
    /// without firing any pane-scoped hook, so the route is allowed to
    /// adopt the session (rewrite `@pane_session_id`), which is what
    /// re-keys the pane to the continued conversation.
    ///
    /// Constructed on Linux only (the walk reads /proc); on other
    /// platforms the variant stays declared so the match sites and
    /// semantics do not fork per-OS.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Inherited,
    /// Resolved via the hermes TUI session map: the payload's session id
    /// matched the active-session file of a live hermes TUI process on
    /// this tmux server. Ground truth — the TUI owns the session — so
    /// identity writes are allowed; re-binding the true pane is what
    /// heals the bindings the gateway-stamped env route corrupted.
    /// Constructed on Linux only (the map reads /proc), same as
    /// [`PaneRoute::Inherited`].
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    SessionMap,
    /// Resolved via a subagent-list entry — a guess that must not
    /// rewrite the pane's session identity.
    Guessed,
}

/// One pane's routing-relevant identity, parsed from a single
/// `list-panes -a` spawn.
struct PaneRow {
    pane: String,
    agent: String,
    session: String,
    subagents: String,
    routes: String,
}

/// Resolve the pane a hook event belongs to.
///
/// `TMUX_PANE` wins when present (the parent CLI always has it). Without
/// it, the payload's session id is matched against the panes' recorded
/// identities, then the process tree is walked (see the module docs). An
/// empty return means "drop the event" — either no session id to match
/// on or no unambiguous pane.
pub(crate) fn resolve_hook_pane(agent: &str, session_id: Option<&str>) -> (String, PaneRoute) {
    // Normalize the alias (`agy` → `antigravity`) before the comparisons
    // below: `pick_bound`/`pick_subagent` compare against `@pane_agent`,
    // which is always written canonically, so a hand-wired
    // `hook agy <event>` without `$TMUX_PANE` could otherwise never match
    // a bound pane or a route entry (audit 2026-11-25 M-hook-4; the same
    // fix `handle_activity_log` got per audit 2026-11-16 #6).
    let agent = crate::event::canonical_agent_name(agent).unwrap_or(agent);
    // Hermes first: the gateway daemon's `$TMUX_PANE` names whichever
    // pane launched it, not the TUI whose turn fired this event (see the
    // module docs), so the env route below would pin every TUI's events
    // to that one pane. The session map is authoritative when it has the
    // payload's session id; everything else falls through to the env
    // route, which stays correct for non-TUI hermes runs spawned in-pane.
    #[cfg(target_os = "linux")]
    if agent == crate::tmux::HERMES_AGENT
        && let Some(sid) = session_id.filter(|sid| !sid.is_empty())
        && let Some(pane) = hermes_session_pane(sid)
    {
        return (pane, PaneRoute::SessionMap);
    }
    if let Ok(pane) = std::env::var("TMUX_PANE")
        && !pane.is_empty()
    {
        return (pane, PaneRoute::Env);
    }
    if let Some(sid) = session_id.filter(|sid| !sid.is_empty()) {
        let rows = query_pane_rows();
        if let Some(pane) = pick_bound(&rows, agent, sid) {
            return (pane.to_string(), PaneRoute::Bound);
        }
        if let Some(pane) = pick_subagent(&rows, agent, sid) {
            return (pane.to_string(), PaneRoute::Guessed);
        }
        // The continuation fallback: only Claude re-keys conversations
        // mid-pane (see the module docs). The process-ancestry walk
        // reads /proc, so it exists on Linux only — elsewhere the
        // session-id routes are the last word and unknown sessions
        // still drop.
        #[cfg(target_os = "linux")]
        if agent == crate::tmux::CLAUDE_AGENT
            && let Some(pane) = inherited_tmux_pane()
        {
            return (pane, PaneRoute::Inherited);
        }
    }
    (String::new(), PaneRoute::Guessed)
}

fn query_pane_rows() -> Vec<PaneRow> {
    let Some(output) = tmux::run_tmux(&[
        "list-panes",
        "-a",
        "-F",
        "#{pane_id}|#{@pane_agent}|#{@pane_session_id}|#{@pane_subagents}|#{@pane_subagent_routes}",
    ]) else {
        return Vec::new();
    };
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(5, '|');
            let pane = fields.next()?.to_string();
            if pane.is_empty() || !pane.starts_with('%') {
                return None;
            }
            Some(PaneRow {
                pane,
                agent: fields.next().unwrap_or_default().to_string(),
                session: fields.next().unwrap_or_default().to_string(),
                subagents: fields.next().unwrap_or_default().to_string(),
                routes: fields.next().unwrap_or_default().to_string(),
            })
        })
        .collect()
}

// ─── process-ancestry fallback (Linux only: /proc reads) ────────────────────
//
// Everything in this section compiles behind `cfg(target_os = "linux")`:
// `/proc` does not exist on macOS, so the walk cannot work there. The
// production impact is graceful — without the walk, session matching is
// the last word and a continued-in session's events still drop (the
// pre-fix behavior). macOS CI runs `cargo test` over everything, which
// is why the walk's tests are gated with it.

/// How far the ancestry walk ascends before giving up. The continuation
/// daemon sits a handful of levels above the hook process
/// (hook → runtime → bg-pty-host/bg-spare → daemon), with slack for
/// launcher shims; every level costs two tiny `/proc` reads and the walk
/// only runs when session matching failed.
#[cfg(target_os = "linux")]
const ANCESTRY_WALK_MAX_DEPTH: u32 = 10;

/// The pane a `TMUX_PANE`-scrubbed hook process inherited, via its
/// process tree.
///
/// The hook's ancestors that still carry `TMUX_PANE` are exactly the
/// ones spawned before the scrub — ultimately the pane's own CLI. A hit
/// is only accepted when the ancestor's `TMUX` socket agrees with the
/// socket this process would talk to: a scoped-server test (or any
/// isolated-socket setup) must never adopt a pane from a differently-
/// socketed ancestor further up the tree.
#[cfg(target_os = "linux")]
fn inherited_tmux_pane() -> Option<String> {
    let own_socket = own_tmux_socket()?;
    walk_to_pane(std::process::id(), &own_socket)
}

/// [`inherited_tmux_pane`] from an explicit start pid against an explicit
/// socket — the walk itself, split out so tests can drive it through a
/// spawned process chain instead of the test harness's own ancestors.
/// The start process's own environment is examined first (in production
/// it never carries `TMUX_PANE` — the `Env` route would have won — so
/// the check is free; it makes the walk a plain "scan the chain
/// starting here").
#[cfg(target_os = "linux")]
fn walk_to_pane(start_pid: u32, own_socket: &str) -> Option<String> {
    let mut pid = Some(start_pid);
    for _ in 0..ANCESTRY_WALK_MAX_DEPTH {
        let current = pid?;
        if current <= 1 {
            return None;
        }
        let Some(env) = proc_environ(current) else {
            // The process vanished or its environ is unreadable: fall
            // through to the parent instead of aborting the walk — a
            // vanished intermediate shim level must not end it when
            // `proc_parent` can still reach the pane (audit 2026-11-25
            // L-hook-6).
            pid = proc_parent(current);
            continue;
        };
        let pane = env_value(&env, "TMUX_PANE").filter(|pane| !pane.is_empty());
        let matched = match pane {
            // `TMUX_PANE` without a `TMUX` socket cannot be validated —
            // skip rather than trust an orphaned marker.
            Some(pane) => env_value(&env, "TMUX").and_then(|tmux| {
                (tmux.split(',').next() == Some(own_socket)).then(|| pane.to_string())
            }),
            None => None,
        };
        if matched.is_some() {
            return matched;
        }
        pid = proc_parent(current);
    }
    None
}

#[cfg(target_os = "linux")]
fn env_value<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .find_map(|(k, v)| (k == key).then_some(v.as_str()))
}

/// The tmux socket path this process's `tmux` CLI calls would resolve
/// to: the socket embedded in `$TMUX` when inside tmux, otherwise
/// `$TMUX_TMPDIR` (or `/tmp`) plus the `tmux-<uid>` directory tmux
/// actually creates, plus the default socket name — the same resolution
/// tmux's client performs. Tmux consults only `TMUX_TMPDIR`, then
/// `/tmp`; it never reads `$TMPDIR` (audit B-28: the missing
/// `/tmux-<uid>` component made the ancestor-socket verification for
/// env-scrubbed Claude `bg-pty-host` continuation hooks fail on any
/// host that sets `TMUX_TMPDIR`).
#[cfg(target_os = "linux")]
fn own_tmux_socket() -> Option<String> {
    if let Ok(tmux) = std::env::var("TMUX")
        && !tmux.is_empty()
    {
        return Some(tmux.split(',').next().unwrap_or_default().to_string());
    }
    let base = match std::env::var("TMUX_TMPDIR") {
        Ok(dir) if !dir.is_empty() => dir,
        _ => "/tmp".to_string(),
    };
    Some(format!("{base}/tmux-{}/default", real_uid()?))
}

/// Real uid from `/proc/self/status` — the same source tmux's
/// `/tmp/tmux-$UID` default derives from. `None` outside Linux (or when
/// the file is unreadable), which disables the ancestry fallback.
#[cfg(target_os = "linux")]
fn real_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("Uid:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// The parent pid of `pid`, from `/proc/<pid>/stat`. The comm field may
/// contain spaces and parens, so parsing starts after the last `)`.
#[cfg(target_os = "linux")]
fn proc_parent(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    let mut fields = after_comm.split_whitespace();
    let _state = fields.next()?;
    fields.next()?.parse().ok()
}

/// The environment of `pid` as `(key, value)` pairs. Fails (→ `None`)
/// when the process is gone or the kernel refuses the read.
#[cfg(target_os = "linux")]
fn proc_environ(pid: u32) -> Option<Vec<(String, String)>> {
    let raw = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    Some(
        raw.split(|byte| *byte == 0)
            .filter_map(|entry| {
                let eq = entry.iter().position(|byte| *byte == b'=')?;
                let (key, value) = entry.split_at(eq);
                Some((
                    String::from_utf8_lossy(key).into_owned(),
                    String::from_utf8_lossy(&value[1..]).into_owned(),
                ))
            })
            .collect(),
    )
}

// ─── hermes TUI session map (Linux only: /proc reads) ───────────────────────
//
// Hermes fires its shell hooks from the profile's shared gateway daemon
// (`hermes gateway run`): the turn loop that invokes the hooks lives in
// the gateway, so every hook inherits the gateway's environment —
// including the `TMUX_PANE` of whichever pane happened to launch the
// gateway first. With two hermes TUIs in one tmux session, every later
// TUI's events arrived stamped with the first pane and overwrote its row
// (observed live 2026-12-05, windows 1 and 3 of session Qwen4).
//
// The ground truth lives in the TUI process tree instead: the launcher
// exports `HERMES_TUI_ACTIVE_SESSION_FILE` — a scratch JSON the TUI
// rewrites on every session create/attach/resume (`writeActiveSessionFile`
// in `ui-tui`) — alongside `TMUX_PANE` into the TUI process. Scanning
// /proc for processes carrying both yields the authoritative
// session→pane mapping, independent of which process spawned the hook.

/// The pane whose live hermes TUI currently hosts `session_id`.
///
/// `None` also covers ambiguity — two TUIs attached to one session
/// (resuming the same session in two panes) must not route to either:
/// like `pick_bound`, an ambiguous match drops the event into the
/// ordinary routes rather than compounding the corruption.
///
/// Cost: one `/proc/<pid>/environ` read per readable process per hermes
/// event. The TUI itself already snapshots every process each poll tick,
/// so the per-event spend is in line with the rest of the pipeline.
#[cfg(target_os = "linux")]
fn hermes_session_pane(session_id: &str) -> Option<String> {
    hermes_session_pane_against(session_id, &own_tmux_socket()?)
}

/// [`hermes_session_pane`] against an explicit socket — the scan itself,
/// split out so tests can drive it with a known socket instead of the
/// harness's own (which may or may not sit in a tmux pane, and shares
/// the process env with the env-mutating `own_tmux_socket` test).
#[cfg(target_os = "linux")]
fn hermes_session_pane_against(session_id: &str, own_socket: &str) -> Option<String> {
    let mut panes: Vec<String> = Vec::new();
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        // Unreadable (kernel threads, other users, vanished): not a TUI
        // we can see — skip rather than abort the scan.
        let Some(env) = proc_environ(pid) else {
            continue;
        };
        let Some(file) =
            env_value(&env, "HERMES_TUI_ACTIVE_SESSION_FILE").filter(|file| !file.is_empty())
        else {
            continue;
        };
        let Some(pane) = env_value(&env, "TMUX_PANE").filter(|pane| !pane.is_empty()) else {
            continue;
        };
        // Server isolation: a TUI on another socket (the user's live
        // server, seen from a scoped-server test) must never claim the
        // event — the same guard the ancestry walk applies to ancestors.
        let socket_matches = env_value(&env, "TMUX")
            .and_then(|tmux| tmux.split(',').next())
            .is_some_and(|socket| socket == own_socket);
        if !socket_matches {
            continue;
        }
        if parse_active_session_file(file).is_some_and(|sid| sid == session_id) {
            panes.push(pane.to_string());
        }
    }
    // Several processes of one TUI (node, the gateway it spawned, tool
    // children) all carry the same pair — dedupe them. What must remain
    // is exactly one pane; anything else is ambiguous.
    panes.sort_unstable();
    panes.dedup();
    match panes.as_slice() {
        [pane] => Some(pane.clone()),
        _ => None,
    }
}

/// The `session_id` inside a `HERMES_TUI_ACTIVE_SESSION_FILE` scratch
/// JSON (`{"session_id": "…"}`, written by the TUI on every session
/// change). Reads are capped: the path comes from a process environment,
/// so a cap keeps a spoofed or device-backed path from becoming an
/// unbounded read.
#[cfg(target_os = "linux")]
fn parse_active_session_file(path: &str) -> Option<String> {
    use std::io::Read;

    let mut raw = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(HERMES_SESSION_FILE_MAX_BYTES)
        .read_to_end(&mut raw)
        .ok()?;
    let value: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    value
        .get("session_id")?
        .as_str()
        .filter(|sid| !sid.is_empty())
        .map(str::to_string)
}

/// Scratch session files are ~70 bytes; 64 KiB is generous headroom.
#[cfg(target_os = "linux")]
const HERMES_SESSION_FILE_MAX_BYTES: u64 = 64 * 1024;

/// The pane that has already bound this exact session id — at most one
/// can exist, and a pane whose agent label differs belongs to another
/// agent's session even if the ids ever collided.
fn pick_bound<'a>(rows: &'a [PaneRow], agent: &str, sid: &str) -> Option<&'a str> {
    let mut matches = rows
        .iter()
        .filter(|row| row.agent == agent && row.session == sid);
    let pane = matches.next()?;
    matches.next().is_none().then_some(pane.pane.as_str())
}

/// The pane whose subagent route list registered this session id (async
/// subagent hosts run with a scrubbed environment; their `SubagentStart`
/// landed on the parent pane, which does know it). Matches the routing
/// list first and the liveness list as a legacy fallback — lists written
/// before the routing split only exist in `@pane_subagents`.
fn pick_subagent<'a>(rows: &'a [PaneRow], agent: &str, sid: &str) -> Option<&'a str> {
    let mut matches = rows.iter().filter(|row| {
        row.agent == agent
            && (subagent_list_contains(&row.routes, sid)
                || subagent_list_contains(&row.subagents, sid))
    });
    let pane = matches.next()?;
    matches.next().is_none().then_some(pane.pane.as_str())
}

/// Whether the `agent_type:agent_id` comma list contains an entry whose
/// id is exactly `sid`. Tolerates the leading comma the atomic append
/// leaves on a previously-unset option.
fn subagent_list_contains(subagents: &str, sid: &str) -> bool {
    subagents
        .split(',')
        .filter_map(|entry| entry.rsplit_once(':'))
        .any(|(_, id)| id == sid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pane: &str, agent: &str, session: &str, subagents: &str) -> PaneRow {
        row_routes(pane, agent, session, subagents, "")
    }

    fn row_routes(
        pane: &str,
        agent: &str,
        session: &str,
        subagents: &str,
        routes: &str,
    ) -> PaneRow {
        PaneRow {
            pane: pane.to_string(),
            agent: agent.to_string(),
            session: session.to_string(),
            subagents: subagents.to_string(),
            routes: routes.to_string(),
        }
    }

    /// Spawn a detached `sleep` carrying a custom environment, so the
    /// ancestry walk can be driven against a known process chain instead
    /// of the test harness's own ancestors (which may or may not sit in
    /// a tmux pane depending on where the suite runs).
    ///
    /// Blocks until the child's `/proc/<pid>/environ` actually exposes
    /// `needle`: reading the environ of a just-exec'd process races the
    /// kernel's mm swap and intermittently returns empty bytes (observed
    /// ~15% of spawns). Production ancestors are seconds old, so the
    /// walk itself needs no such tolerance — this is purely a test
    /// fixture concern.
    #[cfg(target_os = "linux")]
    fn spawn_with_env(env: &[(&str, &str)], needle: &str) -> u32 {
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("5");
        for (key, value) in env {
            cmd.env(key, value);
        }
        // Detach from the terminal plumbing; only the pid matters.
        let child = cmd
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let visible = std::fs::read(format!("/proc/{pid}/environ"))
                .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(needle));
            if visible {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "child {pid} environ never exposed {needle:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // Keep the handle un-reaped for the walk's lifetime; the test
        // process exits right after and reaps everything.
        std::mem::forget(child);
        pid
    }

    #[test]
    fn pick_bound_matches_single_pane_with_same_agent() {
        let rows = vec![
            row("%1", "claude", "s-1", ""),
            row("%2", "codex", "s-2", ""),
        ];
        assert_eq!(pick_bound(&rows, "claude", "s-1"), Some("%1"));
    }

    #[test]
    fn pick_bound_rejects_agent_mismatch_and_unknown_session() {
        let rows = vec![
            row("%1", "claude", "s-1", ""),
            row("%2", "codex", "s-2", ""),
        ];
        // A session id bound under another agent's label must not be
        // claimed, and unknown ids match nothing.
        assert_eq!(pick_bound(&rows, "codex", "s-1"), None);
        assert_eq!(pick_bound(&rows, "claude", "s-9"), None);
    }

    #[test]
    fn pick_bound_drops_ambiguous_matches() {
        // Two panes bound to the same session id is already corrupted
        // state; routing to either would compound it.
        let rows = vec![
            row("%1", "claude", "s-1", ""),
            row("%2", "claude", "s-1", ""),
        ];
        assert_eq!(pick_bound(&rows, "claude", "s-1"), None);
    }

    #[test]
    fn pick_subagent_matches_registered_child() {
        let rows = vec![row("%1", "claude", "parent", ",Explore:sub-1,Plan:sub-2")];
        assert_eq!(pick_subagent(&rows, "claude", "sub-2"), Some("%1"));
    }

    #[test]
    fn pick_subagent_reads_the_routes_list() {
        // The routing copy is what survives the parent's Stop and the
        // child's SubagentStop; an entry only in `@pane_subagent_routes`
        // must still route.
        let rows = vec![row_routes("%1", "claude", "parent", "", ",Explore:sub-1")];
        assert_eq!(pick_subagent(&rows, "claude", "sub-1"), Some("%1"));
    }

    #[test]
    fn pick_subagent_keeps_the_legacy_list_as_fallback() {
        // Lists written before the routing split only exist in
        // `@pane_subagents`; an upgrade must not strand in-flight hosts.
        let rows = vec![row("%1", "claude", "parent", ",Explore:sub-1")];
        assert_eq!(pick_subagent(&rows, "claude", "sub-1"), Some("%1"));
    }

    #[test]
    fn pick_subagent_requires_exact_id_suffix_not_prefix() {
        let rows = vec![row_routes("%1", "claude", "parent", "", ",Explore:sub-1")];
        // "sub-1" must not match an id like "sub-11", and a bare prefix
        // without the entry separator must not match either.
        assert_eq!(pick_subagent(&rows, "claude", "sub-11"), None);
        assert_eq!(pick_subagent(&rows, "claude", "ub-1"), None);
    }

    #[test]
    fn pick_subagent_rejects_agent_mismatch_and_ambiguity() {
        let rows = vec![
            row_routes("%1", "claude", "p1", "", ",Explore:child"),
            row("%2", "codex", "p2", ",Explore:child"),
        ];
        assert_eq!(pick_subagent(&rows, "codex", "child"), Some("%2"));
        // The codex pane's registration must not count for claude, but
        // claude still resolves via its own pane.
        assert_eq!(pick_subagent(&rows, "claude", "child"), Some("%1"));
        // Two same-agent panes registering the same child id is
        // ambiguous state: route nowhere.
        let ambiguous = vec![
            row_routes("%1", "claude", "p1", "", ",Explore:child"),
            row("%2", "claude", "p2", ",Explore:child"),
        ];
        assert_eq!(pick_subagent(&ambiguous, "claude", "child"), None);
    }

    #[test]
    fn subagent_list_contains_tolerates_leading_comma_and_empty_entries() {
        assert!(subagent_list_contains(",Explore:sub-1", "sub-1"));
        assert!(subagent_list_contains("Explore:sub-1,Plan:sub-2", "sub-2"));
        assert!(!subagent_list_contains("", "sub-1"));
        assert!(!subagent_list_contains(",", "sub-1"));
        // An entry without a colon separator can never match.
        assert!(!subagent_list_contains("garbage", "garbage"));
    }

    // ─── ancestry walk (Linux: /proc) ────────────────────────────────

    #[test]
    #[cfg(target_os = "linux")]
    fn proc_parent_and_environ_read_a_spawned_child() {
        let child = spawn_with_env(&[("TMUX_WALK_MARKER", "yes")], "TMUX_WALK_MARKER=yes");
        assert_eq!(proc_parent(child), Some(std::process::id()));
        let env = proc_environ(child).expect("child environ must be readable");
        assert_eq!(env_value(&env, "TMUX_WALK_MARKER"), Some("yes"));
        assert_eq!(env_value(&env, "TMUX_NOPE"), None);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn walk_finds_the_pane_on_a_matching_socket_ancestor() {
        // The child carries TMUX + TMUX_PANE for a socket the walk is
        // told is our own — the daemon-shaped hit.
        let child = spawn_with_env(
            &[
                ("TMUX", "/tmp/walk-test-socket,123,0"),
                ("TMUX_PANE", "%99"),
            ],
            "TMUX_PANE=%99",
        );
        let pane = walk_to_pane(child, "/tmp/walk-test-socket").expect("matching ancestor");
        assert_eq!(pane, "%99");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn walk_rejects_ancestors_on_a_foreign_socket() {
        // The child's socket differs from the one the walk is told is
        // ours. Every real ancestor above the child (the test harness,
        // cargo, the invoking shell) either carries a different socket
        // or none, so the walk must give up rather than adopt the child's
        // pane. This is the guard that keeps scoped-server hooks from
        // landing on the live server's panes.
        let child = spawn_with_env(
            &[
                ("TMUX", "/tmp/walk-test-foreign-socket,123,0"),
                ("TMUX_PANE", "%99"),
            ],
            "TMUX_PANE=%99",
        );
        assert_eq!(walk_to_pane(child, "/tmp/walk-test-own-socket"), None);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn walk_skips_a_pane_marker_without_a_socket_to_validate() {
        // `TMUX_PANE` without `TMUX` is an orphaned marker: no way to
        // prove it belongs to our server, so the walk must not trust it.
        // (Any real ancestor above the child carries no matching socket,
        // so the walk ends with None.)
        let child = spawn_with_env(&[("TMUX_PANE", "%99")], "TMUX_PANE=%99");
        assert_eq!(walk_to_pane(child, "/tmp/walk-test-own-socket"), None);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn own_tmux_socket_resolves_tmux_real_uid_and_fallbacks() {
        // Audit B-28: tmux lays its socket out at
        // `$TMUX_TMPDIR/tmux-<uid>/default` (falling back to `/tmp` when
        // `TMUX_TMPDIR` is unset) — the bare `$TMUX_TMPDIR/default` the
        // old code computed matches no real socket, so the ancestry
        // walk's same-server verification failed on every host that sets
        // TMUX_TMPDIR. Note `$TMPDIR` is deliberately NOT in the chain:
        // tmux's client consults only `TMUX_TMPDIR`, then `/tmp`.
        //
        // SAFETY: env saved and restored immediately around the reads.
        // This test owns ALL of own_tmux_socket's env mutation: it also
        // sets and unsets TMUX (the embedded-socket check) in the same
        // body, because `cargo test --lib` runs a binary's tests on
        // parallel threads and two separate env-mutating tests raced
        // each other's TMUX/TMUX_TMPDIR reads.
        unsafe {
            let saved_tmux = std::env::var("TMUX").ok();
            let saved_tmpdir = std::env::var("TMUX_TMPDIR").ok();
            let saved_tmp = std::env::var("TMPDIR").ok();

            // Embedded TMUX socket wins when set.
            std::env::set_var("TMUX", "/tmp/tmux-1000/default,15263,7");
            assert_eq!(own_tmux_socket().as_deref(), Some("/tmp/tmux-1000/default"));

            // Outside tmux: `$TMUX_TMPDIR/tmux-<uid>/default`.
            std::env::remove_var("TMUX");
            let uid = real_uid().unwrap();
            std::env::set_var("TMUX_TMPDIR", "/tmp/own-socket-test");
            assert_eq!(
                own_tmux_socket().as_deref(),
                Some(format!("/tmp/own-socket-test/tmux-{uid}/default").as_str())
            );

            // `$TMUX_TMPDIR` unset: `$TMPDIR` is NOT honored — tmux's
            // socket base is `TMUX_TMPDIR` or `/tmp` only, so a host
            // with a redirected `TMPDIR` still resolves the stock
            // `/tmp/tmux-<uid>/default`.
            //
            // The redirected TMPDIR must point at a directory that
            // exists for the whole mutation window: `cargo test --lib`
            // runs tests on parallel threads, and any test creating a
            // tempfile during the window (park's tempdir() raced this
            // exact window, 2026-12-05) reads `TMPDIR` too and would
            // fail with NotFound on a path we never created. The path
            // is fixed and process-independent because `temp_dir()`
            // itself consults `TMPDIR` — unusable mid-mutation.
            std::env::remove_var("TMUX_TMPDIR");
            let fallback = std::path::Path::new("/tmp/hermes-socket-fallback");
            let created_fallback = std::fs::create_dir_all(fallback).is_ok();
            std::env::set_var("TMPDIR", fallback);
            assert_eq!(
                own_tmux_socket().as_deref(),
                Some(format!("/tmp/tmux-{uid}/default").as_str())
            );

            // Neither set: `/tmp`.
            std::env::remove_var("TMPDIR");
            if created_fallback {
                let _ = std::fs::remove_dir(fallback);
            }
            assert_eq!(
                own_tmux_socket().as_deref(),
                Some(format!("/tmp/tmux-{uid}/default").as_str())
            );

            match saved_tmux {
                Some(v) => std::env::set_var("TMUX", v),
                None => std::env::remove_var("TMUX"),
            }
            match saved_tmpdir {
                Some(v) => std::env::set_var("TMUX_TMPDIR", v),
                None => std::env::remove_var("TMUX_TMPDIR"),
            }
            match saved_tmp {
                Some(v) => std::env::set_var("TMPDIR", v),
                None => std::env::remove_var("TMPDIR"),
            }
        }
    }

    // ─── hermes TUI session map (Linux: /proc) ───────────────────────

    /// A scratch active-session file the way the hermes TUI writes it
    /// (`{"session_id": "…"}`), at a path unique to this test run;
    /// deleted on drop.
    #[cfg(target_os = "linux")]
    struct SessionFile(std::path::PathBuf);

    #[cfg(target_os = "linux")]
    impl SessionFile {
        fn write(session_id: &str, tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "hermes-tui-active-session-test-{tag}-{}.json",
                std::process::id()
            ));
            std::fs::write(&path, format!(r#"{{"session_id": "{session_id}"}}"#))
                .expect("write session scratch file");
            Self(path)
        }

        fn env_value(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for SessionFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn parse_active_session_file_reads_the_tui_scratch_json() {
        let file = SessionFile::write("scratch-sess-1", "parse");
        assert_eq!(
            parse_active_session_file(&file.env_value()).as_deref(),
            Some("scratch-sess-1")
        );

        // Malformed JSON and a missing field degrade to None rather than
        // panicking — a corrupt scratch file must just lose the map route.
        let junk = std::env::temp_dir().join(format!(
            "hermes-tui-active-session-test-junk-{}.json",
            std::process::id()
        ));
        std::fs::write(&junk, "not json").expect("write junk");
        assert_eq!(parse_active_session_file(junk.to_str().unwrap()), None);
        std::fs::write(&junk, r#"{"other": 1}"#).expect("write fieldless");
        assert_eq!(parse_active_session_file(junk.to_str().unwrap()), None);
        let _ = std::fs::remove_file(&junk);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn hermes_map_resolves_a_live_tui_session() {
        // A TUI-shaped process: TMUX + TMUX_PANE for the socket the scan
        // is told is ours, plus the active-session file pointing at the
        // session under test. This is the gateway-era replacement for the
        // env route: the payload's session id maps to the TUI's pane, not
        // to whoever spawned the hook.
        let socket = "/tmp/hermes-map-test-socket";
        let tmux_env = format!("{socket},123,0");
        let file = SessionFile::write("map-sess-1", "resolve");
        spawn_with_env(
            &[
                ("TMUX", tmux_env.as_str()),
                ("TMUX_PANE", "%77"),
                ("HERMES_TUI_ACTIVE_SESSION_FILE", file.env_value().as_str()),
            ],
            "HERMES_TUI_ACTIVE_SESSION_FILE",
        );
        assert_eq!(
            hermes_session_pane_against("map-sess-1", socket).as_deref(),
            Some("%77")
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn hermes_map_rejects_tuis_on_a_foreign_socket() {
        // The TUI lives on another tmux server: a matching session id
        // must not pull the event off this server (same isolation guard
        // as the ancestry walk).
        let foreign = "/tmp/hermes-map-foreign-socket";
        let tmux_env = format!("{foreign},9,0");
        let file = SessionFile::write("map-sess-3", "foreign");
        spawn_with_env(
            &[
                ("TMUX", tmux_env.as_str()),
                ("TMUX_PANE", "%83"),
                ("HERMES_TUI_ACTIVE_SESSION_FILE", file.env_value().as_str()),
            ],
            "HERMES_TUI_ACTIVE_SESSION_FILE",
        );
        assert_eq!(
            hermes_session_pane_against("map-sess-3", "/tmp/hermes-map-test-socket"),
            None
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn hermes_map_rejects_two_tuis_on_one_session() {
        // Resuming the same session in two panes makes the map ambiguous;
        // routing to either would compound the corruption, so the event
        // falls through to the ordinary routes instead.
        let socket = "/tmp/hermes-map-test-socket";
        let tmux_a = format!("{socket},1,0");
        let tmux_b = format!("{socket},2,0");
        let file_a = SessionFile::write("map-sess-2", "amb-a");
        let file_b = SessionFile::write("map-sess-2", "amb-b");
        spawn_with_env(
            &[
                ("TMUX", tmux_a.as_str()),
                ("TMUX_PANE", "%81"),
                (
                    "HERMES_TUI_ACTIVE_SESSION_FILE",
                    file_a.env_value().as_str(),
                ),
            ],
            "HERMES_TUI_ACTIVE_SESSION_FILE",
        );
        spawn_with_env(
            &[
                ("TMUX", tmux_b.as_str()),
                ("TMUX_PANE", "%82"),
                (
                    "HERMES_TUI_ACTIVE_SESSION_FILE",
                    file_b.env_value().as_str(),
                ),
            ],
            "HERMES_TUI_ACTIVE_SESSION_FILE",
        );
        assert_eq!(hermes_session_pane_against("map-sess-2", socket), None);
    }
}
