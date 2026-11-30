use std::path::Path;

use super::config::{BRANCH_PREFIX_OPTION, SPAWN_LAYOUT_OPTION, WORKTREE_DIR_OPTION};
use crate::{git, tmux};

/// All side effects `spawn_with` / `remove_with` depend on, extracted
/// so failure-path tests can script tmux/git errors without touching a
/// real tmux server or repository. The real implementation lives in
/// `RealEnv` below.
pub(crate) trait SpawnEnv {
    fn branch_prefix(&self) -> Option<String>;
    fn worktree_dir(&self) -> Option<String>;
    /// Raw `@sidebar_spawn_layout` option value; parsed by
    /// [`super::config::spawn_layout`]. `None` = unset (default layout).
    fn spawn_layout(&self) -> Option<String>;
    fn branch_is_free(&self, repo: &str, branch: &str) -> bool;
    /// Whether a branch currently exists in `repo`. Used by the
    /// remove flow to skip `git branch -D` when a previous partial
    /// success already dropped the branch, so retries converge.
    fn branch_exists(&self, repo: &str, branch: &str) -> bool;
    fn worktree_path_is_free(&self, path: &Path) -> bool;
    /// Whether the worktree directory is currently on disk. Distinct
    /// from [`Self::worktree_path_is_free`] only because the fake
    /// implementations in tests need opposite default polarities for
    /// spawn (`is_free=true`, picks a fresh slug) and remove
    /// (`exists=true`, runs the cleanup).
    fn worktree_path_exists(&self, path: &str) -> bool;
    fn worktree_add(&self, repo: &str, worktree_path: &str, branch: &str) -> Result<(), String>;
    fn worktree_remove(&self, repo: &str, worktree_path: &str) -> Result<(), String>;
    fn worktree_prune(&self, repo: &str) -> Result<(), String>;
    fn branch_delete(&self, repo: &str, branch: &str) -> Result<(), String>;
    fn new_window(&self, session: &str, cwd: &str, name: &str) -> Result<(String, String), String>;
    /// Split `target_pane` so the new pane sits to its left at `percent`
    /// of its width, starting in `cwd`, without changing the active pane.
    /// Returns the new pane id. The spawn / resume flows degrade to the
    /// single-pane layout (agent takes over the target pane) on error.
    fn split_window_left(
        &self,
        target_pane: &str,
        cwd: &str,
        percent: u32,
    ) -> Result<String, String>;
    fn kill_window(&self, window_id: &str) -> Result<(), String>;
    /// Move the invoking tmux client to `window_id` inside `session`.
    /// Best-effort tail of the spawn flow: `new-window` only selects
    /// the new window within its own session, so a spawn targeting a
    /// session other than the sidebar's must switch the client over or
    /// the user sees nothing happen.
    fn switch_client_to_window(&self, session: &str, window_id: &str) -> Result<(), String>;
    fn set_window_option(&self, window: &str, key: &str, value: &str) -> Result<(), String>;
    fn send_command(&self, target: &str, command: &str) -> Result<(), String>;
    /// Type `text` into the pane's input as bracketed paste WITHOUT
    /// pressing Enter — the agent keeps it unsubmitted. The real impl
    /// first waits for the freshly launched agent's TUI to actually
    /// come up (bounded readiness poll, see [`prompt_ready`]); fakes
    /// record and return at once.
    fn send_prompt(&self, target: &str, text: &str, agent: &str) -> Result<(), String>;
    fn display_message(&self, pane_id: &str, template: &str) -> String;
}

/// How often the prompt-delivery poll re-checks the agent pane.
const PROMPT_POLL: std::time::Duration = std::time::Duration::from_millis(150);

/// Upper bound on the prompt-delivery poll. Cold starts past this get
/// the paste anyway (best effort — same risk the old fixed sleep had),
/// a pane that never leaves the shell aborts instead.
const PROMPT_MAX_WAIT: std::time::Duration = std::time::Duration::from_millis(8000);

/// Per-agent readiness markers: strings that appear on screen only
/// once the agent's TUI has drawn its input line — the moment input
/// init (tcsetattr, bracketed-paste enable) has run and bytes written
/// into the pty survive. Agents not listed fall back to frame
/// stability (two identical consecutive captures).
const READY_GLYPHS: &[(&str, &str)] = &[("claude", "❯")];

fn ready_glyph(agent: &str) -> Option<&'static str> {
    READY_GLYPHS
        .iter()
        .find(|(a, _)| *a == agent)
        .map(|(_, glyph)| *glyph)
}

/// Screen substrings that mean a first-run dialog is up and will eat
/// whatever we type (the trust prompt's own list marks its selection
/// with the same `❯` glyph the input line uses, so the refusal must be
/// checked before the readiness glyph).
const PROMPT_REFUSALS: &[&str] = &["one you trust"];

/// Whether the captured pane content says a first-run dialog is up.
fn prompt_refused(content: &str) -> bool {
    PROMPT_REFUSALS
        .iter()
        .any(|marker| content.contains(marker))
}

/// Whether the captured content says the agent's input line is ready
/// for text. Glyph agents (see [`READY_GLYPHS`]) are ready the moment
/// the glyph is on screen; every other agent is ready when the frame
/// has been stable across two consecutive polls.
fn prompt_ready(agent: &str, content: &str, prev_content: Option<&str>) -> bool {
    match ready_glyph(agent) {
        Some(glyph) => content.contains(glyph),
        None => matches!(prev_content, Some(prev) if prev == content),
    }
}

pub(super) struct RealEnv;

impl SpawnEnv for RealEnv {
    fn branch_prefix(&self) -> Option<String> {
        tmux::get_all_global_options()
            .get(BRANCH_PREFIX_OPTION)
            .cloned()
    }
    fn worktree_dir(&self) -> Option<String> {
        tmux::get_all_global_options()
            .get(WORKTREE_DIR_OPTION)
            .cloned()
    }
    fn spawn_layout(&self) -> Option<String> {
        tmux::get_all_global_options()
            .get(SPAWN_LAYOUT_OPTION)
            .cloned()
    }
    fn branch_is_free(&self, repo: &str, branch: &str) -> bool {
        !git::branch_exists(repo, branch)
    }
    fn branch_exists(&self, repo: &str, branch: &str) -> bool {
        git::branch_exists(repo, branch)
    }
    fn worktree_path_is_free(&self, path: &Path) -> bool {
        !path.exists()
    }
    fn worktree_path_exists(&self, path: &str) -> bool {
        !path.is_empty() && Path::new(path).exists()
    }
    fn worktree_add(&self, repo: &str, path: &str, branch: &str) -> Result<(), String> {
        git::worktree_add(repo, path, branch)
    }
    fn worktree_remove(&self, repo: &str, path: &str) -> Result<(), String> {
        git::worktree_remove(repo, path)
    }
    fn worktree_prune(&self, repo: &str) -> Result<(), String> {
        git::worktree_prune(repo)
    }
    fn branch_delete(&self, repo: &str, branch: &str) -> Result<(), String> {
        git::branch_delete(repo, branch)
    }
    fn new_window(&self, session: &str, cwd: &str, name: &str) -> Result<(String, String), String> {
        tmux::new_window(session, cwd, name)
    }
    fn split_window_left(
        &self,
        target_pane: &str,
        cwd: &str,
        percent: u32,
    ) -> Result<String, String> {
        tmux::split_window_left(target_pane, cwd, percent)
    }
    fn kill_window(&self, window_id: &str) -> Result<(), String> {
        tmux::kill_window(window_id)
    }
    fn switch_client_to_window(&self, session: &str, window_id: &str) -> Result<(), String> {
        tmux::switch_to_window(session, window_id)
    }
    fn set_window_option(&self, window: &str, key: &str, value: &str) -> Result<(), String> {
        tmux::set_window_option(window, key, value)
    }
    fn send_command(&self, target: &str, command: &str) -> Result<(), String> {
        tmux::send_command(target, command)
    }
    fn send_prompt(&self, target: &str, text: &str, agent: &str) -> Result<(), String> {
        use std::time::Instant;

        let deadline = Instant::now() + PROMPT_MAX_WAIT;
        let mut prev_content: Option<String> = None;
        let mut saw_agent = false;
        loop {
            // Shell foreground check, drive_refusal-style: while the
            // pane's foreground is a bare shell the bytes would land on
            // a command line. Right after send-command the exec is
            // still pending (shell shows, agent not started) — that is
            // booting, not failure. The failure shape is the reverse:
            // we saw the agent, then the shell came back — the agent
            // exited, and pasting would execute the todo as a command.
            let cmd = tmux::display_message(target, "#{pane_current_command}");
            if tmux::is_shell_command(cmd.trim()) {
                if saw_agent {
                    return Err("agent exited before the input was ready".into());
                }
            } else {
                saw_agent = true;
            }
            let content = tmux::run_tmux_capture_raw(&["capture-pane", "-p", "-t", target])
                .unwrap_or_default();
            // Refusal first: the trust dialog draws the same glyph the
            // input line uses, so readiness would false-positive.
            if prompt_refused(&content) {
                return Err("first-run dialog is up — deliver the task yourself".into());
            }
            if saw_agent && prompt_ready(agent, &content, prev_content.as_deref()) {
                break;
            }
            if Instant::now() >= deadline {
                if saw_agent {
                    // Slow boot past the cap: paste anyway — the old
                    // fixed sleep had the same exposure, and the todo
                    // still exists to re-run `p` if the bytes are lost.
                    break;
                }
                return Err("agent never reached the foreground".into());
            }
            std::thread::sleep(PROMPT_POLL);
            prev_content = Some(content);
        }
        tmux::paste_to_pane(target, text)
    }
    fn display_message(&self, pane_id: &str, template: &str) -> String {
        tmux::display_message(pane_id, template)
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
    }
}
