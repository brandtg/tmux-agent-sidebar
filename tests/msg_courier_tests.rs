//! End-to-end courier tests: the real `msg` subcommand drives the
//! delivery ladder against a real, scoped tmux server — idle-to-idle
//! delivery, the shell/waiting holds, the consent gate, pairing, and
//! target resolution.
//!
//! Isolation follows the ScopedServer pattern (hook_pipeline_tests,
//! capture_tests): a throwaway server selected via `TMUX_TMPDIR`, killed
//! by the fixture's Drop impl. The msg subprocesses get `XDG_RUNTIME_DIR`
//! pointed inside the fixture dir so mailbox and lock files never touch
//! the user's real runtime dir.
//!
//! Run single-threaded (`cargo test --test msg_courier_tests
//! --test-threads=1`): the fixture mutates process-global env state
//! (TMUX_TMPDIR pinned, TMUX/TMUX_PANE removed) and the tmux CLI
//! resolves its server from that env.

use std::path::PathBuf;
use std::process::{Command, Output};

/// One scoped server per test, with one pane whose id the test knows.
/// Drop kills the server while TMUX_TMPDIR still points at the throwaway
/// dir (Drop::drop runs before the fields vanish).
struct ScopedServer {
    _dir: tempfile::TempDir,
    pane: String,
    /// Dedicated runtime dir for the msg subprocesses (mailboxes +
    /// pane lock files), inside the fixture's throwaway dir.
    runtime: PathBuf,
}

impl Drop for ScopedServer {
    fn drop(&mut self) {
        // The fixture owns the server's whole lifecycle: kill it on drop or
        // every test run leaks a tmux server process. `kill-server` here is
        // safe: TMUX is unset and TMUX_TMPDIR points at the throwaway dir,
        // so the command can only reach this server.
        let _ = Command::new("tmux").args(["kill-server"]).status();
    }
}

impl ScopedServer {
    fn spawn() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: these tests run under `--test-threads=1` (doc comment);
        // all tmux invocations below inherit this env so they land on the
        // throwaway server, never the user's live one.
        unsafe {
            std::env::set_var("TMUX_TMPDIR", dir.path());
            std::env::remove_var("TMUX");
            std::env::remove_var("TMUX_PANE");
        }
        let status = Command::new("tmux")
            .args([
                "-f",
                "/dev/null",
                "new-session",
                "-d",
                "-s",
                "courier",
                "-x",
                "80",
                "-y",
                "24",
            ])
            .status()
            .expect("tmux new-session");
        assert!(status.success(), "tmux new-session failed");
        let output = Command::new("tmux")
            .args(["list-panes", "-a", "-F", "#{pane_id}"])
            .output()
            .expect("tmux list-panes");
        let pane = String::from_utf8_lossy(&output.stdout).trim().to_string();
        assert!(pane.starts_with('%'), "unexpected pane id: {pane:?}");
        let runtime = dir.path().join("runtime");
        std::fs::create_dir(&runtime).unwrap();
        Self {
            _dir: dir,
            pane,
            runtime,
        }
    }

    /// New window running `command`; returns the new pane id.
    fn new_pane(&self, command: &str) -> String {
        let output = Command::new("tmux")
            .args([
                "new-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                "courier",
                command,
            ])
            .output()
            .expect("tmux new-window");
        assert!(output.status.success(), "tmux new-window failed");
        let pane = String::from_utf8_lossy(&output.stdout).trim().to_string();
        assert!(pane.starts_with('%'), "unexpected pane id: {pane:?}");
        pane
    }

    fn set_option(&self, pane: &str, key: &str, value: &str) {
        let output = Command::new("tmux")
            .args(["set", "-t", pane, "-p", "--", key, value])
            .output()
            .expect("tmux set");
        assert!(output.status.success(), "tmux set {key} failed");
    }

    fn get_option(&self, pane: &str, key: &str) -> String {
        let output = Command::new("tmux")
            .args(["show", "-t", pane, "-pv", key])
            .output()
            .expect("tmux show");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn capture(&self, pane: &str) -> String {
        let output = Command::new("tmux")
            .args(["capture-pane", "-p", "-t", pane])
            .output()
            .expect("tmux capture-pane");
        String::from_utf8_lossy(&output.stdout).to_string()
    }

    /// Run the real binary's `msg` subcommand. TMUX/TMUX_PANE are removed
    /// (a human invocation); extra env pairs are applied after that so a
    /// test can pose as an agent sender via TMUX_PANE.
    fn run_msg(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tmux-agent-sidebar"));
        cmd.args(["msg"]).args(args);
        cmd.env("TMUX_TMPDIR", self._dir.path());
        cmd.env("XDG_RUNTIME_DIR", &self.runtime);
        cmd.env_remove("TMUX");
        cmd.env_remove("TMUX_PANE");
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
        cmd.output().expect("msg subprocess")
    }

    fn run_msg_ok(&self, args: &[&str], extra_env: &[(&str, &str)]) -> String {
        let output = self.run_msg(args, extra_env);
        assert!(
            output.status.success(),
            "msg {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).to_string()
    }

    /// The mailbox file path for a pane, mirroring `msg::mailbox_path_in`.
    fn mailbox(&self, pane: &str) -> PathBuf {
        let encoded = pane.replace('%', "_");
        self.runtime.join(format!("tmux-agent-msg-{encoded}.log"))
    }

    fn mailbox_contents(&self, pane: &str) -> String {
        std::fs::read_to_string(self.mailbox(pane)).unwrap_or_default()
    }
}

#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
#[test]
fn delivered_idle_to_idle_and_list_round_trip() {
    let server = ScopedServer::spawn();
    let recipient = server.new_pane("sleep 200");
    // spike-agent is deliberately NOT in READY_GLYPHS so the
    // stable-frame path runs — a sleep pane's frame is stable.
    server.set_option(&recipient, "@pane_agent", "spike-agent");
    server.set_option(&recipient, "@pane_status", "idle");

    let stdout = server.run_msg_ok(&["send", "--to", &recipient, "hello"], &[]);
    assert_eq!(stdout.trim(), "delivered");

    // The text landed in the recipient pane.
    let frame = server.capture(&recipient);
    assert!(frame.contains("hello"), "pasted text missing from frame");

    // The mailbox line reads delivered.
    let mailbox = server.mailbox_contents(&recipient);
    assert!(mailbox.contains("|delivered|"), "mailbox: {mailbox:?}");

    // Delivery bumps the unread counter and the chyron diff key.
    assert_eq!(server.get_option(&recipient, "@pane_msg_unread"), "1");
    let last = server.get_option(&recipient, "@pane_msg_last");
    assert!(!last.is_empty(), "@pane_msg_last must be set");

    // list round trip: the id and body come back, newest first.
    let id = mailbox.split('|').nth(1).unwrap_or("").to_string();
    assert!(!id.is_empty());
    let stdout = server.run_msg_ok(&["list", "--pane", &recipient], &[]);
    assert!(stdout.contains(&id), "list output: {stdout:?}");
    assert!(stdout.contains("hello"), "list output: {stdout:?}");
    assert!(stdout.contains("delivered"), "list output: {stdout:?}");
}

#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
#[test]
fn hold_on_shell() {
    let server = ScopedServer::spawn();
    // The fixture's default pane runs the user's shell.
    let stdout = server.run_msg_ok(&["send", "--to", &server.pane, "hello"], &[]);
    assert_eq!(stdout.trim(), "queued (hold: shell)");
    let mailbox = server.mailbox_contents(&server.pane);
    assert!(mailbox.contains("|queued|shell|"), "mailbox: {mailbox:?}");
    // The pane is marked for the sidebar's courier worker.
    assert_eq!(server.get_option(&server.pane, "@pane_msg_queued"), "1");
}

#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
#[test]
fn hold_on_waiting() {
    let server = ScopedServer::spawn();
    let recipient = server.new_pane("sleep 200");
    server.set_option(&recipient, "@pane_status", "waiting");
    server.set_option(&recipient, "@pane_wait_reason", "permission");
    let stdout = server.run_msg_ok(&["send", "--to", &recipient, "hello"], &[]);
    assert_eq!(stdout.trim(), "queued (hold: waiting)");
    let mailbox = server.mailbox_contents(&recipient);
    assert!(mailbox.contains("|queued|waiting|"), "mailbox: {mailbox:?}");
}

#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
#[test]
fn consent_refused_for_agent_sender() {
    let server = ScopedServer::spawn();
    let sender = server.new_pane("sleep 200");
    server.set_option(&sender, "@pane_agent", "spike-agent");
    let recipient = server.new_pane("sleep 200");
    // No @pane_accept_msgs on the recipient: an agent-initiated send is
    // a hard refusal, and nothing may be written to the recipient.
    let output = server.run_msg(
        &["send", "--to", &recipient, "hello"],
        &[("TMUX_PANE", &sender)],
    );
    assert_eq!(output.status.code(), Some(1), "consent refusal must exit 1");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("has not consented"), "stderr: {stderr:?}");
    assert!(
        !server.mailbox(&recipient).exists(),
        "a refused send must not create the recipient's mailbox"
    );
}

#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
#[test]
fn human_send_skips_consent() {
    let server = ScopedServer::spawn();
    let recipient = server.new_pane("sleep 200");
    server.set_option(&recipient, "@pane_status", "idle");
    // No TMUX_PANE in the sender env (run_msg strips it): the human is
    // the authority, no consent needed.
    let stdout = server.run_msg_ok(&["send", "--to", &recipient, "hello"], &[]);
    assert_eq!(stdout.trim(), "delivered");
}

#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
#[test]
fn pair_then_unpair_clears_both_sides() {
    let server = ScopedServer::spawn();
    let a = server.new_pane("sleep 200");
    let b = server.new_pane("sleep 200");

    server.run_msg_ok(&["pair", &a, &b], &[]);
    assert_eq!(server.get_option(&a, "@pane_pair_with"), b);
    assert_eq!(server.get_option(&b, "@pane_pair_with"), a);
    let thread = server.get_option(&a, "@pane_pair_thread");
    assert_eq!(thread, server.get_option(&b, "@pane_pair_thread"));
    assert!(!thread.is_empty(), "pairing records a thread id");

    server.run_msg_ok(&["unpair", &a], &[]);
    assert!(
        server.get_option(&a, "@pane_pair_with").is_empty(),
        "unpair must clear the a side"
    );
    assert!(
        server.get_option(&b, "@pane_pair_with").is_empty(),
        "unpair must clear the b side"
    );
}

#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
#[test]
fn body_over_the_cap_is_refused() {
    let server = ScopedServer::spawn();
    let big = "x".repeat(5 * 1024);
    let output = server.run_msg(&["send", "--to", "%999", &big], &[]);
    assert_eq!(output.status.code(), Some(2), "oversize body must exit 2");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("4096"), "stderr: {stderr:?}");
}

#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
#[test]
fn ambiguous_target_lists_candidates() {
    let server = ScopedServer::spawn();
    let first = server.new_pane("sleep 200");
    let second = server.new_pane("sleep 200");
    server.set_option(&first, "@pane_agent", "spike-agent");
    server.set_option(&second, "@pane_agent", "spike-agent");
    let output = server.run_msg(&["send", "--to", "spike-agent", "hello"], &[]);
    assert_eq!(output.status.code(), Some(2), "ambiguity must exit 2");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&first),
        "stderr must list candidates: {stderr:?}"
    );
    assert!(
        stderr.contains(&second),
        "stderr must list both candidates: {stderr:?}"
    );
    assert!(stderr.contains("ambiguous"), "stderr: {stderr:?}");
}
