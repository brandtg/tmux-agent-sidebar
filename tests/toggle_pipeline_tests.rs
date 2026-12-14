//! End-to-end tests for the toggle path: the real binary creates and closes
//! the sidebar split pane on a real, scoped tmux server. This is the TUI's
//! outermost integration seam — entry-point arg parsing, the tmux probe
//! chain, split-window creation, role tagging, and teardown.
//!
//! Isolation: the shared scoped-server fixture (tests/support/
//! scoped_server.rs) — a throwaway server whose socket is captured at
//! spawn and used explicitly (`-S`) for every tmux call the test makes,
//! so kills can never mis-target the user's live server, env races or
//! not. Popups are not covered here — the narrow-viewport popup path
//! hosts a blocking TUI in `display-popup -E`, which has no
//! non-interactive invocation from a test.

#[path = "support/scoped_server.rs"]
mod scoped_server;

use scoped_server::ScopedServer;
use std::process::Command;

impl ScopedServer {
    /// Wide window: above the popup threshold (default 100), so toggle
    /// takes the split-pane path. Seeds the global settings the toggle
    /// path probes, mirroring the plugin conf's defaults
    /// (@sidebar_auto_create is user-settable; the conf seeds "on" when
    /// unset).
    fn spawn_seeded() -> Self {
        let server = ScopedServer::spawn("togglee2e", 160, 40, None);
        for (key, value) in [
            ("@sidebar_auto_create", "on"),
            ("@sidebar_width", "44"),
            ("@sidebar_position", "left"),
            ("@sidebar_popup_max_width", "100"),
        ] {
            server.tmux_ok(&["set", "-g", key, value]);
        }
        server
    }

    fn pane_count(&self) -> usize {
        self.tmux_ok(&["list-panes", "-t", &self.window, "-F", "#{pane_id}"])
            .lines()
            .count()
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

    fn pane_path(&self) -> String {
        self.tmux_ok(&[
            "display-message",
            "-p",
            "-t",
            &self.pane,
            "#{pane_current_path}",
        ])
    }

    fn active_pane(&self) -> String {
        self.tmux_ok(&["display-message", "-p", "-t", &self.window, "#{pane_id}"])
    }

    fn window_option(&self, option: &str) -> String {
        self.tmux_ok(&[
            "display-message",
            "-p",
            "-t",
            &self.window,
            &format!("#{{{}}}", option),
        ])
    }

    fn window_exists(&self) -> bool {
        // After auto-close tears down the window's last pane, the
        // session goes with it and the throwaway server exits entirely
        // (`exit-empty` on, no clients attached) — "no server running"
        // is the expected shape of "window gone" here, not a fixture
        // failure. Only a live server's listing decides existence.
        let out = self.tmux(&["list-windows", "-a", "-F", "#{window_id}"]);
        if !out.status.success() {
            return false;
        }
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|line| line == self.window)
    }
}

fn run_toggle(args: &[&str]) -> i32 {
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

fn active_pane(window: &str) -> String {
    let output = Command::new("tmux")
        .args(["display-message", "-p", "-t", window, "#{pane_id}"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn pane_pid(pane: &str) -> String {
    let output = Command::new("tmux")
        .args(["display-message", "-p", "-t", pane, "#{pane_pid}"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// The user-reported flow: sidebar + two agent panes, one agent pane
/// closes, and tmux's own next-active pick (`window_lost_pane`) lands on
/// the sidebar — the sidebar is in the recently-active stack from the
/// moment the toggle split momentarily selected it. `auto-close` (the
/// pane-exited hook's subcommand) must hand focus to the remaining agent
/// pane, restoring the "tmux without the sidebar" behavior.
///
/// The stack setup matters: select the sidebar, then the agent pane, so
/// the sidebar is the dying pane's previous-active — the state where
/// tmux picks the sidebar. This is the M-a-peek-at-sidebar-then-back
/// flow, not a contrived ordering.
#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn auto_close_restores_focus_when_tmux_picks_the_sidebar_after_a_death() {
    let server = ScopedServer::spawn();
    let pane_path = Command::new("tmux")
        .args([
            "display-message",
            "-p",
            "-t",
            &server.pane,
            "#{pane_current_path}",
        ])
        .output()
        .unwrap();
    let pane_path = String::from_utf8_lossy(&pane_path.stdout)
        .trim()
        .to_string();

    let code = run_toggle(&["toggle", &server.window, &pane_path, "200"]);
    assert_eq!(code, 0, "toggle create must exit 0");
    let sidebar = server.sidebar_pane().expect("sidebar created");

    // Second agent pane; split-window selects it.
    let status = Command::new("tmux")
        .args(["split-window", "-h", "-t", &server.pane])
        .status()
        .expect("seed second agent pane");
    assert!(status.success(), "seeding the second agent pane failed");
    let second = active_pane(&server.window);
    assert_ne!(second, server.pane);
    assert_ne!(second, sidebar);

    // Make the sidebar the dying pane's previous-active, then work in
    // the first agent pane.
    for pane in [&sidebar, &server.pane] {
        let status = Command::new("tmux")
            .args(["select-pane", "-t", pane])
            .status()
            .expect("select-pane");
        assert!(status.success(), "select-pane {pane} failed");
    }
    assert_eq!(active_pane(&server.window), server.pane);

    // Process exit (the pane-exited path): kill the agent's pid.
    let pid = pane_pid(&server.pane);
    let status = Command::new("kill")
        .args(["-9", &pid])
        .status()
        .expect("kill agent pid");
    assert!(status.success(), "killing the agent pid failed");
    std::thread::sleep(std::time::Duration::from_millis(500));

    // Pre-condition: tmux picked the sidebar (the reported bug). If a
    // future tmux stops doing this, the restore is dead code and this
    // test should be retired with it.
    assert_eq!(
        active_pane(&server.window),
        sidebar,
        "expected tmux to pick the sidebar after the pane died"
    );

    let code = run_toggle(&["auto-close", &server.window]);
    assert_eq!(code, 0);
    assert_eq!(
        active_pane(&server.window),
        second,
        "focus must land on the remaining agent pane, not the sidebar"
    );
    assert_eq!(server.sidebar_pane().as_deref(), Some(sidebar.as_str()));
}

/// The kill-pane path: `kill-pane` removes the pane without firing any
/// pane hook (cmd-kill-pane calls window_remove_pane directly), so in
/// production the after-kill-pane hook invokes `auto-close`. Same
/// expected outcome as the process-exit path.
#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn auto_close_restores_focus_after_kill_pane_deaths() {
    let server = ScopedServer::spawn();
    let pane_path = Command::new("tmux")
        .args([
            "display-message",
            "-p",
            "-t",
            &server.pane,
            "#{pane_current_path}",
        ])
        .output()
        .unwrap();
    let pane_path = String::from_utf8_lossy(&pane_path.stdout)
        .trim()
        .to_string();

    let code = run_toggle(&["toggle", &server.window, &pane_path, "200"]);
    assert_eq!(code, 0, "toggle create must exit 0");
    let sidebar = server.sidebar_pane().expect("sidebar created");

    let status = Command::new("tmux")
        .args(["split-window", "-h", "-t", &server.pane])
        .status()
        .expect("seed second agent pane");
    assert!(status.success(), "seeding the second agent pane failed");
    let second = active_pane(&server.window);

    for pane in [&sidebar, &server.pane] {
        let status = Command::new("tmux")
            .args(["select-pane", "-t", pane])
            .status()
            .expect("select-pane");
        assert!(status.success(), "select-pane {pane} failed");
    }

    let status = Command::new("tmux")
        .args(["kill-pane", "-t", &server.pane])
        .status()
        .expect("kill-pane the active agent pane");
    assert!(status.success(), "kill-pane failed");
    assert_eq!(
        active_pane(&server.window),
        sidebar,
        "expected tmux to pick the sidebar after the kill-pane"
    );

    let code = run_toggle(&["auto-close", &server.window]);
    assert_eq!(code, 0);
    assert_eq!(
        active_pane(&server.window),
        second,
        "focus must land on the remaining agent pane after kill-pane"
    );
}

/// Focus is never stolen: when an agent pane already holds focus, the
/// restore must leave it alone.
#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn auto_close_leaves_focus_alone_when_an_agent_pane_is_active() {
    let server = ScopedServer::spawn();
    let pane_path = Command::new("tmux")
        .args([
            "display-message",
            "-p",
            "-t",
            &server.pane,
            "#{pane_current_path}",
        ])
        .output()
        .unwrap();
    let pane_path = String::from_utf8_lossy(&pane_path.stdout)
        .trim()
        .to_string();

    let code = run_toggle(&["toggle", &server.window, &pane_path, "200"]);
    assert_eq!(code, 0, "toggle create must exit 0");

    let status = Command::new("tmux")
        .args(["split-window", "-h", "-t", &server.pane])
        .status()
        .expect("seed second agent pane");
    assert!(status.success(), "seeding the second agent pane failed");
    let second = active_pane(&server.window);

    // Kill the NON-active first agent pane; focus stays on the second.
    let status = Command::new("tmux")
        .args(["kill-pane", "-t", &server.pane])
        .status()
        .expect("kill-pane the non-active agent pane");
    assert!(status.success(), "kill-pane failed");

    let code = run_toggle(&["auto-close", &server.window]);
    assert_eq!(code, 0);
    assert_eq!(
        active_pane(&server.window),
        second,
        "an active agent pane must keep focus"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn toggle_creates_and_closes_the_sidebar_split() {
    let server = ScopedServer::spawn_seeded();
    let pane_path = server.pane_path();

    let code = run_toggle(&["toggle", &server.window, &pane_path, "200"]);
    assert_eq!(code, 0, "toggle create must exit 0");
    assert_eq!(server.pane_count(), 2, "sidebar split must appear");
    let sidebar = server
        .sidebar_pane()
        .expect("a pane tagged @pane_role=sidebar");
    assert_ne!(sidebar, server.pane, "the sidebar must be its own pane");

    let code = run_toggle(&["toggle", &server.window, &pane_path, "200"]);
    assert_eq!(code, 0, "toggle close must exit 0");
    assert_eq!(server.pane_count(), 1, "sidebar split must be gone");
    assert!(
        server.sidebar_pane().is_none(),
        "role tag must leave with the pane"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn toggle_create_only_renders_without_opening() {
    let server = ScopedServer::spawn_seeded();
    let pane_path = server.pane_path();

    // The auto-create hook path (--create-only) must not steal focus from
    // the pane the user is working in: after creation, the original pane
    // is still the active one in its window.
    let code = run_toggle(&["toggle", "--create-only", &server.window, &pane_path]);
    assert_eq!(code, 0, "--create-only must exit 0");
    let sidebar = server.sidebar_pane().expect("sidebar created");
    let active = server.active_pane();
    assert_eq!(
        active, server.pane,
        "--create-only must leave focus on the original pane"
    );
    assert_ne!(sidebar, server.pane);
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn auto_close_kills_sidebar_panes_individually_and_the_window_with_them() {
    let server = ScopedServer::spawn_seeded();
    let pane_path = server.pane_path();

    let code = run_toggle(&["toggle", &server.window, &pane_path, "200"]);
    assert_eq!(code, 0, "toggle create must exit 0");
    let sidebar = server
        .sidebar_pane()
        .expect("a pane tagged @pane_role=sidebar");

    // Guard first: with the user's pane still alive, auto-close must
    // leave the window (and the sidebar) untouched.
    let code = run_toggle(&["auto-close", &server.window]);
    assert_eq!(code, 0);
    assert!(
        server.window_exists(),
        "auto-close must not kill a window with a non-sidebar pane"
    );
    assert_eq!(server.sidebar_pane().as_deref(), Some(sidebar.as_str()));

    // Now only the role-tagged sidebar pane remains — the state the
    // pane-exited hook hands auto-close. The kill must go to the pane
    // itself; killing the last pane destroys the window exactly like
    // `kill-window` did (M-cli-4: minus the raced-in-pane collateral).
    // Socket-scoped: this kills a pane on the throwaway server only.
    let out = server.tmux(&["kill-pane", "-t", &server.pane]);
    assert!(out.status.success(), "kill base pane failed");

    let code = run_toggle(&["auto-close", &server.window]);
    assert_eq!(code, 0);
    assert!(
        !server.window_exists(),
        "auto-close must remove the window once only sidebar panes remain"
    );
}

/// M-07 2026-12-08: the auto-hide flow had no end-to-end coverage — the
/// pipeline suite was wide-only by construction, and the hide/restore
/// predicates were only pure-unit tested. A phone attaching (client
/// width below the popup threshold) must close the split, replay the
/// pre-sidebar arrangement, and leave the `@sidebar_auto_hidden` marker
/// behind; a desktop client driving the window again must reopen the
/// split and clear the marker.
#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn narrow_client_auto_hides_the_split_and_a_wide_client_restores_it() {
    let server = ScopedServer::spawn_seeded();
    // A second base pane gives the window layout real structure, so the
    // replay assertion (post-hide layout == pre-sidebar layout) is not
    // trivially true.
    let out = server.tmux(&["split-window", "-t", &server.window, "-h"]);
    assert!(out.status.success(), "seeding the second pane failed");
    let pane_path = server.pane_path();
    let window_layout = || server.window_option("window_layout");

    // Create the split under a wide (desktop) client.
    assert_eq!(server.pane_count(), 2, "fixture: two base panes");
    let pre_sidebar_layout = window_layout();
    let code = run_toggle(&["toggle", &server.window, &pane_path, "200"]);
    assert_eq!(code, 0, "toggle create must exit 0");
    assert!(server.sidebar_pane().is_some(), "sidebar split must appear");

    // A narrow (phone) client drives the window: the split hides.
    let code = run_toggle(&["maintain-width", &server.window, "60"]);
    assert_eq!(code, 0, "maintain-width hide must exit 0");
    assert!(
        server.sidebar_pane().is_none(),
        "a client below the popup threshold must hide the split"
    );
    assert_eq!(server.pane_count(), 2, "only the base panes remain");
    assert_eq!(
        window_layout(),
        pre_sidebar_layout,
        "the close must replay the pre-sidebar arrangement"
    );
    assert_eq!(
        server.window_option("@sidebar_auto_hidden"),
        "1",
        "the close must be marked as the auto-hide's doing"
    );

    // The phone goes away, a desktop client drives the window again.
    let code = run_toggle(&["maintain-width", &server.window, "200"]);
    assert_eq!(code, 0, "maintain-width restore must exit 0");
    assert!(
        server.sidebar_pane().is_some(),
        "a wide client must reopen the split via the marker"
    );
    assert_eq!(
        server.window_option("@sidebar_auto_hidden"),
        "",
        "the marker must clear with the restore"
    );
}
