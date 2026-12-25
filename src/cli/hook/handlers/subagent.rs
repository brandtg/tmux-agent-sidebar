use crate::cli::set_attention;
use crate::desktop_notification;
use crate::desktop_notification::DesktopNotificationKind;
use crate::tmux;

use super::super::context::{clear_run_state, remove_subagent};
use super::super::notifications::{NotifyLabels, NotifyPayload, notify_lifecycle, stop_body};

/// Run `f` while holding the pane's subagent lock. Fail-open (see
/// `paths::with_pane_lock`): if the lockfile cannot be opened or
/// flocked, proceed unlocked — a skipped write would strand the
/// subagent guard, while an unlocked write is only the pre-fix race.
///
/// Held by both subagent-list writers (`on_subagent_start` /
/// `on_subagent_stop`), by `on_stop`'s stale-list clear, by the
/// session-binding read-modify-write in `sync_pane_location` and by
/// `on_session_title`'s check+write, so identity writers on one pane
/// cannot interleave their read-modify-writes across independent hook
/// processes (audit 2026-11-16: unguarded session-title get-check-set).
pub(in crate::cli::hook) fn with_subagent_lock<T>(pane: &str, f: impl FnOnce() -> T) -> T {
    crate::paths::with_pane_lock("subagent", pane, f)
}

pub(in crate::cli::hook) fn on_subagent_start(
    pane: &str,
    agent_type: &str,
    agent_id: Option<&str>,
    child_session_id: Option<&str>,
) -> i32 {
    // Claude Code always sends agent_id per the hooks spec; drop the
    // event silently if it's missing so the tree never gains an
    // untrackable entry.
    let Some(id) = agent_id.filter(|s| !s.is_empty()) else {
        return 0;
    };
    // Atomic server-side append (`set -a`). Hook events are independent
    // processes sharing this pane option, and the old get→append→set
    // round trip lost an entry whenever two SubagentStart hooks ran
    // concurrently — leaving either a missing row or a subagent guard
    // stuck open/closed. The chunk carries its own joining comma; on an
    // unset option tmux stores it verbatim (leading comma), which every
    // reader tolerates by filtering empty entries.
    //
    // Three lists are appended under one flock:
    //
    // - `@pane_subagents` is the liveness guard: `pane_writes_allowed`
    //   keeps parent-owned identity writes filtered while children run.
    //   Each SubagentStop drains one entry; a parent Stop landing while
    //   children are still live keeps the list and defers the pane's
    //   resolution to the last drain (async Task children outlive the
    //   parent's turn), and the next `UserPromptSubmit` reclaims the
    //   pane by clearing whatever is left.
    // - `@pane_subagent_routes` is the routing copy consulted by
    //   `resolve` when an env-scrubbed process (async subagent host,
    //   bg-pty-host continuation) fires with only a session id. It
    //   deliberately outlives both the parent's Stop and the child's
    //   SubagentStop — the host process keeps running and firing events
    //   after either — and is cleared only on real session teardown.
    // - `@pane_subagent_sessions` maps the child's own session id to its
    //   liveness entry (`session:id`). Hermes' stop payload carries the
    //   session id but no `child_subagent_id`, so this is the fallback
    //   drain key `on_subagent_stop` resolves when no agent id arrives.
    //   Only recorded when the start payload carries a child session id
    //   (Claude's start/stop pair needs no fallback: `agent_id` keys
    //   both sides). Like the liveness guard it drains entry-by-entry as
    //   children stop.
    //
    // The append alone cannot interleave with `on_subagent_stop`'s
    // read-modify-write: a start landing between a stop's read and its
    // write would be clobbered by the stale rewrite. Both sides take
    // the same per-pane flock; only appends-vs-appends rely on `set -a`.
    let entry = tmux::sanitize_option_value(&format!("{agent_type}:{id}"));
    let mapping = child_session_id.filter(|s| !s.is_empty()).map(|sid| {
        format!(
            ",{}:{}",
            tmux::sanitize_option_value(sid),
            tmux::sanitize_option_value(id)
        )
    });
    with_subagent_lock(pane, || {
        tmux::append_pane_option(pane, tmux::PANE_SUBAGENTS, &format!(",{entry}"));
        tmux::append_pane_option(pane, tmux::PANE_SUBAGENT_ROUTES, &format!(",{entry}"));
        if let Some(mapping) = mapping {
            tmux::append_pane_option(pane, tmux::PANE_SUBAGENT_SESSIONS, &mapping);
        }
    });
    0
}

pub(in crate::cli::hook) fn on_subagent_stop(
    pane: &str,
    agent_id: Option<&str>,
    child_session_id: Option<&str>,
    notifications: Option<desktop_notification::DesktopNotificationSettings>,
) -> i32 {
    let child_session_id = child_session_id.filter(|s| !s.is_empty());
    // A stop with neither drain key cannot remove anything — drop it
    // before touching the lock (same fail-open posture as the missing-id
    // drop this replaces).
    if agent_id.is_none_or(|s| s.is_empty()) && child_session_id.is_none() {
        return 0;
    }
    // The removal is a get → rewrite → set round trip across
    // independent hook processes; concurrent stops lost updates (9/25
    // rounds with 6 concurrent hooks), stranding `pane_writes_allowed`
    // and blocking the parent's SessionEnd. Serialize on the same
    // per-pane flock the start path holds.
    //
    // Only the liveness list is drained. `@pane_subagent_routes` keeps
    // the entry: the child's host process (async subagent host) may
    // outlive this SubagentStop and fire further env-scrubbed events
    // that still need to route here. Stale route entries are harmless —
    // they match only events carrying that exact session id, and the
    // exact `@pane_session_id` binding wins over a route match anyway.
    with_subagent_lock(pane, || {
        // Resolve the drain key. `agent_id` first (Claude's stop payload
        // carries it); otherwise the child's own session id, resolved
        // through the mapping recorded at start. Hermes' `subagent_stop`
        // payload never carries `child_subagent_id` — without this
        // fallback every Hermes child stop dropped unread and stranded its
        // liveness entry, rendering a finished delegation as a phantom
        // live subagent row indefinitely (the `└ leaf #sa-0` bug). The
        // resolution happens under the lock so a concurrent start's
        // append cannot interleave between read and drain.
        let drain_id: Option<String> = match agent_id.filter(|s| !s.is_empty()) {
            Some(id) => Some(id.to_string()),
            None => child_session_id.and_then(|sid| resolve_subagent_id_by_session(pane, sid)),
        };
        drain_liveness_entry(pane, drain_id.as_deref(), notifications);
        // Drain this child's start-time session mapping. Independent of
        // the liveness drain above: a stop for an already-untracked child
        // must still clear its stale mapping entry, and a stop carrying an
        // explicit id (an agent that ever sends both) must still clear the
        // mapping recorded for its session.
        if let Some(sid) = child_session_id {
            drop_session_mapping(pane, sid);
        }
    });
    0
}

/// Remove one entry from the `@pane_subagents` liveness list and, when it
/// was the last one, resolve the pane's background state (see the audit
/// notes inline). `None` means the stop carried no resolvable drain key —
/// a no-op, not a failure.
fn drain_liveness_entry(
    pane: &str,
    id: Option<&str>,
    notifications: Option<desktop_notification::DesktopNotificationSettings>,
) {
    let Some(id) = id else { return };
    let current = tmux::get_pane_option_value(pane, tmux::PANE_SUBAGENTS);
    match remove_subagent(&current, id) {
        None => {}
        Some(new_val) if new_val.is_empty() => {
            tmux::unset_pane_option(pane, tmux::PANE_SUBAGENTS);
            // The last child finished. If the parent's Stop deferred to
            // these children (`@pane_stop_pending` set, pane left
            // `running`) or resolved to `background` because of them,
            // nothing else will drop the pane — do it here, but only
            // when no bg shell keeps `background` alive on its own.
            // Clear the run clock first (matching `on_stop`'s idle
            // path): the downgrade write lands idle, and leaving
            // `@pane_started_at` set would render a forever-growing
            // elapsed label under it (audit 2026-11-25 M-hook-1).
            // Direct option write, mirroring the sweep's downgrade
            // so the `done` attention flag set at Stop survives.
            //
            // One batched read for the three options the resolution
            // inspects. A failed read skips the resolution rather than
            // reading as "nothing to resolve" (audit 2026-11-26
            // L-hook-3 posture): the pane keeps its state until the
            // next prompt reclaims it.
            if let Some(reads) = tmux::get_pane_options(
                pane,
                &[
                    tmux::PANE_BG_CMD,
                    tmux::PANE_STATUS,
                    tmux::PANE_STOP_PENDING,
                ],
            ) {
                let bg_cmd_empty = reads
                    .first()
                    .map(String::as_str)
                    .unwrap_or_default()
                    .is_empty();
                let status = reads.get(1).map(String::as_str).unwrap_or_default();
                let stop_pending = !reads
                    .get(2)
                    .map(String::as_str)
                    .unwrap_or_default()
                    .is_empty();
                // `stop_pending` is the authority that the drain owns the
                // resolution: only a Stop that deferred to these children
                // ever sets it, and only this resolution, a prompt
                // reclaim, or a teardown clears it. The status value alone
                // is not authoritative — a writer that slipped past the
                // pane's guards between the deferral and this drain (a
                // child's SessionStart idling a deferred pane out, the
                // empty-state bug) could leave `idle` under a still-pending
                // marker, and keying on the exact status would silently
                // strand the pane stateless. `waiting`/`error` stay out: a
                // live prompt or a failed turn owns the row until the user
                // acts on it.
                let resolves_pane = bg_cmd_empty
                    && (status == "background"
                        || (stop_pending && (status == "running" || status == "idle")));
                // The children's deferral is resolved, but a live bg shell
                // still owns the post-turn state: hand the pane to it
                // (`background`) and let the dead-shell sweep resolve when
                // the shell exits. Skipping the resolution instead would
                // strand the pane in `running` under a stale pending
                // marker — the sweep only downgrades `background`, so
                // nothing would ever drop it (the mirror image of the
                // false-done bug the deferral exists to prevent).
                let bg_shell_takes_over =
                    !bg_cmd_empty && stop_pending && (status == "running" || status == "idle");
                if resolves_pane {
                    tmux::unset_pane_option(pane, tmux::PANE_STOP_PENDING);
                    clear_run_state(pane);
                    tmux::set_pane_option(pane, tmux::PANE_STATUS, "idle");
                    // The parent's Stop resolved to `background` or
                    // deferred to these children and skipped its
                    // TaskCompleted notification because they were
                    // still running (audit B-27): the drain is the
                    // real completion, so fire the deferred
                    // notification here — deduped by the same
                    // run-scoped stamp the Stop path checks, so a
                    // racing Stop (or a later duplicate SubagentStop)
                    // cannot double-notify.
                    let (run_id, already_notified) = match tmux::get_pane_options(
                        pane,
                        &[
                            tmux::PANE_NOTIFICATION_RUN_ID,
                            desktop_notification::task_completed_stamp_key(),
                        ],
                    ) {
                        Some(reads) => {
                            let run_id = reads
                                .first()
                                .map(String::as_str)
                                .and_then(|s| s.parse::<u64>().ok());
                            let already = desktop_notification::stamp_matches_run(
                                reads.get(1).map(String::as_str).unwrap_or_default(),
                                run_id,
                            );
                            (run_id, already)
                        }
                        // A failed read is no evidence of "not notified":
                        // skip the deferred notification rather than risk a
                        // duplicate (mirrors `on_stop`).
                        None => (None, true),
                    };
                    if !already_notified {
                        let agent = tmux::get_pane_option_value(pane, tmux::PANE_AGENT);
                        let _ = notify_lifecycle(
                            pane,
                            NotifyLabels::FromPane { agent: &agent },
                            notifications,
                            run_id,
                            NotifyPayload {
                                kind: DesktopNotificationKind::TaskCompleted,
                                event: desktop_notification::DesktopNotificationEvent::Stop,
                                fingerprint_suffix: "stop",
                                body: &stop_body(""),
                            },
                        );
                    }
                    // The idle status write above cleared attention;
                    // re-raise the done flag after it (same order as
                    // `on_stop`) so the drained pane still flashes the
                    // finished state until the user focuses it. The
                    // sidebar clears the flag on focus; a new prompt or
                    // activity clears it hook-side.
                    set_attention(pane, "done");
                } else if bg_shell_takes_over {
                    tmux::unset_pane_option(pane, tmux::PANE_STOP_PENDING);
                    clear_run_state(pane);
                    tmux::set_pane_option(pane, tmux::PANE_STATUS, "background");
                    // No notification and no done flag: the bg shell is
                    // still working, so the turn's completion is not real
                    // yet — the dead-shell sweep resolves the pane when
                    // the shell exits, exactly as it does for a Stop that
                    // landed with the shell already live.
                }
            }
        }
        Some(new_val) => {
            tmux::set_pane_option(pane, tmux::PANE_SUBAGENTS, &new_val);
        }
    };
}

/// Look up the liveness entry id a child's session id was recorded under
/// at start (`@pane_subagent_sessions` holds `session:id` entries). Used
/// when a stop arrives without `agent_id` — Hermes' wire contract. The
/// session id is the first field; ids carry no colons (Claude's are
/// uuids, Hermes' are `sa-<n>-<hex8>`).
fn resolve_subagent_id_by_session(pane: &str, child_session_id: &str) -> Option<String> {
    let mapping = tmux::get_pane_option_value(pane, tmux::PANE_SUBAGENT_SESSIONS);
    if mapping.is_empty() {
        return None;
    }
    mapping
        .split(',')
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| entry.split_once(':'))
        .find(|(session, _)| *session == child_session_id)
        .map(|(_, id)| id.to_string())
}

/// Remove every `@pane_subagent_sessions` entry recorded for
/// `child_session_id`. A rewrite (not `set -a`): removal is a
/// get → rewrite → set round trip, so it must run under the same
/// per-pane flock as the start/stop paths.
fn drop_session_mapping(pane: &str, child_session_id: &str) {
    let current = tmux::get_pane_option_value(pane, tmux::PANE_SUBAGENT_SESSIONS);
    if current.is_empty() {
        return;
    }
    let items: Vec<&str> = current.split(',').filter(|s| !s.is_empty()).collect();
    let kept: Vec<&str> = items
        .iter()
        .copied()
        .filter(|entry| {
            entry
                .split_once(':')
                .is_none_or(|(session, _)| session != child_session_id)
        })
        .collect();
    if kept.len() == items.len() {
        return;
    }
    if kept.is_empty() {
        tmux::unset_pane_option(pane, tmux::PANE_SUBAGENT_SESSIONS);
    } else {
        tmux::set_pane_option(pane, tmux::PANE_SUBAGENT_SESSIONS, &kept.join(","));
    }
}

#[cfg(test)]
mod tests {
    use super::super::run::on_stop;
    use super::super::session::on_session_end;
    use super::*;
    use crate::cli::hook::activity::lock_exclusive;
    use crate::cli::hook::context::PENDING_SESSION_END;
    use crate::desktop_notification;
    use std::fs;

    fn default_notifications() -> desktop_notification::DesktopNotificationSettings {
        desktop_notification::DesktopNotificationSettings {
            enabled: false,
            events: Default::default(),
        }
    }

    #[test]
    fn on_subagent_start_appends_atomically() {
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_START";
        on_subagent_start(pane, "Explore", Some("sub-1"), None);
        // The chunk carries its own comma; on an unset option tmux stores
        // it verbatim, so the value starts with a leading comma. Readers
        // filter the empty entry.
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENTS).as_deref(),
            Some(",Explore:sub-1")
        );
        // The routing copy gets the same entry: it is what env-scrubbed
        // child events resolve against after the guard list closes.
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENT_ROUTES).as_deref(),
            Some(",Explore:sub-1")
        );
        on_subagent_start(pane, "Plan", Some("sub-2"), None);
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENTS).as_deref(),
            Some(",Explore:sub-1,Plan:sub-2")
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENT_ROUTES).as_deref(),
            Some(",Explore:sub-1,Plan:sub-2")
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_start_records_session_mapping() {
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_SESSION_MAP";
        // Hermes shape: the start payload carries both the subagent id and
        // the child's own session id. The mapping is the drain key Hermes'
        // stop payload needs (it never carries the subagent id back).
        on_subagent_start(pane, "leaf", Some("sa-0-ca371fcc"), Some("child-sess-0"));
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENT_SESSIONS).as_deref(),
            Some(",child-sess-0:sa-0-ca371fcc")
        );
        // Claude shape: no child session id in the payload → no mapping
        // entry; the id path needs no fallback.
        on_subagent_start(pane, "Explore", Some("sub-1"), None);
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENT_SESSIONS).as_deref(),
            Some(",child-sess-0:sa-0-ca371fcc"),
            "a start without a child session id must not write a mapping entry"
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_stop_without_id_drains_by_child_session() {
        // Regression for the `└ leaf #sa-0` phantom-row bug: Hermes'
        // subagent_stop payload carries no child_subagent_id, so the drain
        // resolves the entry through the session id recorded at start. Two
        // parallel same-role children prove the mapping resolves to the
        // exact entry, not "any leaf".
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_SESSION_DRAIN";
        on_subagent_start(pane, "leaf", Some("sa-0-ca371fcc"), Some("child-sess-0"));
        on_subagent_start(pane, "leaf", Some("sa-1-aaaa1111"), Some("child-sess-1"));

        on_subagent_stop(
            pane,
            None,
            Some("child-sess-0"),
            Some(default_notifications()),
        );

        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENTS).as_deref(),
            Some("leaf:sa-1-aaaa1111"),
            "the session-keyed stop must drain exactly its own child"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENT_SESSIONS).as_deref(),
            Some("child-sess-1:sa-1-aaaa1111"),
            "the drained child's mapping entry must be removed"
        );
        // The second child drains the same way; the pane ends empty.
        on_subagent_stop(
            pane,
            None,
            Some("child-sess-1"),
            Some(default_notifications()),
        );
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS));
        assert!(!tmux::test_mock::contains(
            pane,
            tmux::PANE_SUBAGENT_SESSIONS
        ));
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_stop_session_path_drains_last_child_to_idle() {
        // The session-keyed drain is the real completion for a Hermes
        // async delegation: the last child finishing must drop the pane
        // out of `background` exactly like the id-keyed drain does.
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_SESSION_DRAIN_IDLE";
        on_subagent_start(pane, "leaf", Some("sa-0-ca371fcc"), Some("child-sess-0"));
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "background");
        tmux::test_mock::set(pane, tmux::PANE_STARTED_AT, "1700000000");

        on_subagent_stop(
            pane,
            None,
            Some("child-sess-0"),
            Some(default_notifications()),
        );

        assert!(!tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS));
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("idle"),
            "the last child finishing must drop the pane out of background"
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_STARTED_AT),
            "the idle downgrade must clear the run clock"
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_stop_without_either_key_is_noop() {
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_STOP_NO_KEYS";
        on_subagent_start(pane, "leaf", Some("sa-0-ca371fcc"), Some("child-sess-0"));
        on_subagent_stop(pane, None, None, Some(default_notifications()));
        on_subagent_stop(pane, None, Some(""), Some(default_notifications()));
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENTS).as_deref(),
            Some(",leaf:sa-0-ca371fcc"),
            "a keyless stop must not touch the liveness list"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENT_SESSIONS).as_deref(),
            Some(",child-sess-0:sa-0-ca371fcc")
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_stop_drains_mapping_for_untracked_child() {
        // A stop whose liveness entry is already gone (stale-list sweep,
        // or a duplicated stop) must still clear its session mapping —
        // otherwise mappings accumulate for the pane's lifetime.
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_MAP_UNTRACKED";
        tmux::test_mock::set(
            pane,
            tmux::PANE_SUBAGENT_SESSIONS,
            ",child-sess-0:sa-0-ca371fcc",
        );
        on_subagent_stop(
            pane,
            None,
            Some("child-sess-0"),
            Some(default_notifications()),
        );
        assert!(!tmux::test_mock::contains(
            pane,
            tmux::PANE_SUBAGENT_SESSIONS
        ));
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn subagent_lock_excludes_concurrent_holders() {
        // The stop path is a read-modify-write across independent hook
        // processes; the flock is what keeps concurrent rewrites from
        // losing entries. Prove mutual exclusion of the lock itself with
        // real threads: at most one thread may be inside the critical
        // section at any moment, even though every iteration sleeps
        // while holding it.
        let pane = "%SUB_LOCK_RACE";
        let lock = crate::paths::pane_lock_path("subagent", pane);
        let _ = fs::remove_file(&lock);

        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;
        let inside = Arc::new(AtomicUsize::new(0));
        let max_inside = Arc::new(AtomicUsize::new(0));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let inside = inside.clone();
                let max_inside = max_inside.clone();
                std::thread::spawn(move || {
                    for _ in 0..25 {
                        with_subagent_lock(pane, || {
                            let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
                            max_inside.fetch_max(now, Ordering::SeqCst);
                            std::thread::sleep(std::time::Duration::from_micros(200));
                            inside.fetch_sub(1, Ordering::SeqCst);
                        });
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }

        assert_eq!(
            max_inside.load(Ordering::SeqCst),
            1,
            "flock must exclude concurrent subagent writers"
        );
        fs::remove_file(&lock).ok();
    }

    #[test]
    fn on_stop_children_live_waits_for_the_subagent_lock() {
        // Audit 2026-11-16 #4: the parent Stop's list decision used to
        // read+unset `@pane_subagents` with no flock, so an interleaved
        // SubagentStop's read-modify-write could resurrect the removed
        // children — stranding `pane_writes_allowed` and tripping the
        // SessionEnd subagent guard until the next parent Stop. Hold the
        // lock from a helper thread: on_stop must block until it is
        // released, and only then decide from the settled list.
        //
        // The helper touches nothing but the lockfile — the tmux mock is
        // thread-local, so every pane-option access stays on this thread.
        let _guard = tmux::test_mock::install();
        let pane = "%STOP_LOCKED";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, ",Explore:sub-1,Plan:sub-2");
        let lock = crate::paths::pane_lock_path("subagent", pane);
        let _ = fs::remove_file(&lock);

        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let lock_for_helper = lock.clone();
        let helper = std::thread::spawn(move || {
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_for_helper)
                .unwrap();
            assert!(lock_exclusive(&file));
            locked_tx.send(()).unwrap();
            // Hold long enough that an unlocked read would finish
            // entirely inside this window.
            std::thread::sleep(std::time::Duration::from_millis(300));
            // fd drops here, releasing the flock.
        });

        locked_rx.recv().unwrap();
        let ctx = crate::cli::hook::context::AgentContext {
            agent: "claude",
            cwd: "/repo",
            permission_mode: "default",
            worktree: &None,
            session_id: &None,
        };
        let started = std::time::Instant::now();
        let exit = on_stop(pane, &ctx, "", None, &[], Some(default_notifications()));
        let elapsed = started.elapsed();

        assert_eq!(exit, 0);
        assert!(
            elapsed >= std::time::Duration::from_millis(100),
            "the list decision must wait for the subagent lock (took {elapsed:?})"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENTS).as_deref(),
            Some(",Explore:sub-1,Plan:sub-2"),
            "live children must survive the parent's Stop"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("running"),
            "the pane must stay active while its children run"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STOP_PENDING).as_deref(),
            Some("1"),
            "the deferred resolution must be marked"
        );

        helper.join().unwrap();
        fs::remove_file(&lock).ok();
        fs::remove_file(crate::activity::log_file_path(pane)).ok();
    }

    #[test]
    fn on_subagent_stop_cleans_leading_comma_left_by_atomic_append() {
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_COMMA";
        on_subagent_start(pane, "Explore", Some("sub-1"), None);
        on_subagent_start(pane, "Plan", Some("sub-2"), None);
        on_subagent_stop(pane, Some("sub-1"), None, Some(default_notifications()));
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENTS).as_deref(),
            Some("Plan:sub-2"),
            "stop must rewrite the list without the empty leading entry"
        );
        on_subagent_stop(pane, Some("sub-2"), None, Some(default_notifications()));
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS),
            "drained list must be unset"
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_stop_preserves_the_routing_copy() {
        // Regression (dropped-event trigger 3): an async subagent host
        // keeps firing env-scrubbed events after its own SubagentStop —
        // its turn ended but the process lives on for the next turn.
        // Removing its route entry dropped every later event on the
        // floor. The liveness guard drains; the routing copy survives
        // until real session teardown.
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_ROUTES_SURVIVE";
        on_subagent_start(pane, "claude", Some("host-1"), None);
        on_subagent_stop(pane, Some("host-1"), None, Some(default_notifications()));
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS),
            "the liveness guard must drain"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENT_ROUTES).as_deref(),
            Some(",claude:host-1"),
            "the route must survive the child's SubagentStop"
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_start_drops_event_without_id() {
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_NO_ID";
        on_subagent_start(pane, "Explore", None, None);
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS));
        on_subagent_start(pane, "Explore", Some(""), None);
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS));
    }

    #[test]
    fn on_subagent_stop_drains_last_async_child_to_idle() {
        // Hermes async delegation: the parent's Stop resolved to
        // `background` while children ran; when the last child stops, the
        // pane must drop back to idle — nothing else will. The downgrade
        // clears the run state first (matching `on_stop`'s idle path):
        // leaving `@pane_started_at` set would render a forever-growing
        // elapsed label under the idle row (audit 2026-11-25 M-hook-1).
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_DRAIN_IDLE";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, ",leaf:child-1");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "background");
        tmux::test_mock::set(pane, tmux::PANE_STARTED_AT, "1700000000");
        tmux::test_mock::set(pane, tmux::PANE_WAIT_REASON, "permission");

        on_subagent_stop(pane, Some("child-1"), None, Some(default_notifications()));

        assert!(!tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS));
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("idle"),
            "the last child finishing must drop the pane out of background"
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_STARTED_AT),
            "the idle downgrade must clear the run clock"
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_WAIT_REASON),
            "the idle downgrade must clear the wait reason"
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_stop_keeps_background_while_bg_shell_alive() {
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_DRAIN_BG_ALIVE";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, ",leaf:child-1");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "background");
        tmux::test_mock::set(pane, tmux::PANE_BG_CMD, "npm run dev");

        on_subagent_stop(pane, Some("child-1"), None, Some(default_notifications()));

        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("background"),
            "a live bg shell still owns the background status"
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_stop_leaves_running_parent_mid_turn_alone() {
        // A `running` pane WITHOUT the deferred-Stop marker is a parent
        // genuinely mid-turn: its last child's SubagentStop fires before
        // the parent's own Stop (synchronous Task children), and the
        // drain must not idle the pane out from under it. Only the
        // marker (set by a Stop that deferred to live children) hands
        // the resolution to the drain.
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_DRAIN_RUNNING";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, ",leaf:child-1");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "running");

        on_subagent_stop(pane, Some("child-1"), None, Some(default_notifications()));

        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("running"),
            "the downgrade is scoped to the deferred-Stop state"
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_ATTENTION),
            "a mid-turn drain must not flag the pane done"
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_stop_drains_last_deferred_child_to_idle() {
        // The deferred-Stop flow: the parent's Stop landed while async
        // children were still running, so the pane stayed `running` with
        // the `@pane_stop_pending` marker set. The last child's drain
        // owns the resolution — drop to idle, clear the run clock and
        // the marker, re-raise the done attention flag.
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_DRAIN_DEFERRED";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, ",Explore:sub-1");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "running");
        tmux::test_mock::set(pane, tmux::PANE_STOP_PENDING, "1");
        tmux::test_mock::set(pane, tmux::PANE_STARTED_AT, "1700000000");

        on_subagent_stop(pane, Some("sub-1"), None, Some(default_notifications()));

        assert!(!tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS));
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("idle"),
            "the last child finishing must resolve the deferred Stop"
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_STOP_PENDING),
            "the marker must clear once the resolution lands"
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_STARTED_AT),
            "the idle downgrade must clear the run clock"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_ATTENTION).as_deref(),
            Some("done"),
            "the drained completion must flag the finished turn"
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_stop_resolves_deferred_child_after_status_clobber() {
        // The deferred-Stop flow with a clobbered status: something that
        // slipped past the pane's guards idled the deferred pane between
        // the Stop and the drain (the empty-state bug's mechanism — a
        // child's SessionStart landing on the parent pane). The
        // `@pane_stop_pending` marker is the authority that the drain
        // owns the resolution, so the drain must still resolve the pane
        // — drop to idle, clear the marker and run clock, re-raise done —
        // instead of stranding the pane stateless.
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_DRAIN_CLOBBERED";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, ",Explore:sub-1");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "idle");
        tmux::test_mock::set(pane, tmux::PANE_STOP_PENDING, "1");

        on_subagent_stop(pane, Some("sub-1"), None, Some(default_notifications()));

        assert!(!tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS));
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("idle"),
            "the clobbered deferred pane must still resolve"
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_STOP_PENDING),
            "the marker must clear once the resolution lands"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_ATTENTION).as_deref(),
            Some("done"),
            "the drained completion must flag the finished turn"
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_stop_leaves_waiting_pane_to_its_prompt() {
        // The clobber-tolerant resolution keys on `stop_pending` but must
        // not idle out a `waiting` pane: a deferred Stop followed by a
        // live permission prompt leaves `waiting` + the marker, and the
        // user has to act on the prompt regardless — the row must stay
        // visible until the next prompt/activity owns it.
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_DRAIN_WAITING";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, ",Explore:sub-1");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "waiting");
        tmux::test_mock::set(pane, tmux::PANE_STOP_PENDING, "1");
        tmux::test_mock::set(pane, tmux::PANE_WAIT_REASON, "permission");

        on_subagent_stop(pane, Some("sub-1"), None, Some(default_notifications()));

        assert!(!tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS));
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("waiting"),
            "a live prompt outranks the deferred resolution"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_WAIT_REASON).as_deref(),
            Some("permission")
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_stop_hands_deferred_pane_to_live_bg_shell() {
        // A bg shell alive alongside the deferred children: the drain
        // must not idle the pane while the shell runs. It also must not
        // skip the resolution outright — that stranded the pane in
        // `running` under a stale pending marker once the shell exited
        // (the dead-shell sweep only downgrades `background`, so nothing
        // would ever drop it). The drain hands the pane to the shell
        // instead: `background` + the marker cleared, the sweep owns the
        // final downgrade.
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_DRAIN_BG_ALIVE_RUNNING";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, ",leaf:child-1");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "running");
        tmux::test_mock::set(pane, tmux::PANE_STOP_PENDING, "1");
        tmux::test_mock::set(pane, tmux::PANE_BG_CMD, "npm run dev");

        on_subagent_stop(pane, Some("child-1"), None, Some(default_notifications()));

        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("background"),
            "the live bg shell takes the pane over from the drained children"
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_STOP_PENDING),
            "the handoff resolves the deferral; the sweep owns the shell"
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_subagent_stop_re_raises_done_attention_on_drain() {
        // The parent's Stop skipped its done flag (children were live, so
        // the drain was still pending); the drain's idle write clears
        // attention, and the finished pane must re-raise it — same order
        // as `on_stop`'s status-then-done sequence (audit B-27).
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_DRAIN_ATTENTION";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, ",leaf:child-1");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "background");
        tmux::test_mock::set(pane, tmux::PANE_AGENT, "hermes");

        on_subagent_stop(pane, Some("child-1"), None, Some(default_notifications()));

        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("idle")
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_ATTENTION).as_deref(),
            Some("done"),
            "the drained completion must re-raise the done flag after the idle write"
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    // ─── subagent-guarded SessionEnd regression test ────────────────
    //
    // SessionEnd does NOT participate in any deferred-drain dance: we
    // can't tell a parent SessionEnd from a child's, so the safer
    // default is to skip the event entirely while subagents are active
    // and leave the parent's state alone.

    #[test]
    fn session_end_while_subagents_active_is_a_no_op() {
        // Regression: previously `on_session_end` set PENDING_SESSION_END
        // whenever `@pane_subagents` was non-empty, and the next
        // `on_subagent_stop` would turn that marker into
        // `run_session_end_teardown`. Because subagents share the
        // parent's `$TMUX_PANE`, there is no way to guarantee the
        // SessionEnd came from the parent — so the safer default is to
        // skip the event entirely and leave the parent's state alone.
        let _guard = tmux::test_mock::install();
        let pane = "%CHILD_SESSIONEND";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, "Explore:sub-1");
        tmux::test_mock::set(pane, tmux::PANE_AGENT, "claude");
        tmux::test_mock::set(pane, tmux::PANE_CWD, "/repo/parent");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "running");
        let log_path = crate::activity::log_file_path(pane);
        let _ = fs::create_dir_all(log_path.parent().unwrap());
        fs::write(&log_path, "1234567890|Read|main.rs\n").unwrap();

        on_session_end(pane, "claude", "", None, Some(default_notifications()));
        assert!(
            !tmux::test_mock::contains(pane, PENDING_SESSION_END),
            "child SessionEnd must not record a pending teardown"
        );
        // Every parent field must survive.
        assert!(tmux::test_mock::contains(pane, tmux::PANE_AGENT));
        assert!(tmux::test_mock::contains(pane, tmux::PANE_CWD));
        assert!(tmux::test_mock::contains(pane, tmux::PANE_STATUS));
        assert!(log_path.exists());

        // Subsequent subagent stop must not trigger a teardown either.
        on_subagent_stop(pane, Some("sub-1"), None, Some(default_notifications()));
        assert!(
            tmux::test_mock::contains(pane, tmux::PANE_AGENT),
            "SubagentStop draining an empty list must not tear down a live parent"
        );
        assert!(log_path.exists());

        fs::remove_file(&log_path).ok();
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }
}
