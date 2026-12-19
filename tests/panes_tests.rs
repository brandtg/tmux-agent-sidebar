#[allow(dead_code, unused_imports)]
mod test_helpers;

use test_helpers::*;
use tmux_agent_sidebar::group::{PaneGitInfo, RepoGroup};
use tmux_agent_sidebar::state::{AppState, Focus};
use tmux_agent_sidebar::tmux::{AgentType, PaneInfo, PaneStatus, SessionInfo, WindowInfo};
use tmux_agent_sidebar::ui::colors::ColorTheme;
use tmux_agent_sidebar::ui::icons::StatusIcons;

// ─── Agents: auto-scroll behavior Tests ─────────────────────────────

#[test]
fn test_agents_auto_scroll_keeps_selected_visible() {
    // Create enough agents to overflow a small viewport
    let mut panes = Vec::new();
    for i in 0..10 {
        let mut pane = make_pane(AgentType::Claude, PaneStatus::Idle);
        pane.pane_id = format!("%{}", i);
        panes.push(pane);
    }

    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: panes.clone(),
        }],
    }]);
    state.repo_groups = vec![make_repo_group("project", panes)];
    state.focus_state.sidebar_focused = true;
    state.focus_state.focus = Focus::Panes;
    state.rebuild_row_targets();

    // Render with a small height. With the 2-row header, the first pane
    // still stays visible without needing to scroll.
    let _ = render_to_string(&mut state, 28, 5);
    assert_eq!(state.scrolls.panes.offset, 0, "initially at top");

    // Select last agent and re-render
    state.global.selected_pane_row = 9;
    let _ = render_to_string(&mut state, 28, 5);
    assert!(
        state.scrolls.panes.offset > 0,
        "should scroll down to show selected agent"
    );
}

#[test]
fn test_panes_scroll_offset_tracks_total_and_visible() {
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

    let _ = render_to_string(&mut state, 28, 26);
    // After rendering, panes_scroll.total_lines and panes_scroll.visible_height should be set
    assert!(
        state.scrolls.panes.total_lines > 0,
        "total lines should be populated"
    );
    assert!(
        state.scrolls.panes.visible_height > 0,
        "visible height should be populated"
    );
}

// ─── Agents: Codex agent color ──────────────────────────────────────

#[test]
fn snapshot_codex_agent_styled() {
    let theme = ColorTheme::default();
    assert_eq!(
        theme.agent_color(&AgentType::Codex),
        ratatui::style::Color::Indexed(141)
    );
}

// ─── Agents: Unknown agent type ─────────────────────────────────────

#[test]
fn snapshot_unknown_agent_styled() {
    let theme = ColorTheme::default();
    assert_eq!(
        theme.agent_color(&AgentType::Unknown),
        ratatui::style::Color::Indexed(244)
    );
}

// ─── Agents: running icon variants via render ───────────────────────

#[test]
fn test_running_icon_blink_off() {
    let pane = make_pane(AgentType::Claude, PaneStatus::Running);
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
    state.focus_state.sidebar_focused = false;
    state.spinner_frame = 0;

    insta::assert_snapshot!(render_to_string(&mut state, 28, 25), @"
    ☰                        ⓘ ▾
    ▾ project
    ┃ ● claude
    ");
}

#[test]
fn test_running_spinner_frame_advances() {
    let pane = make_pane(AgentType::Claude, PaneStatus::Running);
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
    state.focus_state.sidebar_focused = false;
    state.spinner_frame = 3;

    insta::assert_snapshot!(render_to_string(&mut state, 28, 25), @"
    ☰                        ⓘ ▾
    ▾ project
    ┃ ● claude
    ");
}

#[test]
fn test_waiting_icon() {
    let pane = make_pane(AgentType::Claude, PaneStatus::Waiting);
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
    state.focus_state.sidebar_focused = false;

    insta::assert_snapshot!(render_to_string(&mut state, 28, 25), @"
    ☰                        ⓘ ▾
    ▾ project
    ┃ ◐ claude
    ");
}

#[test]
fn test_error_icon() {
    let pane = make_pane(AgentType::Claude, PaneStatus::Error);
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
    state.focus_state.sidebar_focused = false;

    insta::assert_snapshot!(render_to_string(&mut state, 28, 25), @"
    ☰                        ⓘ ▾
    ▾ project
    ┃ ✕ claude
    ");
}

#[test]
fn test_unknown_status_icon() {
    let icons = StatusIcons::default();
    assert_eq!(icons.status_icon(&PaneStatus::Unknown), "·");
}

// ─── Agents: auto-scroll keeps selected pane visible ───────────────

#[test]
fn test_agents_auto_scroll_shows_last_selected_pane() {
    // When the last agent in a group is selected, the auto-scroll
    // should bring it into view (the selection marker must be visible).
    let mut panes = Vec::new();
    for i in 0..6 {
        let mut pane = make_pane(AgentType::Claude, PaneStatus::Idle);
        pane.pane_id = format!("%{}", i);
        panes.push(pane);
    }

    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: panes.clone(),
        }],
    }]);
    state.repo_groups = vec![make_repo_group("project", panes)];
    state.focus_state.sidebar_focused = true;
    state.focus_state.focus = Focus::Panes;
    state.rebuild_row_targets();

    // Select the last agent
    state.global.selected_pane_row = 5;
    // Use a tight height so the agent list area is small.
    let _ = render_to_string(&mut state, 28, 5);

    // Auto-scroll should have moved forward to keep the last-selected pane visible.
    assert!(
        state.scrolls.panes.offset > 0,
        "selecting the last agent should scroll the list"
    );
}

#[test]
fn test_agents_auto_scroll_up_shows_group_header() {
    // After scrolling down, selecting the first agent should scroll
    // back up enough to show the group header.
    let mut panes = Vec::new();
    for i in 0..8 {
        let mut pane = make_pane(AgentType::Claude, PaneStatus::Idle);
        pane.pane_id = format!("%{}", i);
        panes.push(pane);
    }

    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: panes.clone(),
        }],
    }]);
    state.repo_groups = vec![make_repo_group("project", panes)];
    state.focus_state.sidebar_focused = true;
    state.focus_state.focus = Focus::Panes;
    state.rebuild_row_targets();

    // Scroll to bottom
    state.global.selected_pane_row = 7;
    let _ = render_to_string(&mut state, 28, 5);
    assert!(state.scrolls.panes.offset > 0, "should have scrolled down");

    // Now select first agent and re-render
    state.global.selected_pane_row = 0;
    // The snapshot locks in that the `project` repo header is visible after
    // scrolling back up to the first agent.
    insta::assert_snapshot!(render_to_string(&mut state, 28, 5), @"
    ☰                        ⓘ ▾
    ▾ project
      ○ claude
        Waiting for prompt…
    ┃ ○ claude
    ");
}

// ─── Agents: window/pane switch preserves cursor and viewport ───────

#[test]
fn test_window_switch_preserves_cursor_and_viewport() {
    // A window/pane switch keeps the cursor and the viewport exactly
    // where the user left them: the offset is no longer parked at the
    // top on unfocused ticks, so refocus restores the view instead of
    // jumping down to the preserved cursor (audit 2026-11-16, "viewport
    // jumps when I tab back"). The cursor row is left alone — it is the
    // user's last selection, and the sidebar renders no highlight while
    // unfocused, so nothing animates while they work in the agent pane.
    let mut panes = Vec::new();
    for i in 0..8 {
        let mut pane = make_pane(AgentType::Claude, PaneStatus::Idle);
        pane.pane_id = format!("%{}", i);
        panes.push(pane);
    }

    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: panes.clone(),
        }],
    }]);
    state.repo_groups = vec![make_repo_group("project", panes)];
    state.focus_state.sidebar_focused = true;
    state.focus_state.focus = Focus::Panes;
    state.rebuild_row_targets();

    // Cursor adopted from another window; auto-scroll moves the list down.
    state.global.selected_pane_row = 7;
    let _ = render_to_string(&mut state, 28, 5);
    let offset_while_focused = state.scrolls.panes.offset;
    assert!(
        offset_while_focused > 0,
        "an adopted cursor should scroll the list"
    );

    // The user leaves the sidebar: nothing parks. The viewport and the
    // preserved cursor survive the trip — the unfocused render must not
    // drag the list anywhere (the highlight is focus-gated).
    state.focus_state.sidebar_focused = false;
    let _ = render_to_string(&mut state, 28, 5);
    assert_eq!(
        state.scrolls.panes.offset, offset_while_focused,
        "the viewport sticks while unfocused"
    );
    assert_eq!(
        state.global.selected_pane_row, 7,
        "the selection survives the trip"
    );

    // Back on the sidebar: the same agent is selected and the viewport
    // returns to where the user left it.
    state.focus_state.sidebar_focused = true;
    let _ = render_to_string(&mut state, 28, 5);
    assert_eq!(state.global.selected_pane_row, 7);
    assert_eq!(
        state.scrolls.panes.offset, offset_while_focused,
        "refocus restores the exact view"
    );
}

// ─── Agents: sidebar focus gain selects the tmux context ────────────

#[test]
fn test_focus_gain_selects_context_agent_and_scrolls_it_into_view() {
    // When the user jumps into the sidebar, `app::run` calls
    // `select_focused_context_row` on the sidebar_focused false→true
    // transition: the agent matching the pane the user came from is
    // selected instead of the top row, and the auto-scroll brings that
    // row into view.
    let mut panes = Vec::new();
    for i in 0..10 {
        let mut pane = make_pane(AgentType::Claude, PaneStatus::Idle);
        pane.pane_id = format!("%{}", i);
        panes.push(pane);
    }

    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: panes.clone(),
        }],
    }]);
    state.repo_groups = vec![make_repo_group("project", panes)];
    state.focus_state.focus = Focus::Panes;
    state.rebuild_row_targets();

    // The pane that held focus in this window just before the jump,
    // preserved across the focus-gain tick by `find_focused_pane_from`.
    state.focus_state.focused_pane_id = Some("%9".into());

    assert!(state.select_focused_context_row());
    assert_eq!(state.global.selected_pane_row, 9);

    let _ = render_to_string(&mut state, 28, 5);
    assert!(
        state.scrolls.panes.offset > 0,
        "the context agent should be scrolled into view"
    );
}

#[test]
fn test_empty_view_clamps_scroll_and_resets_cursor() {
    // A view with no matching agents (repo filter) must not keep a
    // stale offset (which renders blank) or a stale cursor (which the
    // next view would auto-scroll to).
    let mut panes = Vec::new();
    for i in 0..8 {
        let mut pane = make_pane(AgentType::Claude, PaneStatus::Idle);
        pane.pane_id = format!("%{}", i);
        panes.push(pane);
    }

    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: panes.clone(),
        }],
    }]);
    state.repo_groups = vec![make_repo_group("project", panes)];
    state.focus_state.sidebar_focused = true;
    state.focus_state.focus = Focus::Panes;
    state.rebuild_row_targets();

    state.global.selected_pane_row = 7;
    let _ = render_to_string(&mut state, 28, 5);
    assert!(
        state.scrolls.panes.offset > 0,
        "scrolled down in the full view"
    );

    // Empty the view via a search that matches no row field (a repo
    // filter for a nonexistent name would be reset by rebuild, not
    // left dangling).
    state.search.query = "no-such-agent".into();
    state.rebuild_row_targets();
    let _ = render_to_string(&mut state, 28, 5);

    assert_eq!(
        state.scrolls.panes.total_lines, 1,
        "only the empty-state line renders"
    );
    assert_eq!(
        state.scrolls.panes.offset, 0,
        "empty view must not keep a stale offset"
    );
    assert_eq!(
        state.global.selected_pane_row, 0,
        "empty view must reset the cursor"
    );
}

// ─── Repo popup rendering ───────────────────────────────────────────

#[test]
fn repo_popup_closes_instead_of_rendering_invisible_on_a_tiny_viewport() {
    // Audit 2026-11-19 B4: on a <=3-row sidebar the menu cannot fit; the
    // popup used to stay open-but-unrendered, silently eating every key
    // and letting Enter apply a filter change the user never saw. The
    // render pass now refuses it.
    let pane = make_pane(AgentType::Claude, PaneStatus::Idle);
    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "frontend".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![pane.clone()],
        }],
    }]);
    state.repo_groups = vec![make_repo_group("frontend", vec![pane])];
    state.rebuild_row_targets();
    state.popup = tmux_agent_sidebar::state::PopupState::Repo {
        scroll: 0,
        repo_start: 0,
        selected: 0,
        area: None,
    };

    let _ = render_to_string(&mut state, 40, 3);

    assert!(
        !state.is_repo_popup_open(),
        "an unrenderable popup must close instead of eating keys"
    );
}

#[test]
fn repo_popup_renders_repo_names_when_open() {
    let pane = make_pane(AgentType::Claude, PaneStatus::Idle);
    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "frontend".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![pane.clone()],
        }],
    }]);
    state.repo_groups = vec![
        make_repo_group("frontend", vec![pane.clone()]),
        make_repo_group("backend", vec![pane.clone()]),
    ];
    state.rebuild_row_targets();
    state.popup = tmux_agent_sidebar::state::PopupState::Repo {
        scroll: 0,
        repo_start: 0,
        selected: 0,
        area: None,
    };

    // The snapshot locks in that the popup lists the `All` entry plus both
    // repo names when opened.
    insta::assert_snapshot!(render_to_string(&mut state, 40, 30), @"
    ☰                                    ⓘ ▾
    ▾ frontend          ┌──────────────────┐
    ┃ ○ claude          │   Missing hooks  │
        Waiting for prom│     claude       │
                        │     - Stop       │
    ▾ backend           │                  │
    ┃ ○ claude          │ Repos            │
        Waiting for prom│ All              │
                        │ frontend         │
                        │ backend          │
                        │──────────────────│
                        │ Help             │
                        └──────────────────┘
    ");
    // The popup area is required for click hit-testing and is non-visual
    // state, so it stays as a direct assertion.
    assert!(
        state.repo_popup_area().is_some(),
        "render should populate repo popup area for hit-testing"
    );
}

// The Connections section of the open menu: every client attached to
// this tmux server gets a row, mobile (phone-width) clients read in the
// warning hue and carry the `mobile` tag, and the section header carries
// the detach-all-mobile action while any are attached.
#[test]
fn repo_popup_renders_connections_section_when_open() {
    let pane = make_pane(AgentType::Claude, PaneStatus::Idle);
    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "frontend".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![pane.clone()],
        }],
    }]);
    state.repo_groups = vec![
        make_repo_group("frontend", vec![pane.clone()]),
        make_repo_group("backend", vec![pane.clone()]),
    ];
    state.rebuild_row_targets();
    state.clients = vec![
        tmux_agent_sidebar::tmux::ClientInfo {
            tty: "/dev/pts/35".into(),
            width: 60,
            height: 20,
            session: "main".into(),
            termname: "xterm-256color".into(),
            control_mode: false,
        },
        tmux_agent_sidebar::tmux::ClientInfo {
            tty: "/dev/pts/1".into(),
            width: 200,
            height: 50,
            session: "main".into(),
            termname: "foot-extra".into(),
            control_mode: false,
        },
    ];
    state.popup = tmux_agent_sidebar::state::PopupState::Repo {
        scroll: 0,
        repo_start: 0,
        selected: 0,
        area: None,
    };

    // The snapshot locks in the section's placement (between the notices
    // and the repo list), the mobile tag, and the detach slots.
    insta::assert_snapshot!(render_to_string(&mut state, 64, 30), @"
    ☰                                                          ⚠ ⓘ ▾
    ▾ f┌───────────────────────────────────────────────────────────┐
    ┃ ○│   Missing hooks                                           │
       │     claude                                                │
       │     - Stop                                                │
    ▾ b│                                                           │
    ┃ ○│   Connections (2)                          [detach mobile]│
       │     /dev/pts/35 · main · 60x20 · mobile           [detach]│
       │     /dev/pts/1 · main · 200x50                    [detach]│
       │ Repos                                                     │
       │ All                                                       │
       │ frontend                                                  │
       │ backend                                                   │
       │───────────────────────────────────────────────────────────│
       │ Help                                                      │
       └───────────────────────────────────────────────────────────┘
    ");
    // The detach click targets are hit-test geometry — non-visual state,
    // so they stay as a direct assertion.
    assert_eq!(
        state.layout.connection_targets.len(),
        3,
        "detach-all-mobile + one [detach] per client"
    );
    assert!(state.layout.connection_targets[0].tty.is_none());
    assert_eq!(
        state.layout.connection_targets[1].tty.as_deref(),
        Some("/dev/pts/35")
    );
}

#[test]
fn repo_popup_highlights_selected_entry_with_background() {
    let pane = make_pane(AgentType::Claude, PaneStatus::Idle);
    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "frontend".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![pane.clone()],
        }],
    }]);
    state.repo_groups = vec![
        make_repo_group("frontend", vec![pane.clone()]),
        make_repo_group("backend", vec![pane.clone()]),
    ];
    state.rebuild_row_targets();
    state.focus_state.sidebar_focused = false; // surface raw colors instead of REVERSED
    state.popup = tmux_agent_sidebar::state::PopupState::Repo {
        scroll: 0,
        repo_start: 0,
        selected: 2, // "backend" (0=All, 1=frontend, 2=backend)
        area: None,
    };

    // Styled snapshot locks in that the `backend` row carries the selection
    // background (bg:239) on each cell of the entry.
    insta::assert_snapshot!(render_to_styled_string(&mut state, 40, 30), @"
    ☰[fg:252]                                    ⓘ[fg:221] ▾[fg:255]
    ▾[fg:153] [fg:153]f[fg:153]r[fg:153]o[fg:153]n[fg:153]t[fg:153]e[fg:153]n[fg:153]d[fg:153]          ┌[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]┐[fg:153]
    ┃[fg:153] ○[fg:110] [fg:173]c[fg:173]l[fg:173]a[fg:173]u[fg:173]d[fg:173]e[fg:173]          │[fg:153] [fg:153] [fg:153] [fg:153]M[fg:153]i[fg:153]s[fg:153]s[fg:153]i[fg:153]n[fg:153]g[fg:153] [fg:153]h[fg:153]o[fg:153]o[fg:153]k[fg:153]s[fg:153] [fg:153] [fg:153]│[fg:153]
       [fg:244] [fg:244]W[fg:244]a[fg:244]i[fg:244]t[fg:244]i[fg:244]n[fg:244]g[fg:244] [fg:244]f[fg:244]o[fg:244]r[fg:244] [fg:244]p[fg:244]r[fg:244]o[fg:244]m[fg:244]│[fg:153] [fg:153,bold] [fg:153,bold] [fg:153,bold] [fg:153,bold] [fg:153,bold]c[fg:153,bold]l[fg:153,bold]a[fg:153,bold]u[fg:153,bold]d[fg:153,bold]e[fg:153,bold] [fg:153,bold] [fg:153,bold] [fg:153,bold] [fg:153,bold] [fg:153,bold] [fg:153,bold] [fg:153,bold]│[fg:153]
                        │[fg:153] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252]-[fg:252] [fg:252]S[fg:252]t[fg:252]o[fg:252]p[fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252]│[fg:153]
    ▾[fg:153] [fg:153]b[fg:153]a[fg:153]c[fg:153]k[fg:153]e[fg:153]n[fg:153]d[fg:153]           │[fg:153]                  │[fg:153]
    ┃[fg:153] ○[fg:110] [fg:173]c[fg:173]l[fg:173]a[fg:173]u[fg:173]d[fg:173]e[fg:173]          │[fg:153] [fg:153]R[fg:153]e[fg:153]p[fg:153]o[fg:153]s[fg:153]            │[fg:153]
       [fg:244] [fg:244]W[fg:244]a[fg:244]i[fg:244]t[fg:244]i[fg:244]n[fg:244]g[fg:244] [fg:244]f[fg:244]o[fg:244]r[fg:244] [fg:244]p[fg:244]r[fg:244]o[fg:244]m[fg:244]│[fg:153] [fg:255]A[fg:255]l[fg:255]l[fg:255] [fg:255] [fg:255] [fg:255] [fg:255] [fg:255] [fg:255] [fg:255] [fg:255] [fg:255] [fg:255] [fg:255] [fg:255] [fg:255] [fg:255]│[fg:153]
                        │[fg:153] [fg:252]f[fg:252]r[fg:252]o[fg:252]n[fg:252]t[fg:252]e[fg:252]n[fg:252]d[fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252]│[fg:153]
                        │[fg:153] [fg:255,bg:239]b[fg:255,bg:239]a[fg:255,bg:239]c[fg:255,bg:239]k[fg:255,bg:239]e[fg:255,bg:239]n[fg:255,bg:239]d[fg:255,bg:239] [fg:255,bg:239] [fg:255,bg:239] [fg:255,bg:239] [fg:255,bg:239] [fg:255,bg:239] [fg:255,bg:239] [fg:255,bg:239] [fg:255,bg:239] [fg:255,bg:239] [fg:255,bg:239]│[fg:153]
                        │[fg:153]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]─[fg:240]│[fg:153]
                        │[fg:153] [fg:252]H[fg:252]e[fg:252]l[fg:252]p[fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252] [fg:252]│[fg:153]
                        └[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]─[fg:153]┘[fg:153]
    ");
}

// ─── Repo popup scrolling (audit 2026-11-25 M-UI-3) ─────────────────

fn repo_popup_scroll_state() -> tmux_agent_sidebar::state::AppState {
    let pane = make_pane(AgentType::Claude, PaneStatus::Idle);
    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "work".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![pane.clone()],
        }],
    }]);
    state.repo_groups = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel",
    ]
    .iter()
    .map(|name| make_repo_group(name, vec![pane.clone()]))
    .collect();
    state.rebuild_row_targets();
    state.popup = tmux_agent_sidebar::state::PopupState::Repo {
        scroll: 0,
        selected: 0,
        area: None,
        repo_start: 0,
    };
    state
}

#[test]
fn repo_popup_scrolls_with_an_n_more_indicator_when_the_list_overflows() {
    // A short sidebar clamps the popup; the last row becomes the
    // `N more ↓` indicator instead of silently hiding the tail, and
    // j/k can still reach every repo.
    let mut state = repo_popup_scroll_state();

    insta::assert_snapshot!(render_to_string(&mut state, 40, 12), @"
    ☰                                    ⓘ ▾
    ▾ alpha             ┌──────────────────┐
    ┃ ○ claude          │   Missing hooks  │
        Waiting for prom│     claude       │
                        │     - Stop       │
    ▾ bravo             │                  │
    ┃ ○ claude          │ Repos            │
        Waiting for prom│ All              │
                        │ 8 more ↓         │
    ▾ charlie           │──────────────────│
    ┃ ○ claude          │ Help             │
        Waiting for prom└──────────────────┘
    ");
    // The renderer wrote the geometry back for click hit-testing.
    assert_eq!(state.repo_popup_scroll(), 0);
}

#[test]
fn repo_popup_scrolls_to_keep_the_selection_visible() {
    // Opening the popup on a filtered repo deep in the list (or navving
    // down to the tail) must land with the selection inside the window.
    let mut state = repo_popup_scroll_state();
    state.set_repo_popup_selected(8); // "hotel", past the window

    insta::assert_snapshot!(render_to_string(&mut state, 40, 12), @"
    ☰                                    ⓘ ▾
    ▾ alpha             ┌──────────────────┐
    ┃ ○ claude          │   Missing hooks  │
        Waiting for prom│     claude       │
                        │     - Stop       │
    ▾ bravo             │                  │
    ┃ ○ claude          │ Repos            │
        Waiting for prom│ hotel            │
                        │ ↑8               │
    ▾ charlie           │──────────────────│
    ┃ ○ claude          │ Help             │
        Waiting for prom└──────────────────┘
    ");
    assert_eq!(
        state.repo_popup_scroll(),
        8,
        "the window moved so the selection renders (the footer's two \
         rows come off the list window)"
    );
}

// ─── Agents: compact mode ───────────────────────────────────────────

#[test]
fn snapshot_compact_mode_renders_one_line_per_pane() {
    // Compact mode collapses each pane to a single row: status icon,
    // session title, badges, elapsed.
    let mut running = make_pane(AgentType::Claude, PaneStatus::Running);
    running.pane_id = "%1".into();
    running.session_name = "fix-api".into();
    running.started_at = Some(FIXED_NOW - 65);

    let mut idle = make_pane(AgentType::Codex, PaneStatus::Idle);
    idle.pane_id = "%2".into();
    idle.session_name = "docs".into();
    idle.subagents = vec!["Explore".into(), "Plan".into()];

    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![running.clone(), idle.clone()],
        }],
    }]);
    state.repo_groups = vec![make_repo_group("project", vec![running, idle])];
    state.rebuild_row_targets();
    state.focus_state.sidebar_focused = false;
    state.global.compact = true;

    insta::assert_snapshot!(render_to_string(&mut state, 28, 14), @"
    ☰                        ⓘ ▾
    ▾ project
    ┃ ● fix-api             1m5s
      ○ docs +2
    ");
}

#[test]
fn snapshot_compact_mode_multiple_repo_groups() {
    let mut a = make_pane(AgentType::Claude, PaneStatus::Running);
    a.pane_id = "%1".into();
    a.session_name = "alpha".into();
    let mut b = make_pane(AgentType::Codex, PaneStatus::Running);
    b.pane_id = "%2".into();
    b.session_name = "beta".into();

    let mut state = make_state(vec![SessionInfo {
        session_name: "main".into(),
        windows: vec![WindowInfo {
            window_id: "@1".into(),
            window_name: "project".into(),
            window_active: true,
            auto_rename: false,
            panes: vec![a.clone(), b.clone()],
        }],
    }]);
    state.repo_groups = vec![
        make_repo_group("frontend", vec![a]),
        make_repo_group("backend", vec![b]),
    ];
    state.rebuild_row_targets();
    state.focus_state.sidebar_focused = false;
    state.global.compact = true;

    insta::assert_snapshot!(render_to_string(&mut state, 28, 14), @"
    ☰                        ⓘ ▾
    ▾ frontend
    ┃ ● alpha
    ▾ backend
      ● beta
    ");
}

#[test]
fn snapshot_compact_mode_spawned_worktree_remove_marker() {
    // Sidebar-spawned worktrees keep the trailing `×` remove affordance
    // in compact mode, pinned to the rightmost column.
    let mut pane = make_pane(AgentType::Claude, PaneStatus::Running);
    pane.pane_id = "%1".into();
    pane.session_name = "fix-api".into();
    pane.sidebar_spawned = true;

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
    state.repo_groups = vec![RepoGroup {
        name: "project".into(),
        has_focus: true,
        panes: vec![(
            pane,
            PaneGitInfo {
                repo_root: Some("/home/user/project".into()),
                branch: Some("agent/fix-api".into()),
                is_worktree: true,
                ..Default::default()
            },
        )],
    }];
    state.rebuild_row_targets();
    state.focus_state.sidebar_focused = false;
    state.global.compact = true;

    insta::assert_snapshot!(render_to_string(&mut state, 28, 14), @"
    ☰                        ⓘ ▾
    ▾ project                  +
    ┃ ● fix-api + agent/fix-a… ×
    ");
}

// ─── Search ─────────────────────────────────────────────────────────

fn search_pane(id: &str, agent: AgentType, tmux_session: &str, session_name: &str) -> PaneInfo {
    let mut pane = make_pane(agent, PaneStatus::Idle);
    pane.pane_id = id.into();
    pane.tmux_session = tmux_session.into();
    pane.session_name = session_name.into();
    pane
}

fn search_state() -> AppState {
    let mut state = make_state(vec![]);
    state.repo_groups = vec![
        make_repo_group(
            "backend",
            vec![
                search_pane("%1", AgentType::Claude, "work", "claude-api"),
                search_pane("%2", AgentType::Codex, "work", "codex-ui"),
            ],
        ),
        make_repo_group(
            "frontend",
            vec![search_pane("%3", AgentType::Claude, "web", "frontend")],
        ),
    ];
    state.rebuild_row_targets();
    state
}

#[test]
fn snapshot_search_bar_filters_list_but_keeps_group() {
    let mut state = search_state();
    state.search.query = "codex".into();
    state.search.active = true;
    state.rebuild_row_targets();

    insta::assert_snapshot!(render_to_string(&mut state, 40, 20), @"
    ☰  /codex█                           ⓘ ▾
    ▾ backend
      ○ codex-ui
        Waiting for prompt…
    ");
}

#[test]
fn snapshot_collapsed_group_renders_header_only() {
    let mut state = search_state();
    state.global.collapsed_groups.insert("backend".into());
    state.rebuild_row_targets();

    insta::assert_snapshot!(render_to_string(&mut state, 40, 20), @"
    ☰                                    ⓘ ▾
    ▸ backend (2 panes)
    ▾ frontend
      ○ frontend
        Waiting for prompt…
    ");
}

#[test]
fn snapshot_collapsed_group_badge_colors_status_segments() {
    // The fold summary reuses the row palette: the pane count is muted,
    // waiting gold, error red — so a collapsed group still signals
    // "come look" without expanding it.
    let mut waiting = make_pane(AgentType::Claude, PaneStatus::Waiting);
    waiting.pane_id = "%1".into();
    let mut error = make_pane(AgentType::Codex, PaneStatus::Error);
    error.pane_id = "%2".into();
    let mut state = make_state(vec![]);
    state.repo_groups = vec![make_repo_group("backend", vec![waiting, error])];
    state.global.collapsed_groups.insert("backend".into());
    state.rebuild_row_targets();

    insta::assert_snapshot!(render_to_styled_string(&mut state, 40, 20), @"
    ☰[fg:252]                                    ⓘ[fg:221] ▾[fg:252]
    ▸[fg:153,bg:239] [fg:153,bg:239]b[fg:153,bg:239]a[fg:153,bg:239]c[fg:153,bg:239]k[fg:153,bg:239]e[fg:153,bg:239]…[fg:153,bg:239] [fg:252,bg:239]([fg:252,bg:239]2[fg:252,bg:239] [fg:252,bg:239]p[fg:252,bg:239]a[fg:252,bg:239]n[fg:252,bg:239]e[fg:252,bg:239]s[fg:252,bg:239])[fg:252,bg:239] [fg:221,bg:239]·[fg:221,bg:239] [fg:221,bg:239]1[fg:221,bg:239] [fg:221,bg:239]w[fg:221,bg:239]a[fg:221,bg:239]i[fg:221,bg:239]t[fg:221,bg:239]i[fg:221,bg:239]n[fg:221,bg:239]g[fg:221,bg:239] [fg:167,bg:239]·[fg:167,bg:239] [fg:167,bg:239]1[fg:167,bg:239] [fg:167,bg:239]e[fg:167,bg:239]r[fg:167,bg:239]r[fg:167,bg:239]o[fg:167,bg:239]r[fg:167,bg:239]
    ");
}

#[test]
fn snapshot_search_no_matches_empty_state() {
    let mut state = search_state();
    state.search.query = "zzz".into();
    state.search.active = false;
    state.rebuild_row_targets();

    insta::assert_snapshot!(render_to_string(&mut state, 40, 20), @"
    ☰  /zzz                              ⓘ ▾
      no matches for zzz
    ");
}

// ─── Spawn modal snapshots ──────────────────────────────────────────

#[test]
fn snapshot_spawn_modal_folder_kind_hides_name_field() {
    // Default kind is the folder spawn: MODE first, then AGENT, and no
    // NAME row — the modal is one section shorter than the worktree one.
    let mut state = make_state(vec![]);
    state.open_spawn_input_for_repo(
        "project".into(),
        "/home/u/project".into(),
        "sess".into(),
        None,
        String::new(),
        false,
    );
    state.focus_state.sidebar_focused = false;

    insta::assert_snapshot!(render_to_string(&mut state, 40, 25), @"
    ☰                                    ⓘ ▾
        ╭ Spawn agent ─────────────────╮
        │ REPO                         │
        │ project                      │
        │ MODE                         │
        │ default                      │
        │ AGENT                        │
        │ claude                       │
        │ [ Spawn ]  [ Cancel ]        │
        ╰──────────────────────────────╯
    ");
}

#[test]
fn snapshot_spawn_modal_worktree_kind_shows_name_field() {
    // Worktree kind adds the NAME row (last, per MODE → AGENT → NAME)
    // with a text cursor while it has focus.
    let mut state = make_state(vec![]);
    state.open_spawn_input_for_repo(
        "project".into(),
        "/home/u/project".into(),
        "sess".into(),
        None,
        String::new(),
        false,
    );
    if let tmux_agent_sidebar::state::PopupState::SpawnInput {
        kind_idx, field, ..
    } = &mut state.popup
    {
        *kind_idx = 1;
        *field = tmux_agent_sidebar::state::SpawnField::Name;
    }
    state.focus_state.sidebar_focused = false;

    insta::assert_snapshot!(render_to_string(&mut state, 40, 25), @"
    ☰                                    ⓘ ▾
        ╭ Spawn agent ─────────────────╮
        │ REPO                         │
        │ project                      │
        │ MODE                         │
        │ worktree                     │
        │ AGENT                        │
        │ claude                       │
        │ NAME                         │
        │ █                            │
        │ [ Spawn ]  [ Cancel ]        │
        ╰──────────────────────────────╯
    ");
}

#[test]
fn snapshot_spawn_modal_compact_folder_kind() {
    // Compact layout (short terminal): MODE / AGENT rows only.
    let mut state = make_state(vec![]);
    state.open_spawn_input_for_repo(
        "project".into(),
        "/home/u/project".into(),
        "sess".into(),
        None,
        String::new(),
        false,
    );
    state.focus_state.sidebar_focused = false;

    insta::assert_snapshot!(render_to_string(&mut state, 40, 10), @"
    ☰                                    ⓘ ▾
        ╭ Spawn agent ─────────────────╮
        │ project                      │
        │ default                      │
        │ claude                       │
        │ [ Spawn ]  [ Cancel ]        │
        ╰──────────────────────────────╯
    ");
}

// ─── Remove confirm snapshots ───────────────────────────────────────

#[test]
fn snapshot_remove_confirm_folder_spawn_offers_window_close_only() {
    // Folder spawns have no worktree/branch: no [c] row, and the
    // warning block spells out that only the window closes.
    let mut state = make_state(vec![]);
    state.popup = tmux_agent_sidebar::state::PopupState::RemoveConfirm {
        pane_id: "%1".into(),
        label: "project".into(),
        has_worktree: false,
        warning: vec!["Closes the window;".into(), "no worktree or branch".into()],
        error: None,
        working: None,
        area: None,
    };
    state.focus_state.sidebar_focused = false;

    insta::assert_snapshot!(render_to_string(&mut state, 40, 25), @"
    ☰                                    ⓘ ▾
          ╭ project ─────────────────╮
          │[y] close window          │
          │[n] cancel                │
          │Closes the window;        │
          │no worktree or branch     │
          ╰──────────────────────────╯
    ");
}

#[test]
fn snapshot_remove_confirm_worktree_spawn_keeps_three_options() {
    // Worktree spawns keep the full y/c/n dialog with the consequence
    // block between the options and the title.
    let mut state = make_state(vec![]);
    state.popup = tmux_agent_sidebar::state::PopupState::RemoveConfirm {
        pane_id: "%1".into(),
        label: "add-login-form".into(),
        has_worktree: true,
        warning: vec![
            "Deletes uncommitted".into(),
            "changes, untracked files".into(),
        ],
        error: None,
        working: None,
        area: None,
    };
    state.focus_state.sidebar_focused = false;

    insta::assert_snapshot!(render_to_string(&mut state, 40, 25), @"
    ☰                                    ⓘ ▾
          ╭ add-login-form ──────────╮
          │[y] remove worktree       │
          │[c] close window only     │
          │[n] cancel                │
          │Deletes uncommitted       │
          │changes, untracked files  │
          ╰──────────────────────────╯
    ");
}

// ─── Mobile-client detach confirm snapshots ──────────────────────────

#[test]
fn snapshot_detach_confirm_dialog_asks_before_detaching() {
    // The header's `⚠` warning click opens this dialog instead of
    // detaching outright: the question names the pinned clients, the
    // option rows carry the y/n parity, and the trailing line spells
    // out the reassurance — a detached client's session keeps running.
    let mut state = make_state(vec![]);
    state.popup = tmux_agent_sidebar::state::PopupState::ClientDetachConfirm {
        ttys: vec!["/dev/pts/35".into()],
        area: None,
    };
    state.focus_state.sidebar_focused = false;

    insta::assert_snapshot!(render_to_string(&mut state, 40, 25), @"
    ☰                                    ⓘ ▾
            ╭ other clients ───────────────╮
            │Disconnect 1 mobile client?   │
            │[y] detach                    │
            │[n] cancel                    │
            │Sessions keep running.        │
            ╰──────────────────────────────╯
    ");
}

#[test]
fn snapshot_manual_and_project_todos_stack_with_divider() {
    // The whole point of the feature: the managed list on top, the
    // project's checklist file below it, each behind its own `─` rule,
    // pinned to the bottom under the agent list.
    let mut pane = make_pane(AgentType::Claude, PaneStatus::Idle);
    pane.pane_id = "%1".into();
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
    state.focus_state.sidebar_focused = true;
    state.focus_state.focus = Focus::Panes;
    state.rebuild_row_targets();

    use tmux_agent_sidebar::project_todo::ProjectTodoItem;
    use tmux_agent_sidebar::todo::TodoItem;
    state.todos.visible = true;
    state.todos.lists = vec![tmux_agent_sidebar::todo::TodoList {
        name: tmux_agent_sidebar::todo::DEFAULT_LIST_NAME.into(),
        named: false,
        items: vec![
            TodoItem {
                text: "buy milk".into(),
                done: false,
            },
            TodoItem {
                text: "shipped".into(),
                done: true,
            },
        ],
    }];
    state.global.project_todos_visible = true;
    state.project_todos.visible = true;
    state.project_todos.path = Some(std::path::PathBuf::from("/home/user/project/todos.md"));
    state.project_todos.items = vec![
        ProjectTodoItem {
            text: "wire exporter".into(),
            done: false,
            line: 1,
            raw: "- [ ] wire exporter".into(),
        },
        ProjectTodoItem {
            text: "done item".into(),
            done: true,
            line: 2,
            raw: "- [x] done item".into(),
        },
    ];

    insta::assert_snapshot!(render_to_string(&mut state, 28, 14), @"
    ☰                        ⓘ ▾
    ▾ project
    ┃ ○ claude
        Waiting for prompt…
    ─ □ todos.md · 1/2──────────
    [ ] wire exporter
    [✓] done item
    ─ □ todos · default · 1/2───
    [ ] buy milk
    [✓] shipped
    ");
}
