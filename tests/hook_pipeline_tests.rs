//! End-to-end tests for the hook pipeline: a real `hook.sh` (staged into a
//! fake plugin dir next to the real binary, so its own binary-resolution
//! logic runs) receives agent payloads and writes pane options through a
//! real, scoped tmux server.
//!
//! Isolation follows the shared scoped-server fixture (tests/support/
//! scoped_server.rs): the server's socket is captured at spawn and used
//! explicitly (`-S`) for every tmux call, so the Drop kill can never
//! mis-target the user's live server. Run single-threaded
//! (`--test-threads=1`) because the tests mutate process-global env state.

use std::io::Write;
use std::process::{Command, Stdio};

#[path = "support/scoped_server.rs"]
mod scoped_server;

use scoped_server::ScopedServer;

impl ScopedServer {
    /// One scoped server per test, with one pane whose id the test
    /// knows.
    fn spawn_hookpipe() -> Self {
        ScopedServer::spawn("hookpipe", 80, 24, None)
    }
}

/// Stage a plugin dir: `bin/tmux-agent-sidebar` (the real test binary) plus
/// `hook.sh`, exactly the layout hook.sh's own resolution prefers.
fn stage_plugin_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir(&bin_dir).unwrap();
    std::fs::copy(
        env!("CARGO_BIN_EXE_tmux-agent-sidebar"),
        bin_dir.join("tmux-agent-sidebar"),
    )
    .unwrap();
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/hook.sh"),
        dir.path().join("hook.sh"),
    )
    .unwrap();
    dir
}

/// Run the staged hook.sh: `hook.sh <agent> <event>` with `payload` on
/// stdin and `TMUX_PANE` targeting `pane` on the scoped server. Returns
/// (exit code, combined output).
fn run_hook(
    plugin_dir: &std::path::Path,
    pane: &str,
    agent: &str,
    event: &str,
    payload: &str,
) -> (i32, String) {
    let mut child = Command::new("bash")
        .arg(plugin_dir.join("hook.sh"))
        .args([agent, event])
        .env("TMUX_PANE", pane)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hook.sh");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    (
        output.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

/// Run the staged hook.sh without `TMUX_PANE` — the environment a
/// Claude `bg-pty-host` continuation fork or async subagent host gives
/// its hooks. The scoped server is still reached via the inherited
/// `TMUX_TMPDIR`.
fn run_hook_paneless(
    plugin_dir: &std::path::Path,
    agent: &str,
    event: &str,
    payload: &str,
) -> (i32, String) {
    let mut child = Command::new("bash")
        .arg(plugin_dir.join("hook.sh"))
        .args([agent, event])
        .env_remove("TMUX_PANE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hook.sh");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    (
        output.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

/// Seed a pane option on the scoped server.
impl ScopedServer {
    fn set_pane_option(&self, option: &str, value: &str) {
        let out = self.tmux(&["set-option", "-p", "-t", &self.pane, option, value]);
        assert!(out.status.success(), "tmux set-option {option} failed");
    }

    /// Read a pane option from the scoped server. Unset options make
    /// `tmux show` exit non-zero with empty stdout — that is the
    /// "unset" signal the tests assert on, not a failure.
    fn pane_option(&self, option: &str) -> String {
        let out = self.tmux(&["show", "-p", "-v", "-t", &self.pane, option]);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
}

/// Run the staged hook.sh as a grandchild of a shell that carries
/// `TMUX_PANE` + `TMUX` while the hook process itself has neither — the
/// environment shape Claude's continuation daemon chain produces (the
/// daemon inherits both from the pane's CLI; the hosts it spawns scrub
/// them). `shell_env` must include a `TMUX` whose socket agrees with the
/// hook's own socket resolution, or the ancestry walk rejects the chain.
fn run_hook_continuation(
    plugin_dir: &std::path::Path,
    shell_env: &[(&str, String)],
    agent: &str,
    event: &str,
    payload: &str,
) -> (i32, String) {
    let script = format!(
        "printf '%s' \"$PAYLOAD\" | env -u TMUX_PANE -u TMUX bash {hook} {agent} {event}",
        hook = plugin_dir.join("hook.sh").display(),
        agent = agent,
        event = event,
    );
    let mut cmd = Command::new("bash");
    cmd.arg("-c").arg(&script).env("PAYLOAD", payload);
    if std::env::var("HOOK_DEBUG").is_ok() {
        cmd.env("TMUX_AGENT_SIDEBAR_DEBUG", "1");
    }
    for (key, value) in shell_env {
        cmd.env(key, value);
    }
    let output = cmd.output().expect("spawn continuation shell");
    (
        output.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_claude_session_start_writes_agent_identity() {
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();

    let payload = r#"{"session_id":"e2e-claude","transcript_path":"/tmp/none.jsonl","hook_event_name":"SessionStart","source":"startup"}"#;
    // hooks.json maps Claude's upstream "SessionStart" trigger to the CLI
    // event name "session-start" — this test drives the real contract.
    let (code, out) = run_hook(
        plugin.path(),
        &server.pane,
        "claude",
        "session-start",
        payload,
    );
    assert_eq!(code, 0, "hook.sh must always exit 0: {out}");

    assert_eq!(server.pane_option("@pane_agent"), "claude");
    assert_eq!(server.pane_option("@pane_session_id"), "e2e-claude");
    assert!(
        !server.pane_option("@pane_status").is_empty(),
        "SessionStart must set a status"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_claude_user_prompt_submit_records_prompt() {
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();

    let (code, out) = run_hook(
        plugin.path(),
        &server.pane,
        "claude",
        "user-prompt-submit",
        r#"{"session_id":"e2e-claude","prompt":"list the failing tests"}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(server.pane_option("@pane_agent"), "claude");
    let status = server.pane_option("@pane_status");
    assert!(
        !status.is_empty() && status != "idle",
        "a submitted prompt must move the pane out of idle, got {status:?}"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_claude_compact_resume_tool_events_promote_running() {
    // Auto-compact mid-turn fires SessionStart(source=compact) and then
    // continues the interrupted turn's tools under the SAME session id
    // with no UserPromptSubmit. Regression for the pane sitting at
    // idle + "resumed (compact)" while Bash calls were running.
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();

    let (code, out) = run_hook(
        plugin.path(),
        &server.pane,
        "claude",
        "session-start",
        r#"{"session_id":"e2e-compact","hook_event_name":"SessionStart","source":"compact"}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(server.pane_option("@pane_status"), "idle");
    assert_eq!(
        server.pane_option("@pane_wait_reason"),
        "session_resumed_compact"
    );

    let (code, out) = run_hook(
        plugin.path(),
        &server.pane,
        "claude",
        "tool-start",
        r#"{"session_id":"e2e-compact","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls"}}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        server.pane_option("@pane_status"),
        "running",
        "a post-compact tool call in the same session must promote the pane"
    );
    assert!(
        server.pane_option("@pane_wait_reason").is_empty(),
        "resuming after compact must clear the resumed (compact) label"
    );
    assert!(!server.pane_option("@pane_started_at").is_empty());

    // Once Stop lands, post-turn dangling calls are blocked again.
    let (code, out) = run_hook(
        plugin.path(),
        &server.pane,
        "claude",
        "stop",
        r#"{"session_id":"e2e-compact","hook_event_name":"Stop"}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(server.pane_option("@pane_status"), "idle");

    let (code, out) = run_hook(
        plugin.path(),
        &server.pane,
        "claude",
        "activity-log",
        r#"{"session_id":"e2e-compact","hook_event_name":"PostToolUse","tool_name":"Bash","tool_input":{"command":"ls"},"tool_response":{"stdout":"ok"}}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        server.pane_option("@pane_status"),
        "idle",
        "post-Stop dangling PostToolUse must still not promote"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_codex_session_start_writes_agent_identity() {
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();

    let (code, out) = run_hook(
        plugin.path(),
        &server.pane,
        "codex",
        "session-start",
        r#"{"cwd":"/tmp","session_id":"e2e-codex"}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(server.pane_option("@pane_agent"), "codex");
    assert_eq!(server.pane_option("@pane_session_id"), "e2e-codex");
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_opencode_session_start_writes_agent_identity() {
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();

    let (code, out) = run_hook(
        plugin.path(),
        &server.pane,
        "opencode",
        "session-start",
        r#"{"session_id":"e2e-oc","source":"startup"}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(server.pane_option("@pane_agent"), "opencode");
    assert_eq!(server.pane_option("@pane_session_id"), "e2e-oc");
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_drops_malformed_payloads_without_touching_the_pane() {
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();

    let (code, out) = run_hook(
        plugin.path(),
        &server.pane,
        "claude",
        "SessionStart",
        "{\"session_id\": truncated",
    );
    assert_eq!(code, 0, "malformed payloads must still exit 0: {out}");
    assert!(
        server.pane_option("@pane_agent").is_empty(),
        "a dropped event must not write agent identity"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_exits_silently_without_tmux_pane() {
    let plugin = stage_plugin_dir();
    // The scoped server exists (its env is set), but the hook fire carries
    // no TMUX_PANE — exactly what happens when a hook escapes its pane.
    let output = Command::new("bash")
        .arg(plugin.path().join("hook.sh"))
        .args(["claude", "SessionStart"])
        .env_remove("TMUX_PANE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stdout.is_empty() && output.stderr.is_empty(),
        "a pane-less hook must be silent: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_routes_paneless_event_via_session_binding() {
    // Claude's bg-pty-host continuation forks and async subagent hosts
    // scrub TMUX_PANE from their hooks' environment. A payload whose
    // session id matches the pane's `@pane_session_id` binding must
    // still reach the pane instead of being dropped.
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();
    server.set_pane_option("@pane_agent", "claude");
    server.set_pane_option("@pane_session_id", "e2e-fork");
    server.set_pane_option("@pane_status", "waiting");

    let (code, out) = run_hook_paneless(
        plugin.path(),
        "claude",
        "tool-start",
        r#"{"session_id":"e2e-fork","tool_name":"Bash","tool_input":{"command":"ls"}}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        server.pane_option("@pane_status"),
        "running",
        "a pane-less tool event routed by session binding must promote the pane"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_routes_paneless_subagent_start_and_session_end_via_session_binding() {
    // Regression: `AgentEvent::session_id()` previously omitted `SessionEnd`
    // and `SubagentStart` carried no `session_id`, so both events dropped when
    // `$TMUX_PANE` was scrubbed from a continuation fork's environment.
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();
    server.set_pane_option("@pane_agent", "claude");
    server.set_pane_option("@pane_session_id", "e2e-fork-end");
    server.set_pane_option("@pane_status", "running");

    let (code, out) = run_hook_paneless(
        plugin.path(),
        "claude",
        "subagent-start",
        r#"{"session_id":"e2e-fork-end","agent_type":"Explore","agent_id":"sub-7"}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        server
            .pane_option("@pane_subagents")
            .contains("Explore:sub-7"),
        "pane-less subagent-start must register on the session-bound pane, got {:?}",
        server.pane_option("@pane_subagents")
    );

    let (code, out) = run_hook_paneless(
        plugin.path(),
        "claude",
        "subagent-stop",
        r#"{"session_id":"e2e-fork-end","agent_type":"Explore","agent_id":"sub-7"}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        server.pane_option("@pane_subagents"),
        "",
        "pane-less subagent-stop must clear the registered subagent"
    );

    let (code, out) = run_hook_paneless(
        plugin.path(),
        "claude",
        "session-end",
        r#"{"session_id":"e2e-fork-end","end_reason":"exit"}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        server.pane_option("@pane_agent"),
        "",
        "pane-less session-end must clear the session-bound pane"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_routes_paneless_subagent_event_without_rebinding() {
    // A subagent host's session id is registered on the parent pane's
    // `@pane_subagents` list. Events from the child must route to the
    // parent pane, and the route is a guess: the parent's session
    // binding must survive untouched.
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();
    server.set_pane_option("@pane_agent", "claude");
    server.set_pane_option("@pane_session_id", "e2e-parent");
    server.set_pane_option("@pane_subagents", ",Explore:child-1");
    server.set_pane_option("@pane_status", "waiting");

    let (code, out) = run_hook_paneless(
        plugin.path(),
        "claude",
        "tool-start",
        r#"{"session_id":"child-1","tool_name":"Bash","tool_input":{"command":"ls"}}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        server.pane_option("@pane_status"),
        "running",
        "a pane-less subagent event must promote the parent pane"
    );
    assert_eq!(
        server.pane_option("@pane_session_id"),
        "e2e-parent",
        "a guessed subagent route must not rewrite the parent's session binding"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_child_session_start_does_not_clobber_deferred_pane() {
    // The empty-state bug's end-to-end chain: the parent's Stop deferred
    // to a still-running async subagent (pane `running` + the pending
    // marker), then the child host's own SessionStart lands on the parent
    // pane (env-scrubbed, routed via the subagent list). A guessed-route
    // child lifecycle event must be dropped — the pane keeps its deferred
    // state — and the child's SubagentStop must still resolve it to
    // idle + done instead of stranding the row stateless.
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();
    server.set_pane_option("@pane_agent", "claude");
    server.set_pane_option("@pane_session_id", "e2e-parent");
    server.set_pane_option("@pane_status", "running");
    server.set_pane_option("@pane_subagents", ",Explore:child-1");
    server.set_pane_option("@pane_stop_pending", "1");

    // The child host boots: its own SessionStart, no agent_id (its own
    // top-level session), no TMUX_PANE.
    let (code, out) = run_hook_paneless(
        plugin.path(),
        "claude",
        "session-start",
        r#"{"session_id":"child-1","source":"startup","cwd":"/tmp"}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        server.pane_option("@pane_status"),
        "running",
        "a child's SessionStart must not clobber the deferred pane, got {:?}",
        server.pane_option("@pane_status")
    );
    assert_eq!(
        server.pane_option("@pane_stop_pending"),
        "1",
        "the deferred-Stop marker must survive the child's SessionStart"
    );

    // The child finishes: the drain owns the resolution.
    let (code, out) = run_hook_paneless(
        plugin.path(),
        "claude",
        "subagent-stop",
        r#"{"session_id":"child-1","agent_type":"Explore","agent_id":"child-1"}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        server.pane_option("@pane_status"),
        "idle",
        "the last child's drain must resolve the deferred pane"
    );
    assert_eq!(
        server.pane_option("@pane_attention"),
        "done",
        "the resolved pane must flag the finished turn"
    );
    assert_eq!(
        server.pane_option("@pane_session_id"),
        "e2e-parent",
        "a guessed subagent route must never rebind the parent pane"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_drops_paneless_event_that_matches_no_pane() {
    // Fail-closed: a session id no pane claims (and no subagent entry
    // registers) must not land on an arbitrary pane.
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();
    server.set_pane_option("@pane_agent", "claude");
    server.set_pane_option("@pane_session_id", "e2e-bound");

    let (code, out) = run_hook_paneless(
        plugin.path(),
        "claude",
        "tool-start",
        r#"{"session_id":"e2e-stranger","tool_name":"Bash","tool_input":{"command":"ls"}}"#,
    );
    assert_eq!(code, 0, "a dropped event must still exit 0: {out}");
    assert!(
        server.pane_option("@pane_status").is_empty(),
        "an unmatched pane-less event must not touch the pane"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_routes_continuation_event_via_process_ancestry_and_adopts_it() {
    // The Claude continuation handoff ("continued-in") re-keys the
    // pane's conversation to a NEW session id and moves the work to
    // bg-pty-host descendants whose environment scrubs TMUX_PANE. No
    // pane-scoped hook ever fires for the new session, so the binding
    // still names the old one and exact + subagent matching both fail.
    // The event must land via the ancestry walk, the pane must adopt the
    // new session, and the post-turn promotion guards must let the new
    // session's turn through (the pulse the user actually watches).
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();
    server.set_pane_option("@pane_agent", "claude");
    server.set_pane_option("@pane_session_id", "e2e-old-session");
    server.set_pane_option("@pane_status", "idle");

    let shell_env = [
        ("TMUX", format!("{},123,0", server.socket())),
        ("TMUX_PANE", server.pane.clone()),
    ];
    let (code, out) = run_hook_continuation(
        plugin.path(),
        &shell_env,
        "claude",
        "tool-start",
        r#"{"session_id":"e2e-new-session","tool_name":"Bash","tool_input":{"command":"ls"}}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        server.pane_option("@pane_status"),
        "running",
        "a continuation's tool event must promote the pane even from idle"
    );
    assert_eq!(
        server.pane_option("@pane_session_id"),
        "e2e-new-session",
        "an ancestry-routed continuation must re-key the pane's session binding"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_continuation_activity_log_routes_and_promotes() {
    // A continuation's PostToolUse stream is the bulk of its traffic and
    // carries the payload's session id. It must route through the same
    // ancestry fallback and promote the pane (from idle) so the row
    // pulses while the continued session works.
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();
    server.set_pane_option("@pane_agent", "claude");
    server.set_pane_option("@pane_session_id", "e2e-old-session");
    server.set_pane_option("@pane_status", "idle");

    let shell_env = [
        ("TMUX", format!("{},123,0", server.socket())),
        ("TMUX_PANE", server.pane.clone()),
    ];
    let (code, out) = run_hook_continuation(
        plugin.path(),
        &shell_env,
        "claude",
        "activity-log",
        r#"{"session_id":"e2e-new-session","tool_name":"Bash","tool_input":{"command":"ls"},"tool_response":{"stdout":"ok"}}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        server.pane_option("@pane_status"),
        "running",
        "a continuation's PostToolUse must promote the pane even from idle"
    );
    // The binding re-key happens on identity-bearing events (PreToolUse,
    // Stop, Notification call `set_agent_meta`); a bare activity event
    // drives state only. In a real continuation the turn's first tool
    // call always fires PreToolUse first, so the binding heals
    // immediately.
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_rejects_continuation_chain_from_a_foreign_socket() {
    // The ancestry walk must not adopt a pane whose TMUX socket differs
    // from the one the hook process would talk to: a hook running
    // against a scoped server whose shell ancestor carries the LIVE
    // server's TMUX would otherwise write to (or adopt) live panes.
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();
    server.set_pane_option("@pane_agent", "claude");
    server.set_pane_option("@pane_session_id", "e2e-old-session");

    let shell_env = [
        ("TMUX", "/tmp/tmux-9999-foreign-socket,123,0".to_string()),
        ("TMUX_PANE", server.pane.clone()),
    ];
    let (code, out) = run_hook_continuation(
        plugin.path(),
        &shell_env,
        "claude",
        "tool-start",
        r#"{"session_id":"e2e-new-session","tool_name":"Bash","tool_input":{"command":"ls"}}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        server.pane_option("@pane_session_id"),
        "e2e-old-session",
        "a foreign-socket chain must not reach the scoped pane"
    );
    assert!(
        server.pane_option("@pane_status").is_empty(),
        "a foreign-socket chain must not touch the scoped pane"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn set_buffer_takes_dash_payload_verbatim_after_double_dash() {
    // H-tmux-1 (audit 2026-11-25): pin the tmux behavior the clipboard
    // shim relies on. Without `--`, a payload starting with `-` is
    // parsed as a flag (`tmux set-buffer -w '-w hello'` → `invalid
    // flag -`), the copy silently fails, and the first failure pins
    // W_SUPPORTED=false for the process lifetime. All four argv shapes
    // `copy_via_tmux_buffer` builds must store the payload verbatim.
    let server = ScopedServer::spawn_hookpipe();
    for payload in ["-w hello", "- fix the login bug"] {
        for with_clipboard in [true, false] {
            let mut args: Vec<&str> = vec!["set-buffer"];
            if with_clipboard {
                args.push("-w");
            }
            args.push("--");
            args.push(payload);
            let status = server.tmux(&args);
            assert!(status.status.success(), "tmux {args:?} failed");
            let out = server.tmux_ok(&["show-buffer"]);
            assert_eq!(
                out.trim_end_matches('\n'),
                payload,
                "tmux {args:?} stored the wrong buffer"
            );
        }
    }
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn hook_sh_agy_alias_routes_to_the_bound_pane_without_tmux_pane() {
    // M-hook-4 (audit 2026-11-25): a hand-wired `hook agy <event>` must
    // resolve like `hook antigravity <event>`. @pane_agent is always
    // written canonically, so pane resolution compares against
    // "antigravity" — the raw alias used to match nothing and drop.
    let server = ScopedServer::spawn_hookpipe();
    let plugin = stage_plugin_dir();
    server.set_pane_option("@pane_agent", "antigravity");
    server.set_pane_option("@pane_session_id", "e2e-agy-session");

    let (code, out) = run_hook_paneless(
        plugin.path(),
        "agy",
        "activity-log",
        r#"{"conversationId":"e2e-agy-session","toolCall":{"name":"run_command","args":{"CommandLine":"ls"}}}"#,
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        server.pane_option("@pane_status"),
        "running",
        "the agy alias must route the paneless event onto the bound pane"
    );
}

#[test]
#[ignore = "requires local tmux; mutates process-global env (run via make test-ignored)"]
fn get_pane_options_strips_trailing_newline_from_real_tmux() {
    let server = ScopedServer::spawn_hookpipe();
    tmux_agent_sidebar::tmux::enable_tmux_ipc();
    server.set_pane_option("@pane_status", "running");
    server.set_pane_option("@pane_session_id", "sess-real-1");

    let single = tmux_agent_sidebar::tmux::get_pane_options(&server.pane, &["@pane_status"])
        .expect("single-key read succeeds");
    assert_eq!(single, vec!["running"]);

    let multi = tmux_agent_sidebar::tmux::get_pane_options(
        &server.pane,
        &["@pane_status", "@pane_session_id", "@pane_started_at"],
    )
    .expect("multi-key read succeeds");
    assert_eq!(multi, vec!["running", "sess-real-1", ""]);

    let multi_pop_last = tmux_agent_sidebar::tmux::get_pane_options(
        &server.pane,
        &["@pane_status", "@pane_session_id"],
    )
    .expect("multi-key populated last read succeeds");
    assert_eq!(multi_pop_last, vec!["running", "sess-real-1"]);
}
