//! Same isolation rules as the other pipeline tests: the shared
//! scoped-server fixture (tests/support/scoped_server.rs), socket-explicit
//! calls, serial execution (`make test-ignored`). The smart-layout paths
//! need tmux 3.8+ (JSON layout trees); on older tmux the binary correctly
//! falls back to the stock command, so the tests asserting that geometry
//! skip via [`json_layouts_available`].

#[path = "support/scoped_server.rs"]
mod scoped_server;

use scoped_server::ScopedServer;
use std::process::Command;

impl ScopedServer {
    /// Wide window: above the popup threshold (default 100), so toggle
    /// takes the split-pane path. Two base panes, seeded with the
    /// options the toggle/layout paths probe.
    fn spawn_seeded() -> Self {
        let server = ScopedServer::spawn("layoutse2e", 160, 40, Some(&["sleep", "300"]));
        for (key, value) in [
            ("@sidebar_auto_create", "on"),
            ("@sidebar_width", "30"),
            ("@sidebar_position", "left"),
            ("@sidebar_popup_max_width", "100"),
        ] {
            server.tmux_ok(&["set", "-g", key, value]);
        }
        // A second base pane so the builtins have something to arrange.
        let out = server.tmux(&[
            "split-window",
            "-v",
            "-t",
            &server.pane,
            "-p",
            "50",
            "sleep",
            "300",
        ]);
        assert!(out.status.success(), "tmux split-window failed");
        server
    }

    /// `(pane_id, left, top, width, height)` for every pane in the
    /// window, in tmux's own listing order.
    fn geometry(&self) -> Vec<(String, u32, u32, u32, u32)> {
        self.tmux_ok(&[
            "list-panes",
            "-t",
            &self.window,
            "-F",
            "#{pane_id} #{pane_left} #{pane_top} #{pane_width} #{pane_height}",
        ])
        .lines()
        .map(|line| {
            let parts: Vec<&str> = line.split_whitespace().collect();
            (
                parts[0].to_string(),
                parts[1].parse().unwrap(),
                parts[2].parse().unwrap(),
                parts[3].parse().unwrap(),
                parts[4].parse().unwrap(),
            )
        })
        .collect()
    }

    fn sidebar_pane(&self) -> Option<String> {
        self.tmux_ok(&[
            "list-panes",
            "-t",
            &self.window,
            "-F",
            "#{pane_id}|#{@pane_role}",
        ])
        .lines()
        .find(|line| line.ends_with("|sidebar"))
        .map(|line| line.trim_end_matches("|sidebar").to_string())
    }

    fn window_option(&self, format: &str) -> String {
        self.tmux_ok(&["display-message", "-p", "-t", &self.window, format])
    }

    fn pane_geometry(&self, pane: &str) -> (u32, u32, u32, u32) {
        self.geometry()
            .into_iter()
            .find(|(id, ..)| id == pane)
            .map(|(_, l, t, w, h)| (l, t, w, h))
            .unwrap_or_else(|| panic!("pane {pane} not in window {:?}", self.window))
    }
}

fn run_layouts(args: &[&str]) -> i32 {
    let status = Command::new(env!("CARGO_BIN_EXE_tmux-agent-sidebar"))
        .args(args)
        .env(
            "TMUX_TMPDIR",
            std::env::var("TMUX_TMPDIR").unwrap_or_default(),
        )
        .status()
        .expect("run binary");
    status.code().unwrap_or(-1)
}

fn run_toggle(args: &[&str]) -> i32 {
    run_layouts(args)
}

/// Whether the local tmux parses JSON layout trees (`{"V":2,"L":...}`,
/// tmux 3.8+). Mirrors the binary's own gate (`version_supports_json_
/// layouts` in cli::layouts): on older tmux the sidebar-aware paths
/// fall back to the stock command, so tests asserting smart-path
/// geometry must skip.
fn json_layouts_available() -> bool {
    let output = Command::new("tmux").arg("-V").output().unwrap();
    let version = String::from_utf8_lossy(&output.stdout);
    let digits = version
        .trim()
        .trim_start_matches(|c: char| !c.is_ascii_digit());
    let mut parts = digits.split('.');
    let Some(major) = parts.next().and_then(|p| p.parse::<u32>().ok()) else {
        return false;
    };
    let minor: Option<u32> = parts.next().and_then(|p| {
        p.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .ok()
    });
    match minor {
        Some(minor) => major > 3 || (major == 3 && minor >= 8),
        None => major > 3,
    }
}

/// Skip guard for tests whose assertions only hold on tmux 3.8+: the
/// smart-layout paths fall back to the stock command on older tmux, so
/// the geometry those tests assert never materializes there. Call as
/// `if skip_without_json_layouts() { return; }` at the top of a test.
fn skip_without_json_layouts() -> bool {
    if json_layouts_available() {
        return false;
    }
    let version = Command::new("tmux").arg("-V").output().unwrap();
    eprintln!(
        "skipping: {} cannot parse JSON layout trees (sidebar-aware \
         layouts need tmux 3.8+; the binary falls back to the stock \
         command)",
        String::from_utf8_lossy(&version.stdout).trim()
    );
    true
}

/// Create the sidebar split via the auto-create path (`--create-only`),
/// mirroring what the after-new-window hook does.
fn create_sidebar(server: &ScopedServer) -> String {
    let pane_path = server.tmux_ok(&[
        "display-message",
        "-p",
        "-t",
        &server.pane,
        "#{pane_current_path}",
    ]);
    let code = run_toggle(&["toggle", "--create-only", &server.window, &pane_path]);
    assert_eq!(code, 0, "--create-only must exit 0");
    server
        .sidebar_pane()
        .expect("sidebar pane tagged @pane_role=sidebar")
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn layouts_even_vertical_keeps_the_sidebar_at_the_left_edge() {
    if skip_without_json_layouts() {
        return;
    }
    let server = ScopedServer::spawn_seeded();
    let sidebar = create_sidebar(&server);

    let code = run_layouts(&["layouts", "even-vertical", &server.window]);
    assert_eq!(code, 0, "layouts must exit 0");
    assert_eq!(
        server.window_option("#{@sidebar_layout_base}"),
        "even-vertical",
        "the applied builtin is recorded as the window's base"
    );

    // Sidebar pinned: left edge, configured width, full height.
    assert_eq!(server.pane_geometry(&sidebar), (0, 0, 30, 40));
    // The two base panes share the remaining 129 columns, stacked
    // evenly (spread(40, 2) = 20, 19) starting after the sidebar and
    // its border.
    let (l, _t, w, h) = server.pane_geometry(&server.pane);
    assert_eq!((l, w), (31, 129), "base pane column geometry");
    assert_eq!(h, 20, "first stacked pane height");
    let other = server
        .geometry()
        .iter()
        .map(|(id, ..)| id.clone())
        .find(|id| *id != server.pane && *id != sidebar)
        .expect("second base pane");
    let (l, t, w, h) = server.pane_geometry(&other);
    assert_eq!((l, t, w, h), (31, 21, 129, 19), "second stacked pane");
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn layouts_main_vertical_gives_the_main_pane_its_width_next_to_the_sidebar() {
    if skip_without_json_layouts() {
        return;
    }
    let server = ScopedServer::spawn_seeded();
    let sidebar = create_sidebar(&server);

    let code = run_layouts(&["layouts", "main-vertical", &server.window]);
    assert_eq!(code, 0);

    assert_eq!(server.pane_geometry(&sidebar), (0, 0, 30, 40));
    // Main pane (the window's first pane) at main-pane-width 80, the
    // other pane in the remaining strip.
    let (l, t, w, h) = server.pane_geometry(&server.pane);
    assert_eq!((l, t, w, h), (31, 0, 80, 40), "main pane geometry");
    let other = server
        .geometry()
        .iter()
        .map(|(id, ..)| id.clone())
        .find(|id| *id != server.pane && *id != sidebar)
        .expect("second base pane");
    assert_eq!(server.pane_geometry(&other), (112, 0, 48, 40));
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn maintain_width_replays_proportions_after_a_window_resize() {
    if skip_without_json_layouts() {
        return;
    }
    let server = ScopedServer::spawn_seeded();
    let sidebar = create_sidebar(&server);

    // Snapshot the even arrangement (first maintain-width run records
    // the live layout), then carve a non-uniform split: top pane 24
    // rows, bottom 15. The second run adopts it as the baseline
    // (constant-size layout change).
    let code = run_toggle(&["maintain-width", &server.window]);
    assert_eq!(code, 0);
    let out = server.tmux(&["resize-pane", "-t", &server.pane, "-y", "24"]);
    assert!(out.status.success(), "tmux resize-pane failed");
    let code = run_toggle(&["maintain-width", &server.window]);
    assert_eq!(code, 0);
    assert_eq!(server.pane_geometry(&server.pane), (31, 0, 129, 24));

    // Resize the window the way `window-size latest` does on a session
    // switch into a stale-sized window. tmux's redistribution drifts
    // every pane (the sidebar grabs a share of the delta), so the
    // sidebar is no longer at its configured width.
    let out = server.tmux(&["resize-window", "-t", &server.window, "-x", "253"]);
    assert!(out.status.success(), "tmux resize-window failed");
    assert_ne!(
        server.pane_geometry(&sidebar).2,
        30,
        "precondition: tmux's redistribution moved the sidebar"
    );

    // The replay restores the recorded proportions: sidebar pinned at
    // 30 columns, the base subtree takes the freed 222, and the carved
    // 24/15 height split survives exactly.
    let code = run_toggle(&["maintain-width", &server.window]);
    assert_eq!(code, 0);
    assert_eq!(
        server.pane_geometry(&sidebar),
        (0, 0, 30, 40),
        "sidebar pinned at its configured width"
    );
    assert_eq!(
        server.pane_geometry(&server.pane),
        (31, 0, 222, 24),
        "top pane keeps its carved height and the freed width"
    );
    let other = server
        .geometry()
        .iter()
        .map(|(id, ..)| id.clone())
        .find(|id| *id != server.pane && *id != sidebar)
        .expect("second base pane");
    assert_eq!(
        server.pane_geometry(&other),
        (31, 25, 222, 15),
        "bottom pane keeps its carved height"
    );

    // Idempotent: the hook re-fires after the replay's own
    // select-layout and must not move anything.
    let code = run_toggle(&["maintain-width", &server.window]);
    assert_eq!(code, 0);
    assert_eq!(server.pane_geometry(&sidebar), (0, 0, 30, 40));
    assert_eq!(server.pane_geometry(&server.pane), (31, 0, 222, 24));
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn maintain_width_adopts_constant_size_changes_and_never_fights_them() {
    if skip_without_json_layouts() {
        return;
    }
    let server = ScopedServer::spawn_seeded();
    let sidebar = create_sidebar(&server);
    let code = run_toggle(&["maintain-width", &server.window]);
    assert_eq!(code, 0);

    // A manual sidebar widening is a constant-size layout change: the
    // replay must adopt it as the new baseline, not revert it.
    let out = server.tmux(&["resize-pane", "-t", &sidebar, "-x", "50"]);
    assert!(out.status.success(), "tmux resize-pane failed");
    let code = run_toggle(&["maintain-width", &server.window]);
    assert_eq!(code, 0);
    assert_eq!(
        server.pane_geometry(&sidebar),
        (0, 0, 50, 40),
        "manual sidebar resize is respected at constant size"
    );

    // A later window resize replays from the widened baseline: the
    // sidebar is pinned back to its configured width (that policy is
    // unchanged), and the base panes keep their proportions.
    let out = server.tmux(&["resize-window", "-t", &server.window, "-x", "253"]);
    assert!(out.status.success(), "tmux resize-window failed");
    let code = run_toggle(&["maintain-width", &server.window]);
    assert_eq!(code, 0);
    assert_eq!(server.pane_geometry(&sidebar), (0, 0, 30, 40));
    // The base subtree takes the freed 222 columns; the stacked split
    // is preserved exactly (the fixture's -p 50 split gave the new
    // bottom pane 20 rows, so the original top pane keeps 19).
    let (l, _t, w, h) = server.pane_geometry(&server.pane);
    assert_eq!((l, w), (31, 222));
    assert_eq!(h, 19);
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn maintain_width_self_heals_when_panes_change_then_replays() {
    if skip_without_json_layouts() {
        return;
    }
    let server = ScopedServer::spawn_seeded();
    let sidebar = create_sidebar(&server);
    let code = run_toggle(&["maintain-width", &server.window]);
    assert_eq!(code, 0);

    // A new base pane after the snapshot: the recorded arrangement no
    // longer describes the window. A resize must NOT force the stale
    // three-pane tree onto four panes.
    let out = server.tmux(&[
        "split-window",
        "-v",
        "-p",
        "50",
        "-t",
        &server.pane,
        "sleep",
        "300",
    ]);
    assert!(out.status.success(), "tmux split-window failed");
    let out = server.tmux(&["resize-window", "-t", &server.window, "-x", "253"]);
    assert!(out.status.success(), "tmux resize-window failed");
    let code = run_toggle(&["maintain-width", &server.window]);
    assert_eq!(code, 0);
    assert_ne!(
        server.pane_geometry(&sidebar).2,
        30,
        "a stale pane set must not be replayed"
    );

    // The skipped replay baselined the drifted four-pane layout; a
    // further resize now replays proportionally with the sidebar
    // pinned and all four panes tiled edge to edge.
    let out = server.tmux(&["resize-window", "-t", &server.window, "-x", "200"]);
    assert!(out.status.success(), "tmux resize-window failed");
    let code = run_toggle(&["maintain-width", &server.window]);
    assert_eq!(code, 0);
    assert_eq!(server.pane_geometry(&sidebar), (0, 0, 30, 40));
    let base: Vec<(u32, u32, u32, u32)> = server
        .geometry()
        .iter()
        .filter(|(id, ..)| *id != sidebar)
        .map(|(_, l, t, w, h)| (*l, *t, *w, *h))
        .collect();
    assert_eq!(base.len(), 3, "three base panes");
    for (l, _t, w, _h) in &base {
        assert_eq!(*l, 31, "no dead columns between sidebar and base panes");
        assert_eq!(*w, 169, "base subtree fills the freed width");
    }
    let height_sum: u32 = base.iter().map(|(_, _, _, h)| h).sum();
    assert_eq!(height_sum + 2, 40, "stacked base panes tile the height");
}

/// Regression: a recorded M-1-shape builtin base must not be forced back
/// over the panes when the sidebar closes. The close path preserves the
/// arrangement the user currently has: dropping the sidebar rescales the
/// surviving panes proportionally (90:38 at 129 cols → 112:47 at 159),
/// never rewriting them to the base's equal columns (80/79).
#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn closing_the_sidebar_preserves_the_current_layout_over_a_recorded_base() {
    if skip_without_json_layouts() {
        return;
    }
    let server = ScopedServer::spawn_seeded();
    create_sidebar(&server);

    // The user applies the sidebar-aware even-horizontal builtin
    // (prefix+M-1): the two base panes go equal columns and the builtin
    // is recorded as the window's `@sidebar_layout_base`.
    let code = run_layouts(&["layouts", "even-horizontal", &server.window]);
    assert_eq!(code, 0);
    assert_eq!(
        server.window_option("#{@sidebar_layout_base}"),
        "even-horizontal"
    );

    // While the sidebar stays open they resize the panes into their own
    // unequal arrangement.
    let out = server.tmux(&["resize-pane", "-t", &server.pane, "-x", "90"]);
    assert!(out.status.success(), "tmux resize-pane failed");
    let main_w = server
        .geometry()
        .into_iter()
        .find(|(id, ..)| id == &server.pane)
        .map(|(_, _, _, w, _)| w)
        .expect("main pane");
    assert_eq!(main_w, 90, "fixture: main pane resized to 90 cols");

    let pane_path = server.tmux_ok(&[
        "display-message",
        "-p",
        "-t",
        &server.pane,
        "#{pane_current_path}",
    ]);
    let code = run_toggle(&["toggle", &server.window, &pane_path, "200"]);
    assert_eq!(code, 0, "toggle close must exit 0");
    assert!(server.sidebar_pane().is_none(), "sidebar gone");

    // The 90:38 split is rescaled to the full window: spread(159, 90/38)
    // → 112/47. The old close path replayed the recorded base instead,
    // snapping the panes back to equal 80/79 columns.
    let (l, t, w, h) = server.pane_geometry(&server.pane);
    assert_eq!((l, t, w, h), (0, 0, 112, 40), "first pane keeps its share");
    let other = server
        .geometry()
        .iter()
        .map(|(id, ..)| id.clone())
        .find(|id| *id != server.pane)
        .expect("second base pane");
    assert_eq!(
        server.pane_geometry(&other),
        (113, 0, 47, 40),
        "second pane keeps its share"
    );
}

/// Close → reopen → close keeps the user's proportions: the reopened
/// sidebar is split off the edge without forcing a builtin layout, and
/// the next close reclaims its columns proportionally again.
#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn closing_and_reopening_the_sidebar_preserves_pane_proportions() {
    if skip_without_json_layouts() {
        return;
    }
    let server = ScopedServer::spawn_seeded();
    create_sidebar(&server);
    let pane_path = server.tmux_ok(&[
        "display-message",
        "-p",
        "-t",
        &server.pane,
        "#{pane_current_path}",
    ]);

    // Side-by-side base panes with a custom 90/38 split, arranged while
    // the sidebar is open.
    let code = run_layouts(&["layouts", "even-horizontal", &server.window]);
    assert_eq!(code, 0);
    let out = server.tmux(&["resize-pane", "-t", &server.pane, "-x", "90"]);
    assert!(out.status.success(), "tmux resize-pane failed");

    let base_widths = |server: &ScopedServer| -> Vec<u32> {
        let sidebar = server.sidebar_pane();
        server
            .geometry()
            .into_iter()
            .filter(|(id, ..)| Some(id) != sidebar.as_ref())
            .map(|(_, _, _, w, _)| w)
            .collect()
    };
    assert_eq!(
        base_widths(&server),
        vec![90, 38],
        "fixture: custom 90/38 base split"
    );

    let code = run_toggle(&["toggle", &server.window, &pane_path, "200"]);
    assert_eq!(code, 0, "close must exit 0");
    assert!(server.sidebar_pane().is_none());
    assert_eq!(
        base_widths(&server),
        vec![112, 47],
        "close preserves proportions"
    );

    let code = run_toggle(&["toggle", &server.window, &pane_path, "200"]);
    assert_eq!(code, 0, "reopen must exit 0");
    assert!(server.sidebar_pane().is_some());
    let code = run_toggle(&["toggle", &server.window, &pane_path, "200"]);
    assert_eq!(code, 0, "second close must exit 0");
    assert!(server.sidebar_pane().is_none());
    assert_eq!(
        base_widths(&server),
        vec![112, 47],
        "close-reopen-close converges on the same proportions"
    );
}
#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn layouts_without_a_sidebar_applies_the_plain_builtin() {
    let server = ScopedServer::spawn_seeded();
    let code = run_layouts(&["layouts", "even-horizontal", &server.window]);
    assert_eq!(code, 0);

    // Two base panes side by side: spread(160, 2) = 80, 79.
    let (l, t, w, h) = server.pane_geometry(&server.pane);
    assert_eq!((l, t, w, h), (0, 0, 80, 40));
    let other = server
        .geometry()
        .iter()
        .map(|(id, ..)| id.clone())
        .find(|id| *id != server.pane)
        .expect("second base pane");
    assert_eq!(server.pane_geometry(&other), (81, 0, 79, 40));
}
