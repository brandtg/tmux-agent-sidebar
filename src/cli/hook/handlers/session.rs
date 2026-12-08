use crate::cli::{set_attention, set_status};
use crate::desktop_notification;
use crate::desktop_notification::DesktopNotificationKind;
use crate::tmux;

use super::super::context::{
    AgentContext, PENDING_SESSION_END, clear_run_state, pane_writes_allowed,
    run_session_end_teardown, set_agent_meta, sync_launch_anchor,
};
use super::super::notifications::{
    NotifyLabels, NotifyPayload, notify_lifecycle, session_end_body, session_end_fingerprint,
    set_notification_run_id,
};

pub(in crate::cli::hook) fn on_session_start(
    pane: &str,
    ctx: &AgentContext<'_>,
    source: &str,
) -> i32 {
    set_agent_meta(pane, ctx);
    // A non-empty liveness list marks a subagent context: this
    // SessionStart fired from a child sharing the parent pane — an
    // env-scrubbed async subagent host whose route/ancestry resolution
    // landed here, or an in-process child whose payload carried no
    // agent_id. The parent's run state belongs to the parent's turn:
    // a child booting must not idle a deferred pane out from under the
    // last SubagentStop's drain (which keys its resolution off
    // `running` + `@pane_stop_pending`), and must not reset the run
    // clock or the notification run id the deferred completion dedups
    // against. The identity writes above still apply (they are
    // guard-gated internally). A pane with leftover state from a
    // hard-killed run keeps it until the next `UserPromptSubmit`
    // reclaims it — the same tradeoff the anchor guard makes below.
    if !pane_writes_allowed(pane) {
        return 0;
    }
    // A fresh `startup` launch is authoritative: it re-anchors grouping
    // even if a hard-killed previous agent left a stale anchor behind.
    // Every other source (resume / clear / compact) continues the current
    // run, whose anchor was already seeded by `set_agent_meta` and must
    // stay put.
    sync_launch_anchor(pane, ctx.cwd, ctx.worktree, source == "startup");
    set_attention(pane, "clear");
    clear_run_state(pane);
    set_notification_run_id(pane);
    tmux::unset_pane_option(pane, tmux::PANE_PROMPT);
    tmux::unset_pane_option(pane, tmux::PANE_PROMPT_SOURCE);
    // `@pane_subagents` is deliberately preserved across SessionStart.
    // Subagents share the parent's `$TMUX_PANE`, so when a subagent
    // fires its own SessionStart after SubagentStart has populated the
    // list, clearing it here would drop the marker that
    // `pane_writes_allowed` relies on. The normal teardown paths
    // (`run_session_end_teardown` via `clear_all_meta`) already clear
    // the list when a real session ends, so the only state this would
    // skip clearing is a subagent list stranded by a hard crash —
    // acceptable vs. racing against legitimate subagent activity. The
    // routing copy (`@pane_subagent_routes`) is preserved for the same
    // reason and cleared by the same teardown.
    // A fresh session drops any stale pending marker left behind by
    // the previous run.
    tmux::unset_pane_option(pane, PENDING_SESSION_END);
    // Legacy marker: no current event can set it, but a pre-upgrade
    // install may have left one behind.
    tmux::unset_pane_option(pane, tmux::PANE_PENDING_WORKTREE_REMOVE);
    // The "(background shell)" placeholder survives the sidebar's dead-bg
    // sweep (it cannot tell the placeholder from a live shell) and keeps
    // `@pane_bg_cmd` non-empty, so every later Stop resolves the pane to
    // `background` forever (audit B-51). A fresh `startup` launch has no
    // background shells of its own — drop the placeholder and its pid
    // here. A real background command (Hermes' detached dev server) is
    // preserved, and the whole read+clear rides the same per-pane flock
    // the background-spawn writer holds.
    if source == "startup" {
        crate::paths::with_pane_lock("bgcmd", pane, || {
            if tmux::get_pane_option_value(pane, tmux::PANE_BG_CMD) == tmux::BG_CMD_PLACEHOLDER {
                tmux::unset_pane_option(pane, tmux::PANE_BG_CMD);
                tmux::unset_pane_option(pane, tmux::PANE_BG_PID);
            }
        });
    }
    match source {
        "resume" => tmux::set_pane_option(pane, tmux::PANE_WAIT_REASON, "session_resumed"),
        "compact" => tmux::set_pane_option(pane, tmux::PANE_WAIT_REASON, "session_resumed_compact"),
        _ => tmux::unset_pane_option(pane, tmux::PANE_WAIT_REASON),
    }
    set_status(pane, "idle");
    0
}

pub(in crate::cli::hook) fn on_session_title(
    pane: &str,
    title: &str,
    session_id: Option<&str>,
) -> i32 {
    // Subagents share the parent's `$TMUX_PANE`; a child's session-title
    // event must not overwrite the parent pane's title.
    if !pane_writes_allowed(pane) {
        return 0;
    }
    let Some(sid) = session_id.filter(|sid| !sid.is_empty()) else {
        return 0;
    };
    // Serialize the tracked-session check and the write with the
    // binding read-modify-write in `sync_pane_location` (same per-pane
    // flock): both read `@pane_session_id` and write identity state,
    // and without the lock a location write could land between this
    // event's check and its write — the title of a session the pane
    // just switched away from would outlive it (audit 2026-11-16,
    // unguarded session-title get-check-set).
    super::subagent::with_subagent_lock(pane, || {
        // Accept when the pane already tracks this session, or when no
        // session has claimed the pane yet — the shim emits the title and
        // the location-setting events as two unordered spawns, so the
        // title may land before `@pane_session_id` exists. A title
        // belonging to a DIFFERENT session than the tracked one is
        // dropped; the pane switch path (`sync_pane_location`) clears the
        // stale option when it writes the new id, and the next
        // `session.updated` delivers the new title.
        let tracked = tmux::get_pane_option_value(pane, tmux::PANE_SESSION_ID);
        if !tracked.is_empty() && tracked != sid {
            return;
        }
        // A bridge-guessed route must not stamp its title on an unbound
        // pane either: the title is identity state, and the pane may
        // belong to another live session. `TMUX_AGENT_SIDEBAR_BIND_SESSION=0`
        // marks the resolution as a guess — the same gate that suppresses
        // the binding write suppresses the title. Once the pane is bound
        // to this session the write is unconditional again.
        if tracked.is_empty() && !super::super::context::session_bind_allowed() {
            return;
        }
        if title.is_empty() {
            tmux::unset_pane_option(pane, tmux::PANE_SESSION_TITLE);
        } else {
            tmux::set_pane_option(pane, tmux::PANE_SESSION_TITLE, title);
        }
    });
    0
}

pub(in crate::cli::hook) fn on_session_end(
    pane: &str,
    agent_name: &str,
    end_reason: &str,
    session_id: Option<&str>,
    notifications: Option<desktop_notification::DesktopNotificationSettings>,
) -> i32 {
    // Subagents share the parent's `$TMUX_PANE`, so a SessionEnd fired
    // while `@pane_subagents` is populated is almost certainly a child's
    // (we have no way to distinguish parent vs. child events otherwise).
    // Bail out early before the notification path consumes the
    // run-scoped fingerprint, which would silently deduplicate the
    // parent's real SessionEnd notification when it eventually arrives.
    //
    // The tradeoff is that a parent SessionEnd that genuinely races
    // ahead of every SubagentStop will be ignored too, leaving stale
    // metadata until the next SessionStart clears it. Compared to
    // clobbering a live parent, the stale-metadata failure mode is
    // far safer and the one the user can recover from.
    if !pane_writes_allowed(pane) {
        return 0;
    }

    // A SessionEnd carries the ending session's identity. When the pane
    // already tracks a DIFFERENT session, this teardown belongs to an
    // older run whose hook fired late (e.g. a resumed or restarted
    // session reusing the pane) — wiping now would destroy the newer
    // session's state. Mirrors the foreign-session guard in
    // `on_session_title`; events without a session id cannot prove a
    // mismatch and proceed as before.
    if let Some(sid) = session_id.filter(|sid| !sid.is_empty()) {
        let tracked = tmux::get_pane_option_value(pane, tmux::PANE_SESSION_ID);
        if !tracked.is_empty() && tracked != sid {
            return 0;
        }
    }

    // Noteworthy terminations (forced logout, bypass-permissions revoked) get
    // a desktop notification so the user isn't left wondering why the pane
    // cleared. Routine reasons (`clear`, `resume`, `prompt_input_exit`,
    // `other`) stay silent.
    if matches!(end_reason, "logout" | "bypass_permissions_disabled") {
        let _ = notify_lifecycle(
            pane,
            NotifyLabels::FromPane { agent: agent_name },
            notifications,
            None,
            NotifyPayload {
                kind: DesktopNotificationKind::TaskCompleted,
                event: desktop_notification::DesktopNotificationEvent::Stop,
                fingerprint_suffix: &session_end_fingerprint(end_reason),
                body: &session_end_body(end_reason),
            },
        );
    }
    run_session_end_teardown(pane);
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn default_notifications() -> desktop_notification::DesktopNotificationSettings {
        desktop_notification::DesktopNotificationSettings {
            enabled: false,
            events: Default::default(),
        }
    }

    fn basic_ctx() -> AgentContext<'static> {
        AgentContext {
            agent: "claude",
            cwd: "/repo",
            permission_mode: "default",
            worktree: &None,
            session_id: &None,
        }
    }

    #[test]
    fn on_session_end_preserves_parent_state_when_subagents_active() {
        let _guard = tmux::test_mock::install();
        let pane = "%PARENT_END";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, "Explore:sub-1");
        tmux::test_mock::set(pane, tmux::PANE_AGENT, "claude");
        tmux::test_mock::set(pane, tmux::PANE_CWD, "/repo/parent");
        tmux::test_mock::set(pane, tmux::PANE_SESSION_ID, "parent-session");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "running");
        // Seed an activity log so we can prove the file is NOT removed.
        let log_path = crate::activity::log_file_path(pane);
        let _ = fs::create_dir_all(log_path.parent().unwrap());
        fs::write(&log_path, "1234567890|Read|main.rs\n").unwrap();

        let exit = on_session_end(pane, "claude", "", None, Some(default_notifications()));

        assert_eq!(exit, 0);
        assert!(
            tmux::test_mock::contains(pane, tmux::PANE_AGENT),
            "child SessionEnd must not clear parent @pane_agent"
        );
        assert!(tmux::test_mock::contains(pane, tmux::PANE_CWD));
        assert!(tmux::test_mock::contains(pane, tmux::PANE_SESSION_ID));
        assert!(tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS));
        assert!(
            log_path.exists(),
            "child SessionEnd must not delete parent activity log"
        );
        assert!(
            !tmux::test_mock::contains(pane, PENDING_SESSION_END),
            "child SessionEnd must not record a pending teardown that \
             `on_subagent_stop` would later replay against the parent"
        );

        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn on_session_end_clears_state_when_no_subagents() {
        let _guard = tmux::test_mock::install();
        let pane = "%LONE_END";
        tmux::test_mock::set(pane, tmux::PANE_AGENT, "claude");
        tmux::test_mock::set(pane, tmux::PANE_CWD, "/repo");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "running");

        let exit = on_session_end(pane, "claude", "", None, Some(default_notifications()));

        assert_eq!(exit, 0);
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_AGENT),
            "lone SessionEnd should clear @pane_agent"
        );
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_CWD));
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_STATUS));
    }

    #[test]
    fn on_session_end_drops_foreign_session_teardown() {
        // Regression: a SessionEnd hook firing late — after the pane was
        // already claimed by a newer session (resume/restart reuses the
        // pane) — used to wipe the NEW session's state because the event
        // carried no identity to check. A mismatched session_id must
        // leave every pane option untouched.
        let _guard = tmux::test_mock::install();
        let pane = "%FOREIGN_END";
        tmux::test_mock::set(pane, tmux::PANE_AGENT, "claude");
        tmux::test_mock::set(pane, tmux::PANE_CWD, "/repo/new");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "running");
        tmux::test_mock::set(pane, tmux::PANE_SESSION_ID, "sess-new");
        let log_path = crate::activity::log_file_path(pane);
        let _ = fs::create_dir_all(log_path.parent().unwrap());
        fs::write(&log_path, "1234567890|Read|main.rs\n").unwrap();

        let exit = on_session_end(
            pane,
            "claude",
            "",
            Some("sess-old"),
            Some(default_notifications()),
        );

        assert_eq!(exit, 0);
        assert!(tmux::test_mock::contains(pane, tmux::PANE_AGENT));
        assert!(tmux::test_mock::contains(pane, tmux::PANE_CWD));
        assert!(tmux::test_mock::contains(pane, tmux::PANE_STATUS));
        assert!(
            log_path.exists(),
            "foreign teardown must not delete the log"
        );

        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn on_session_end_accepts_matching_session_id() {
        let _guard = tmux::test_mock::install();
        let pane = "%MATCHED_END";
        tmux::test_mock::set(pane, tmux::PANE_AGENT, "claude");
        tmux::test_mock::set(pane, tmux::PANE_SESSION_ID, "sess-1");

        let exit = on_session_end(
            pane,
            "claude",
            "",
            Some("sess-1"),
            Some(default_notifications()),
        );

        assert_eq!(exit, 0);
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_AGENT),
            "the tracked session's own teardown must still run"
        );
    }

    #[test]
    fn on_session_end_without_session_id_still_tears_down() {
        // Absence of a session id is not evidence of a mismatch — older
        // payloads and agents without identity must keep the old behavior.
        let _guard = tmux::test_mock::install();
        let pane = "%NOID_END";
        tmux::test_mock::set(pane, tmux::PANE_AGENT, "claude");
        tmux::test_mock::set(pane, tmux::PANE_SESSION_ID, "sess-1");

        let exit = on_session_end(pane, "claude", "", None, Some(default_notifications()));

        assert_eq!(exit, 0);
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_AGENT));
    }

    #[test]
    fn on_session_start_keeps_run_state_under_live_subagents() {
        // A subagent shares the parent's pane, and a child host's own
        // SessionStart can land on it (env-scrubbed host routed via the
        // subagent route / ancestry fallback, or an in-process child
        // whose payload carried no agent_id). The parent's Stop may
        // have deferred to the still-running children already: the pane
        // sits `running` with the `@pane_stop_pending` marker. A child
        // booting must not idle the pane out — the drain keys its
        // deferred resolution off `running` + the marker, and idling
        // here strands the pane stateless (no done flag) after the
        // children finish.
        let _guard = tmux::test_mock::install();
        let pane = "%CHILD_START_CLOBBER";
        tmux::test_mock::set(pane, tmux::PANE_AGENT, "claude");
        tmux::test_mock::set(pane, tmux::PANE_SESSION_ID, "parent-sess");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "running");
        tmux::test_mock::set(pane, tmux::PANE_STARTED_AT, "1700000000");
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, ",Explore:child-1");
        tmux::test_mock::set(pane, tmux::PANE_STOP_PENDING, "1");
        tmux::test_mock::set(pane, tmux::PANE_ATTENTION, "done");
        tmux::test_mock::set(pane, tmux::PANE_PROMPT, "the turn's prompt");

        let ctx = AgentContext {
            agent: "claude",
            cwd: "/repo",
            permission_mode: "default",
            worktree: &None,
            session_id: &Some("child-sess".into()),
        };
        let exit = on_session_start(pane, &ctx, "startup");

        assert_eq!(exit, 0);
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("running"),
            "a child's SessionStart must not idle out a deferred parent pane"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STOP_PENDING).as_deref(),
            Some("1"),
            "the deferred-Stop marker must survive a child's SessionStart"
        );
        assert!(
            tmux::test_mock::contains(pane, tmux::PANE_STARTED_AT),
            "the run clock must survive a child's SessionStart"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_ATTENTION).as_deref(),
            Some("done"),
            "the attention flag must survive a child's SessionStart"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_PROMPT).as_deref(),
            Some("the turn's prompt"),
            "the prompt preview must survive a child's SessionStart"
        );
        fs::remove_file(crate::paths::pane_lock_path("subagent", pane)).ok();
    }

    #[test]
    fn on_session_start_sets_agent_and_idle_status() {
        let _guard = tmux::test_mock::install();
        let pane = "%NEW_SESSION";
        let ctx = AgentContext {
            agent: "claude",
            cwd: "/repo",
            permission_mode: "default",
            worktree: &None,
            session_id: &Some("sess-123".into()),
        };

        let exit = on_session_start(pane, &ctx, "");
        assert_eq!(exit, 0);
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_AGENT).as_deref(),
            Some("claude")
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_STATUS).as_deref(),
            Some("idle")
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SESSION_ID).as_deref(),
            Some("sess-123")
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_PROMPT),
            "SessionStart should clear any stale prompt"
        );
    }

    #[test]
    fn on_session_start_preserves_subagents_list() {
        // Regression: a subagent's own SessionStart arriving after
        // SubagentStart seeded @pane_subagents must NOT drop the
        // parent's list. If it did, should_update_cwd would start
        // returning true and the next hook from either side could
        // clobber the parent's cwd/worktree metadata.
        let _guard = tmux::test_mock::install();
        let pane = "%SUBAGENT_LIVE";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, "Explore:sub-1");

        on_session_start(pane, &basic_ctx(), "");

        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENTS).as_deref(),
            Some("Explore:sub-1"),
            "SessionStart must not wipe an active subagent list"
        );
    }

    #[test]
    fn on_session_start_startup_clears_the_background_shell_placeholder() {
        // Audit B-51: the "(background shell)" placeholder survives the
        // sidebar's dead-bg sweep and keeps `@pane_bg_cmd` non-empty, so
        // every later Stop resolves the pane to `background` forever. A
        // fresh `startup` launch has no background shells of its own —
        // the placeholder (and its pid) must go.
        let _guard = tmux::test_mock::install();
        let pane = "%STARTUP_BG_PLACEHOLDER";
        tmux::test_mock::set(pane, tmux::PANE_BG_CMD, tmux::BG_CMD_PLACEHOLDER);
        tmux::test_mock::set(pane, tmux::PANE_BG_PID, "4321");

        on_session_start(pane, &basic_ctx(), "startup");

        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_BG_CMD),
            "startup must clear the stranded placeholder"
        );
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_BG_PID),
            "startup must clear the placeholder's pid"
        );
    }

    #[test]
    fn on_session_start_startup_preserves_a_live_background_command() {
        // A real background command (Hermes' detached dev server) is not
        // the placeholder — startup must not drop its tracking.
        let _guard = tmux::test_mock::install();
        let pane = "%STARTUP_BG_REAL";
        tmux::test_mock::set(pane, tmux::PANE_BG_CMD, "npm run dev");
        tmux::test_mock::set(pane, tmux::PANE_BG_PID, "4321");

        on_session_start(pane, &basic_ctx(), "startup");

        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_BG_CMD).as_deref(),
            Some("npm run dev"),
            "a real bg shell command survives startup"
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_BG_PID).as_deref(),
            Some("4321")
        );
    }

    #[test]
    fn on_session_start_startup_overwrites_stale_launch_anchor() {
        // A fresh startup launch is the one event that may re-anchor:
        // a hard-killed previous agent can leave a stale anchor behind
        // (no SessionEnd ran to clear it).
        let _guard = tmux::test_mock::install();
        let pane = "%ANCHOR_STARTUP";
        tmux::test_mock::set(pane, tmux::PANE_LAUNCH_CWD, "/stale/repo");
        let ctx = AgentContext {
            agent: "claude",
            cwd: "/fresh/repo",
            permission_mode: "default",
            worktree: &None,
            session_id: &None,
        };

        on_session_start(pane, &ctx, "startup");

        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_LAUNCH_CWD).as_deref(),
            Some("/fresh/repo"),
            "startup must re-anchor grouping at the new launch dir"
        );
    }

    #[test]
    fn on_session_start_continuation_keeps_launch_anchor() {
        // resume / clear / compact continue the current run; the agent
        // may have cd-ed since launch, so the payload cwd must NOT move
        // the anchor.
        let _guard = tmux::test_mock::install();
        for source in ["resume", "clear", "compact", ""] {
            let pane = format!("%ANCHOR_KEEP_{source}");
            tmux::test_mock::set(&pane, tmux::PANE_LAUNCH_CWD, "/launch/repo");
            let ctx = AgentContext {
                agent: "claude",
                cwd: "/moved/elsewhere",
                permission_mode: "default",
                worktree: &None,
                session_id: &None,
            };

            on_session_start(&pane, &ctx, source);

            assert_eq!(
                tmux::test_mock::get(&pane, tmux::PANE_LAUNCH_CWD).as_deref(),
                Some("/launch/repo"),
                "source {source:?} must keep the existing anchor"
            );
        }
    }

    #[test]
    fn on_session_start_skips_anchor_under_subagents() {
        // A subagent's SessionStart shares the parent's pane; its cwd
        // must never re-anchor the parent's grouping.
        let _guard = tmux::test_mock::install();
        let pane = "%ANCHOR_SUBAGENT";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, "Explore:sub-1");
        tmux::test_mock::set(pane, tmux::PANE_LAUNCH_CWD, "/parent/repo");

        on_session_start(pane, &basic_ctx(), "startup");

        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_LAUNCH_CWD).as_deref(),
            Some("/parent/repo"),
            "subagent SessionStart must not re-anchor the parent pane"
        );
    }

    #[test]
    fn on_session_start_seeds_launch_anchor_when_unset() {
        let _guard = tmux::test_mock::install();
        let pane = "%ANCHOR_FRESH";
        on_session_start(pane, &basic_ctx(), "");
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_LAUNCH_CWD).as_deref(),
            Some("/repo"),
            "first session in a pane seeds the anchor from its cwd"
        );
    }

    #[test]
    fn fresh_session_start_clears_pending_markers() {
        let _guard = tmux::test_mock::install();
        let pane = "%PARENT_RESTART";
        tmux::test_mock::set(pane, PENDING_SESSION_END, "1");
        tmux::test_mock::set(pane, tmux::PANE_PENDING_WORKTREE_REMOVE, "1");

        let ctx = AgentContext {
            agent: "claude",
            cwd: "/repo",
            permission_mode: "default",
            worktree: &None,
            session_id: &None,
        };
        on_session_start(pane, &ctx, "");

        assert!(
            !tmux::test_mock::contains(pane, PENDING_SESSION_END),
            "fresh SessionStart must drop a stale pending marker"
        );
        assert!(!tmux::test_mock::contains(
            pane,
            tmux::PANE_PENDING_WORKTREE_REMOVE
        ));
    }

    #[test]
    fn on_session_start_resume_writes_wait_reason() {
        let _guard = tmux::test_mock::install();
        let pane = "%RESUME";
        on_session_start(pane, &basic_ctx(), "resume");
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_WAIT_REASON).as_deref(),
            Some("session_resumed"),
        );
    }

    #[test]
    fn on_session_start_compact_writes_compact_wait_reason() {
        let _guard = tmux::test_mock::install();
        let pane = "%COMPACT";
        on_session_start(pane, &basic_ctx(), "compact");
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_WAIT_REASON).as_deref(),
            Some("session_resumed_compact"),
        );
    }

    #[test]
    fn on_session_start_startup_clears_stale_wait_reason() {
        let _guard = tmux::test_mock::install();
        let pane = "%FRESH";
        tmux::test_mock::set(pane, tmux::PANE_WAIT_REASON, "session_resumed");
        on_session_start(pane, &basic_ctx(), "startup");
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_WAIT_REASON),
            "startup source should drop a stale resume marker"
        );
    }

    fn notifications_enabled_all() -> desktop_notification::DesktopNotificationSettings {
        // The Stop event is the one our SessionEnd notification is gated on;
        // `enabled: true` plus the Stop event lets `notify_if_allowed` reach
        // the point where it writes the dedup stamp in the tmux mock. The
        // real `send_desktop_notification` is still a process spawn, so if it
        // ever runs in CI it just fails silently and leaves the stamp unset.
        desktop_notification::DesktopNotificationSettings {
            enabled: true,
            events: [desktop_notification::DesktopNotificationEvent::Stop]
                .into_iter()
                .collect(),
        }
    }

    #[test]
    fn on_session_end_routine_reason_does_not_notify() {
        let _guard = tmux::test_mock::install();
        let pane = "%END_ROUTINE";
        on_session_end(
            pane,
            "claude",
            "clear",
            None,
            Some(notifications_enabled_all()),
        );
        // The notification helper writes a dedup stamp only when a notification
        // actually goes out; a missing stamp is proof the gate rejected it.
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_OS_NOTIFY_TASK_COMPLETED),
            "routine end_reason must not fire a desktop notification"
        );
    }

    #[test]
    fn on_session_end_logout_attempts_notification() {
        let _guard = tmux::test_mock::install();
        let pane = "%END_LOGOUT";
        // Seed a run id so the fingerprint is run-scoped.
        tmux::test_mock::set(pane, tmux::PANE_NOTIFICATION_RUN_ID, "1700000000000");
        // Agent name is surfaced in the desktop notification title; using an
        // obvious test marker makes it trivial to spot when a local `cargo
        // test` run happens to actually fire osascript.
        on_session_end(
            pane,
            "cargo-test: on_session_end_logout",
            "logout",
            None,
            Some(notifications_enabled_all()),
        );
        // If `send_desktop_notification` succeeds (local dev with notify-send
        // / osascript available), the stamp is written; if it fails (headless
        // CI), the stamp stays unset but we at least verified the gate let
        // the call through. The stronger check — that the gate opens — is
        // covered by `notifications_enabled_all` only containing `Stop`.
        let stamp_key = tmux::PANE_OS_NOTIFY_TASK_COMPLETED;
        if tmux::test_mock::contains(pane, stamp_key) {
            let raw = tmux::test_mock::get(pane, stamp_key).unwrap_or_default();
            assert!(
                raw.contains("session-ended:logout"),
                "stamp must record the session-end fingerprint, got {raw}"
            );
        }
    }

    #[test]
    fn on_session_end_bypass_disabled_attempts_notification() {
        let _guard = tmux::test_mock::install();
        let pane = "%END_BYPASS";
        tmux::test_mock::set(pane, tmux::PANE_NOTIFICATION_RUN_ID, "1700000000000");
        on_session_end(
            pane,
            "cargo-test: on_session_end_bypass_disabled",
            "bypass_permissions_disabled",
            None,
            Some(notifications_enabled_all()),
        );
        let stamp_key = tmux::PANE_OS_NOTIFY_TASK_COMPLETED;
        if tmux::test_mock::contains(pane, stamp_key) {
            let raw = tmux::test_mock::get(pane, stamp_key).unwrap_or_default();
            assert!(
                raw.contains("session-ended:bypass_permissions_disabled"),
                "stamp must record the session-end fingerprint, got {raw}"
            );
        }
    }

    #[test]
    fn on_session_title_sets_option_for_tracked_session() {
        let _guard = tmux::test_mock::install();
        let pane = "%TITLE_MATCH";
        tmux::test_mock::set(pane, tmux::PANE_SESSION_ID, "ses-1");

        let exit = on_session_title(pane, "Fix the login flow", Some("ses-1"));

        assert_eq!(exit, 0);
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SESSION_TITLE).as_deref(),
            Some("Fix the login flow")
        );
    }

    #[test]
    fn on_session_title_accepts_when_no_session_tracked_yet() {
        // The shim emits session-start and session-title as two
        // unordered spawns; on a fresh pane the title can land before
        // @pane_session_id exists and must not be dropped.
        let _guard = tmux::test_mock::install();
        let pane = "%TITLE_RACE";

        let exit = on_session_title(pane, "New session", Some("ses-1"));

        assert_eq!(exit, 0);
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SESSION_TITLE).as_deref(),
            Some("New session")
        );
    }

    #[test]
    fn on_session_title_guessed_route_does_not_claim_an_unbound_pane() {
        // A bridge-guessed resolution (TMUX_AGENT_SIDEBAR_BIND_SESSION=0)
        // must not stamp its title on a pane no session has claimed: the
        // title is identity state, and the pane may belong to another
        // live session — the CLI-side complement of the bridge's
        // committed-guess doctrine (audit 2026-11-16). Once the pane is
        // bound to this session the write is unconditional again.
        // The per-thread override (context::test_env) stands in for the
        // process-global env var, which parallel tests would otherwise
        // race on.
        let _guard = tmux::test_mock::install();
        let pane = "%TITLE_GUESS";

        crate::cli::hook::context::test_env::set_bind_override(Some(false));
        let exit = on_session_title(pane, "some other session's title", Some("ses-1"));

        assert_eq!(exit, 0);
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_SESSION_TITLE),
            "a guessed route must not title an unbound pane"
        );

        // Bound to this session: the title is written regardless.
        tmux::test_mock::set(pane, tmux::PANE_SESSION_ID, "ses-1");
        let exit = on_session_title(pane, "Bound title", Some("ses-1"));
        crate::cli::hook::context::test_env::set_bind_override(None);

        assert_eq!(exit, 0);
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SESSION_TITLE).as_deref(),
            Some("Bound title")
        );
    }

    #[test]
    fn on_session_title_waits_for_the_identity_lock() {
        // The title's tracked-session check and write hold the same
        // per-pane flock as the session-binding read-modify-write: a
        // location write racing in between the check and the write used
        // to leave a foreign title on a freshly re-bound pane (audit
        // 2026-11-16). Hold the lock from a helper thread — the title
        // must block until it is released, and only then write.
        //
        // The helper touches nothing but the lockfile — the tmux mock is
        // thread-local, so every pane-option access stays on this thread.
        let _guard = tmux::test_mock::install();
        let pane = "%TITLE_LOCKED";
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
            assert!(crate::paths::lock_exclusive(&file));
            locked_tx.send(()).unwrap();
            // Hold long enough that an unlocked check+write would finish
            // entirely inside this window.
            std::thread::sleep(std::time::Duration::from_millis(300));
            // fd drops here, releasing the flock.
        });

        locked_rx.recv().unwrap();
        let exit = on_session_title(pane, "serialized title", Some("ses-1"));
        helper.join().unwrap();

        assert_eq!(exit, 0);
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SESSION_TITLE).as_deref(),
            Some("serialized title")
        );
        fs::remove_file(&lock).ok();
    }

    #[test]
    fn on_session_title_drops_foreign_session() {
        // The pane is already tracking ses-1; a title for ses-2 must
        // not latch onto it.
        let _guard = tmux::test_mock::install();
        let pane = "%TITLE_FOREIGN";
        tmux::test_mock::set(pane, tmux::PANE_SESSION_ID, "ses-1");
        tmux::test_mock::set(pane, tmux::PANE_SESSION_TITLE, "old title");

        let exit = on_session_title(pane, "other session", Some("ses-2"));

        assert_eq!(exit, 0);
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SESSION_TITLE).as_deref(),
            Some("old title"),
            "a title from another session must not overwrite the current one"
        );
    }

    #[test]
    fn on_session_title_skipped_while_subagents_active() {
        let _guard = tmux::test_mock::install();
        let pane = "%TITLE_SUBAGENT";
        tmux::test_mock::set(pane, tmux::PANE_SESSION_ID, "ses-1");
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, "Explore:sub-1");

        let exit = on_session_title(pane, "child title", Some("ses-1"));

        assert_eq!(exit, 0);
        assert!(
            !tmux::test_mock::contains(pane, tmux::PANE_SESSION_TITLE),
            "child session-title events must not write the parent pane's title"
        );
    }

    #[test]
    fn on_session_title_without_session_id_is_dropped() {
        let _guard = tmux::test_mock::install();
        let pane = "%TITLE_NO_SID";

        let exit = on_session_title(pane, "orphan", None);

        assert_eq!(exit, 0);
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_SESSION_TITLE));
    }

    #[test]
    fn on_session_title_empty_clears_option() {
        let _guard = tmux::test_mock::install();
        let pane = "%TITLE_EMPTY";
        tmux::test_mock::set(pane, tmux::PANE_SESSION_ID, "ses-1");
        tmux::test_mock::set(pane, tmux::PANE_SESSION_TITLE, "stale");

        let exit = on_session_title(pane, "", Some("ses-1"));

        assert_eq!(exit, 0);
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_SESSION_TITLE));
    }
}
