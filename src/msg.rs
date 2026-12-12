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
use std::time::Instant;

use crate::cli::hook::handlers::status_priority::is_permission_wait_reason;
use crate::composer::{PROMPT_MAX_WAIT, PROMPT_POLL, prompt_ready, prompt_refused};
use crate::tmux::{
    PANE_AGENT, PANE_MSG_LAST, PANE_MSG_QUEUED, PANE_MSG_UNREAD, PANE_SESSION_TITLE, PANE_STATUS,
    PANE_WAIT_REASON, PaneOptionWrite,
};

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
/// (`activity::log_file_path`). Callers resolve the runtime dir once via
/// [`mailbox_path_in`]; the dir-injected seam is what keeps tests off
/// the real filesystem.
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
pub(crate) fn read_mailbox_in(dir: &Path, pane: &str) -> Vec<MsgLine> {
    crate::paths::with_pane_lock("msg", pane, || read_mailbox_locked(dir, pane))
}

/// Lock-free inner half of [`read_mailbox_in`]: the executor's
/// finalization reads the queue under the same lock that guards its
/// rewrite, and a nested `with_pane_lock` on the same scope would
/// self-conflict (flock is per open file description, even in-process).
fn read_mailbox_locked(dir: &Path, pane: &str) -> Vec<MsgLine> {
    let path = mailbox_path_in(dir, pane);
    let Ok(mut f) = crate::paths::open_read(&path) else {
        return Vec::new();
    };
    use std::io::Read;
    let mut content = String::new();
    if f.read_to_string(&mut content).is_err() {
        return Vec::new();
    }
    let lines: Vec<&str> = content.lines().filter(|l| !l.is_empty()).collect();
    // Parse the post-trim survivor set, not the pre-trim content: the
    // trim rewrites the file in place, and the returned Vec must agree
    // with what a re-read would see.
    let kept: &[&str] = if lines.len() > MAILBOX_TRIM_THRESHOLD {
        let kept = &lines[lines.len() - MAILBOX_KEEP..];
        trim_locked(&path, kept);
        kept
    } else {
        &lines[..]
    };
    kept.iter().filter_map(|l| parse_line(l)).collect()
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
/// file in place under the pane's msg lock. No-op with a debug trace
/// when the id is gone — it was either drained by the courier between
/// the append and this call, or trimmed away. Callers that already hold
/// the lock (the executor's finalization) use [`rewrite_msg_locked`].
pub(crate) fn rewrite_msg_in(dir: &Path, pane: &str, id: &str, state: MsgState, hold: &str) {
    crate::paths::with_pane_lock("msg", pane, || {
        rewrite_msg_locked(dir, pane, id, state, hold)
    })
}

/// Lock-free inner half of the mailbox rewrite: the executor's
/// finalization rewrites and reads under one held lock (a nested
/// `with_pane_lock` on the same scope would self-conflict — flock is
/// per open file description, even in-process). Also used by tests via
/// `with_pane_lock`.
fn rewrite_msg_locked(dir: &Path, pane: &str, id: &str, state: MsgState, hold: &str) {
    let path = mailbox_path_in(dir, pane);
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
            // Rewrite the matching record from its parsed form so the
            // state/hold fields are re-sanitized like a fresh append.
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
}

/// Stamp every `delivered` message in `pane`'s mailbox `seen` in one
/// locked read-modify-write — the courier pass's passive read receipt.
/// Delivered lines never carry a hold (delivery clears it), so the
/// rewrite changes nothing but the state; every other line, parseable
/// or not, is preserved verbatim like [`rewrite_msg_locked`]. A missing
/// or unreadable mailbox stamps zero.
fn mark_delivered_seen_locked(dir: &Path, pane: &str) -> usize {
    let path = mailbox_path_in(dir, pane);
    use std::io::{Read, Seek, SeekFrom, Write};
    let Ok(mut f) = crate::paths::open_read_write_private(&path) else {
        return 0;
    };
    let mut content = String::new();
    if f.read_to_string(&mut content).is_err() {
        return 0;
    }
    let mut stamped = 0usize;
    let mut out = String::with_capacity(content.len());
    for line in content.lines().filter(|l| !l.is_empty()) {
        match parse_line(line) {
            Some(mut msg) if msg.state == MsgState::Delivered => {
                msg.state = MsgState::Seen;
                msg.hold.clear();
                stamped += 1;
                out.push_str(&msg.serialize());
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    if stamped > 0 {
        let _ = f.seek(SeekFrom::Start(0));
        if f.write_all(out.as_bytes()).is_ok() {
            let _ = f.set_len(out.len() as u64);
        }
    }
    stamped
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
    format!("{now}{:04x}", n)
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

// ─── Delivery ladder: the executor ───────────────────────────────────

/// Result of one [`deliver`] attempt. `Staged` is executor-only: the
/// text was pasted but the Enter was withheld because a dialog frame
/// appeared after the paste — it sits unsubmitted in the recipient's
/// composer, visible to the human.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DeliveryOutcome {
    Delivered,
    Staged,
    Held(&'static str),
}

/// tmux surface the executor needs. A trait (rather than direct
/// `tmux::` calls) so the poll/paste/enter choreography is unit-testable
/// against a recording fake; [`RealMsgTmux`] is the production impl.
///
/// Deviations from the plan's method list, each forced by the plan's own
/// semantics: `pane_options` also returns the recipient's `@pane_agent`
/// (the readiness gate's glyph fast path needs the *recipient's*
/// agent); `session_title` fetches the sender's title for the
/// provenance header's parenthetical; `set_queued` marks/clears the
/// courier flag on hold and staged outcomes.
pub(crate) trait MsgTmux {
    fn pane_exists(&self, pane: &str) -> bool;
    fn current_command(&self, pane: &str) -> String;
    /// `(status, wait_reason, agent)` from the pane options.
    fn pane_options(&self, pane: &str) -> (String, String, String);
    fn capture(&self, pane: &str) -> String;
    fn paste(&self, pane: &str, text: &str) -> Result<(), String>;
    fn enter(&self, pane: &str) -> Result<(), String>;
    fn session_title(&self, pane: &str) -> String;
    /// Record a delivery: `@pane_msg_unread` incremented, `@pane_msg_last`
    /// set to `delivered_id`, and `@pane_msg_queued` cleared when
    /// `queue_empty`. Called inside the mailbox lock so the increment
    /// cannot be lost to a concurrent sender.
    fn set_msg_options(&self, pane: &str, delivered_id: &str, queue_empty: bool);
    /// Set or clear the courier flag `@pane_msg_queued`.
    fn set_queued(&self, pane: &str, queued: bool);
}

/// Production [`MsgTmux`] over the shared tmux helpers.
pub(crate) struct RealMsgTmux;

impl MsgTmux for RealMsgTmux {
    fn pane_exists(&self, pane: &str) -> bool {
        // Same shape as `tmux::pane_session_name`: a failed
        // display-message (pane gone) reads as empty.
        !crate::tmux::display_message(pane, "#{pane_id}").is_empty()
    }
    fn current_command(&self, pane: &str) -> String {
        crate::tmux::display_message(pane, "#{pane_current_command}")
    }
    fn pane_options(&self, pane: &str) -> (String, String, String) {
        match crate::tmux::get_pane_options(pane, &[PANE_STATUS, PANE_WAIT_REASON, PANE_AGENT]) {
            Some(values) => (
                values.first().cloned().unwrap_or_default(),
                values.get(1).cloned().unwrap_or_default(),
                values.get(2).cloned().unwrap_or_default(),
            ),
            None => (String::new(), String::new(), String::new()),
        }
    }
    fn capture(&self, pane: &str) -> String {
        crate::tmux::run_tmux_capture_raw(&["capture-pane", "-p", "-t", pane]).unwrap_or_default()
    }
    fn paste(&self, pane: &str, text: &str) -> Result<(), String> {
        crate::tmux::paste_to_pane(pane, text)
    }
    fn enter(&self, pane: &str) -> Result<(), String> {
        crate::tmux::send_key(pane, "Enter")
    }
    fn session_title(&self, pane: &str) -> String {
        crate::tmux::get_pane_option_value(pane, PANE_SESSION_TITLE)
    }
    fn set_msg_options(&self, pane: &str, delivered_id: &str, queue_empty: bool) {
        let current = crate::tmux::get_pane_option_value(pane, PANE_MSG_UNREAD);
        let unread_next = bump_unread(&current);
        let mut writes = vec![
            PaneOptionWrite::Set {
                key: PANE_MSG_UNREAD,
                value: &unread_next,
            },
            PaneOptionWrite::Set {
                key: PANE_MSG_LAST,
                value: delivered_id,
            },
        ];
        if queue_empty {
            writes.push(PaneOptionWrite::Unset {
                key: PANE_MSG_QUEUED,
            });
        }
        crate::tmux::apply_pane_options(pane, &writes);
    }
    fn set_queued(&self, pane: &str, queued: bool) {
        let write = if queued {
            PaneOptionWrite::Set {
                key: PANE_MSG_QUEUED,
                value: "1",
            }
        } else {
            PaneOptionWrite::Unset {
                key: PANE_MSG_QUEUED,
            }
        };
        crate::tmux::apply_pane_options(pane, &[write]);
    }
}

/// Next value for `@pane_msg_unread` given the current raw option
/// value. A missing or unparseable count reads as 0 — the option is
/// written by several processes and a garbage value must not wedge the
/// counter.
fn bump_unread(current: &str) -> String {
    (current.trim().parse::<u32>().unwrap_or(0) + 1).to_string()
}

/// Deliver one message to `to` through the ladder. Holds leave the
/// mailbox line queued and mark the pane for the sidebar's courier.
/// Callers resolve the mailbox directory via [`deliver_in`]; the sidebar
/// worker (phase 2) reuses the same seam.
pub(crate) fn deliver_in(
    dir: &Path,
    to: &str,
    msg: &MsgLine,
    tmux: &dyn MsgTmux,
) -> DeliveryOutcome {
    deliver_in_until(dir, to, msg, tmux, PROMPT_MAX_WAIT)
}

/// [`deliver_in`] with an injectable poll deadline (test seam for the
/// not-ready timeout, which otherwise costs the full 8s cap).
pub(crate) fn deliver_in_until(
    dir: &Path,
    to: &str,
    msg: &MsgLine,
    tmux: &dyn MsgTmux,
    max_wait: std::time::Duration,
) -> DeliveryOutcome {
    if !tmux.pane_exists(to) {
        return DeliveryOutcome::Held(HOLD_PANE_GONE);
    }
    let outcome = deliver_to_pane(dir, to, msg, tmux, max_wait);
    if let DeliveryOutcome::Held(reason) = outcome {
        // The line stays queued; persist the hold reason into it and
        // mark the pane so the sidebar's courier worker drains it at
        // the next idle window. Pane-gone cannot take options (the
        // dead-pane sweep clears them anyway) and must not touch the
        // mailbox.
        if reason != HOLD_PANE_GONE {
            crate::paths::with_pane_lock("msg", to, || {
                rewrite_msg_locked(dir, to, &msg.id, MsgState::Queued, reason);
                tmux.set_queued(to, true);
            });
        }
    }
    outcome
}

fn deliver_to_pane(
    dir: &Path,
    to: &str,
    msg: &MsgLine,
    tmux: &dyn MsgTmux,
    max_wait: std::time::Duration,
) -> DeliveryOutcome {
    // Poll for a delivery window: one pure decide() per iteration on
    // fresh reads. Definitive holds return at once; not-ready keeps
    // polling — readiness is exactly what the poll is for — until the
    // cap falls back to a not-ready hold (spawn-prompt parity).
    let deadline = Instant::now() + max_wait;
    let mut prev_frame: Option<String> = None;
    loop {
        let (status, wait_reason, agent) = tmux.pane_options(to);
        let foreground_cmd = tmux.current_command(to);
        let frame = tmux.capture(to);
        let decision = decide(LadderInput {
            pane: to,
            status: &status,
            wait_reason: &wait_reason,
            foreground_cmd: &foreground_cmd,
            frame: &frame,
            prev_frame: prev_frame.as_deref(),
            agent: &agent,
        });
        match decision {
            Decision::Deliver => break,
            Decision::Hold(HOLD_NOT_READY) => {}
            Decision::Hold(reason) => return DeliveryOutcome::Held(reason),
        }
        if Instant::now() >= deadline {
            return DeliveryOutcome::Held(HOLD_NOT_READY);
        }
        std::thread::sleep(PROMPT_POLL);
        prev_frame = Some(frame);
    }

    // Paste, then verify the frame again before the Enter — the spike
    // proved the Enter alone can approve a permission dialog that
    // appeared mid-sequence (spike P3 / TOCTOU backstop).
    let title = tmux.session_title(&msg.from_pane);
    let header = provenance_header(&msg.from_agent, &title, &msg.from_pane, &msg.thread);
    if let Err(err) = tmux.paste(to, &format!("{}\n{}", header, msg.body)) {
        crate::debug::log(&format!(
            "msg: paste into {to} failed ({err}); leaving queued"
        ));
        return DeliveryOutcome::Held(HOLD_NOT_READY);
    }
    if prompt_refused(&tmux.capture(to)) {
        // The text sits unsubmitted in the composer, visible to the
        // human; the courier never Enters it and will not re-paste (it
        // drains queued lines only). No unread bump: nothing was
        // delivered.
        crate::paths::with_pane_lock("msg", to, || {
            rewrite_msg_locked(dir, to, &msg.id, MsgState::Staged, HOLD_DIALOG);
            let queued_left = read_mailbox_locked(dir, to)
                .iter()
                .any(|m| m.state == MsgState::Queued);
            tmux.set_queued(to, queued_left);
        });
        return DeliveryOutcome::Staged;
    }

    if let Err(err) = tmux.enter(to) {
        // The paste landed but the Enter failed: same visible shape as
        // staged — text unsubmitted in the composer. The message is not
        // queued again, or the courier would re-paste over it.
        crate::debug::log(&format!(
            "msg: enter into {to} failed ({err}); leaving staged"
        ));
        crate::paths::with_pane_lock("msg", to, || {
            rewrite_msg_locked(dir, to, &msg.id, MsgState::Staged, "");
        });
        return DeliveryOutcome::Staged;
    }

    // Delivered: rewrite under the mailbox lock together with the
    // option writes, so a concurrent sender cannot interleave between
    // the state change and the unread increment (design decision 8).
    crate::paths::with_pane_lock("msg", to, || {
        rewrite_msg_locked(dir, to, &msg.id, MsgState::Delivered, "");
        let queued_left = read_mailbox_locked(dir, to)
            .iter()
            .any(|m| m.state == MsgState::Queued);
        tmux.set_msg_options(to, &msg.id, queued_left);
    });
    crate::cli::notify_focus::notify_sidebars_of_pane(to);
    DeliveryOutcome::Delivered
}

// ─── Courier drain ───────────────────────────────────────────────────

/// Deliver every queued message for `to`, oldest first. Stops at the
/// first message the ladder will not deliver now — a `Held` outcome, or
/// a `Staged` one (text already sits unsubmitted in the composer; the
/// next paste would land on top of it and one Enter would submit both).
/// Returns the delivered count. The delivered message flips the
/// recipient to `running`, so a remaining queue naturally waits for the
/// next idle window.
///
/// Each pass also carries the passive seen receipt: a recipient that
/// has gone `running` since the pass was queued (the snapshot saw idle;
/// a direct send delivered meanwhile and fed the turn now in flight)
/// has consumed its `delivered` messages, so they are stamped `seen`
/// before the drain. Reading the status first keeps messages this pass
/// delivers from stamping themselves — they wait for a later pass to
/// confirm consumption.
pub(crate) fn drain_due(dir: &Path, to: &str, tmux: &dyn MsgTmux) -> usize {
    let (status, _, _) = tmux.pane_options(to);
    let queued: Vec<MsgLine> = crate::paths::with_pane_lock("msg", to, || {
        if status == "running" {
            mark_delivered_seen_locked(dir, to);
        }
        read_mailbox_locked(dir, to)
            .into_iter()
            .filter(|m| m.state == MsgState::Queued)
            .collect()
    });
    let mut delivered = 0;
    for msg in queued {
        match deliver_in(dir, to, &msg, tmux) {
            DeliveryOutcome::Delivered => delivered += 1,
            DeliveryOutcome::Staged | DeliveryOutcome::Held(_) => break,
        }
    }
    delivered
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
        let rewrite = |id: &str, state: MsgState, hold: &str| {
            crate::paths::with_pane_lock("msg", pane, || {
                rewrite_msg_locked(&dir, pane, id, state, hold)
            })
        };
        append_mailbox_in(&dir, pane, &line("r1", "first", MsgState::Queued));
        append_mailbox_in(&dir, pane, &line("r2", "second", MsgState::Queued));
        rewrite("r2", MsgState::Delivered, "");
        let msgs = read_mailbox_in(&dir, pane);
        assert_eq!(msgs[0].state, MsgState::Queued, "untouched line intact");
        assert_eq!(msgs[1].state, MsgState::Delivered);
        assert_eq!(msgs[1].hold, "");
        rewrite("r1", MsgState::Staged, "dialog");
        let msgs = read_mailbox_in(&dir, pane);
        assert_eq!(msgs[0].state, MsgState::Staged);
        assert_eq!(msgs[0].hold, "dialog");
        // Unknown id: no rewrite, no corruption.
        rewrite("missing", MsgState::Seen, "");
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
        assert_eq!(msgs[0].id, "t20", "oldest kept line is the first survivor");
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

    #[test]
    fn bump_unread_parses_or_resets() {
        assert_eq!(bump_unread("0"), "1");
        assert_eq!(bump_unread("7"), "8");
        assert_eq!(bump_unread(""), "1", "missing option counts as zero");
        assert_eq!(bump_unread("garbage"), "1");
    }
}

// ─── Executor unit tests (no tmux: the IPC gate blocks every real call,
// so the fake is the only tmux the executor sees) ─────────────────────

#[cfg(test)]
mod executor_tests {
    use super::*;
    use std::cell::RefCell;

    struct FakeTmux {
        exists: bool,
        status: String,
        wait_reason: String,
        agent: String,
        foreground: String,
        title: String,
        /// Frames returned by consecutive `capture` calls; the last one
        /// repeats once the sequence runs out.
        captures: Vec<String>,
        paste_fails: bool,
        enter_fails: bool,
        capture_idx: std::cell::Cell<usize>,
        calls: RefCell<Vec<String>>,
        pasted: RefCell<Vec<String>>,
        queued_marks: RefCell<Vec<bool>>,
        msg_options: RefCell<Vec<(String, bool)>>,
    }

    impl FakeTmux {
        fn ready(pane_agent: &str) -> Self {
            Self {
                exists: true,
                status: "idle".into(),
                wait_reason: String::new(),
                agent: pane_agent.into(),
                foreground: String::new(),
                title: String::new(),
                captures: vec!["input box".into()],
                paste_fails: false,
                enter_fails: false,
                capture_idx: std::cell::Cell::new(0),
                calls: RefCell::new(Vec::new()),
                pasted: RefCell::new(Vec::new()),
                queued_marks: RefCell::new(Vec::new()),
                msg_options: RefCell::new(Vec::new()),
            }
        }

        fn call(&self, what: &str) {
            self.calls.borrow_mut().push(what.into());
        }
    }

    impl MsgTmux for FakeTmux {
        fn pane_exists(&self, _: &str) -> bool {
            self.exists
        }
        fn current_command(&self, _: &str) -> String {
            self.foreground.clone()
        }
        fn pane_options(&self, _: &str) -> (String, String, String) {
            (
                self.status.clone(),
                self.wait_reason.clone(),
                self.agent.clone(),
            )
        }
        fn capture(&self, _: &str) -> String {
            let idx = self.capture_idx.get();
            let frame = self
                .captures
                .get(idx)
                .unwrap_or_else(|| self.captures.last().unwrap())
                .clone();
            self.capture_idx.set(idx + 1);
            frame
        }
        fn paste(&self, _: &str, text: &str) -> Result<(), String> {
            self.call("paste");
            self.pasted.borrow_mut().push(text.into());
            if self.paste_fails {
                Err("paste boom".into())
            } else {
                Ok(())
            }
        }
        fn enter(&self, _: &str) -> Result<(), String> {
            self.call("enter");
            if self.enter_fails {
                Err("enter boom".into())
            } else {
                Ok(())
            }
        }
        fn session_title(&self, _: &str) -> String {
            self.title.clone()
        }
        fn set_msg_options(&self, _: &str, delivered_id: &str, queue_empty: bool) {
            self.call("set_msg_options");
            self.msg_options
                .borrow_mut()
                .push((delivered_id.into(), queue_empty));
        }
        fn set_queued(&self, _: &str, queued: bool) {
            self.call("set_queued");
            self.queued_marks.borrow_mut().push(queued);
        }
    }

    fn test_msg(id: &str) -> MsgLine {
        MsgLine {
            epoch: 1,
            id: id.into(),
            from_pane: "%1".into(),
            from_agent: "claude".into(),
            kind: "note".into(),
            thread: id.into(),
            state: MsgState::Queued,
            hold: String::new(),
            body: "hello".into(),
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tas_msg_exec_{name}_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn holds_without_polling_on_definitive_gates() {
        // Shell foreground: held at once, nothing pasted, pane marked
        // queued for the courier.
        let mut tmux = FakeTmux::ready("codex");
        tmux.foreground = "zsh".into();
        let dir = scratch("hold_shell");
        append_mailbox_in(&dir, "%9", &test_msg("h1"));
        let outcome = deliver_in_until(
            &dir,
            "%9",
            &test_msg("h1"),
            &tmux,
            std::time::Duration::ZERO,
        );
        assert_eq!(outcome, DeliveryOutcome::Held(HOLD_SHELL));
        assert!(!tmux.calls.borrow().iter().any(|c| c == "paste"));
        assert_eq!(tmux.queued_marks.borrow().last(), Some(&true));
        // The hold reason is persisted into the mailbox line — the
        // inbox and `msg list` read it from there, not from stdout.
        let mailbox = std::fs::read_to_string(mailbox_path_in(&dir, "%9")).unwrap();
        assert!(mailbox.contains("|queued|shell|"), "mailbox: {mailbox:?}");

        // Permission-class waiting: same shape.
        let mut tmux = FakeTmux::ready("codex");
        tmux.status = "waiting".into();
        tmux.wait_reason = "permission".into();
        let dir = scratch("hold_waiting");
        let outcome = deliver_in_until(
            &dir,
            "%9",
            &test_msg("h2"),
            &tmux,
            std::time::Duration::ZERO,
        );
        assert_eq!(outcome, DeliveryOutcome::Held(HOLD_WAITING));

        // Dialog frame: refusal beats the glyph fast path.
        let mut tmux = FakeTmux::ready("claude");
        tmux.captures = vec!["❯ No, exit\nIs this a project you created or one you trust?".into()];
        let dir = scratch("hold_dialog");
        let outcome = deliver_in_until(
            &dir,
            "%9",
            &test_msg("h3"),
            &tmux,
            std::time::Duration::ZERO,
        );
        assert_eq!(outcome, DeliveryOutcome::Held(HOLD_DIALOG));

        // Pane gone: held without touching any options.
        let mut tmux = FakeTmux::ready("codex");
        tmux.exists = false;
        let dir = scratch("hold_gone");
        let outcome = deliver_in_until(
            &dir,
            "%9",
            &test_msg("h4"),
            &tmux,
            std::time::Duration::ZERO,
        );
        assert_eq!(outcome, DeliveryOutcome::Held(HOLD_PANE_GONE));
        assert!(
            tmux.queued_marks.borrow().is_empty(),
            "no options on a dead pane"
        );
    }

    #[test]
    fn not_ready_polls_then_times_out() {
        // Never-ready frames: with a zero deadline the first poll
        // iteration times out into the not-ready hold without sleeping.
        let tmux = FakeTmux::ready("codex");
        let dir = scratch("timeout");
        let outcome = deliver_in_until(
            &dir,
            "%9",
            &test_msg("h5"),
            &tmux,
            std::time::Duration::ZERO,
        );
        assert_eq!(outcome, DeliveryOutcome::Held(HOLD_NOT_READY));
        assert!(!tmux.calls.borrow().iter().any(|c| c == "paste"));
    }

    #[test]
    fn ready_after_one_stable_frame_delivers() {
        // Stable-frame agent: iteration 1 is not-ready (no prev frame),
        // iteration 2 sees the same frame again and delivers. Exercises
        // the poll loop's continue path.
        let tmux = FakeTmux::ready("codex");
        let dir = scratch("poll_ready");
        let outcome = deliver_in(&dir, "%9", &test_msg("d1"), &tmux);
        assert_eq!(outcome, DeliveryOutcome::Delivered);
        let pasted = tmux.pasted.borrow();
        assert_eq!(pasted.len(), 1);
        assert!(
            pasted[0].starts_with("[message from claude"),
            "provenance header first"
        );
        assert!(pasted[0].ends_with("hello"), "body last");
        assert_eq!(tmux.calls.borrow().last().unwrap(), "set_msg_options");
    }

    #[test]
    fn dialog_after_paste_stages_and_never_enters() {
        // Spike P3 backstop: the frame is clean at paste time, the
        // trust dialog appears before the Enter. The message must be
        // staged, the Enter must never fire, and the courier flag must
        // clear (nothing left queued). claude takes the glyph fast path
        // on poll iteration 1, so the second capture is the post-paste
        // frame.
        let mut tmux = FakeTmux::ready("claude");
        tmux.captures = vec![
            "❯ ".into(),
            "Do you trust the contents of this project?".into(),
        ];
        let dir = scratch("staged");
        append_mailbox_in(&dir, "%9", &test_msg("s1"));
        let outcome = deliver_in(&dir, "%9", &test_msg("s1"), &tmux);
        assert_eq!(outcome, DeliveryOutcome::Staged);
        let calls = tmux.calls.borrow();
        assert_eq!(
            calls.iter().filter(|c| *c == "enter").count(),
            0,
            "the Enter must never fire on a dialog"
        );
        assert_eq!(calls.iter().filter(|c| *c == "paste").count(), 1);
        drop(calls);
        let msgs = read_mailbox_in(&dir, "%9");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].state, MsgState::Staged);
        assert_eq!(msgs[0].hold, HOLD_DIALOG);
        assert_eq!(tmux.queued_marks.borrow().last(), Some(&false));
    }

    #[test]
    fn delivery_rewrites_state_and_marks_options() {
        // A queued sibling stays behind, so the courier flag must stay
        // set while the delivered message is recorded.
        let tmux = FakeTmux::ready("codex");
        let dir = scratch("delivered");
        append_mailbox_in(&dir, "%9", &test_msg("q1"));
        append_mailbox_in(&dir, "%9", &test_msg("q2"));
        let outcome = deliver_in(&dir, "%9", &test_msg("q1"), &tmux);
        assert_eq!(outcome, DeliveryOutcome::Delivered);
        let msgs = read_mailbox_in(&dir, "%9");
        assert_eq!(msgs[0].state, MsgState::Delivered);
        assert_eq!(msgs[0].hold, "");
        assert_eq!(msgs[1].state, MsgState::Queued, "sibling untouched");
        assert_eq!(
            tmux.msg_options.borrow().last(),
            Some(&("q1".into(), true)),
            "msg_last set, queued flag kept while a sibling waits"
        );

        // Without a sibling, the flag clears.
        let tmux = FakeTmux::ready("codex");
        let dir = scratch("delivered_last");
        append_mailbox_in(&dir, "%9", &test_msg("q3"));
        let outcome = deliver_in(&dir, "%9", &test_msg("q3"), &tmux);
        assert_eq!(outcome, DeliveryOutcome::Delivered);
        assert_eq!(
            tmux.msg_options.borrow().last(),
            Some(&("q3".into(), false))
        );
    }

    #[test]
    fn paste_failure_leaves_the_message_queued() {
        let mut tmux = FakeTmux::ready("codex");
        tmux.paste_fails = true;
        let dir = scratch("paste_fail");
        let outcome = deliver_in(&dir, "%9", &test_msg("p1"), &tmux);
        assert_eq!(outcome, DeliveryOutcome::Held(HOLD_NOT_READY));
        assert_eq!(
            tmux.calls.borrow().iter().filter(|c| *c == "enter").count(),
            0
        );
    }

    #[test]
    fn enter_failure_stages_instead_of_requeuing() {
        // Requeueing would make the courier re-paste over text that is
        // already sitting in the composer — staged is the honest shape.
        let mut tmux = FakeTmux::ready("codex");
        tmux.enter_fails = true;
        let dir = scratch("enter_fail");
        append_mailbox_in(&dir, "%9", &test_msg("e1"));
        let outcome = deliver_in(&dir, "%9", &test_msg("e1"), &tmux);
        assert_eq!(outcome, DeliveryOutcome::Staged);
        let msgs = read_mailbox_in(&dir, "%9");
        assert_eq!(msgs[0].state, MsgState::Staged);
        assert_eq!(msgs[0].hold, "");
    }

    #[test]
    fn drain_delivers_until_the_first_stall() {
        // Three queued messages: the first delivers, the second holds
        // (shell appears), the drain stops — the third stays queued for
        // the next idle window.
        let mut tmux = FakeTmux::ready("codex");
        tmux.captures = vec![
            "input box".into(), // msg 1 poll 1: not-ready (no prev)
            "input box".into(), // msg 1 poll 2: stable → deliver
            "input box".into(), // msg 2 poll 1: not-ready
        ];
        let dir = scratch("drain");
        append_mailbox_in(&dir, "%9", &test_msg("q1"));
        append_mailbox_in(&dir, "%9", &test_msg("q2"));
        append_mailbox_in(&dir, "%9", &test_msg("q3"));
        // The shell gate is consulted per poll iteration; flip it on
        // after the first delivery by making current_command a shell
        // from the start would hold msg 1 too. Instead: give the fake a
        // foreground that turns into a shell after msg 1 delivered —
        // simplest is two fakes… but drain_due takes one. Use a shell
        // foreground only for msg 2 by counting pastes.
        struct FlipFlop<'a>(&'a FakeTmux);
        impl MsgTmux for FlipFlop<'_> {
            fn pane_exists(&self, p: &str) -> bool {
                self.0.pane_exists(p)
            }
            fn current_command(&self, p: &str) -> String {
                // After one paste (msg 1 delivered), the foreground is a
                // shell: msg 2 holds.
                if !self.0.pasted.borrow().is_empty() {
                    "zsh".into()
                } else {
                    self.0.current_command(p)
                }
            }
            fn pane_options(&self, p: &str) -> (String, String, String) {
                self.0.pane_options(p)
            }
            fn capture(&self, p: &str) -> String {
                self.0.capture(p)
            }
            fn paste(&self, p: &str, t: &str) -> Result<(), String> {
                self.0.paste(p, t)
            }
            fn enter(&self, p: &str) -> Result<(), String> {
                self.0.enter(p)
            }
            fn session_title(&self, p: &str) -> String {
                self.0.session_title(p)
            }
            fn set_msg_options(&self, p: &str, id: &str, q: bool) {
                self.0.set_msg_options(p, id, q)
            }
            fn set_queued(&self, p: &str, q: bool) {
                self.0.set_queued(p, q)
            }
        }
        let delivered = drain_due(&dir, "%9", &FlipFlop(&tmux));
        assert_eq!(delivered, 1);
        let msgs = read_mailbox_in(&dir, "%9");
        assert_eq!(msgs[0].state, MsgState::Delivered);
        assert_eq!(msgs[1].state, MsgState::Queued, "held at the shell gate");
        assert_eq!(msgs[1].hold, HOLD_SHELL);
        assert_eq!(msgs[2].state, MsgState::Queued, "never attempted");
        // One Enter per delivered message only.
        assert_eq!(
            tmux.calls.borrow().iter().filter(|c| *c == "enter").count(),
            1
        );
    }

    #[test]
    fn drain_stops_on_a_staged_message() {
        // A staged message leaves text unsubmitted in the composer; the
        // drain must not paste the next message on top of it.
        let mut tmux = FakeTmux::ready("claude");
        tmux.captures = vec![
            "❯ ".into(),                                         // q1 poll: ready
            "Do you trust the contents of this project?".into(), // q1 post-paste: stage
        ];
        let dir = scratch("drain_staged");
        append_mailbox_in(&dir, "%9", &test_msg("s1"));
        append_mailbox_in(&dir, "%9", &test_msg("s2"));
        let delivered = drain_due(&dir, "%9", &tmux);
        assert_eq!(delivered, 0);
        let msgs = read_mailbox_in(&dir, "%9");
        assert_eq!(msgs[0].state, MsgState::Staged);
        assert_eq!(msgs[1].state, MsgState::Queued, "never attempted");
    }

    #[test]
    fn drain_with_nothing_queued_is_a_noop() {
        let tmux = FakeTmux::ready("codex");
        let dir = scratch("drain_empty");
        assert_eq!(drain_due(&dir, "%9", &tmux), 0);
        assert!(tmux.calls.borrow().is_empty());
    }

    #[test]
    fn drain_stamps_delivered_messages_seen_when_running() {
        // The pass was queued while the pane was idle; by the time it
        // runs, a direct send has delivered m1 and the recipient flipped
        // to running — the turn m1 fed is in flight, so m1 is seen. m2
        // is delivered by this pass (running skips readiness) and stays
        // delivered until a later pass confirms consumption.
        let mut tmux = FakeTmux::ready("codex");
        tmux.status = "running".into();
        let dir = scratch("drain_seen");
        let mut m1 = test_msg("m1");
        m1.state = MsgState::Delivered;
        append_mailbox_in(&dir, "%9", &m1);
        append_mailbox_in(&dir, "%9", &test_msg("m2"));
        let delivered = drain_due(&dir, "%9", &tmux);
        assert_eq!(delivered, 1);
        let msgs = read_mailbox_in(&dir, "%9");
        assert_eq!(msgs[0].state, MsgState::Seen, "delivered before the pass");
        assert_eq!(msgs[0].hold, "");
        assert_eq!(
            msgs[1].state,
            MsgState::Delivered,
            "delivered by this pass, not stamped by it"
        );
    }

    #[test]
    fn drain_leaves_delivered_messages_alone_when_idle() {
        // An idle recipient has not visibly consumed anything: the
        // delivered message keeps waiting for its receipt while the
        // queued one still delivers.
        let tmux = FakeTmux::ready("codex");
        let dir = scratch("drain_seen_idle");
        let mut m1 = test_msg("m1");
        m1.state = MsgState::Delivered;
        append_mailbox_in(&dir, "%9", &m1);
        append_mailbox_in(&dir, "%9", &test_msg("m2"));
        let delivered = drain_due(&dir, "%9", &tmux);
        assert_eq!(delivered, 1);
        let msgs = read_mailbox_in(&dir, "%9");
        assert_eq!(msgs[0].state, MsgState::Delivered);
        assert_eq!(msgs[1].state, MsgState::Delivered);
    }

    #[test]
    fn drain_stamps_nothing_when_the_mailbox_has_no_delivered_lines() {
        // Queued-only mailbox on a running pane: the upgrade pass runs
        // and finds nothing to stamp, and the drain is unaffected.
        let mut tmux = FakeTmux::ready("codex");
        tmux.status = "running".into();
        let dir = scratch("drain_seen_none");
        append_mailbox_in(&dir, "%9", &test_msg("m1"));
        assert_eq!(drain_due(&dir, "%9", &tmux), 1);
        assert_eq!(read_mailbox_in(&dir, "%9")[0].state, MsgState::Delivered);
        // A missing mailbox stamps zero too (no pane_options call was
        // wasted — the fake always answers, the file simply is not
        // there).
        let dir = scratch("drain_seen_absent");
        assert_eq!(drain_due(&dir, "%9", &tmux), 0);
    }
}
