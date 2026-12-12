//! `msg` subcommand — inter-agent messaging from scripts, slash
//! commands, and agents (docs/agent-messaging-plan.md).
//!
//! Transport is the house doctrine: no daemon, no sockets — this
//! process resolves the target from one tmux listing, appends the
//! message to the recipient's mailbox file, and runs the delivery
//! ladder once. Holds keep the line queued for the sidebar's courier.
//!
//! Exit codes follow the house pattern (`todo`): bad usage exits 2, a
//! refused or unresolvable request exits 1 with a stderr line, success
//! exits 0 — including a queued message, which is not an error.

use std::io::Read;
use std::path::Path;

use crate::msg::{
    DeliveryOutcome, MsgLine, MsgState, RealMsgTmux, append_mailbox_in, deliver_in, msg_id,
    read_mailbox_in, rewrite_msg_in,
};
use crate::tmux::{
    PANE_ACCEPT_MSGS, PANE_AGENT, PANE_PAIR_THREAD, PANE_PAIR_WITH, PaneOptionWrite,
    apply_pane_options, fetch_pane_listing, get_option, get_pane_option_value,
};
use crate::{cli, time, tmux};

const USAGE: &str = "\
usage: tmux-agent-sidebar msg send --to <pane> [--thread <id>] [--kind note|task|reply] [--stdin] <text...>
       tmux-agent-sidebar msg list [--pane <id>] [--state <state>] [--since <epoch>]
       tmux-agent-sidebar msg pair <a> <b> [--thread <id>]
       tmux-agent-sidebar msg unpair <a>
       tmux-agent-sidebar msg id";

/// Bodies above this many bytes are refused at the CLI: bracketed-
/// pasting a novel into a TUI is hostile, and long content belongs in a
/// file the body points to.
const BODY_CAP_BYTES: usize = 4096;

/// Resolve the runtime dir and dispatch. The mailbox files live in the
/// runtime dir; the tmux reads happen inline.
pub fn cmd_msg(args: &[String]) -> i32 {
    cmd_msg_in(&crate::paths::runtime_dir(), args)
}

/// Testable core: operates on an explicit runtime directory so tests
/// never touch the real one.
pub(crate) fn cmd_msg_in(dir: &Path, args: &[String]) -> i32 {
    let Some(sub) = args.first().map(String::as_str) else {
        eprintln!("{USAGE}");
        return 2;
    };
    match sub {
        "send" => cmd_send(
            dir,
            &args[1..],
            &std::env::var("TMUX_PANE").unwrap_or_default(),
        ),
        "list" => cmd_list(dir, &args[1..]),
        "pair" => cmd_pair(&args[1..]),
        "unpair" => cmd_unpair(&args[1..]),
        "id" => {
            println!("{}", msg_id());
            0
        }
        _ => {
            eprintln!("error: unknown msg subcommand {sub:?}\n{USAGE}");
            2
        }
    }
}

// ─── send ────────────────────────────────────────────────────────────

fn cmd_send(dir: &Path, args: &[String], sender_pane: &str) -> i32 {
    let mut to: Option<String> = None;
    let mut thread: Option<String> = None;
    let mut kind = "note".to_string();
    let mut stdin_body = false;
    let mut text: Vec<String> = Vec::new();
    let mut iter = args.iter().peekable();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--to" => to = iter.next().cloned(),
            "--thread" => thread = iter.next().cloned(),
            "--kind" => {
                let Some(k) = iter.next() else {
                    eprintln!("error: --kind needs a value\n{USAGE}");
                    return 2;
                };
                kind = k.clone();
            }
            "--stdin" => stdin_body = true,
            _ => text.push(arg.clone()),
        }
    }
    if !matches!(kind.as_str(), "note" | "task" | "reply") {
        eprintln!("error: unknown --kind {kind:?} (note|task|reply)\n{USAGE}");
        return 2;
    }
    let Some(raw_to) = to else {
        eprintln!("error: --to is required\n{USAGE}");
        return 2;
    };
    let to = match resolve_target(&raw_to) {
        Ok(pane) => pane,
        Err(ResolveError::Tmux) => {
            eprintln!("error: tmux pane listing failed");
            return 1;
        }
        Err(ResolveError::NotFound) => {
            eprintln!("error: no pane matches {raw_to:?}");
            return 1;
        }
        Err(ResolveError::Ambiguous(candidates)) => {
            eprintln!("error: ambiguous target {raw_to:?}; candidates:");
            for candidate in candidates {
                eprintln!("  {candidate}");
            }
            return 2;
        }
    };

    let body = if stdin_body {
        let mut buf = String::new();
        if std::io::stdin().read_to_string(&mut buf).is_err() {
            eprintln!("error: failed to read message body from stdin");
            return 1;
        }
        buf.trim().to_string()
    } else {
        text.join(" ").trim().to_string()
    };
    if body.is_empty() {
        eprintln!("error: message body is empty\n{USAGE}");
        return 2;
    }
    if body.len() > BODY_CAP_BYTES {
        eprintln!(
            "error: message body is {} bytes (cap {BODY_CAP_BYTES}); long content belongs in a file the body points to",
            body.len()
        );
        return 2;
    }

    // Consent: a send from a pane that carries an agent is
    // agent-initiated and needs the recipient's opt-in. A human send
    // (no TMUX_PANE, or a plain shell pane) is unrestricted — the human
    // is the authority.
    let sender_agent = if sender_pane.is_empty() {
        String::new()
    } else {
        get_pane_option_value(sender_pane, PANE_AGENT)
    };
    if !sender_agent.trim().is_empty() {
        let consented = get_pane_option_value(&to, PANE_ACCEPT_MSGS).trim() == "1"
            || get_option(tmux::SIDEBAR_MSG_ACCEPT)
                .map(|v| v.trim() == "1")
                .unwrap_or(false);
        if !consented {
            eprintln!(
                "error: recipient has not consented to agent-initiated messages \
                 (set @pane_accept_msgs 1 on {to}, or @sidebar_msg_accept 1 globally)"
            );
            return 1;
        }
    }

    let id = msg_id();
    let reply_thread = thread.clone().unwrap_or_else(|| id.clone());
    let line = MsgLine {
        epoch: time::now_epoch_secs(),
        id: id.clone(),
        from_pane: sender_pane.to_string(),
        from_agent: if sender_agent.trim().is_empty() {
            "human".into()
        } else {
            sender_agent.trim().to_string()
        },
        kind,
        thread: reply_thread,
        state: MsgState::Queued,
        hold: String::new(),
        body,
    };
    append_mailbox_in(dir, &to, &line);
    // Replied receipt: an explicit --thread names the message this send
    // answers (the provenance header pairs the reply instruction with
    // the original msg id). That original line lives in the replying
    // pane's own mailbox — the reply author is the original recipient —
    // so it is stamped there, where its inbox popup and `msg list` read
    // it; the reply's recipient holds no copy of it. A human send (no
    // sender pane) has no mailbox to stamp, and an unknown id no-ops
    // with a debug trace.
    if let Some(t) = thread.as_deref() {
        if !sender_pane.is_empty() {
            rewrite_msg_in(dir, sender_pane, t, MsgState::Replied, "");
        }
    }
    match deliver_in(dir, &to, &line, &RealMsgTmux) {
        DeliveryOutcome::Delivered => println!("delivered"),
        DeliveryOutcome::Staged => {
            println!("staged (a dialog is up — the text sits unsubmitted in the composer)");
        }
        DeliveryOutcome::Held(reason) => println!("queued (hold: {reason})"),
    }
    0
}

/// Errors from [`resolve_target`].
enum ResolveError {
    /// The tmux listing itself failed.
    Tmux,
    NotFound,
    Ambiguous(Vec<String>),
}

/// Resolve `--to`: a literal pane id (`%N`) passes through; anything
/// else is matched against a single `list-panes -a` snapshot by agent
/// name (case-insensitive), session-title substring, or window name.
/// Ambiguity is an error listing the candidates — a message to the
/// wrong agent is worse than no message.
fn resolve_target(target: &str) -> Result<String, ResolveError> {
    if target.starts_with('%') {
        return Ok(target.to_string());
    }
    let Some(listing) = fetch_pane_listing() else {
        return Err(ResolveError::Tmux);
    };
    let needle = target.to_lowercase();
    let mut matches: Vec<String> = Vec::new();
    for line in listing.lines() {
        let fields: Vec<&str> = line.split('|').collect();
        let Some(pane_id) = fields.get(14) else {
            continue;
        };
        let agent = fields.get(9).copied().unwrap_or("");
        let window = fields.get(3).copied().unwrap_or("");
        let title = fields.get(28).copied().unwrap_or("");
        let hit = agent.eq_ignore_ascii_case(target)
            || title.to_lowercase().contains(&needle)
            || window.eq_ignore_ascii_case(target);
        if hit {
            matches.push(format!(
                "{pane_id} (agent {agent:?}, window {window:?}, title {title:?})"
            ));
            if matches.len() > 1 {
                // Keep scanning so the ambiguity error can list every
                // candidate.
                continue;
            }
        }
    }
    match matches.len() {
        0 => Err(ResolveError::NotFound),
        1 => Ok(matches[0].split_once(' ').unwrap_or_default().0.to_string()),
        _ => Err(ResolveError::Ambiguous(matches)),
    }
}

// ─── list ────────────────────────────────────────────────────────────

fn cmd_list(dir: &Path, args: &[String]) -> i32 {
    let mut pane: Option<String> = None;
    let mut state: Option<MsgState> = None;
    let mut since: Option<u64> = None;
    let mut iter = args.iter().peekable();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--pane" => pane = iter.next().cloned(),
            "--state" => {
                let Some(s) = iter.next() else {
                    eprintln!("error: --state needs a value\n{USAGE}");
                    return 2;
                };
                match MsgState::from_str(s) {
                    Some(parsed) => state = Some(parsed),
                    None => {
                        eprintln!("error: unknown --state {s:?}\n{USAGE}");
                        return 2;
                    }
                }
            }
            "--since" => {
                let Some(s) = iter.next() else {
                    eprintln!("error: --since needs a value\n{USAGE}");
                    return 2;
                };
                match s.parse::<u64>() {
                    Ok(epoch) => since = Some(epoch),
                    Err(_) => {
                        eprintln!("error: --since must be an epoch value\n{USAGE}");
                        return 2;
                    }
                }
            }
            other => {
                eprintln!("error: unknown list flag {other:?}\n{USAGE}");
                return 2;
            }
        }
    }

    let panes: Vec<String> = match pane {
        Some(p) => vec![p],
        None => match std::env::var("TMUX_PANE") {
            Ok(p) if !p.is_empty() => vec![p],
            _ => all_mailbox_panes(dir),
        },
    };
    for line in list_lines(dir, panes, state, since) {
        println!("{line}");
    }
    0
}

/// Read + filter + format one `msg list` invocation. Shared by the
/// command and its tests. Newest first: each mailbox is reversed out of
/// its oldest-first file order, then the stable epoch sort keeps that
/// order within equal epochs.
fn list_lines(
    dir: &Path,
    panes: Vec<String>,
    state: Option<MsgState>,
    since: Option<u64>,
) -> Vec<String> {
    let mut msgs: Vec<MsgLine> = Vec::new();
    for pane in &panes {
        msgs.extend(read_mailbox_in(dir, pane).into_iter().rev());
    }
    if let Some(since) = since {
        msgs.retain(|m| m.epoch >= since);
    }
    if let Some(state) = state {
        msgs.retain(|m| m.state == state);
    }
    msgs.sort_by_key(|m| std::cmp::Reverse(m.epoch));
    msgs.iter()
        .map(|m| {
            let first_line = m.body.lines().next().unwrap_or("");
            format!(
                "{}\t{}\t{}\t{}\t{}",
                m.id,
                m.state.as_str(),
                m.from_agent,
                m.kind,
                first_line
            )
        })
        .collect()
}

/// Every pane id with a mailbox file in `dir` (the `msg list` all-panes
/// default when no TMUX_PANE is set). Mirrors the encoder in
/// `msg::mailbox_path_in`.
fn all_mailbox_panes(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut panes: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with("tmux-agent-msg-") && name.ends_with(".log"))
        .map(|name| {
            let stem = name
                .trim_start_matches("tmux-agent-msg-")
                .trim_end_matches(".log");
            // Encode was `%` → `_`; the first `_` maps back.
            stem.replacen('_', "%", 1)
        })
        .collect();
    panes.sort();
    panes
}

// ─── pair / unpair ───────────────────────────────────────────────────

fn cmd_pair(args: &[String]) -> i32 {
    let mut thread: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut iter = args.iter().peekable();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--thread" => thread = iter.next().cloned(),
            _ => positional.push(arg.clone()),
        }
    }
    let [a, b] = positional.as_slice() else {
        eprintln!("error: msg pair needs two panes\n{USAGE}");
        return 2;
    };
    let Ok(a) = resolve_target(a) else {
        eprintln!("error: no pane matches {a:?}");
        return 1;
    };
    let Ok(b) = resolve_target(b) else {
        eprintln!("error: no pane matches {b:?}");
        return 1;
    };
    if a == b {
        eprintln!("error: cannot pair a pane with itself");
        return 2;
    }
    // Pairs are pane-id metadata, not connections: two batched writes,
    // one per pane, then a sidebar nudge so the pair glyph shows up.
    let thread = thread.unwrap_or_else(msg_id);
    apply_pane_options(
        &a,
        &[
            PaneOptionWrite::Set {
                key: PANE_PAIR_WITH,
                value: &b,
            },
            PaneOptionWrite::Set {
                key: PANE_PAIR_THREAD,
                value: &thread,
            },
        ],
    );
    apply_pane_options(
        &b,
        &[
            PaneOptionWrite::Set {
                key: PANE_PAIR_WITH,
                value: &a,
            },
            PaneOptionWrite::Set {
                key: PANE_PAIR_THREAD,
                value: &thread,
            },
        ],
    );
    cli::notify_focus::notify_sidebars_of_pane(&a);
    cli::notify_focus::notify_sidebars_of_pane(&b);
    0
}

fn cmd_unpair(args: &[String]) -> i32 {
    let Some(a) = args.first() else {
        eprintln!("error: msg unpair needs a pane\n{USAGE}");
        return 2;
    };
    let Ok(a) = resolve_target(a) else {
        eprintln!("error: no pane matches {a:?}");
        return 1;
    };
    let b = get_pane_option_value(&a, PANE_PAIR_WITH);
    if b.trim().is_empty() {
        // Idempotent: unpairing an unpaired pane is a no-op.
        return 0;
    }
    apply_pane_options(
        &a,
        &[
            PaneOptionWrite::Unset {
                key: PANE_PAIR_WITH,
            },
            PaneOptionWrite::Unset {
                key: PANE_PAIR_THREAD,
            },
        ],
    );
    apply_pane_options(
        &b,
        &[
            PaneOptionWrite::Unset {
                key: PANE_PAIR_WITH,
            },
            PaneOptionWrite::Unset {
                key: PANE_PAIR_THREAD,
            },
        ],
    );
    cli::notify_focus::notify_sidebars_of_pane(&a);
    cli::notify_focus::notify_sidebars_of_pane(&b);
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tas_cli_msg_{name}_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn arg(v: &str) -> String {
        v.to_string()
    }

    #[test]
    fn usage_errors_exit_2() {
        let dir = scratch("usage");
        assert_eq!(cmd_msg_in(&dir, &[]), 2);
        assert_eq!(cmd_msg_in(&dir, &[arg("bogus")]), 2);
        assert_eq!(
            cmd_msg_in(&dir, &[arg("send"), arg("hello")]),
            2,
            "send without --to"
        );
        assert_eq!(
            cmd_msg_in(
                &dir,
                &[
                    arg("send"),
                    arg("--to"),
                    arg("%9"),
                    arg("--kind"),
                    arg("bogus")
                ]
            ),
            2
        );
        assert_eq!(
            cmd_msg_in(&dir, &[arg("send"), arg("--to"), arg("%9")]),
            2,
            "empty body"
        );
        // A 5 KB body is refused.
        let big = "x".repeat(5000);
        assert_eq!(
            cmd_msg_in(&dir, &[arg("send"), arg("--to"), arg("%9"), arg(&big)]),
            2
        );
    }

    #[test]
    fn send_to_a_missing_pane_queues_with_pane_gone() {
        // Under `cargo test` the tmux IPC gate is off, so every tmux
        // read fails: the literal pane id is accepted, the delivery
        // ladder finds no pane, and the message stays queued. Exit 0 —
        // queued is not an error.
        let dir = scratch("send_missing");
        let code = cmd_msg_in(
            &dir,
            &[arg("send"), arg("--to"), arg("%999"), arg("hello there")],
        );
        assert_eq!(code, 0);
        let msgs = read_mailbox_in(&dir, "%999");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].state, MsgState::Queued);
        assert_eq!(msgs[0].body, "hello there");
        assert_eq!(msgs[0].kind, "note", "default kind");
        assert_eq!(msgs[0].thread, msgs[0].id, "thread defaults to the msg id");
        assert_eq!(msgs[0].from_agent, "human", "no TMUX_PANE in tests");
    }

    #[test]
    fn list_filters_by_state_and_since() {
        let dir = scratch("list");
        let pane = "%L1";
        let mk = |id: &str, epoch: u64, state: MsgState| MsgLine {
            epoch,
            id: id.into(),
            from_pane: "%L0".into(),
            from_agent: "claude".into(),
            kind: "note".into(),
            thread: id.into(),
            state,
            hold: String::new(),
            body: "first line\nsecond line".into(),
        };
        msg::append_mailbox_in(&dir, pane, &mk("old", 100, MsgState::Delivered));
        msg::append_mailbox_in(&dir, pane, &mk("new", 200, MsgState::Queued));
        // Full listing, newest first; only the body's first line shows.
        let out = list_lines(&dir, vec![pane.into()], None, None);
        assert_eq!(
            out,
            vec![
                "new\tqueued\tclaude\tnote\tfirst line".to_string(),
                "old\tdelivered\tclaude\tnote\tfirst line".to_string(),
            ]
        );
        // State filter.
        let out = list_lines(&dir, vec![pane.into()], Some(MsgState::Delivered), None);
        assert_eq!(
            out,
            vec!["old\tdelivered\tclaude\tnote\tfirst line".to_string()]
        );
        // Since filter drops the old line.
        let out = list_lines(&dir, vec![pane.into()], None, Some(150));
        assert_eq!(
            out,
            vec!["new\tqueued\tclaude\tnote\tfirst line".to_string()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_mailbox_panes_decodes_filenames() {
        let dir = scratch("panes");
        msg::append_mailbox_in(&dir, "%A1", &mk_test_line("x1"));
        msg::append_mailbox_in(&dir, "%A2", &mk_test_line("x2"));
        assert_eq!(all_mailbox_panes(&dir), vec!["%A1", "%A2"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_threaded_reply_stamps_the_original_replied() {
        // The reply lands in the recipient's mailbox; the message it
        // answers lives in the replying pane's own mailbox (the reply
        // author is the original recipient) and is stamped replied
        // there — the read-receipt pair with the courier's passive seen
        // stamp. The stamp fires even though the delivery itself holds
        // (pane gone under the IPC gate): the answer was sent.
        let dir = scratch("replied");
        let sender = "%S1";
        let mut original = mk_test_line("m1");
        original.state = MsgState::Delivered;
        msg::append_mailbox_in(&dir, sender, &original);
        let code = cmd_send(
            &dir,
            &[
                arg("--to"),
                arg("%R1"),
                arg("--thread"),
                arg("m1"),
                arg("on it"),
            ],
            sender,
        );
        assert_eq!(code, 0);
        let replies = read_mailbox_in(&dir, "%R1");
        assert_eq!(replies.len(), 1, "reply queued for the recipient");
        assert_eq!(replies[0].thread, "m1");
        let originals = read_mailbox_in(&dir, sender);
        assert_eq!(originals.len(), 1);
        assert_eq!(originals[0].state, MsgState::Replied);
        assert_eq!(originals[0].hold, "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_send_without_thread_stamps_nothing() {
        // Only an explicit --thread is a reply; the default (thread =
        // the new msg's own id) must not touch the sender's mailbox.
        let dir = scratch("no_stamp");
        let sender = "%S2";
        let mut original = mk_test_line("m1");
        original.state = MsgState::Delivered;
        msg::append_mailbox_in(&dir, sender, &original);
        let code = cmd_send(&dir, &[arg("--to"), arg("%R2"), arg("hello")], sender);
        assert_eq!(code, 0);
        let originals = read_mailbox_in(&dir, sender);
        assert_eq!(originals.len(), 1);
        assert_eq!(originals[0].state, MsgState::Delivered);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_threaded_reply_to_an_unknown_id_leaves_the_mailbox_intact() {
        // --thread naming an id the sender's mailbox does not hold (the
        // original was trimmed, or the thread came from elsewhere):
        // no-op with a debug trace, the reply still sends.
        let dir = scratch("unknown_thread");
        let sender = "%S3";
        msg::append_mailbox_in(&dir, sender, &mk_test_line("m1"));
        let code = cmd_send(
            &dir,
            &[
                arg("--to"),
                arg("%R3"),
                arg("--thread"),
                arg("missing"),
                arg("hello"),
            ],
            sender,
        );
        assert_eq!(code, 0);
        let originals = read_mailbox_in(&dir, sender);
        assert_eq!(originals.len(), 1);
        assert_eq!(originals[0].state, MsgState::Queued, "untouched");
        assert_eq!(read_mailbox_in(&dir, "%R3").len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn mk_test_line(id: &str) -> MsgLine {
        MsgLine {
            epoch: 1,
            id: id.into(),
            from_pane: "%L0".into(),
            from_agent: "claude".into(),
            kind: "note".into(),
            thread: id.into(),
            state: MsgState::Queued,
            hold: String::new(),
            body: "body".into(),
        }
    }
}
