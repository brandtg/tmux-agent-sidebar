//! Shared scoped-tmux-server fixture for the integration tests.
//!
//! Every test that touches a real tmux server gets one throwaway server
//! whose socket path is captured at spawn and used EXPLICITLY (`tmux -S
//! <socket>`) for the destructive teardown. That is the load-bearing
//! safety property: `-S` overrides the ambient `TMUX` environment
//! variable (verified on tmux 3.8 — with `TMUX` pointing at the live
//! server, `tmux -S <scoped> list-sessions` still lists the scoped one),
//! so the kill reaches exactly one server no matter what the test
//! process's environment says at the moment Drop runs.
//!
//! History that forces this design:
//!
//! - 2026-11-18: a fixture kill ran while the invoking shell's `TMUX`
//!   pointed at the live server — the TMUX-env trap documented in
//!   AGENTS.md — and destroyed real work.
//! - 2026-12-13: `cargo test -- --ignored` run without
//!   `--test-threads=1` raced the fixtures' `std::env` mutation across
//!   threads; four scoped servers leaked and a kill landed on the live
//!   server. `std::env::set_var`/`remove_var` in a multi-threaded
//!   process is UB — children can inherit torn, stale environments, so
//!   ambient-env scoping can never be made airtight. Explicit sockets
//!   can.
//!
//! Usage (each test crate includes this file directly — files under
//! tests/support/ are not test targets themselves):
//!
//! ```ignore
//! #[path = "support/scoped_server.rs"]
//! mod scoped_server;
//! use scoped_server::ScopedServer;
//!
//! let server = ScopedServer::spawn("mytest", 160, 40, Some(&["sleep", "300"]));
//! // Queries and writes go through the explicit-socket helper:
//! let out = server.tmux(&["list-panes", "-a", "-F", "#{pane_id}"]);
//! // Drop kills the server via `tmux -S <socket> kill-server`.
//! ```

use std::process::{Command, Output};
use std::sync::{Mutex, MutexGuard};

/// Serializes every fixture user in this process. Held from spawn to
/// Drop: the fixture mutates process-global env (`TMUX_TMPDIR`) and the
/// sidebar-binary children resolve tmux through it, so two concurrent
/// fixtures in one test binary would otherwise cross-talk (and in
/// parallel `cargo test` runs, `std::env` mutation is UB outright).
/// This restores the `--test-threads=1` discipline even when someone
/// forgets the flag.
static FIXTURE_LOCK: Mutex<()> = Mutex::new(());

/// A throwaway tmux server, fully isolated from the user's live one.
pub struct ScopedServer {
    /// The server's socket path, queried from tmux itself at spawn
    /// (`#{socket_path}`) and asserted to live inside the throwaway
    /// tempdir. Every destructive call goes through `-S socket`.
    socket: String,
    /// The tempdir backing `TMUX_TMPDIR` (and the socket). Held so the
    /// directory — and with it the socket file — outlives the server.
    _dir: tempfile::TempDir,
    /// The initial session's window id (`@N`), captured at spawn.
    pub window: String,
    /// The initial session's first pane id (`%N`), captured at spawn.
    pub pane: String,
    /// The fixture lock, held until Drop — after the kill, since fields
    /// drop in declaration order and this one is last.
    _lock: MutexGuard<'static, ()>,
}

impl Drop for ScopedServer {
    fn drop(&mut self) {
        // The fixture owns the server's whole lifecycle: kill it on drop
        // or every run leaks a server process (learned twice — ten
        // `hookpipe` servers in 2026-11, four `togglee2e` servers on
        // 2026-12-13). The kill is socket-explicit (`-S`), which tmux
        // honors ahead of the ambient `TMUX` variable, and the env is
        // sanitized first as belt-and-braces for the tmux child's
        // *non-socket* fallback paths. Even if a sibling thread tore the
        // environment mid-mutation, `-S` pins the target server.
        sanitize_env(self._dir.path());
        let _ = self.tmux(&["kill-server"]);
    }
}

impl ScopedServer {
    /// Start a config-clean throwaway server (`-f /dev/null`: no
    /// `~/.tmux.conf`, no TPM, no user hooks) and capture its socket and
    /// initial targets. `command` is the pane's initial command; `None`
    /// runs the default shell.
    ///
    /// Panics if the socket query fails or the socket is not inside the
    /// throwaway dir — the invariant every later `-S` kill relies on.
    pub fn spawn(session: &str, x: u32, y: u32, command: Option<&[&str]>) -> Self {
        // Poisoned-lock recovery: a panicking test must not deadlock the
        // whole suite behind a poisoned mutex.
        let lock = FIXTURE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = tempfile::tempdir().expect("tempdir for scoped tmux server");
        // The env mutation is still required for the *sidebar binary*
        // children the tests spawn (they resolve their own tmux calls
        // via `TMUX_TMPDIR`), but it is no longer what makes the
        // teardown safe — the explicit socket is.
        sanitize_env(dir.path());
        let mut args: Vec<String> = vec![
            "-f".into(),
            "/dev/null".into(),
            "new-session".into(),
            "-d".into(),
            "-s".into(),
            session.into(),
            "-x".into(),
            x.to_string(),
            "-y".into(),
            y.to_string(),
        ];
        if let Some(command) = command {
            args.extend(command.iter().map(|s| s.to_string()));
        }
        let status = Command::new("tmux")
            .args(&args)
            .status()
            .expect("spawn tmux new-session");
        assert!(status.success(), "tmux new-session failed");

        // Capture the socket from tmux itself rather than assuming a
        // layout (`$TMUX_TMPDIR/tmux-<uid>/default` is today's shape but
        // not a contract).
        let output = Command::new("tmux")
            .args(["display-message", "-p", "#{socket_path}"])
            .output()
            .expect("query #{socket_path}");
        assert!(output.status.success(), "socket_path query failed");
        let socket = String::from_utf8_lossy(&output.stdout).trim().to_string();
        assert!(!socket.is_empty(), "empty socket_path");
        // The invariant that makes every `-S socket` call in this file
        // provably scoped: the socket must live inside the throwaway
        // dir. If tmux ever reports a socket elsewhere, stop here —
        // never kill blind.
        let socket_path = std::path::Path::new(&socket);
        assert!(
            socket_path.starts_with(dir.path()),
            "scoped server socket {socket:?} escaped its tempdir {:?}",
            dir.path()
        );

        let mut server = Self {
            socket,
            _dir: dir,
            window: String::new(),
            pane: String::new(),
            _lock: lock,
        };
        server.capture_targets();
        server
    }
    /// Run a tmux command on THIS server (explicit `-S socket`),
    /// returning the raw output. The only sanctioned way to talk to the
    /// scoped server from a test — ambient `Command::new("tmux")` calls
    /// are what made kills mis-target.
    #[allow(dead_code)] // used by the including crates that need it
    pub fn tmux(&self, args: &[&str]) -> Output {
        Command::new("tmux")
            .arg("-S")
            .arg(&self.socket)
            .args(args)
            .output()
            .expect("spawn tmux")
    }

    /// Run a tmux command and return its trimmed stdout; panics on
    /// failure (test-fixture calls are supposed to succeed).
    #[allow(dead_code)] // used by the including crates that need it
    pub fn tmux_ok(&self, args: &[&str]) -> String {
        let out = self.tmux(args);
        assert!(
            out.status.success(),
            "tmux {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Refresh `window`/`pane` from the server's current listing.
    #[allow(dead_code)] // used by the including crates that need it
    pub fn capture_targets(&mut self) {
        self.window = self.tmux_ok(&["list-windows", "-a", "-F", "#{window_id}"]);
        assert!(
            self.window.starts_with('@'),
            "unexpected window id: {:?}",
            self.window
        );
        self.pane = self.tmux_ok(&["list-panes", "-a", "-F", "#{pane_id}"]);
        assert!(
            self.pane.starts_with('%'),
            "unexpected pane id: {:?}",
            self.pane
        );
    }

    /// The server's socket path — for the rare caller that must embed it
    /// in a child's `TMUX=` env (the hook-pipeline ancestry walk).
    #[allow(dead_code)] // used by the including crates that need it
    pub fn socket(&self) -> &str {
        &self.socket
    }
}

/// Point this process's tmux env at the throwaway layout: `TMUX_TMPDIR`
/// at `dir`, `TMUX`/`TMUX_PANE` gone. Required for the sidebar-binary
/// children (they resolve tmux via `TMUX_TMPDIR`); NOT the safety
/// mechanism for kills — the explicit socket is.
pub fn sanitize_env(dir: &std::path::Path) {
    // SAFETY: tests that call this run under `--test-threads=1` (the
    // Makefile's test-ignored target). The mutation is still racy under
    // parallel threads — which is exactly why kills no longer depend on
    // it.
    unsafe {
        std::env::set_var("TMUX_TMPDIR", dir);
        std::env::remove_var("TMUX");
        std::env::remove_var("TMUX_PANE");
    }
}
