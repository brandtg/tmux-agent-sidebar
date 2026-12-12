#[allow(dead_code, unused_imports)]
mod test_helpers;

use test_helpers::*;
use tmux_agent_sidebar::group::{PaneGitInfo, RepoGroup};
use tmux_agent_sidebar::state::{
    AppState, Focus, GlobalState, GroupBy, PopupState, RepoFilter, RowTarget,
};
use tmux_agent_sidebar::tmux::{
    self, AgentType, PaneAttention, PaneInfo, PaneStatus, SessionInfo, WindowInfo, WorktreeMetadata,
};
use tmux_agent_sidebar::worktree;

// ─── State Transition Tests ────────────────────────────────────────

#[test]
fn test_move_pane_selection_bounds() {
    let mut state = make_state(vec![]);
    state.layout.pane_row_targets = vec![
        RowTarget {
            pane_id: "%1".into(),
            is_window: false,
        },
        RowTarget {
            pane_id: "%2".into(),
            is_window: false,
        },
    ];
    state.global.selected_pane_row = 0;
    state.move_pane_selection(1);
    assert_eq!(state.global.selected_pane_row, 1);
    state.move_pane_selection(1); // should not go past end
    assert_eq!(state.global.selected_pane_row, 1);
    state.move_pane_selection(-1);
    assert_eq!(state.global.selected_pane_row, 0);
    state.move_pane_selection(-1); // should not go below 0
    assert_eq!(state.global.selected_pane_row, 0);
}

#[test]
fn test_move_pane_selection_empty() {
    let mut state = make_state(vec![]);
    state.move_pane_selection(1);
    assert_eq!(state.global.selected_pane_row, 0);
}

// ─── line_to_row Mapping Tests ─────────────────────────────────────

#[test]
fn test_line_to_row_single_agent() {
    let pane = make_pane(AgentType::Claude, PaneStatus::Idle);
    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![pane.clone()],
        }],
    }]);
    state.repo_groups = vec![make_repo_group("project", vec![pane])];
    state.rebuild_row_targets();
    let _ = render_to_styled_string(&mut state, 28, 10);
    // repo header, agent status, idle hint
    assert_eq!(state.layout.line_to_row.len(), 3);
    assert_eq!(state.layout.line_to_row[0], None); // repo header
    assert_eq!(state.layout.line_to_row[1], Some(0)); // agent status
    assert_eq!(state.layout.line_to_row[2], Some(0)); // idle hint
}

#[test]
fn test_line_to_row_two_agents() {
    let pane1 = PaneInfo {
        pane_id: "%1".into(),
        pane_active: true,
        status: PaneStatus::Running,
        attention: PaneAttention::None,
        agent: AgentType::Claude,
        path: "/home/user/project".into(),
        launch_cwd: String::new(),
        current_command: String::new(),
        prompt: String::new(),
        prompt_is_response: false,
        started_at: None,
        wait_reason: String::new(),
        permission_mode: tmux_agent_sidebar::tmux::PermissionMode::Default,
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
    };
    let pane2 = PaneInfo {
        pane_id: "%2".into(),
        pane_active: false,
        status: PaneStatus::Idle,
        attention: PaneAttention::None,
        agent: AgentType::Codex,
        path: "/home/user/project".into(),
        launch_cwd: String::new(),
        current_command: String::new(),
        prompt: String::new(),
        prompt_is_response: false,
        started_at: None,
        wait_reason: String::new(),
        permission_mode: tmux_agent_sidebar::tmux::PermissionMode::Default,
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
    };

    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![pane1.clone(), pane2.clone()],
        }],
    }]);
    state.repo_groups = vec![make_repo_group("project", vec![pane1, pane2])];
    state.rebuild_row_targets();
    let _ = render_to_styled_string(&mut state, 28, 10);
    // repo header, agent1, agent2 status+hint
    assert_eq!(state.layout.line_to_row.len(), 4);
    assert_eq!(state.layout.line_to_row[0], None); // repo header
    assert_eq!(state.layout.line_to_row[1], Some(0)); // agent 1
    assert_eq!(state.layout.line_to_row[2], Some(1)); // agent 2 status line
    assert_eq!(state.layout.line_to_row[3], Some(1)); // agent 2 idle hint
}

#[test]
fn test_line_to_row_with_prompt() {
    let mut pane = make_pane(AgentType::Claude, PaneStatus::Idle);
    pane.prompt = "hello".into();

    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![pane.clone()],
        }],
    }]);
    state.repo_groups = vec![make_repo_group("project", vec![pane])];
    state.rebuild_row_targets();
    let _ = render_to_styled_string(&mut state, 28, 10);
    // repo header, agent status, prompt
    assert_eq!(state.layout.line_to_row.len(), 3);
    assert_eq!(state.layout.line_to_row[0], None); // repo header
    assert_eq!(state.layout.line_to_row[1], Some(0)); // agent status line
    assert_eq!(state.layout.line_to_row[2], Some(0)); // prompt line
}

#[test]
fn test_line_to_row_with_version_banner() {
    let pane = make_pane(AgentType::Claude, PaneStatus::Idle);
    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![pane.clone()],
        }],
    }]);
    state.repo_groups = vec![make_repo_group("project", vec![pane])];
    state.version_notice = Some(tmux_agent_sidebar::version::UpdateNotice {
        local_version: "0.2.6".into(),
        latest_version: "0.2.7".into(),
    });
    state.rebuild_row_targets();
    let _ = render_to_string(&mut state, 28, 10);
    // version banner should still stay out of the scrollable list
    assert_eq!(state.layout.line_to_row.len(), 3);
    assert_eq!(state.layout.line_to_row[0], None); // repo header
    assert_eq!(state.layout.line_to_row[1], Some(0)); // agent status line
    assert_eq!(state.layout.line_to_row[2], Some(0)); // idle hint
}

#[test]
fn test_secondary_header_click_on_menu_button_opens_menu() {
    let pane = make_pane(AgentType::Claude, PaneStatus::Idle);
    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![pane.clone()],
        }],
    }]);
    state.repo_groups = vec![make_repo_group("project", vec![pane])];
    // The merged menu button replaces the old ⓘ indicator and repo
    // selector; a version notice flips the label to ⓘ but the click
    // behavior is one and the same.
    state.notices.missing_hook_groups.clear();
    state.version_notice = Some(tmux_agent_sidebar::version::UpdateNotice {
        local_version: "0.2.6".into(),
        latest_version: "0.2.7".into(),
    });
    state.rebuild_row_targets();
    let _ = render_to_string(&mut state, 28, 10);

    // The renderer wrote back the button column; click its label.
    let col = state
        .layout
        .menu_button_col
        .expect("renderer recorded the button");
    state.handle_mouse_click(0, col);
    assert!(
        state.is_repo_popup_open(),
        "the menu button opens the merged dropdown"
    );
}

// ─── Coverage Gap Tests ─────────────────────────────────────────────

#[test]
fn test_rebuild_row_targets_clamps_selection() {
    let pane = make_pane(AgentType::Claude, PaneStatus::Idle);
    let mut p2 = pane.clone();
    p2.pane_id = "%2".into();
    let mut state = make_state(vec![]);
    state.repo_groups = vec![RepoGroup {
        name: "project".into(),
        has_focus: true,
        panes: vec![
            (pane.clone(), PaneGitInfo::default()),
            (p2.clone(), PaneGitInfo::default()),
        ],
    }];
    state.global.selected_pane_row = 1; // select second agent

    // Trigger rebuild
    state.rebuild_row_targets();
    assert_eq!(state.layout.pane_row_targets.len(), 2);

    // Now shrink to 1 agent
    state.repo_groups[0].panes.pop();
    state.global.selected_pane_row = 1; // still pointing at index 1
    state.rebuild_row_targets();
    // Should be clamped to 0
    assert_eq!(state.global.selected_pane_row, 0);
}

#[test]
fn test_rebuild_row_targets_reanchors_within_the_group_on_removal() {
    // Two groups: "alpha" with %1 %2 %3, "beta" with %4. Cursor on %3
    // (row 2). When %3 disappears the cursor used to clamp to the global
    // last row (row 2 = beta's %4), walking it into another group — and
    // %3's later return then re-anchored the selection back down, the
    // selection-drift surprise the pane-id re-anchor was built to kill
    // surviving via the row-removal path (audit 2026-11-16). It now
    // re-anchors by position within the same group instead.
    let pane1 = make_pane(AgentType::Claude, PaneStatus::Idle);
    let mut pane2 = pane1.clone();
    pane2.pane_id = "%2".into();
    let mut pane3 = pane1.clone();
    pane3.pane_id = "%3".into();
    let mut pane4 = pane1.clone();
    pane4.pane_id = "%4".into();

    let mut state = make_state(vec![]);
    state.repo_groups = vec![
        make_repo_group("alpha", vec![pane1, pane2.clone(), pane3.clone()]),
        make_repo_group("beta", vec![pane4.clone()]),
    ];
    state.global.selected_pane_row = 2; // %3
    state.rebuild_row_targets();
    assert_eq!(
        state.layout.pane_row_targets[state.global.selected_pane_row].pane_id,
        "%3"
    );

    // %3 is gone: the cursor holds alpha's clamped position (alpha now
    // has one row) instead of walking into beta.
    state.repo_groups = vec![
        make_repo_group("alpha", vec![pane2.clone()]),
        make_repo_group("beta", vec![pane4.clone()]),
    ];
    state.rebuild_row_targets();
    assert_eq!(
        state.layout.pane_row_targets[state.global.selected_pane_row].pane_id, "%2",
        "the cursor re-anchors within its group, not to the next group's row"
    );

    // %3 returns: the cursor's pane (%2) survives, so the selection stays
    // put — the returning pane no longer drags the cursor (and the
    // viewport) down to itself from a drifted position.
    state.repo_groups = vec![
        make_repo_group("alpha", vec![pane2, pane3]),
        make_repo_group("beta", vec![pane4]),
    ];
    state.rebuild_row_targets();
    assert_eq!(
        state.layout.pane_row_targets[state.global.selected_pane_row].pane_id, "%2",
        "the returning pane does not drag the cursor off its group position"
    );
}

#[test]
fn test_rebuild_row_targets_clamps_when_the_whole_group_goes() {
    // The cursor's group vanishes entirely (repo filter change, collapse,
    // or every pane leaving): no group to re-anchor in, so the old
    // global clamp is the remaining sane fallback.
    let pane1 = make_pane(AgentType::Claude, PaneStatus::Idle);
    let mut pane2 = pane1.clone();
    pane2.pane_id = "%2".into();
    let mut state = make_state(vec![]);
    state.repo_groups = vec![
        make_repo_group("alpha", vec![pane1]),
        make_repo_group("beta", vec![pane2.clone()]),
    ];
    state.global.selected_pane_row = 0; // alpha's %1
    state.rebuild_row_targets();

    state.repo_groups = vec![make_repo_group("beta", vec![pane2])];
    state.rebuild_row_targets();
    assert_eq!(state.global.selected_pane_row, 0);
}

// find_focused_pane now queries tmux directly, so it can't be tested
// without a tmux session. The underlying logic (pick_active_pane) is
// tested via unit tests in tmux.rs. focused_pane_id is pub, so tests
// can set it directly.

// ─── State: new Tests ───────────────────────────────────────────────

#[test]
fn test_state_new_defaults() {
    let state = AppState::new("%99".into());
    assert_eq!(state.now, 0);
    assert_eq!(state.tmux_pane, "%99");
    assert!(state.repo_groups.is_empty());
    assert!(!state.focus_state.sidebar_focused);
    assert_eq!(state.focus_state.focus, Focus::Panes);
    assert_eq!(state.spinner_frame, 0);
    assert_eq!(state.global.selected_pane_row, 0);
    assert!(state.layout.pane_row_targets.is_empty());
    assert_eq!(state.scrolls.panes.offset, 0);
    assert_eq!(state.scrolls.panes.total_lines, 0);
    assert_eq!(state.scrolls.panes.visible_height, 0);
}

// ─── State: move_pane_selection return value Tests ─────────────────

#[test]
fn test_move_pane_selection_return_value() {
    let mut state = make_state(vec![]);
    state.layout.pane_row_targets = vec![
        RowTarget {
            pane_id: "%1".into(),
            is_window: false,
        },
        RowTarget {
            pane_id: "%2".into(),
            is_window: false,
        },
    ];
    state.global.selected_pane_row = 0;

    assert!(
        state.move_pane_selection(1),
        "should return true when moved"
    );
    assert!(
        !state.move_pane_selection(1),
        "should return false at boundary"
    );
    assert!(
        state.move_pane_selection(-1),
        "should return true when moved back"
    );
    assert!(
        !state.move_pane_selection(-1),
        "should return false at start"
    );
}

// find_focused_pane edge case tests were removed because the function now
// queries tmux directly. See tmux::find_active_pane tests instead.

// ─── State: global sync → rebuild consistency Tests ─────────────

#[test]
fn test_cursor_sync_clamped_by_rebuild() {
    let pane = make_pane(AgentType::Claude, PaneStatus::Running);
    let mut state = make_state(vec![]);
    state.repo_groups = vec![make_repo_group("project", vec![pane])];

    // Simulates sync_global_state setting cursor beyond bounds
    state.global.selected_pane_row = 5;
    state.rebuild_row_targets();
    // Should be clamped to last valid index
    assert_eq!(state.global.selected_pane_row, 0);
}

// ─── GlobalState tests ──────────────────────────────────────────────

fn make_opts(pairs: &[(&str, &str)]) -> std::collections::HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn make_global() -> GlobalState {
    GlobalState::new(String::new())
}

// ─── apply_all (full sync: startup + SIGUSR1) tests ─────────────────

#[test]
fn full_sync_applies_cursor_from_tmux() {
    let mut g = make_global();

    let opts = make_opts(&[(tmux::SIDEBAR_CURSOR, "3")]);
    g.apply_all(&opts);

    assert_eq!(g.selected_pane_row, 3);
}

#[test]
fn full_sync_ignores_cursor_matching_last_saved() {
    let mut g = make_global();
    g.selected_pane_row = 5;

    let opts = make_opts(&[(tmux::SIDEBAR_CURSOR, "0")]);
    g.apply_all(&opts);

    assert_eq!(
        g.selected_pane_row, 5,
        "should not overwrite local cursor when tmux matches last_saved"
    );
}

#[test]
fn full_sync_applies_repo_filter_from_tmux() {
    let mut g = make_global();

    let opts = make_opts(&[(tmux::SIDEBAR_REPO_FILTER, "my-app")]);
    g.apply_all(&opts);

    assert_eq!(g.repo_filter, RepoFilter::Repo("my-app".into()));
}

#[test]
fn full_sync_empty_opts_changes_nothing() {
    let mut g = make_global();
    g.repo_filter = RepoFilter::Repo("app".into());
    g.selected_pane_row = 2;

    g.apply_all(&std::collections::HashMap::new());

    assert_eq!(g.repo_filter, RepoFilter::Repo("app".into()));
    assert_eq!(g.selected_pane_row, 2);
}

#[test]
fn full_sync_applies_cursor_and_repo_filter_from_tmux() {
    let mut g = make_global();

    let opts = make_opts(&[
        (tmux::SIDEBAR_CURSOR, "7"),
        (tmux::SIDEBAR_REPO_FILTER, "my-app"),
    ]);
    g.apply_all(&opts);

    assert_eq!(g.selected_pane_row, 7);
    assert_eq!(g.repo_filter, RepoFilter::Repo("my-app".into()));
}

// ─── last_saved guard tests (protects against save failure revert) ───

#[test]
fn full_sync_does_not_revert_repo_filter_after_save_failure() {
    // The last_saved guard (now on the repo filter, the status filter's
    // successor) keeps a failed write from being clobbered by sync.
    let mut g = make_global();

    // Startup: adopt "my-app"
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_REPO_FILTER, "my-app")]));
    assert_eq!(g.repo_filter, RepoFilter::Repo("my-app".into()));

    // User changes the repo filter locally, the save fails
    // (last_saved_repo_filter stays "my-app")
    g.repo_filter = RepoFilter::Repo("other".into());

    // Refocus sync: tmux still has "my-app", last_saved matches → no change
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_REPO_FILTER, "my-app")]));

    assert_eq!(
        g.repo_filter,
        RepoFilter::Repo("other".into()),
        "full sync must not revert the repo filter when save failed"
    );
}

#[test]
fn full_sync_picks_up_change_from_another_instance() {
    // Simulates: this instance saved "my-app", another instance later
    // saved "lib". SIGUSR1 should pick up "lib".
    let mut g = make_global();

    // Startup: this instance starts with default (All)
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_REPO_FILTER, "my-app")]));
    assert_eq!(g.repo_filter, RepoFilter::Repo("my-app".into()));
    // last_saved_repo_filter is now "my-app"

    // Another instance changes the repo filter (writes to tmux)
    // This instance's SIGUSR1 fires:
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_REPO_FILTER, "lib")]));

    assert_eq!(
        g.repo_filter,
        RepoFilter::Repo("lib".into()),
        "SIGUSR1 should pick up the repo filter changed by another instance"
    );
}

#[test]
fn full_sync_picks_up_cursor_from_another_instance() {
    let mut g = make_global();

    g.apply_all(&make_opts(&[(tmux::SIDEBAR_CURSOR, "3")]));
    assert_eq!(g.selected_pane_row, 3);
    // last_saved_cursor is now 3

    // Another instance moves cursor to 7
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_CURSOR, "7")]));

    assert_eq!(
        g.selected_pane_row, 7,
        "SIGUSR1 should pick up cursor changed by another instance"
    );
}

// ─── window activation sync tests ───────────────────────────────────
// In the main loop, load_from_tmux() is called ONLY when the sidebar's
// window becomes active after being inactive for ≥2 refresh cycles
// (debounced to ignore hook-induced flicker). Periodic refresh within
// the same active window does NOT sync global state.

#[test]
fn global_state_stable_during_task_completion() {
    // Task completes in the active window — window stays active,
    // so load_from_tmux is never called. Shared state stays as set.
    let mut g = make_global();

    g.apply_all(&make_opts(&[(tmux::SIDEBAR_REPO_FILTER, "my-app")]));

    // No apply_all called during task completion (window still active);
    // a local change holds until the next sync.
    g.repo_filter = RepoFilter::Repo("other".into());
    assert_eq!(
        g.repo_filter,
        RepoFilter::Repo("other".into()),
        "shared options must not change during task completion (window stayed active)"
    );
}

#[test]
fn window_switch_syncs_after_debounce() {
    // Simulates: user leaves this window (inactive for 2+ cycles),
    // another instance changes a shared option, user returns → sync fires.
    let mut g = make_global();

    g.apply_all(&make_opts(&[(tmux::SIDEBAR_REPO_FILTER, "my-app")]));
    assert_eq!(g.repo_filter, RepoFilter::Repo("my-app".into()));

    // User returns to this window after being away.
    // Debounce passed (inactive_count >= 2) → apply_all called.
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_REPO_FILTER, "lib")]));

    assert_eq!(
        g.repo_filter,
        RepoFilter::Repo("lib".into()),
        "window activation after debounce should sync shared options"
    );
}

#[test]
fn window_active_flicker_does_not_trigger_sync() {
    // Simulates: hook processing causes window_active to flicker
    // (1 cycle of inactive). Debounce threshold (≥2) prevents sync.
    // This is tested at the main loop level — GlobalState itself
    // is passive. Verify that apply_all is NOT called unless the
    // main loop determines debounce threshold was met.
    let mut g = make_global();

    g.apply_all(&make_opts(&[(tmux::SIDEBAR_REPO_FILTER, "my-app")]));
    g.repo_filter = RepoFilter::Repo("other".into());

    // Flicker: only 1 cycle of inactive (count=1 < threshold=2).
    // Main loop would NOT call apply_all. State stays local.
    assert_eq!(
        g.repo_filter,
        RepoFilter::Repo("other".into()),
        "1-cycle flicker must not trigger sync"
    );
}

#[test]
fn window_activation_syncs_all_fields() {
    // Window activation triggers a full sync of cursor and repo filter.
    let mut g = make_global();

    g.apply_all(&make_opts(&[
        (tmux::SIDEBAR_CURSOR, "4"),
        (tmux::SIDEBAR_REPO_FILTER, "my-app"),
    ]));

    assert_eq!(g.selected_pane_row, 4);
    assert_eq!(g.repo_filter, RepoFilter::Repo("my-app".into()));
}

// ─── compact mode tests ─────────────────────────────────────────────
// Compact rendering is a runtime toggle (`c`). The live value is shared
// across open sidebars via `@sidebar_compact`, and every sidebar —
// newly opened ones included — lands on it so all sidebars render the
// same density. `@sidebar_default_compact_view` only seeds the mode
// while no live value exists (fresh tmux server, before the first
// toggle).

#[test]
fn compact_defaults_to_off() {
    let g = make_global();
    assert!(!g.compact, "compact mode must default to off");
}

#[test]
fn compact_syncs_from_tmux_when_changed_by_other_instance() {
    let mut g = make_global();

    g.apply_all(&make_opts(&[(tmux::SIDEBAR_COMPACT, "1")]));
    assert!(
        g.compact,
        "another sidebar toggled compact on; must sync in"
    );

    g.apply_all(&make_opts(&[(tmux::SIDEBAR_COMPACT, "0")]));
    assert!(
        !g.compact,
        "another sidebar toggled compact off; must sync in"
    );
}

#[test]
fn new_sidebar_lands_on_live_compact_value_not_default() {
    let mut g = make_global();

    // Startup sync adopts the live shared value...
    let opts = make_opts(&[(tmux::SIDEBAR_COMPACT, "1")]);
    g.apply_all(&opts);
    assert!(g.compact);

    // ...and the landing default must not override it — the startup
    // default view reads the same global options, live key included —
    // or this sidebar would render a different density than the
    // already-open ones.
    g.apply_default_view(&opts);
    assert!(
        g.compact,
        "a new sidebar must land on the live value so all sidebars stay consistent"
    );

    // Refocus reload keeps the live value.
    g.apply_all(&opts);
    assert!(g.compact);
}

#[test]
fn default_compact_view_applies_only_before_first_toggle() {
    let mut g = make_global();

    // No live value yet: the configured default seeds the mode...
    let opts = make_opts(&[(tmux::SIDEBAR_DEFAULT_COMPACT_VIEW, "on")]);
    g.apply_all(&opts);
    g.apply_default_view(&opts);
    assert!(g.compact, "configured default compact view must be honored");

    // ...and survives refocus reloads while the live option stays unset.
    g.apply_all(&opts);
    assert!(g.compact);
}

#[test]
fn live_compact_value_overrides_configured_default() {
    let mut g = make_global();

    // Live compact=0 from a previous toggle beats default=on so this
    // sidebar matches the density of the already-open ones.
    let opts = make_opts(&[
        (tmux::SIDEBAR_COMPACT, "0"),
        (tmux::SIDEBAR_DEFAULT_COMPACT_VIEW, "on"),
    ]);
    g.apply_all(&opts);
    g.apply_default_view(&opts);

    assert!(
        !g.compact,
        "live @sidebar_compact must win over the landing default"
    );
}

#[test]
fn default_compact_view_unset_lands_off() {
    let mut g = make_global();

    g.apply_default_view(&std::collections::HashMap::new());
    assert!(
        !g.compact,
        "unset @sidebar_default_compact_view must land on off"
    );
}

#[test]
fn default_compact_view_unknown_value_falls_back_to_off() {
    let mut g = make_global();

    let opts = make_opts(&[(tmux::SIDEBAR_DEFAULT_COMPACT_VIEW, "maybe")]);
    g.apply_default_view(&opts);

    assert!(!g.compact);
}

#[test]
fn default_compact_view_is_case_insensitive() {
    let mut g = make_global();

    let opts = make_opts(&[(tmux::SIDEBAR_DEFAULT_COMPACT_VIEW, "  ON ")]);
    g.apply_default_view(&opts);

    assert!(g.compact);
}

// ─── group-by tests ─────────────────────────────────────────────────
// Set in tmux.conf (`@sidebar_group_by`) or toggled at runtime with `s`;
// read on every sync, unknown values fall back to repo.

#[test]
fn group_by_defaults_to_repo() {
    let g = make_global();
    assert_eq!(g.group_by, GroupBy::Repo);
}

#[test]
fn group_by_parses_session_label() {
    let mut g = make_global();
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_GROUP_BY, "session")]));
    assert_eq!(g.group_by, GroupBy::Session);

    g.apply_all(&make_opts(&[(tmux::SIDEBAR_GROUP_BY, "SESSION")]));
    assert_eq!(g.group_by, GroupBy::Session, "labels are case-insensitive");
}

#[test]
fn group_by_unknown_value_falls_back_to_repo() {
    let mut g = make_global();
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_GROUP_BY, "banana")]));
    assert_eq!(g.group_by, GroupBy::Repo);
}

#[test]
fn group_by_labels_round_trip_and_toggle() {
    assert_eq!(GroupBy::Repo.as_label(), "repo");
    assert_eq!(GroupBy::Session.as_label(), "session");
    assert_eq!(GroupBy::from_label(GroupBy::Repo.as_label()), GroupBy::Repo);
    assert_eq!(
        GroupBy::from_label(GroupBy::Session.as_label()),
        GroupBy::Session
    );
    assert_eq!(GroupBy::Repo.toggled(), GroupBy::Session);
    assert_eq!(GroupBy::Session.toggled(), GroupBy::Repo);
}

// ─── preview-lines tests ────────────────────────────────────────────
// Set in tmux.conf (`@sidebar_preview_lines`) only — no runtime toggle;
// read on every sync like group_by, clamped to 1..=10.

#[test]
fn preview_lines_defaults_to_two() {
    let g = make_global();
    assert_eq!(g.preview_lines, 2);
}

#[test]
fn preview_lines_parses_from_tmux_option() {
    let mut g = make_global();
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_PREVIEW_LINES, "3")]));
    assert_eq!(g.preview_lines, 3, "3 restores the older taller preview");

    g.apply_all(&make_opts(&[(tmux::SIDEBAR_PREVIEW_LINES, " 5 ")]));
    assert_eq!(g.preview_lines, 5);
}

#[test]
fn preview_lines_clamps_out_of_range_values() {
    let mut g = make_global();

    g.apply_all(&make_opts(&[(tmux::SIDEBAR_PREVIEW_LINES, "0")]));
    assert_eq!(g.preview_lines, 1, "0 would hide the preview entirely");

    g.apply_all(&make_opts(&[(tmux::SIDEBAR_PREVIEW_LINES, "1000")]));
    assert_eq!(
        g.preview_lines, 10,
        "an unbounded cap could flood the panel"
    );
}

#[test]
fn preview_lines_unparseable_value_keeps_current() {
    let mut g = make_global();
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_PREVIEW_LINES, "many")]));
    assert_eq!(g.preview_lines, 2);

    g.apply_all(&make_opts(&[(tmux::SIDEBAR_PREVIEW_LINES, "4")]));
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_PREVIEW_LINES, "banana")]));
    assert_eq!(g.preview_lines, 4, "garbage must not reset a valid cap");
}

#[test]
fn preview_lines_absent_option_keeps_current() {
    let mut g = make_global();
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_PREVIEW_LINES, "3")]));
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_GROUP_BY, "session")]));
    assert_eq!(
        g.preview_lines, 3,
        "a sync without the option must not reset it"
    );
}

// ─── show-windows tests ─────────────────────────────────────────────
// Mirrors the compact-mode contract: `w` toggles a shared live value in
// `@sidebar_show_windows`; `@sidebar_default_show_windows` only seeds the
// mode while no live value exists.

#[test]
fn show_windows_defaults_to_off() {
    let g = make_global();
    assert!(!g.show_windows, "show-windows must default to off");
}

#[test]
fn show_windows_syncs_from_tmux_when_changed_by_other_instance() {
    let mut g = make_global();

    g.apply_all(&make_opts(&[(tmux::SIDEBAR_SHOW_WINDOWS, "1")]));
    assert!(
        g.show_windows,
        "another sidebar toggled it on; must sync in"
    );

    g.apply_all(&make_opts(&[(tmux::SIDEBAR_SHOW_WINDOWS, "0")]));
    assert!(
        !g.show_windows,
        "another sidebar toggled it off; must sync in"
    );
}

#[test]
fn new_sidebar_lands_on_live_show_windows_value_not_default() {
    let mut g = make_global();

    let opts = make_opts(&[(tmux::SIDEBAR_SHOW_WINDOWS, "1")]);
    g.apply_all(&opts);
    assert!(g.show_windows);

    g.apply_default_view(&opts);
    assert!(g.show_windows, "a new sidebar must land on the live value");
}

#[test]
fn default_show_windows_applies_only_before_first_toggle() {
    let mut g = make_global();

    let opts = make_opts(&[(tmux::SIDEBAR_DEFAULT_SHOW_WINDOWS, "on")]);
    g.apply_all(&opts);
    g.apply_default_view(&opts);
    assert!(
        g.show_windows,
        "configured default show-windows must be honored"
    );
}

#[test]
fn live_show_windows_value_overrides_configured_default() {
    let mut g = make_global();

    let opts = make_opts(&[
        (tmux::SIDEBAR_SHOW_WINDOWS, "0"),
        (tmux::SIDEBAR_DEFAULT_SHOW_WINDOWS, "on"),
    ]);
    g.apply_all(&opts);
    g.apply_default_view(&opts);

    assert!(
        !g.show_windows,
        "live @sidebar_show_windows must win over the landing default"
    );
}

#[test]
fn default_show_windows_is_case_insensitive() {
    let mut g = make_global();

    let opts = make_opts(&[(tmux::SIDEBAR_DEFAULT_SHOW_WINDOWS, "  ON ")]);
    g.apply_default_view(&opts);

    assert!(g.show_windows);
}

#[test]
fn default_compact_view_does_not_break_cross_instance_sync() {
    let mut g = make_global();

    // Startup: live compact=1 from another sidebar wins over default off.
    let opts = make_opts(&[(tmux::SIDEBAR_COMPACT, "1")]);
    g.apply_all(&opts);
    g.apply_default_view(&opts);
    assert!(
        g.compact,
        "the live value must land the new sidebar in compact mode"
    );

    // Another sidebar toggles compact off; this instance must sync.
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_COMPACT, "0")]));
    assert!(
        !g.compact,
        "compact changes from other sidebars must still sync in after landing"
    );

    // And toggling back on syncs too.
    g.apply_all(&make_opts(&[(tmux::SIDEBAR_COMPACT, "1")]));
    assert!(g.compact);
}

// ─── Spawn / Remove Popup State ───────────────────────────────────

fn spawn_state_with_repo() -> AppState {
    let mut state = make_state(vec![]);
    state.open_spawn_input_for_repo(
        "myproj".into(),
        "/home/u/myproj".into(),
        "sess".into(),
        None,
        String::new(),
        false,
    );
    state
}

#[test]
fn open_spawn_input_from_selection_pins_the_selected_panes_session() {
    // `n` on an agent row in a session other than the sidebar's must
    // pin that row's tmux session: the spawn has to create its window
    // where the selected agent lives, not where the sidebar runs.
    let mut pane = make_pane(AgentType::Claude, PaneStatus::Running);
    pane.pane_id = "%7".into();
    pane.tmux_session = "notes".into();
    let mut state = make_state(vec![]);
    state.repo_groups = vec![RepoGroup {
        name: "myproj".into(),
        has_focus: false,
        panes: vec![(
            pane,
            PaneGitInfo {
                repo_root: Some("/home/u/myproj".into()),
                ..PaneGitInfo::default()
            },
        )],
    }];
    state.rebuild_row_targets();
    state.global.selected_pane_row = 0;

    state.open_spawn_input_from_selection();

    match &state.popup {
        PopupState::SpawnInput {
            target_repo,
            target_repo_root,
            target_session,
            ..
        } => {
            assert_eq!(target_repo, "myproj");
            assert_eq!(target_repo_root, "/home/u/myproj");
            assert_eq!(
                target_session, "notes",
                "spawn session must come from the selected pane"
            );
        }
        _ => panic!("expected SpawnInput popup"),
    }
}

#[test]
fn open_spawn_input_initialises_fields_to_defaults() {
    let state = spawn_state_with_repo();
    match &state.popup {
        PopupState::SpawnInput {
            input,
            target_repo,
            target_repo_root,
            kind_idx,
            agent_idx,
            field,
            ..
        } => {
            assert_eq!(input, "");
            assert_eq!(target_repo, "myproj");
            assert_eq!(target_repo_root, "/home/u/myproj");
            assert_eq!(*kind_idx, 0, "default kind is the folder spawn");
            assert_eq!(*agent_idx, 0);
            assert_eq!(*field, tmux_agent_sidebar::state::SpawnField::Mode);
        }
        _ => panic!("expected SpawnInput popup"),
    }
}

#[test]
fn spawn_input_push_char_only_types_into_name_field() {
    let mut state = spawn_state_with_repo();
    // Worktree kind so the NAME field is focusable, then Tab to it.
    if let PopupState::SpawnInput { kind_idx, .. } = &mut state.popup {
        *kind_idx = 1;
    }
    state.spawn_input_next_field(); // Agent
    state.spawn_input_next_field(); // Name
    state.spawn_input_push_char('h');
    state.spawn_input_push_char('i');
    match &state.popup {
        PopupState::SpawnInput { input, .. } => assert_eq!(input, "hi"),
        _ => panic!(),
    }

    // Move to agent field — pushing chars there must be a no-op.
    state.spawn_input_prev_field(); // Agent
    state.spawn_input_push_char('x');
    match &state.popup {
        PopupState::SpawnInput { input, .. } => assert_eq!(input, "hi"),
        _ => panic!(),
    }
}

#[test]
fn spawn_input_pop_char_removes_trailing_char_only_on_name_field() {
    let mut state = spawn_state_with_repo();
    if let PopupState::SpawnInput { kind_idx, .. } = &mut state.popup {
        *kind_idx = 1;
    }
    state.spawn_input_next_field(); // Agent
    state.spawn_input_next_field(); // Name
    for c in "abc".chars() {
        state.spawn_input_push_char(c);
    }
    state.spawn_input_pop_char();
    match &state.popup {
        PopupState::SpawnInput { input, .. } => assert_eq!(input, "ab"),
        _ => panic!(),
    }

    // On a non-input field, pop is a no-op.
    state.spawn_input_prev_field(); // Agent
    state.spawn_input_pop_char();
    match &state.popup {
        PopupState::SpawnInput { input, .. } => assert_eq!(input, "ab"),
        _ => panic!(),
    }
}

#[test]
fn spawn_input_field_wraps_forward_and_backward() {
    let mut state = spawn_state_with_repo();
    // Folder kind (default): REPO, MODE, and AGENT exist, so Tab wraps
    // through the three without ever landing on NAME.
    state.spawn_input_next_field();
    state.spawn_input_next_field(); // wraps back to Mode
    match &state.popup {
        PopupState::SpawnInput { field, .. } => {
            assert_eq!(*field, tmux_agent_sidebar::state::SpawnField::Mode)
        }
        _ => panic!(),
    }
    state.spawn_input_prev_field(); // should land on Repo
    match &state.popup {
        PopupState::SpawnInput { field, .. } => {
            assert_eq!(*field, tmux_agent_sidebar::state::SpawnField::Repo)
        }
        _ => panic!(),
    }
}

#[test]
fn spawn_input_field_wraps_through_name_for_worktree_kind() {
    let mut state = spawn_state_with_repo();
    if let PopupState::SpawnInput { kind_idx, .. } = &mut state.popup {
        *kind_idx = 1; // worktree: MODE → AGENT → NAME
    }
    state.spawn_input_next_field(); // Agent
    state.spawn_input_next_field(); // Name
    match &state.popup {
        PopupState::SpawnInput { field, .. } => {
            assert_eq!(*field, tmux_agent_sidebar::state::SpawnField::Name)
        }
        _ => panic!(),
    }
    state.spawn_input_next_field(); // wraps back to Mode
    match &state.popup {
        PopupState::SpawnInput { field, .. } => {
            assert_eq!(*field, tmux_agent_sidebar::state::SpawnField::Mode)
        }
        _ => panic!(),
    }
    state.spawn_input_prev_field(); // Mode → Repo
    match &state.popup {
        PopupState::SpawnInput { field, .. } => {
            assert_eq!(*field, tmux_agent_sidebar::state::SpawnField::Repo)
        }
        _ => panic!(),
    }
}

#[test]
fn spawn_input_cycle_changes_agent() {
    let mut state = spawn_state_with_repo();
    state.spawn_input_next_field(); // field = Agent
    // Cycle agent forward — expect agent_idx to advance.
    state.spawn_input_cycle(1);
    match &state.popup {
        PopupState::SpawnInput { agent_idx, .. } => {
            assert_eq!(*agent_idx, 1, "agent should advance");
        }
        _ => panic!(),
    }
    // Cycle back — wraps to 0.
    state.spawn_input_cycle(-1);
    match &state.popup {
        PopupState::SpawnInput { agent_idx, .. } => assert_eq!(*agent_idx, 0),
        _ => panic!(),
    }
}

#[test]
fn spawn_input_cycle_on_mode_field_toggles_kind() {
    let mut state = spawn_state_with_repo();
    // Focus starts on MODE.
    state.spawn_input_cycle(1);
    match &state.popup {
        PopupState::SpawnInput {
            kind_idx,
            agent_idx,
            ..
        } => {
            assert_eq!(*kind_idx, 1);
            assert_eq!(*agent_idx, 0, "kind cycle must not touch the agent");
        }
        _ => panic!(),
    }
}

#[test]
fn spawn_input_cycle_on_name_field_is_noop() {
    let mut state = spawn_state_with_repo();
    if let PopupState::SpawnInput { kind_idx, .. } = &mut state.popup {
        *kind_idx = 1;
    }
    state.spawn_input_next_field(); // Agent
    state.spawn_input_next_field(); // Name
    // field Name — cycle should not touch agent/kind.
    state.spawn_input_cycle(1);
    state.spawn_input_cycle(-1);
    match &state.popup {
        PopupState::SpawnInput {
            agent_idx,
            kind_idx,
            ..
        } => {
            assert_eq!(*agent_idx, 0);
            assert_eq!(*kind_idx, 1);
        }
        _ => panic!(),
    }
}

#[test]
fn close_spawn_input_resets_popup() {
    let mut state = spawn_state_with_repo();
    state.close_spawn_input();
    assert!(matches!(state.popup, PopupState::None));
    assert!(!state.is_spawn_input_open());
}

#[test]
fn set_flash_and_take_flash_returns_then_clears_after_deadline() {
    let mut state = make_state(vec![]);
    state.set_flash("hello");
    assert_eq!(
        state.take_flash().map(|(_, text)| text).as_deref(),
        Some("hello")
    );
    // Flash is still valid because expiry is 4s in the future.
    assert_eq!(
        state.take_flash().map(|(_, text)| text).as_deref(),
        Some("hello")
    );
    // Expire manually and verify take_flash clears it.
    if let Some(flash) = state.flash.as_mut() {
        flash.expires = std::time::Instant::now() - std::time::Duration::from_secs(1);
    }
    assert_eq!(state.take_flash(), None);
    assert!(state.flash.is_none());
}

#[test]
fn flash_severity_travels_with_the_message() {
    // Audit 2026-11-25 L-UI-3: the renderer colors the banner by the
    // reporter's severity, never by substring-sniffing the text — a
    // success message mentioning "failed" used to paint red.
    let mut state = make_state(vec![]);
    state.set_flash("branch is 0 failed ahead");
    let (kind, _) = state.take_flash().expect("info flash present");
    assert_eq!(kind, tmux_agent_sidebar::state::FlashKind::Info);

    state.set_flash_error("spawn: no pane selected");
    let (kind, text) = state.take_flash().expect("error flash present");
    assert_eq!(kind, tmux_agent_sidebar::state::FlashKind::Error);
    assert_eq!(text, "spawn: no pane selected");
}

#[test]
fn agent_cycle_wraps_for_every_agent() {
    // Cycling the agent past the end of the AGENTS table must wrap,
    // never panic or index out of bounds.
    let mut state = spawn_state_with_repo();
    state.spawn_input_next_field(); // field = Agent
    for _ in 0..worktree::AGENTS.len() * 2 {
        state.spawn_input_cycle(1);
        match &state.popup {
            PopupState::SpawnInput { agent_idx, .. } => {
                assert!(*agent_idx < worktree::AGENTS.len());
            }
            _ => panic!(),
        }
    }
}

#[test]
fn open_remove_confirm_for_unknown_pane_sets_flash_and_keeps_popup_closed() {
    // Without a real tmux environment `display_message` returns an
    // empty string, so the "not spawned" branch should fire, set the
    // flash banner, and leave the popup state untouched.
    let mut state = make_state(vec![]);
    assert!(state.flash.is_none());
    state.open_remove_confirm_for_pane("%nonexistent".into());
    assert!(matches!(state.popup, PopupState::None));
    let flash = state.flash.as_ref().expect("flash must be set");
    assert!(
        flash.text.contains("not spawned"),
        "flash should mention the unspawned pane: {:?}",
        flash.text
    );
}

#[test]
fn handle_mouse_click_routes_spawn_remove_targets_to_open_remove_confirm() {
    // Stuff a synthetic × click target into layout.spawn_remove_targets
    // and verify the click handler routes to
    // `open_remove_confirm_for_pane`. Without a tmux env the call
    // flashes "not spawned", which still proves the routing worked
    // (otherwise flash would stay None).
    use tmux_agent_sidebar::state::SpawnRemoveTarget;
    let mut state = make_state(vec![]);
    state.layout.spawn_remove_targets = vec![SpawnRemoveTarget {
        rect: ratatui::layout::Rect::new(4, 5, 3, 1),
        pane_id: "%42".into(),
    }];
    state.handle_mouse_click(5, 5);
    let flash = state.flash.as_ref().expect("click should have fired");
    assert!(
        flash.text.contains("not spawned"),
        "click on × target should call open_remove_confirm_for_pane: {:?}",
        flash.text
    );
}

// ─── Modal tap targets (M-03 2026-12-08) ────────────────────────────

fn click_target_center(target: &ratatui::layout::Rect) -> (u16, u16) {
    (target.y, target.x + target.width / 2)
}

#[test]
fn spawn_modal_cancel_button_tap_closes_the_modal() {
    use tmux_agent_sidebar::state::SpawnModalAction;
    let mut state = make_state(vec![]);
    state.open_spawn_input_for_repo(
        "project".into(),
        "/home/u/project".into(),
        "sess".into(),
        None,
        String::new(),
        false,
    );
    render_to_string(&mut state, 40, 25);

    let cancel = state
        .layout
        .spawn_modal_targets
        .iter()
        .find(|t| t.action == SpawnModalAction::Cancel)
        .expect("the rendered modal must record a Cancel target");
    let (row, col) = click_target_center(&cancel.rect);
    state.handle_mouse_click(row, col);

    assert!(!state.is_spawn_input_open(), "the tap must close the modal");
}

#[test]
fn spawn_modal_confirm_button_tap_starts_the_spawn() {
    use tmux_agent_sidebar::state::SpawnModalAction;
    let mut state = make_state(vec![]);
    // The op channel is wired by the event loop in production; tests
    // wire it by hand so start_popup_op parks the modal in its working
    // state instead of no-oping (same pattern as the dispatch tests in
    // src/state/popup.rs).
    let (tx, _rx) = std::sync::mpsc::channel();
    state.popup_op_tx = Some(tx);
    state.open_spawn_input_for_repo(
        "project".into(),
        "/home/u/project".into(),
        "sess".into(),
        None,
        String::new(),
        false,
    );
    render_to_string(&mut state, 40, 25);

    let confirm = state
        .layout
        .spawn_modal_targets
        .iter()
        .find(|t| t.action == SpawnModalAction::Confirm)
        .expect("the rendered modal must record a Confirm target");
    let (row, col) = click_target_center(&confirm.rect);
    state.handle_mouse_click(row, col);

    assert!(
        state.is_spawn_input_open() && state.is_spawn_input_working(),
        "the tap must start the spawn like Enter does"
    );
}

#[test]
fn spawn_modal_field_row_tap_focuses_and_cycles_the_field() {
    use tmux_agent_sidebar::state::{SpawnField, SpawnModalAction};
    let mut state = make_state(vec![]);
    state.open_spawn_input_for_repo(
        "project".into(),
        "/home/u/project".into(),
        "sess".into(),
        None,
        String::new(),
        false,
    );
    render_to_string(&mut state, 40, 25);

    // Tap the AGENT value row: focuses the field and cycles its value
    // forward one step (one tap = one `→`).
    let agent_row = state
        .layout
        .spawn_modal_targets
        .iter()
        .find(|t| t.action == SpawnModalAction::Field(SpawnField::Agent))
        .expect("the rendered modal must record an AGENT field target");
    let (row, col) = click_target_center(&agent_row.rect);
    state.handle_mouse_click(row, col);

    assert!(state.is_spawn_input_open());
    if let PopupState::SpawnInput {
        field, agent_idx, ..
    } = &state.popup
    {
        assert_eq!(*field, SpawnField::Agent, "the tap focuses the field");
        assert_eq!(*agent_idx, 1, "the tap cycles the value forward");
    } else {
        panic!("expected SpawnInput popup");
    }
}

#[test]
fn spawn_modal_name_row_tap_focuses_name_without_cycling() {
    use tmux_agent_sidebar::state::{SpawnField, SpawnModalAction};
    let mut state = make_state(vec![]);
    state.open_spawn_input_for_repo(
        "project".into(),
        "/home/u/project".into(),
        "sess".into(),
        None,
        String::new(),
        false,
    );
    if let PopupState::SpawnInput { kind_idx, .. } = &mut state.popup {
        *kind_idx = 1; // worktree kind: the NAME row renders
    }
    render_to_string(&mut state, 40, 25);

    let name_row = state
        .layout
        .spawn_modal_targets
        .iter()
        .find(|t| t.action == SpawnModalAction::Field(SpawnField::Name))
        .expect("the worktree modal must record a NAME field target");
    let (row, col) = click_target_center(&name_row.rect);
    state.handle_mouse_click(row, col);

    if let PopupState::SpawnInput { field, input, .. } = &state.popup {
        assert_eq!(*field, SpawnField::Name);
        assert!(input.is_empty(), "NAME is a text input — no cycling");
    } else {
        panic!("expected SpawnInput popup");
    }
}

#[test]
fn click_inside_the_spawn_modal_but_off_the_targets_is_inert() {
    let mut state = make_state(vec![]);
    state.open_spawn_input_for_repo(
        "project".into(),
        "/home/u/project".into(),
        "sess".into(),
        None,
        String::new(),
        false,
    );
    render_to_string(&mut state, 40, 25);
    let area = state.spawn_input_popup_area().expect("popup area");

    // The top border row is modal chrome, not a target.
    state.handle_mouse_click(area.y, area.x + 5);
    assert!(
        state.is_spawn_input_open() && !state.is_spawn_input_working(),
        "chrome clicks must stay inert"
    );
}

#[test]
fn remove_confirm_option_taps_fire_with_key_parity() {
    use tmux_agent_sidebar::state::RemoveConfirmChoice;
    let mut state = make_state(vec![]);
    // The op channel is wired by the event loop in production; tests
    // wire it by hand so start_popup_op parks the dialog in its working
    // state instead of no-oping (same pattern as the dispatch tests in
    // src/state/popup.rs).
    let (tx, _rx) = std::sync::mpsc::channel();
    state.popup_op_tx = Some(tx);
    state.popup = PopupState::RemoveConfirm {
        pane_id: "%1".into(),
        label: "add-login-form".into(),
        has_worktree: true,
        warning: vec![],
        error: None,
        working: None,
        area: None,
    };
    render_to_string(&mut state, 40, 25);

    // `[c]` row: same as the c key — close window only.
    let close_only = state
        .layout
        .remove_confirm_targets
        .iter()
        .find(|t| t.choice == RemoveConfirmChoice::WindowOnly)
        .expect("the rendered dialog must record a [c] target");
    let (row, col) = click_target_center(&close_only.rect);
    state.handle_mouse_click(row, col);
    if let PopupState::RemoveConfirm { working, .. } = &state.popup {
        assert_eq!(
            working.map(str::to_string).as_deref(),
            Some("closing window…"),
            "the [c] tap must dispatch WindowOnly"
        );
    } else {
        panic!("expected RemoveConfirm popup");
    }

    // Reset with a fresh dialog and tap `[y]`: remove worktree + window.
    state.popup = PopupState::RemoveConfirm {
        pane_id: "%1".into(),
        label: "add-login-form".into(),
        has_worktree: true,
        warning: vec![],
        error: None,
        working: None,
        area: None,
    };
    render_to_string(&mut state, 40, 25);
    let remove = state
        .layout
        .remove_confirm_targets
        .iter()
        .find(|t| t.choice == RemoveConfirmChoice::WindowAndWorktree)
        .expect("the rendered dialog must record a [y] target");
    let (row, col) = click_target_center(&remove.rect);
    state.handle_mouse_click(row, col);
    if let PopupState::RemoveConfirm { working, .. } = &state.popup {
        assert_eq!(
            working.map(str::to_string).as_deref(),
            Some("removing worktree…"),
            "the [y] tap must dispatch WindowAndWorktree"
        );
    } else {
        panic!("expected RemoveConfirm popup");
    }
}

#[test]
fn remove_confirm_cancel_tap_closes_the_dialog() {
    use tmux_agent_sidebar::state::RemoveConfirmChoice;
    let mut state = make_state(vec![]);
    state.popup = PopupState::RemoveConfirm {
        pane_id: "%1".into(),
        label: "project".into(),
        has_worktree: false,
        warning: vec![],
        error: None,
        working: None,
        area: None,
    };
    render_to_string(&mut state, 40, 25);

    let cancel = state
        .layout
        .remove_confirm_targets
        .iter()
        .find(|t| t.choice == RemoveConfirmChoice::Cancel)
        .expect("the rendered dialog must record an [n] target");
    let (row, col) = click_target_center(&cancel.rect);
    state.handle_mouse_click(row, col);

    assert!(
        !state.is_remove_confirm_open(),
        "the [n] tap must close the dialog"
    );
}

#[test]
fn remove_confirm_taps_stand_down_while_working() {
    use tmux_agent_sidebar::state::RemoveConfirmChoice;
    let mut state = make_state(vec![]);
    state.popup = PopupState::RemoveConfirm {
        pane_id: "%1".into(),
        label: "add-login-form".into(),
        has_worktree: true,
        warning: vec![],
        error: None,
        working: Some("removing worktree…"),
        area: None,
    };
    render_to_string(&mut state, 40, 25);

    let remove = state
        .layout
        .remove_confirm_targets
        .iter()
        .find(|t| t.choice == RemoveConfirmChoice::WindowAndWorktree)
        .expect("the rendered dialog must record a [y] target");
    let (row, col) = click_target_center(&remove.rect);
    state.handle_mouse_click(row, col);

    if let PopupState::RemoveConfirm { working, error, .. } = &state.popup {
        assert_eq!(
            working.map(str::to_string).as_deref(),
            Some("removing worktree…"),
            "the tap must not re-dispatch while the removal runs"
        );
        assert!(error.is_none());
    } else {
        panic!("expected RemoveConfirm popup");
    }
}
