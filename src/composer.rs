//! Readiness knowledge for delivering text into an agent TUI's
//! composer: which strings on screen mean the input line has drawn,
//! and which mean a dialog is up that will eat whatever we type.
//! Shared by the spawn-prompt delivery ([`crate::worktree`]) and the
//! inter-agent courier ([`crate::msg`]) so both apply the same gates.
//!
//! Ordering invariant: the refusal check must run before the readiness
//! glyph everywhere. Claude's first-run trust dialog renders the same
//! `❯` the input line uses, so a glyph-only readiness check would read
//! the dialog as ready.

/// How often the prompt-delivery poll re-checks the agent pane.
pub(crate) const PROMPT_POLL: std::time::Duration = std::time::Duration::from_millis(150);

/// Upper bound on the prompt-delivery poll. Cold starts past this get
/// the paste anyway (best effort — same risk the old fixed sleep had),
/// a pane that never leaves the shell aborts instead.
pub(crate) const PROMPT_MAX_WAIT: std::time::Duration = std::time::Duration::from_millis(8000);

/// Per-agent readiness markers: strings that appear on screen only
/// once the agent's TUI has drawn its input line — the moment input
/// init (tcsetattr, bracketed-paste enable) has run and bytes written
/// into the pty survive. Agents not listed fall back to frame
/// stability (two identical consecutive captures). hermes renders the
/// same `❯` prompt as claude; agy's composer is a bare `>`.
const READY_GLYPHS: &[(&str, &str)] = &[("claude", "❯"), ("hermes", "❯"), ("agy", ">")];

pub(crate) fn ready_glyph(agent: &str) -> Option<&'static str> {
    READY_GLYPHS
        .iter()
        .find(|(a, _)| *a == agent)
        .map(|(_, glyph)| *glyph)
}

/// Screen substrings that mean a dialog is up and will eat whatever
/// we type (the trust prompt's own list marks its selection with the
/// same `❯` glyph the input line uses, so the refusal must be checked
/// before the readiness glyph). claude and agy both gate first runs on
/// a folder-trust dialog; agy's permission prompts carry a
/// "Requesting permission for:" header (verified against the agy
/// binary's UI strings, see `app/workers.rs` PERMISSION_PROMPT_PATTERNS).
const PROMPT_REFUSALS: &[&str] = &[
    "one you trust",
    "Do you trust the contents of this project?",
    "Requesting permission for:",
];

/// Whether the captured pane content says a first-run dialog is up.
pub(crate) fn prompt_refused(content: &str) -> bool {
    PROMPT_REFUSALS
        .iter()
        .any(|marker| content.contains(marker))
}

/// Whether the captured content says the agent's input line is ready
/// for text. Glyph agents (see [`READY_GLYPHS`]) are ready the moment
/// the glyph is on screen; every other agent is ready when the frame
/// has been stable across two consecutive polls.
pub(crate) fn prompt_ready(agent: &str, content: &str, prev_content: Option<&str>) -> bool {
    match ready_glyph(agent) {
        Some(glyph) => content.contains(glyph),
        None => matches!(prev_content, Some(prev) if prev == content),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_agents_are_ready_the_moment_the_input_line_draws() {
        assert!(prompt_ready("claude", "❯ ", None));
        assert!(!prompt_ready("claude", "Welcome banner", None));
        // The glyph must be the agent's own: unknown agents never take
        // the glyph fast path.
        assert!(!prompt_ready("codex", "❯ ", None));
        // Spike-verified idle composers: hermes shares claude's glyph,
        // agy uses a bare `>`.
        assert!(prompt_ready("hermes", "❯ ", None));
        assert!(prompt_ready("agy", "> ", None));
    }

    #[test]
    fn other_agents_wait_for_a_stable_frame() {
        // First capture: nothing to compare against, not ready.
        assert!(!prompt_ready("codex", "input box", None));
        // Same frame twice in a row: the TUI has drawn and settled.
        assert!(prompt_ready("codex", "input box", Some("input box")));
        assert!(!prompt_ready("codex", "input box 2", Some("input box")));
    }

    #[test]
    fn the_trust_dialog_refuses_delivery() {
        assert!(prompt_refused(
            "Quick safety check: Is this a project you created or one you trust?"
        ));
        assert!(!prompt_refused("❯ Fix the login bug"));
        // Refusal wins over readiness: the dialog marks its selection
        // with the same glyph the input line uses.
        let dialog = "❯ No, exit\nIs this a project you created or one you trust?";
        assert!(prompt_refused(dialog));
        // agy's first-run trust dialog and permission-dialog header
        // (spike capture / agy UI strings).
        assert!(prompt_refused(
            "Do you trust the contents of this project? > 1. Yes, proceed"
        ));
        assert!(prompt_refused(
            "Requesting permission for:\n   touch permission-test.txt\nRun this command?"
        ));
    }
}
