//! Inter-agent message mailbox and delivery ladder (docs/agent-messaging-plan.md).
//!
//! One append-only mailbox file per recipient pane, in the runtime dir,
//! following the activity-log conventions: `%` → `_` in the pane id,
//! `O_NOFOLLOW` + `0600` opens via [`crate::paths`], and an exclusive
//! per-pane flock around every read-modify-write. Messages are single
//! lines, pipe-separated like activity-log lines, so a reader can never
//! lose field alignment:
//!
//! `epoch|msg_id|from_pane|from_agent|kind|thread|state|hold|body_len|body`
//!
//! Body newlines are escaped as the literal two characters `\n` (the
//! todo CLI folds newlines for the same reason: a raw newline splits the
//! record), and `body_len` is the *decoded* byte length so a truncated
//! write is detectable on read. Delivery (the ladder) lives with the
//! executor below; the CLI surface is `cli/msg.rs`.

use std::path::Path;
use std::sync::atomic::{AtomicU16, Ordering};

use crate::cli::hook::handlers::status_priority::is_permission_wait_reason;
use crate::composer::{prompt_ready, prompt_refused};

/// Lifecycle of one message, as stored in field 7 of the mailbox line.
/// `queued` messages wait for a delivery window; `staged` means the
/// text was pasted but the Enter was withheld because a dialog appeared
/// mid-sequence; `refused` never reaches a mailbox (it is the consent
/// gate's exit-code-only outcome).
/// `Seen`/`Replied` are stamped by the phase-2 read receipts and
/// `Refused` is deliberately never constructed (exit-code-only), hence
/// the dead-code allowance on the variants.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MsgState {
    Queued,
    Staged,
    Delivered,
    Seen,
    Replied,
    Refused,
}

impl MsgState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            MsgState::Queued => "queued",
            MsgState::Staged => "staged",
            MsgState::Delivered => "delivered",
            MsgState::Seen => "seen",
            MsgState::Replied => "replied",
            MsgState::Refused => "refused",
        }
    }

    /// Unknown strings return `None`; callers drop the line with a
    /// debug trace rather than guessing a state.
    pub(crate) fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "queued" => MsgState::Queued,
            "staged" => MsgState::Staged,
            "delivered" => MsgState::Delivered,
            "seen" => MsgState::Seen,
            "replied" => MsgState::Replied,
            "refused" => MsgState::Refused,
            _ => return None,
        })
    }
}

/// One mailbox record. `thread` ties a reply to the message it answers
/// (defaults to the message's own id on send). `hold` carries the
/// delivery-ladder hold reason and is empty once delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MsgLine {
    pub(crate) epoch: u64,
    pub(crate) id: String,
    pub(crate) from_pane: String,
    pub(crate) from_agent: String,
    pub(crate) kind: String,
    pub(crate) thread: String,
    pub(crate) state: MsgState,
    pub(crate) hold: String,
    pub(crate) body: String,
}

impl MsgLine {
    /// Serialize to one mailbox line (newline-terminated). Fields 0-8
    /// run through the tmux option sanitizer so a `|` or newline in any
    /// of them cannot shift the record's field alignment; the body is
    /// the last field, so its own `|` characters survive verbatim.
    pub(crate) fn serialize(&self) -> String {
        let sanitized = |s: &str| crate::tmux::sanitize_option_value(s);
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}\n",
            self.epoch,
            sanitized(&self.id),
            sanitized(&self.from_pane),
            sanitized(&self.from_agent),
            sanitized(&self.kind),
            sanitized(&self.thread),
            self.state.as_str(),
            sanitized(&self.hold),
            self.body.len(),
            escape_body(&self.body),
        )
    }
}

/// Escape a body for the line's last field: `\` doubled, newline as the
/// literal two characters `\n`, carriage returns dropped (they only
/// ever ride along with `\n` on CRLF payloads).
fn escape_body(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    for c in body.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            other => out.push(other),
        }
    }
    out
}

/// Inverse of [`escape_body`]. Unknown `\x` sequences are kept verbatim
/// so nothing is silently eaten (same discipline as the tmux option
/// value decoder).
fn decode_body(escaped: &str) -> String {
    let mut out = String::with_capacity(escaped.len());
    let mut chars = escaped.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Parse one mailbox line. Fewer than 10 fields, an unknown state, or a
/// decoded body whose byte length disagrees with field 8 (truncated
/// write) all reject the line — the caller skips it.
pub(crate) fn parse_line(line: &str) -> Option<MsgLine> {
    let mut parts = line.splitn(10, '|');
    let epoch = parts.next()?.parse().ok()?;
    let id = parts.next()?.to_string();
    let from_pane = parts.next()?.to_string();
    let from_agent = parts.next()?.to_string();
    let kind = parts.next()?.to_string();
    let thread = parts.next()?.to_string();
    let state_str = parts.next()?;
    let Some(state) = MsgState::from_str(state_str) else {
        crate::debug::log(&format!(
            "msg: dropping mailbox line with unknown state {state_str:?}"
        ));
        return None;
    };
    let hold = parts.next()?.to_string();
    let body_len: usize = parts.next()?.parse().ok()?;
    let body = decode_body(parts.next().unwrap_or(""));
    if body.len() != body_len {
        crate::debug::log(&format!(
            "msg: dropping truncated mailbox line {id} (declared {body_len} bytes, decoded {})",
            body.len()
        ));
        return None;
    }
    Some(MsgLine {
        epoch,
        id,
        from_pane,
        from_agent,
        kind,
        thread,
        state,
        hold,
        body,
    })
}

/// Per-pane mailbox path: the pane id with its leading `%` replaced by
/// `_`, in the user's runtime dir — same encoding as the activity log
/// (`activity::log_file_path`).
pub(crate) fn mailbox_path(pane: &str) -> std::path::PathBuf {
    mailbox_path_in(&crate::paths::runtime_dir(), pane)
}

/// [`mailbox_path`] against an explicit directory (test seam; production
/// callers resolve the runtime dir).
pub(crate) fn mailbox_path_in(dir: &Path, pane: &str) -> std::path::PathBuf {
    let encoded = pane.replace('%', "_");
    dir.join(format!("tmux-agent-msg-{encoded}.log"))
}

/// Mailbox lines kept when the in-place trim fires.
pub(crate) const MAILBOX_KEEP: usize = 200;
/// Line count that triggers the trim — `MAILBOX_KEEP` plus slack, so
/// the rewrite does not fire on every append once the mailbox is full
/// (same 200/210 shape as the activity log).
const MAILBOX_TRIM_THRESHOLD: usize = 210;

/// Append one message to `pane`'s mailbox. `O_APPEND` keeps concurrent
/// writers' lines intact even when the flock fails open; the lock makes
/// the read-modify-write paths (rewrite, read-trim) safe against them.
pub(crate) fn append_mailbox(pane: &str, msg: &MsgLine) {
    append_mailbox_in(&crate::paths::runtime_dir(), pane, msg);
}

/// [`append_mailbox`] against an explicit directory (test seam).
pub(crate) fn append_mailbox_in(dir: &Path, pane: &str, msg: &MsgLine) {
    let path = mailbox_path_in(dir, pane);
    crate::paths::with_pane_lock("msg", pane, || {
        use std::io::Write;
        let Ok(mut f) = crate::paths::open_append_private(&path) else {
            crate::debug::log(&format!(
                "msg: failed to open {} for append",
                path.display()
            ));
            return;
        };
        let _ = f.write_all(msg.serialize().as_bytes());
    });
}

/// Read `pane`'s mailbox in file order (oldest first; `msg list` prints
/// reversed). Lines that fail to parse are skipped. When the file
/// exceeds [`MAILBOX_TRIM_THRESHOLD`] lines it is rewritten in place
/// under the lock keeping only the newest [`MAILBOX_KEEP`].
pub(crate) fn read_mailbox(pane: &str) -> Vec<MsgLine> {
    read_mailbox_in(&crate::paths::runtime_dir(), pane)
}

/// [`read_mailbox`] against an explicit directory (test seam).
pub(crate) fn read_mailbox_in(dir: &Path, pane: &str) -> Vec<MsgLine> {
    let path = mailbox_path_in(dir, pane);
    crate::paths::with_pane_lock("msg", pane, || {
        let Ok(mut f) = crate::paths::open_read(&path) else {
            return Vec::new();
        };
        use std::io::Read;
        let mut content = String::new();
        if f.read_to_string(&mut content).is_err() {
            return Vec::new();
        }
        let lines: Vec<&str> = content.lines().filter(|l| !l.is_empty()).collect();
        // Parse the post-trim survivor set, not the pre-trim content:
        // the trim rewrites the file in place, and the returned Vec
        // must agree with what a re-read would see.
        let kept: &[&str] = if lines.len() > MAILBOX_TRIM_THRESHOLD {
            let kept = &lines[lines.len() - MAILBOX_KEEP..];
            trim_locked(&path, kept);
            kept
        } else {
            &lines[..]
        };
        kept.iter().filter_map(|l| parse_line(l)).collect()
    })
}

/// Rewrite the mailbox in place keeping exactly `kept` lines. Separate
/// read/write opens are safe here: the flock lives on the lockfile, not
/// on the mailbox fd, and the rewrite only ever fires inside the lock.
fn trim_locked(path: &Path, kept: &[&str]) {
    use std::io::{Seek, SeekFrom, Write};
    let Ok(mut f) = crate::paths::open_read_write_private(path) else {
        crate::debug::log(&format!("msg: failed to open {} for trim", path.display()));
        return;
    };
    let mut out = String::new();
    for line in kept {
        out.push_str(line);
        out.push('\n');
    }
    let _ = f.seek(SeekFrom::Start(0));
    if f.write_all(out.as_bytes()).is_ok() {
        let _ = f.set_len(out.len() as u64);
    }
}

/// Transition one message's `state` (and `hold`) by id, rewriting the
/// file in place. No-op with a debug trace when the id is gone — it was
/// either drained by the courier between the append and this call, or
/// trimmed away.
pub(crate) fn rewrite_msg(pane: &str, id: &str, state: MsgState, hold: &str) {
    rewrite_msg_in(&crate::paths::runtime_dir(), pane, id, state, hold);
}

/// [`rewrite_msg`] against an explicit directory (test seam).
pub(crate) fn rewrite_msg_in(dir: &Path, pane: &str, id: &str, state: MsgState, hold: &str) {
    let path = mailbox_path_in(dir, pane);
    crate::paths::with_pane_lock("msg", pane, || {
        use std::io::{Read, Seek, SeekFrom, Write};
        let Ok(mut f) = crate::paths::open_read_write_private(&path) else {
            return;
        };
        let mut content = String::new();
        if f.read_to_string(&mut content).is_err() {
            return;
        }
        let mut found = false;
        let mut out = String::with_capacity(content.len());
        for line in content.lines().filter(|l| !l.is_empty()) {
            match parse_line(line) {
                // Rewrite the matching record from its parsed form so
                // the state/hold fields are re-sanitized like a fresh
                // append.
                Some(mut msg) if msg.id == id => {
                    msg.state = state;
                    msg.hold = hold.to_string();
                    found = true;
                    out.push_str(&msg.serialize());
                }
                // Everything else (parseable or not) is preserved
                // verbatim — a rewrite must not destroy history it does
                // not understand.
                _ => {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        if !found {
            crate::debug::log(&format!(
                "msg: rewrite: id {id} not found in {}",
                path.display()
            ));
            return;
        }
        let _ = f.seek(SeekFrom::Start(0));
        if f.write_all(out.as_bytes()).is_ok() {
            let _ = f.set_len(out.len() as u64);
        }
    });
}

static ID_COUNTER: AtomicU16 = AtomicU16::new(0);

/// Fresh message id: epoch millis + 4 hex chars from a process-local
/// counter. Honest caveat: unique per process, not globally —
/// cross-process collisions resolve by append order, and ids only need
/// uniqueness within one mailbox.
pub(crate) fn msg_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let n = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{now}{:04x}", n & 0xffff)
}

/// The spike-proven provenance header pinned to every delivered
/// message — it is how recipients learn the reply path. Agent and
/// title are sanitized first: they are agent-controlled strings headed
/// into a pane's transcript, and a `|`/newline would also corrupt the
/// mailbox line the header rides in.
pub(crate) fn provenance_header(agent: &str, title: &str, pane: &str, thread: &str) -> String {
    let agent = crate::cli::sanitize_tmux_value(agent);
    let title = crate::cli::sanitize_tmux_value(title);
    if title.is_empty() {
        format!(
            "[message from {agent} - reply via: \
             tmux-agent-sidebar msg send --to {pane} --thread {thread} \"<text>\"]"
        )
    } else {
        format!(
            "[message from {agent} ({title}, pane {pane}) - reply via: \
             tmux-agent-sidebar msg send --to {pane} --thread {thread} \"<text>\"]"
        )
    }
}

// ─── Delivery ladder: the pure decision ──────────────────────────────

/// Stable hold-reason strings. These ride in mailbox lines (field 8)
/// and surface in `msg list` output, so they are contract: never rename.
pub(crate) const HOLD_SHELL: &str = "shell";
pub(crate) const HOLD_WAITING: &str = "waiting";
pub(crate) const HOLD_DIALOG: &str = "dialog";
pub(crate) const HOLD_NOT_READY: &str = "not-ready";
pub(crate) const HOLD_PANE_GONE: &str = "pane-gone";

/// Everything [`decide`] needs, gathered fresh by the executor from one
/// poll iteration. `status` / `wait_reason` come from the pane options,
/// `foreground_cmd` from `#{pane_current_command}`, `frame` /
/// `prev_frame` from consecutive `capture-pane` reads, `agent` from the
/// recipient's `@pane_agent`.
pub(crate) struct LadderInput<'a> {
    pub(crate) pane: &'a str,
    pub(crate) status: &'a str,
    pub(crate) wait_reason: &'a str,
    pub(crate) foreground_cmd: &'a str,
    pub(crate) frame: &'a str,
    pub(crate) prev_frame: Option<&'a str>,
    pub(crate) agent: &'a str,
}

/// The outcome of the pure delivery decision. `Hold` carries the stable
/// reason string. There is no `Staged` variant: staging is an
/// executor-only outcome (it requires the post-paste frame, which the
/// decision never sees).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Deliver,
    Hold(&'static str),
}

/// Gates, in order:
///
/// 1. a shell in the foreground would execute the pasted text as a
///    command — hold. An empty foreground proceeds: tmux unset means
///    nothing to match, and agent TUIs report their own process name.
/// 2. the status pipeline already knows a permission-class dialog is up
///    (hook-driven) — hold without parsing frames.
/// 3. a dialog frame is visible (generalized prompt refusals) — hold.
///    This gate must precede readiness: claude's trust dialog renders
///    the same `❯` the input line uses.
/// 4. a `running` recipient skips readiness entirely — mid-turn input
///    queues reliably on every harness the spike probed (spike P2), and
///    queueing is the mechanism, not a fallback.
/// 5. readiness: glyph fast path, else a stable frame across two
///    consecutive captures.
pub(crate) fn decide(input: LadderInput<'_>) -> Decision {
    if !input.foreground_cmd.is_empty() && crate::tmux::is_shell_command(input.foreground_cmd) {
        return hold(input.pane, HOLD_SHELL);
    }
    if input.status == "waiting" && is_permission_wait_reason(input.wait_reason) {
        return hold(input.pane, HOLD_WAITING);
    }
    if prompt_refused(input.frame) {
        return hold(input.pane, HOLD_DIALOG);
    }
    if input.status == "running" {
        return Decision::Deliver;
    }
    if prompt_ready(input.agent, input.frame, input.prev_frame) {
        Decision::Deliver
    } else {
        hold(input.pane, HOLD_NOT_READY)
    }
}

fn hold(pane: &str, reason: &'static str) -> Decision {
    crate::debug::log(&format!("msg: hold {reason} for pane {pane}"));
    Decision::Hold(reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tas_msg_{name}_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn line(id: &str, body: &str, state: MsgState) -> MsgLine {
        MsgLine {
            epoch: 1_765_000_000,
            id: id.into(),
            from_pane: "%1".into(),
            from_agent: "claude".into(),
            kind: "note".into(),
            thread: id.into(),
            state,
            hold: String::new(),
            body: body.into(),
        }
    }

    #[test]
    fn mailbox_line_round_trips() {
        let msg = line("m1", "hello there", MsgState::Queued);
        let parsed = parse_line(msg.serialize().trim_end()).unwrap();
        assert_eq!(parsed, msg);
    }

    #[test]
    fn body_with_pipes_and_newlines_survives_the_line_format() {
        let body = "step 1 | do this\nstep 2 | then a backslash: C:\\path\n done";
        let msg = line("m2", body, MsgState::Queued);
        let serialized = msg.serialize();
        // One physical line: the newline must be escaped, not raw.
        assert_eq!(serialized.lines().count(), 1);
        assert!(serialized.contains("\\n"), "newline escaped as two chars");
        assert!(serialized.contains("C:\\\\path"), "backslash doubled");
        let parsed = parse_line(serialized.trim_end()).unwrap();
        assert_eq!(parsed.body, body);
        // The body's pipes survive: they are field 9, past splitn's cut.
        assert!(parsed.body.contains('|'));
    }

    #[test]
    fn truncated_body_is_rejected() {
        // A write that died mid-line: field 8 promises 5 bytes, the tail
        // decodes to 3.
        let bad = "1765000000|m3|%1|claude|note|m3|queued||5|hel";
        assert!(parse_line(bad).is_none());
        // A consistent line of the same shape still parses.
        let good = "1765000000|m3|%1|claude|note|m3|queued||3|hel";
        assert!(parse_line(good).is_some());
    }

    #[test]
    fn unknown_state_drops_the_line() {
        assert!(MsgState::from_str("archived").is_none());
        let bad = "1765000000|m4|%1|claude|note|m4|archived||2|hi";
        assert!(parse_line(bad).is_none());
    }

    #[test]
    fn fewer_than_ten_fields_is_rejected() {
        assert!(parse_line("1765000000|m5|%1|claude|note|m5|queued").is_none());
        assert!(parse_line("").is_none());
    }

    #[test]
    fn append_and_read_round_trip_in_file_order() {
        let dir = scratch("append_read");
        let pane = "%MSG_AR";
        append_mailbox_in(&dir, pane, &line("a1", "first", MsgState::Queued));
        append_mailbox_in(&dir, pane, &line("a2", "second", MsgState::Queued));
        let msgs = read_mailbox_in(&dir, pane);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].id, "a1", "oldest first");
        assert_eq!(msgs[1].id, "a2");
        // Reading an absent mailbox is empty, not an error.
        assert!(read_mailbox_in(&dir, "%MSG_NONE").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rewrite_transitions_only_the_matching_id() {
        let dir = scratch("rewrite");
        let pane = "%MSG_RW";
        append_mailbox_in(&dir, pane, &line("r1", "first", MsgState::Queued));
        append_mailbox_in(&dir, pane, &line("r2", "second", MsgState::Queued));
        rewrite_msg_in(&dir, pane, "r2", MsgState::Delivered, "");
        let msgs = read_mailbox_in(&dir, pane);
        assert_eq!(msgs[0].state, MsgState::Queued, "untouched line intact");
        assert_eq!(msgs[1].state, MsgState::Delivered);
        assert_eq!(msgs[1].hold, "");
        rewrite_msg_in(&dir, pane, "r1", MsgState::Staged, "dialog");
        let msgs = read_mailbox_in(&dir, pane);
        assert_eq!(msgs[0].state, MsgState::Staged);
        assert_eq!(msgs[0].hold, "dialog");
        // Unknown id: no rewrite, no corruption.
        rewrite_msg_in(&dir, pane, "missing", MsgState::Seen, "");
        assert_eq!(read_mailbox_in(&dir, pane).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mailbox_trim_keeps_the_newest_lines() {
        let dir = scratch("trim");
        let pane = "%MSG_TRIM";
        for i in 0..(MAILBOX_TRIM_THRESHOLD + 10) {
            append_mailbox_in(
                &dir,
                pane,
                &line(&format!("t{i}"), "body", MsgState::Queued),
            );
        }
        let msgs = read_mailbox_in(&dir, pane);
        assert_eq!(msgs.len(), MAILBOX_KEEP);
        assert_eq!(
            msgs[0].id,
            format!("t20"),
            "oldest kept line is the first survivor"
        );
        assert_eq!(
            msgs.last().unwrap().id,
            format!("t{}", MAILBOX_TRIM_THRESHOLD + 9)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn msg_ids_are_unique_within_a_process() {
        let a = msg_id();
        let b = msg_id();
        assert_ne!(a, b);
        assert!(a.len() > 8, "epoch millis plus a 4-hex suffix");
    }

    #[test]
    fn provenance_header_matches_the_spike_format() {
        assert_eq!(
            provenance_header("claude", "auth-refactor", "%3", "m1"),
            "[message from claude (auth-refactor, pane %3) - reply via: \
             tmux-agent-sidebar msg send --to %3 --thread m1 \"<text>\"]"
        );
        // No title: the whole parenthetical is dropped.
        assert_eq!(
            provenance_header("agy", "", "%7", "m2"),
            "[message from agy - reply via: \
             tmux-agent-sidebar msg send --to %7 --thread m2 \"<text>\"]"
        );
    }

    // ── Delivery ladder decision ─────────────────────────────────────

    fn input<'a>(
        pane: &'a str,
        status: &'a str,
        foreground: &'a str,
        frame: &'a str,
    ) -> LadderInput<'a> {
        LadderInput {
            pane,
            status,
            wait_reason: "",
            foreground_cmd: foreground,
            frame,
            prev_frame: None,
            agent: "spike-agent",
        }
    }

    #[test]
    fn a_shell_in_the_foreground_holds() {
        assert_eq!(
            decide(input("%1", "idle", "zsh", "❯ prompt")),
            Decision::Hold(HOLD_SHELL)
        );
        // The shell check is on the basename, path or not.
        assert_eq!(
            decide(input("%1", "idle", "/bin/bash", "❯ prompt")),
            Decision::Hold(HOLD_SHELL)
        );
    }

    #[test]
    fn empty_foreground_proceeds_to_the_later_gates() {
        // tmux unset: no foreground to match — the ladder keeps going
        // and lands on the readiness gate (unknown agent, unstable
        // frame → not-ready, not shell).
        assert_eq!(
            decide(input("%1", "idle", "", "some frame")),
            Decision::Hold(HOLD_NOT_READY)
        );
    }

    #[test]
    fn a_permission_class_wait_holds() {
        let mut inp = input("%1", "waiting", "", "❯ prompt");
        inp.wait_reason = "permission";
        assert_eq!(decide(inp), Decision::Hold(HOLD_WAITING));
        // A non-permission wait reason is not a delivery gate.
        let mut inp = input("%1", "waiting", "", "❯ prompt");
        inp.wait_reason = "session_resumed";
        assert_eq!(decide(inp), Decision::Hold(HOLD_NOT_READY));
    }

    #[test]
    fn a_dialog_frame_holds_before_readiness() {
        // claude's trust dialog renders the same ❯ the input line uses;
        // the refusal gate must win over the glyph fast path. With a
        // claude agent the glyph would otherwise read as ready.
        let dialog = "❯ No, exit\nIs this a project you created or one you trust?";
        let mut inp = input("%1", "idle", "", dialog);
        inp.agent = "claude";
        assert_eq!(decide(inp), Decision::Hold(HOLD_DIALOG));
        assert_eq!(
            decide(input(
                "%1",
                "idle",
                "",
                "Do you trust the contents of this project?"
            )),
            Decision::Hold(HOLD_DIALOG)
        );
    }

    #[test]
    fn running_recipients_skip_readiness() {
        // Unstable frame (prev differs), unknown agent: still deliver —
        // mid-turn queueing is the mechanism (spike P2).
        let mut inp = input("%1", "running", "node", "frame A");
        inp.prev_frame = Some("frame B");
        assert_eq!(decide(inp), Decision::Deliver);
    }

    #[test]
    fn ready_by_glyph_and_by_stable_frame() {
        let mut inp = input("%1", "idle", "", "❯ ");
        inp.agent = "claude";
        assert_eq!(decide(inp), Decision::Deliver);
        let mut inp = input("%1", "idle", "", "input box");
        inp.agent = "codex";
        inp.prev_frame = Some("input box");
        assert_eq!(decide(inp), Decision::Deliver);
    }
}
