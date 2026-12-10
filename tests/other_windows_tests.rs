#[allow(dead_code, unused_imports)]
mod test_helpers;

use test_helpers::*;
use tmux_agent_sidebar::group::{OtherWindow, PaneGitInfo};
use tmux_agent_sidebar::tmux::{AgentType, PaneStatus, SessionInfo, WindowInfo, WindowStatus};

fn other_window(pane_id: &str, name: &str, command: &str, status: WindowStatus) -> OtherWindow {
    OtherWindow {
        window_id: "@5".into(),
        window_index: 0,
        window_name: name.into(),
        window_active: false,
        session_name: "main".into(),
        session_attached: true,
        attention: tmux_agent_sidebar::tmux::PaneAttention::None,
        pane_id: pane_id.into(),
        pane_active: true,
        pane_pid: None,
        command: command.into(),
        command_args: None,
        path: "/home/user/project".into(),
        git_info: PaneGitInfo::default(),
        status,
        pane_title: String::new(),
        flagged: false,
    }
}

fn state_with_windows(show: bool) -> tmux_agent_sidebar::state::AppState {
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
    state.global.show_windows = show;
    state.other_windows.insert(
        "/home/user/project".into(),
        vec![
            other_window("%10", "cargo test", "cargo", WindowStatus::Task),
            other_window("%11", "nvim", "nvim", WindowStatus::Busy),
        ],
    );
    state.rebuild_row_targets();
    state
}

#[test]
fn snapshot_other_windows_rendered() {
    let mut state = state_with_windows(true);

    let output = render_to_string(&mut state, 34, 40);
    insta::assert_snapshot!(output, @"
    ☰                              ⓘ ▾
    ▾ project
    ┃ ○ claude
        Waiting for prompt…
      ▲ cargo
      ▲ nvim
    ");
}

#[test]
fn snapshot_other_windows_with_args_rendered() {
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
    state.global.show_windows = true;
    state.other_windows.insert(
        "/home/user/project".into(),
        vec![
            OtherWindow {
                window_id: "@5".into(),
                window_index: 0,
                window_name: "web".into(),
                window_active: false,
                session_name: "main".into(),
                session_attached: true,
                attention: tmux_agent_sidebar::tmux::PaneAttention::None,
                pane_id: "%10".into(),
                pane_active: false,
                pane_pid: None,
                command: "node".into(),
                command_args: Some("server.js".into()),
                path: "/home/user/project".into(),
                git_info: PaneGitInfo::default(),
                status: WindowStatus::Task,
                pane_title: String::new(),
                flagged: false,
            },
            OtherWindow {
                window_id: "@5".into(),
                window_index: 1,
                window_name: "tests".into(),
                window_active: false,
                session_name: "main".into(),
                session_attached: true,
                attention: tmux_agent_sidebar::tmux::PaneAttention::None,
                pane_id: "%11".into(),
                pane_active: false,
                pane_pid: None,
                command: "cargo".into(),
                command_args: Some("test --lib".into()),
                path: "/home/user/project".into(),
                git_info: PaneGitInfo::default(),
                status: WindowStatus::Task,
                pane_title: String::new(),
                flagged: false,
            },
        ],
    );
    state.rebuild_row_targets();

    let output = render_to_string(&mut state, 34, 40);
    insta::assert_snapshot!(output, @"
    ☰                              ⓘ ▾
    ▾ project
    ┃ ○ claude
        Waiting for prompt…
      ▲ node server.js
      ▲ cargo test --lib
    ");
}

#[test]
fn snapshot_other_windows_hidden_when_off() {
    let mut state = state_with_windows(false);

    let output = render_to_string(&mut state, 34, 40);
    insta::assert_snapshot!(output, @"
    ☰                              ⓘ ▾
    ▾ project
    ┃ ○ claude
        Waiting for prompt…
    ");
}

#[test]
fn window_rows_participate_in_selection_targets() {
    let mut state = state_with_windows(true);
    // Rendering populates `line_to_row`; targets were built by
    // `state_with_windows` via `rebuild_row_targets`.
    let _ = render_to_string(&mut state, 34, 40);

    let targets = &state.layout.pane_row_targets;
    assert_eq!(targets.len(), 3, "one agent pane plus two windows");
    assert!(!targets[0].is_window, "agent row comes first");
    assert!(targets[1].is_window, "window rows follow the agent row");
    assert!(targets[2].is_window);
    assert_eq!(targets[1].pane_id, "%10");
    assert_eq!(targets[2].pane_id, "%11");

    // Every selectable row must actually render, and the render order must
    // line up with the target order (the two are built by separate code
    // paths that have to agree).
    let mut seen = vec![false; targets.len()];
    for row in state.layout.line_to_row.iter().flatten() {
        assert!(*row < targets.len(), "line maps to an out-of-range row");
        seen[*row] = true;
    }
    assert!(
        seen.iter().all(|&hit| hit),
        "every selection target must be rendered: {seen:?}"
    );
}

#[test]
fn activating_a_window_row_sets_focus_without_a_pane_info() {
    let mut state = state_with_windows(true);
    state.global.selected_pane_row = 1; // first window row

    assert!(
        state.selected_pane().is_none(),
        "a window row has no agent PaneInfo"
    );

    state.activate_selected_pane();

    assert_eq!(
        state.focus_state.focused_pane_id.as_deref(),
        Some("%10"),
        "jumping to a window focuses its active pane"
    );
}

#[test]
fn row_targets_interleave_windows_after_their_window_agent() {
    // With w on, `pane_row_targets` must mirror the interleaved render
    // order (session → window → pane, agents before their window's
    // processes) — selection and clicks address rows by index, so a
    // stale agents-first order would target the wrong pane.
    let mut agent1 = make_pane(AgentType::Claude, PaneStatus::Idle);
    agent1.pane_id = "%1".into();
    agent1.tmux_session = "main".into();
    agent1.window_index = 0;
    let mut agent2 = make_pane(AgentType::Claude, PaneStatus::Idle);
    agent2.pane_id = "%2".into();
    agent2.tmux_session = "main".into();
    agent2.window_index = 1;

    let mut state = make_state(vec![]);
    state.repo_groups = vec![make_repo_group("project", vec![agent1, agent2])];
    state.global.show_windows = true;
    state.other_windows.insert(
        "/home/user/project".into(),
        vec![
            other_window("%10", "backend", "node", WindowStatus::Task), // main, index 0
            other_window("%11", "tests", "cargo", WindowStatus::Task),  // main, index 0
        ],
    );
    state.rebuild_row_targets();

    let targets: Vec<(&str, bool)> = state
        .layout
        .pane_row_targets
        .iter()
        .map(|t| (t.pane_id.as_str(), t.is_window))
        .collect();
    assert_eq!(
        targets,
        vec![("%1", false), ("%10", true), ("%11", true), ("%2", false),],
        "window rows must sit between their window's agent and the next window's agent"
    );
}

// ─── finished / failed task tracking ───────────────────────────────

/// Drive a window pane through task → shell transitions via
/// `apply_session_snapshot`, the same path the live refresh uses.
fn tick_window(
    state: &mut tmux_agent_sidebar::state::AppState,
    command: &str,
    last_cmd: &str,
    last_exit: Option<i64>,
) {
    let other = tmux_agent_sidebar::tmux::OtherPane {
        session_name: "main".into(),
        session_attached: true,
        window_id: "@5".into(),
        window_index: 0,
        window_name: "tests".into(),
        window_active: false,
        pane_id: "%10".into(),
        pane_active: true,
        attention: if state
            .pane_state("%10")
            .and_then(|s| s.window_finished.as_ref())
            .is_some()
        {
            tmux_agent_sidebar::tmux::PaneAttention::Done
        } else {
            tmux_agent_sidebar::tmux::PaneAttention::None
        },
        path: "/home/user/project".into(),
        command: command.into(),
        command_args: None,
        pane_pid: None,
        // Mirror the parse-time classification: `zsh` is an idle shell;
        // every other command arrives as `Task` (a non-shell foreground,
        // or a script promoted by the process-tree scan).
        status: if command == "zsh" {
            tmux_agent_sidebar::tmux::WindowStatus::Idle
        } else {
            tmux_agent_sidebar::tmux::WindowStatus::Task
        },
        last_cmd: if last_cmd.is_empty() {
            None
        } else {
            Some(last_cmd.into())
        },
        last_exit,
        pane_title: String::new(),
        flagged: false,
    };
    let sessions = vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![make_pane(AgentType::Claude, PaneStatus::Idle)],
        }],
    }];
    state.repo_groups = vec![make_repo_group(
        "project",
        vec![make_pane(AgentType::Claude, PaneStatus::Idle)],
    )];
    state.global.repo_filter = tmux_agent_sidebar::state::RepoFilter::All;
    state.apply_session_snapshot(sessions, vec![other], Vec::new(), std::time::Instant::now());
    state.rebuild_row_targets();
}

use tmux_agent_sidebar::state::WindowFinished;

#[test]
fn window_task_finishes_and_flashes_until_focused() {
    let state = &mut tmux_agent_sidebar::state::AppState::new("%99".into());
    state.global.show_windows = true;

    // No integration installed: task observed while running.
    tick_window(state, "cargo", "", None);
    assert!(
        state
            .pane_state("%10")
            .unwrap()
            .window_task_command
            .is_some(),
        "first sight of a task starts the tracking"
    );

    // Task drops back to the shell → finished, unknown exit code.
    state.now += 20; // past TASK_MIN_RUN_SECS
    tick_window(state, "zsh", "", None);
    let runtime = state.pane_state("%10").unwrap();
    assert_eq!(
        runtime.window_finished.as_ref().map(|f| f.command.as_str()),
        Some("cargo"),
        "task → shell transition confirms the finish even without integration"
    );
    assert_eq!(runtime.window_finished.as_ref().unwrap().exit_code, None);

    // …until the pane gains focus, which consumes the flag. The flash
    // grace is expired by ageing the finish first.
    if let Some(finished) = state.pane_state_mut("%10").window_finished.as_mut() {
        finished.finished_at = finished.finished_at.saturating_sub(6);
    }
    state.focus_state.sidebar_focused = false;
    state.focus_state.window_active = true;
    state.focus_state.focused_pane_id = Some("%10".into());
    state.mark_focused_pane_seen(true, true);
    tick_window(state, "zsh", "", None);
    assert!(
        state
            .pane_state("%10")
            .is_none_or(|s| s.window_finished.is_none()),
        "focusing the pane clears the finished flag"
    );
}

#[test]
fn window_task_nonzero_exit_records_the_exit_code() {
    let state = &mut tmux_agent_sidebar::state::AppState::new("%99".into());
    state.global.show_windows = true;

    // Integration active: the shell recorded the command and its exit code.
    tick_window(state, "cargo", "cargo", Some(0));
    state.now += 20; // past TASK_MIN_RUN_SECS
    tick_window(state, "cargo", "cargo", Some(1));
    tick_window(state, "zsh", "cargo", Some(1));

    let runtime = state.pane_state("%10").unwrap();
    let finished = runtime.window_finished.clone().unwrap();
    assert_eq!(finished.command, "cargo");
    assert_eq!(finished.exit_code, Some(1));
    assert_eq!(finished.finished_at, state.now);
}

#[test]
fn window_task_chain_must_not_flash_between_commands() {
    // With shell integration present, the brief shell foreground inside
    // a `a && b` chain (the sidebar's poll catching the gap) must not
    // confirm a finish for `a`: the preexec record already names `b`.
    let state = &mut tmux_agent_sidebar::state::AppState::new("%99".into());
    state.global.show_windows = true;

    tick_window(state, "cargo", "cargo", Some(0)); // task starts (preexec wrote cargo)
    state.now += 20; // past TASK_MIN_RUN_SECS
    tick_window(state, "zsh", "cargo", Some(0)); // real finish, confirmed

    let state = &mut tmux_agent_sidebar::state::AppState::new("%99".into());
    state.global.show_windows = true;

    tick_window(state, "cargo", "cargo", Some(0)); // cargo starts
    // Poll lands in the gap before `cargo` was confirmed? No: the gap
    // between cargo && pytest — last_cmd now names pytest.
    tick_window(state, "zsh", "pytest", Some(0));
    assert!(
        state
            .pane_state("%10")
            .is_none_or(|s| s.window_finished.is_none()),
        "a mismatched recorded command must not confirm the tracked task"
    );
}

#[test]
fn window_script_task_finishes_with_integration_confirm() {
    // A script run arrives pre-promoted to Task (the process tree saw
    // non-shell work beneath the interpreter). The tracked task arms
    // under the interpreter name (`bash`) while preexec recorded the
    // typed line (`deploy.sh`); the finish confirm must accept the
    // non-shell recorded command, and the flash rides the normal path.
    let state = &mut tmux_agent_sidebar::state::AppState::new("%99".into());
    state.global.show_windows = true;

    // Script starts: foreground reads "bash", preexec wrote "deploy.sh".
    tick_window(state, "bash", "deploy.sh", None);
    assert_eq!(
        state
            .pane_state("%10")
            .unwrap()
            .window_task_command
            .as_deref(),
        Some("bash"),
        "a promoted script pane arms its task under the interpreter name"
    );

    // Script ends: back to zsh, preexec record still names the script.
    state.now += 20; // past TASK_MIN_RUN_SECS
    tick_window(state, "zsh", "deploy.sh", Some(0));

    let runtime = state.pane_state("%10").unwrap();
    assert_eq!(
        runtime.window_finished.as_ref().map(|f| f.command.as_str()),
        Some("bash"),
        "the non-shell preexec record confirms the script finish"
    );
    assert_eq!(runtime.window_finished.as_ref().unwrap().exit_code, Some(0));
}

#[test]
fn window_finish_survives_focus_during_min_flash_grace() {
    // A task that finishes while its pane is already focused (the user is
    // watching it) must still flash for the minimum-flash grace before a
    // pane-focus tick consumes the flag — otherwise the row snaps to idle
    // with never a visible pulse.
    let state = &mut tmux_agent_sidebar::state::AppState::new("%99".into());
    state.global.show_windows = true;
    tick_window(state, "cargo", "cargo", Some(0));
    state.now += 20; // past TASK_MIN_RUN_SECS
    tick_window(state, "zsh", "cargo", Some(0));
    assert!(
        state
            .pane_state("%10")
            .is_some_and(|s| s.window_finished.is_some())
    );

    // Focused pane, within the grace: the flag survives.
    state.focus_state.sidebar_focused = false;
    state.focus_state.window_active = true;
    state.focus_state.focused_pane_id = Some("%10".into());
    state.mark_focused_pane_seen(true, true);
    assert!(
        state
            .pane_state("%10")
            .is_some_and(|s| s.window_finished.is_some()),
        "finish must survive the grace even while the pane is focused"
    );

    // Simulate the grace expiring: age the finish past the constant.
    state.pane_state_mut("%10").window_finished = Some(WindowFinished {
        command: "cargo".into(),
        exit_code: Some(0),
        finished_at: state.now.saturating_sub(6),
    });
    state.mark_focused_pane_seen(true, true);
    assert!(
        state
            .pane_state("%10")
            .is_none_or(|s| s.window_finished.is_none()),
        "after the grace, focusing the pane still consumes the finish flag"
    );
}

#[test]
fn window_task_under_min_runtime_ends_silently() {
    // A quick command (`ls`, and the task-classified child processes a zsh
    // prompt renderer spawns when redrawing) observed for one tick drops
    // back to the shell without ever earning the completion flash: it
    // completes while the user is still looking at the pane.
    let state = &mut tmux_agent_sidebar::state::AppState::new("%99".into());
    state.global.show_windows = true;

    tick_window(state, "ls", "", None);
    tick_window(state, "zsh", "", None);

    let runtime = state.pane_state("%10");
    assert!(
        runtime.is_none_or(|s| s.window_finished.is_none() && s.window_task_command.is_none()),
        "a sub-second task must end with no finish flag"
    );

    // The same command run long must flash, proving the gate is
    // runtime-based rather than command-specific.
    state.now += 20; // past TASK_MIN_RUN_SECS
    tick_window(state, "ls", "ls", Some(0));
    state.now += 20;
    tick_window(state, "zsh", "ls", Some(0));
    assert!(
        state
            .pane_state("%10")
            .is_some_and(|s| s.window_finished.is_some()),
        "the same command past the minimum runtime earns the flash"
    );
}

#[test]
fn window_pane_that_never_ran_a_command_is_idle_only() {
    // Plain shells must never flash: they belong to the idle tab.
    let state = &mut tmux_agent_sidebar::state::AppState::new("%99".into());
    state.global.show_windows = true;
    tick_window(state, "zsh", "", None);

    let runtime = state.pane_state("%10");
    assert!(
        runtime.is_none_or(|s| s.window_finished.is_none() && s.window_task_command.is_none()),
        "no task was ever tracked"
    );
}

#[test]
fn window_task_clears_when_other_window_pane_focused() {
    // When a task finishes in a window separate from the sidebar's window
    // (sidebar is in @1, task ran in @5), focusing @5 in an attached session
    // must consume the finish flag after the flash grace expires.
    let state = &mut tmux_agent_sidebar::state::AppState::new("%99".into());
    state.global.show_windows = true;

    // Task starts in @5 (%10)
    tick_window(state, "cargo", "", None);
    state.now += 20; // past TASK_MIN_RUN_SECS
    tick_window(state, "zsh", "", None);

    assert!(
        state
            .pane_state("%10")
            .is_some_and(|s| s.window_finished.is_some()),
        "task finish is armed"
    );

    // The user switches to window @5: window @5 becomes active with %10 active.
    // The sidebar's own window (@1) is now inactive (sidebar_window_active = false).
    let other_active = tmux_agent_sidebar::tmux::OtherPane {
        session_name: "main".into(),
        session_attached: true,
        window_id: "@5".into(),
        window_index: 0,
        window_name: "tests".into(),
        window_active: true,
        pane_id: "%10".into(),
        pane_active: true,
        attention: tmux_agent_sidebar::tmux::PaneAttention::Done,
        path: "/home/user/project".into(),
        command: "zsh".into(),
        command_args: None,
        pane_pid: None,
        status: tmux_agent_sidebar::tmux::WindowStatus::Idle,
        last_cmd: None,
        last_exit: None,
        pane_title: String::new(),
        flagged: false,
    };
    let sessions = vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: false, // sidebar window is inactive!
            auto_rename: false,
            panes: vec![make_pane(AgentType::Claude, PaneStatus::Idle)],
        }],
    }];
    state.apply_session_snapshot(
        sessions.clone(),
        vec![other_active.clone()],
        Vec::new(),
        std::time::Instant::now(),
    );

    // Still within grace: flag survives even while focused.
    state.mark_focused_pane_seen(false, true);
    assert!(
        state
            .pane_state("%10")
            .is_some_and(|s| s.window_finished.is_some()),
        "finish survives while still within grace"
    );

    // Age past the grace (5 seconds)
    state.now += 6;
    state.apply_session_snapshot(
        sessions,
        vec![other_active],
        Vec::new(),
        std::time::Instant::now(),
    );

    assert!(
        state
            .pane_state("%10")
            .is_none_or(|s| s.window_finished.is_none()),
        "focusing the other window pane consumes the finish flag once grace expires"
    );
}

#[test]
fn window_task_in_unattached_session_does_not_clear() {
    // If a session is unattached (in the background), active panes inside it
    // must not consume the finish flag — the user hasn't looked at them yet.
    let state = &mut tmux_agent_sidebar::state::AppState::new("%99".into());
    state.global.show_windows = true;

    tick_window(state, "cargo", "", None);
    state.now += 20;
    tick_window(state, "zsh", "", None);

    assert!(
        state
            .pane_state("%10")
            .is_some_and(|s| s.window_finished.is_some())
    );

    // Age past the grace
    state.now += 6;

    // Snapshot where window and pane are active, but session_attached is false.
    let other_unattached = tmux_agent_sidebar::tmux::OtherPane {
        session_name: "main".into(),
        session_attached: false, // detached session!
        window_id: "@5".into(),
        window_index: 0,
        window_name: "tests".into(),
        window_active: true,
        pane_id: "%10".into(),
        pane_active: true,
        attention: tmux_agent_sidebar::tmux::PaneAttention::Done,
        path: "/home/user/project".into(),
        command: "zsh".into(),
        command_args: None,
        pane_pid: None,
        status: tmux_agent_sidebar::tmux::WindowStatus::Idle,
        last_cmd: None,
        last_exit: None,
        pane_title: String::new(),
        flagged: false,
    };
    let sessions = vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: false,
            auto_rename: false,
            panes: vec![make_pane(AgentType::Claude, PaneStatus::Idle)],
        }],
    }];
    state.apply_session_snapshot(
        sessions,
        vec![other_unattached],
        Vec::new(),
        std::time::Instant::now(),
    );

    assert!(
        state
            .pane_state("%10")
            .is_some_and(|s| s.window_finished.is_some()),
        "finish must not be consumed while session is detached"
    );
}

#[test]
fn window_task_clears_across_sessions_when_tmux_attention_is_none() {
    // Simulates the user's bug: Sidebar 2 (in WE-1193) has window_finished
    // tracked for a pane from Session A. Session A already consumed the attention,
    // so in tmux @pane_attention is unset (PaneAttention::None).
    // Sidebar 2 must drop its stale finished state and return to idle.
    let state = &mut tmux_agent_sidebar::state::AppState::new("%99".into());
    state.global.show_windows = true;

    // Seed prior finished state in Sidebar 2's memory (as if it observed the finish earlier)
    state.pane_state_mut("%10").window_finished = Some(tmux_agent_sidebar::state::WindowFinished {
        command: "deploy.sh".into(),
        exit_code: Some(0),
        finished_at: state.now.saturating_sub(10),
    });

    // Pane snapshot arrives from tmux: pane is idle, and @pane_attention is None
    // because Session A consumed the attention.
    let other_cleared = tmux_agent_sidebar::tmux::OtherPane {
        session_name: "other_session".into(),
        session_attached: false,
        window_id: "@5".into(),
        window_index: 0,
        window_name: "deploy".into(),
        window_active: false,
        pane_id: "%10".into(),
        pane_active: false,
        attention: tmux_agent_sidebar::tmux::PaneAttention::None, // tmux says attention is gone!
        path: "/home/user/project".into(),
        command: "zsh".into(),
        command_args: None,
        pane_pid: None,
        status: tmux_agent_sidebar::tmux::WindowStatus::Idle,
        last_cmd: None,
        last_exit: None,
        pane_title: String::new(),
        flagged: false,
    };
    let sessions = vec![SessionInfo {
        session_name: "we_1193".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "agent".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![make_pane(AgentType::Claude, PaneStatus::Running)],
        }],
    }];
    state.apply_session_snapshot(
        sessions,
        vec![other_cleared],
        Vec::new(),
        std::time::Instant::now(),
    );

    assert!(
        state
            .pane_state("%10")
            .is_none_or(|s| s.window_finished.is_none()),
        "when tmux @pane_attention is None, stale finish in other sessions is cleared"
    );
}

#[test]
fn spawn_opens_from_a_window_row_via_the_rows_git_info() {
    let pane = make_pane(AgentType::Claude, PaneStatus::Idle);
    let mut state = make_state(vec![]);
    state.repo_groups = vec![make_repo_group("project", vec![pane])];
    state.repo_groups[0].panes[0].1.repo_root = Some("/home/user/project".into());
    state.global.show_windows = true;
    state.other_windows.insert(
        "/home/user/project".into(),
        vec![OtherWindow {
            window_id: "@5".into(),
            window_index: 0,
            window_name: "nvim".into(),
            window_active: false,
            session_name: "main".into(),
            session_attached: true,
            attention: tmux_agent_sidebar::tmux::PaneAttention::None,
            pane_id: "%11".into(),
            pane_active: true,
            pane_pid: None,
            command: "nvim".into(),
            command_args: None,
            path: "/home/user/project".into(),
            git_info: PaneGitInfo {
                repo_root: Some("/home/user/project".into()),
                ..PaneGitInfo::default()
            },
            status: WindowStatus::Busy,
            pane_title: String::new(),
            flagged: false,
        }],
    );
    state.rebuild_row_targets();
    // Target order mirrors the render order: agent row first, window
    // rows after (same window index). The nvim row is target index 1.
    assert!(state.layout.pane_row_targets[1].is_window);
    state.global.selected_pane_row = 1;

    state.open_spawn_input_from_selection();

    assert!(
        state.is_spawn_input_open(),
        "n on a window row must open the spawn popup"
    );
    match &state.popup {
        tmux_agent_sidebar::state::PopupState::SpawnInput {
            target_repo,
            target_repo_root,
            target_session,
            ..
        } => {
            assert_eq!(target_repo, "project");
            assert_eq!(target_repo_root, "/home/user/project");
            assert_eq!(
                target_session, "main",
                "the spawn targets the window row's tmux session, not the sidebar's"
            );
        }
        other => panic!("expected SpawnInput popup, got {other:?}"),
    }
}
