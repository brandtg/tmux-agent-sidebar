//! The `switch` subcommand: a native quick switcher over live panes.
//!
//! fzf-shaped but self-contained — the plugin ships a single binary with no
//! runtime deps, so the matcher is our own: a contiguous-substring gate
//! over the row's visible fields plus a small subsequence scorer that
//! ranks the survivors (see [`fuzzy_score`]), and the UI is the same
//! ratatui-in-a-tmux-popup pattern the overview uses. The pane list (one
//! `list-panes -a` snapshot), the jump (`select_pane`'s switch-client →
//! select-window → select-pane
//! chain, proven from inside the overview's popup), and the popup spawn
//! (the `--popup --popup-client` pattern shared with the overview) are all
//! reused; the new surface is just the query → rank → select loop.
//!
//! Agent panes always: panes whose `@pane_agent` (or foreground command,
//! or process ancestry for shimmed launchers) resolves to an `AgentType`.
//! While the sidebar's show-windows mode is on (`w` — the live
//! `@sidebar_show_windows`, or the landing default when it is unset), the
//! non-agent panes join the list too: the same process windows the
//! sidebar renders as △/▲ rows, read from the same parse, with the same
//! triangle vocabulary. The finished-task exit flash stays sidebar-only —
//! that tracking lives in the sidebar process, where this popup child
//! cannot see it. The snapshot refreshes once a second while open so an
//! agent that starts or dies mid-query still lands in (or leaves) the
//! list — and a `w` toggle lands in (or out of) the window rows just as
//! fast — and the selection stays pinned to its pane across refreshes:
//! an index would silently move it onto a different agent, the lesson
//! the overview's grid learned first.
//!
//! The status icon reads like the sidebar's rows: a Running entry rides
//! the spinner pulse and an attention flag (`@pane_attention`, the
//! done/waiting state) overrides with its own ramp, so a finished turn
//! flashes in the popup exactly as it does in the sidebar.
//!
//! Every entry is exactly one line, uniform across kinds so the list
//! scans like a column: the status icon and content on the left — an
//! agent row's agent label, repo/worktree, and the last prompt (the
//! session title standing in when no prompt was captured); a window
//! row's program and args — and the tmux session name
//! right-aligned in the muted gray, kept quiet so the left edge leads.
//! The content truncates with an ellipsis when the row runs out of room:
//! the preview text is the first thing cut, and the location block only
//! truncates when the popup is too narrow for both. A
//! left click on a row jumps straight to its pane — the sidebar's
//! one-click agent-row convention (click = activate; the popup closes
//! either way) — and the wheel steps the selection like the arrows.
//!
//! Ordering is recency-first so `<key> <enter> <key> <enter>` bounces
//! between the two agents you are working in, alt-tab style. Every jump
//! is recorded in the `@sidebar_switch_mru` global option (most recent
//! first, capped); on open the list sorts by that recency (never-jumped
//! panes keep tmux order behind them) and the default selection is the
//! first entry that is not the pane you are on — the "last agent". With
//! a query typed, ranking is relevance instead (recency is no opinion
//! about what you are searching for), and clearing the query falls back
//! to the recency default.
//!
//! Keys: type to filter, ↑/↓ (or Tab/Shift-Tab, Ctrl-N/Ctrl-P,
//! Ctrl-J/Ctrl-K) to move, Enter to jump — the popup closes and the
//! invoking client lands on the pane — Esc or Ctrl-C to leave without
//! jumping. Line editing is the shared [`LineEdit`] vocabulary (arrows,
//! home/end, Ctrl-U clear, Ctrl-W kill word).

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Position, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

use crate::SPINNER_PULSE;
use crate::line_edit::LineEdit;
use crate::session::{self, ScannedNames};
use crate::state::GlobalState;
use crate::tmux::{self, AgentType, OtherPane, PaneAttention, PaneInfo, PaneStatus, WindowStatus};
use crate::ui::colors::ColorTheme;
use crate::ui::icons::StatusIcons;
use crate::ui::text::display_width;

/// How often the pane snapshot rebuilds while the switcher is open. A
/// quick switcher is a seconds-long interaction; one spawn a second keeps
/// statuses and the agent set honest without the overview's drive cadence.
const REFRESH: Duration = Duration::from_millis(1000);

/// How often the background thread re-scans agent session stores
/// (`~/.claude/sessions/*.json`, Hermes/Antigravity/OpenCode SQLite DBs) for
/// session titles while the switcher stays open. Matches the sidebar's own
/// session-poll cadence.
const SESSION_NAMES_REFRESH: Duration = Duration::from_secs(5);

/// How often the frame redraws between snapshot rebuilds: the tick the
/// attention pulse and the running spinner step on. Matches the sidebar's
/// spinner interval (app.rs) so a Done flag flashes with the same rhythm
/// in both surfaces. Redrawing is cheap — no tmux spawns in the draw
/// path; the snapshot spawn keeps the [`REFRESH`] cadence.
const PULSE_TICK: Duration = Duration::from_millis(200);

/// Lines every entry occupies: one — the content left, the location
/// right. One line per entry keeps the list a dense, uniform grid and
/// the scroll window trivial arithmetic.
const ROW_LINES: usize = 1;
/// Minimum columns between the content and the right-aligned location —
/// the two never touch, and the breathing room keeps a full-width row
/// from reading as one unbroken wall of text.
const LOCATION_GAP: usize = 4;

/// Popup geometry defaults: compact and centered (tmux centers when -x/-y
/// are omitted). A quick switcher is a dialog, not a dashboard — the
/// overview owns the fullscreen end of the spectrum. Overridable with the
/// `@sidebar_switch_width` / `@sidebar_switch_height` global options
/// (tmux popup size strings: percentages or column/row counts).
const POPUP_WIDTH_DEFAULT: &str = "80%";
const POPUP_HEIGHT_DEFAULT: &str = "60%";
const SWITCH_WIDTH_OPTION: &str = "@sidebar_switch_width";
const SWITCH_HEIGHT_OPTION: &str = "@sidebar_switch_height";

/// The switcher's own recency memory: a global option holding the jumped-
/// to pane ids, most recent first. Only switcher jumps write it — manual
/// tmux movement is not tracked — but the alt-tab default selection reads
/// the pane you are actually on from tmux, so the flow survives manual
/// movement between switcher uses.
const MRU_OPTION: &str = "@sidebar_switch_mru";
/// Cap on stored recency entries: pane ids are a few bytes each; 32
/// covers any real agent set and keeps the option trivially small.
const MRU_MAX: usize = 32;

/// One switcher row: the identity the jump needs (the pane id) plus the
/// renderable lines; the searchable set is the rows' visible vocabulary
/// only (see [`SwitchEntry::haystack`]).
struct SwitchEntry {
    pane_id: String,
    /// What the row represents — an agent pane, or a non-agent process
    /// window listed while the sidebar's show-windows mode is on.
    kind: EntryKind,
    /// The tmux session name, right-aligned on the row in the muted gray:
    /// the pane's place in tmux's own hierarchy. The window level was
    /// dropped — `session › index:name` on every row read as noise, and
    /// the session is the identity that survives a jump. The same shape
    /// on every row is what makes the right edge scannable.
    location: String,
    /// Repo basename, plus the worktree name in parens when the pane has
    /// one — the same identity the sidebar's row leads with. Window rows
    /// carry none: they mirror the sidebar's window row, program and
    /// args only, and the session on the right carries the context.
    repo_label: String,
    /// The agent session's title, shown on the content line only when
    /// no prompt text was captured. The chain that picks it (hook-
    /// provided name → explicit store name → agent-published terminal
    /// title → derived store name) lives in [`fallback_title`]. The old
    /// window-name/tmux-session fallbacks are gone: line 1 spells both
    /// out, so the title never has to stand in for them. Empty for
    /// window rows.
    title: String,
    /// Everything searchable as one char sequence: exactly the rows'
    /// visible vocabulary — agent label, repo/worktree label, the tmux
    /// session name the location label shows, and the content-line
    /// text (the displayed prompt, or the title standing in for it; for
    /// window rows, the program and args). A name the content line did
    /// not pick (the title behind a prompt) is row-invisible and stays
    /// unsearchable — matching it would drop rows in for reasons nothing
    /// on screen explains. The pane index is a position, not a name, and
    /// stays unsearchable like a line number. Matching is a
    /// contiguous-substring gate against this — a query only keeps rows
    /// it visibly matches (see [`SwitchState::requery`]).
    haystack: Vec<char>,
}

/// What a row represents. The two kinds share the jump identity (the
/// pane id) and the repo context, but nothing else: an agent row leads
/// with its agent label and prompt, a window row with the triangle and
/// the program the sidebar's window row renders.
enum EntryKind {
    Agent {
        agent: AgentType,
        status: PaneStatus,
        /// The `@pane_attention` flag from the snapshot — drives the icon's
        /// done/waiting flash, exactly like the sidebar's rows.
        attention: PaneAttention,
        /// Last prompt/response text the hook layer captured, whitespace-
        /// collapsed to one line. It is the row's content text (the
        /// session title standing in when none was captured).
        prompt: String,
    },
    /// A non-agent pane, as the sidebar's show-windows mode lists it:
    /// the same [`OtherPane`] parse the sidebar's window rows consume
    /// (sidebar pane and unhooked/shimmed agents excluded, command
    /// resolved through the process snapshot). The finished-task exit
    /// flash is deliberately absent — that tracking lives in the
    /// sidebar process's runtime state, not in tmux.
    Window {
        status: WindowStatus,
        /// Resolved foreground program (basename, exe suffix stripped).
        command: String,
        /// Cleaned foreground arguments, when resolved.
        args: Option<String>,
    },
}

/// The searchable vocabulary: the identity line's visible fields joined
/// with single spaces, empty fields dropped. Callers pass exactly what
/// the row renders — matching anything else drops rows in for reasons
/// nothing on screen explains.
fn haystack_for(fields: &[&str]) -> Vec<char> {
    let mut joined = String::new();
    for field in fields {
        if field.is_empty() {
            continue;
        }
        if !joined.is_empty() {
            joined.push(' ');
        }
        joined.push_str(field);
    }
    joined.chars().collect()
}

/// The last path segment of a repo anchor — `/home/u/proj` → `proj`, with
/// a trailing slash tolerated (`/home/u/proj/` → `proj`).
fn path_basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    let start = trimmed.rfind('/').map(|i| i + 1).unwrap_or(0);
    &trimmed[start..]
}

fn entry_from_info(info: &PaneInfo) -> SwitchEntry {
    let repo = path_basename(info.grouping_anchor()).to_string();
    // The worktree parenthetical carries the worktree name only when it
    // adds something: a worktree directory's basename usually IS its
    // name, and `foo (foo)` is a wall of repeated text.
    let repo_label = if info.worktree.name.is_empty() || info.worktree.name == repo {
        repo
    } else {
        format!("{} ({})", repo, info.worktree.name)
    };
    // The title is the agent session's name only — the location label
    // spells out the tmux session, so the old fallback chain (window
    // name → tmux session) would just repeat what it shows.
    let title = info.session_name.clone();
    let prompt = info.prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    // The row shows the prompt when one was captured, the title standing
    // in when none was — that is the row's searchable text.
    let text = if prompt.is_empty() { &title } else { &prompt };
    // The location label is the tmux session name alone: the window level
    // was dropped — `session › index:name` made every row noisy, and the
    // session is the identity that survives a jump.
    let location = info.tmux_session.clone();
    // The searchable set is the rows' visible vocabulary and nothing
    // else: agent, repo (worktree), the tmux session the location label
    // spells out, and the displayed text. The hidden name (the one the
    // text did not pick), the window name, and the branch are
    // row-invisible — matching any of them drops rows in for reasons
    // nothing on screen explains.
    let haystack = haystack_for(&[info.agent.label(), &repo_label, &info.tmux_session, text]);
    SwitchEntry {
        pane_id: info.pane_id.clone(),
        kind: EntryKind::Agent {
            agent: info.agent.clone(),
            status: info.status.clone(),
            attention: info.attention,
            prompt,
        },
        location,
        repo_label,
        title,
        haystack,
    }
}

/// One non-agent pane as a window row: the program is the identity (the
/// sidebar's window row leads with it, two-toned with its arguments) and
/// nothing else — the location label, the tmux session name, says where
/// the pane lives, and the session name it shows is searchable with it.
/// The repo basename stays off the row like the sidebar's, where the
/// group header owns it; on a flat row it read as a mystery token.
fn window_entry_from_pane(pane: &OtherPane) -> SwitchEntry {
    let location = pane.session_name.clone();
    let haystack = haystack_for(&[
        &pane.command,
        pane.command_args.as_deref().unwrap_or(""),
        &pane.session_name,
    ]);
    SwitchEntry {
        pane_id: pane.pane_id.clone(),
        kind: EntryKind::Window {
            status: pane.status,
            command: pane.command.clone(),
            args: pane.command_args.clone(),
        },
        location,
        repo_label: String::new(),
        title: String::new(),
        haystack,
    }
}

/// Whether the sidebar is currently in show-windows mode — the same
/// state the sidebar renders: the live `@sidebar_show_windows` when it
/// carries a value (the `w` toggle writes it), else the landing default
/// `@sidebar_default_show_windows` a freshly opened sidebar would apply.
/// A set-but-empty live value reads off, mirroring the sidebar's own
/// parse.
fn shows_windows_from_options(opts: &HashMap<String, String>) -> bool {
    match opts.get(tmux::SIDEBAR_SHOW_WINDOWS) {
        Some(value) => value.trim() == "1",
        None => GlobalState::default_show_windows_from_options(opts),
    }
}

/// [`shows_windows_from_options`] fed straight from tmux. A failed read
/// answers `false`: agents-only is the safe set — the switcher never
/// lists rows the user's sidebar would not show.
fn sidebar_shows_windows() -> bool {
    tmux::try_get_all_global_options().is_some_and(|opts| shows_windows_from_options(&opts))
}

/// One fresh `list-panes -a` pass, flattened to deduplicated panes in
/// tmux's own session → window → pane order: the agent panes, plus —
/// while the sidebar's show-windows mode is on — the non-agent panes the
/// sidebar renders as window rows. `None` when the listing spawn failed
/// — the caller keeps its previous frame.
fn collect_pane_infos() -> Option<(Vec<PaneInfo>, Vec<OtherPane>)> {
    let listing = tmux::fetch_pane_listing()?;
    let process_snapshot = tmux::process_snapshot_for_panes(&listing);
    let show_windows = sidebar_shows_windows();
    let snapshot = tmux::build_session_snapshot_with(&listing, "%switch-none", process_snapshot);
    let mut infos = Vec::new();
    let mut seen = HashSet::new();
    for session in snapshot.sessions {
        for window in session.windows {
            for info in window.panes {
                if info.agent == AgentType::Unknown {
                    continue;
                }
                // Grouped sessions can surface the same pane twice; the
                // pane id is the dedup key (same as the overview's grid).
                if seen.insert(info.pane_id.clone()) {
                    infos.push(info);
                }
            }
        }
    }
    let mut windows = Vec::new();
    if show_windows {
        for pane in snapshot.other_panes {
            // The parse already excludes agents, the sidebar pane, and
            // dedupes grouped-session duplicates; the shared seen set
            // only pins the invariant.
            if seen.insert(pane.pane_id.clone()) {
                windows.push(pane);
            }
        }
    }
    Some((infos, windows))
}

/// Build [`SwitchEntry`] rows from raw agent panes, overlaying the
/// title chain ([`fallback_title`]) onto panes whose hook-provided
/// `session_name` is empty — matching the sidebar's
/// `refresh_session_names` precedence, plus the agent-published
/// terminal title the switcher owns.
fn entries_from_infos(infos: &[PaneInfo], scanned: &ScannedNames) -> Vec<SwitchEntry> {
    infos
        .iter()
        .map(|info| {
            if info.session_name.is_empty() {
                let mut enriched = info.clone();
                enriched.session_name = fallback_title(info, scanned);
                return entry_from_info(&enriched);
            }
            entry_from_info(info)
        })
        .collect()
}

/// The title a row shows when the hook provided none. An explicit
/// (user `/rename`-style) store name wins; then the agent-published
/// terminal title — Claude Code writes its session summary to
/// `#{pane_title}` behind a live status glyph, and OpenCode's bridge
/// publishes its title the same way — because it is on the first frame,
/// while the store poll lags a thread behind; the store's auto-derived
/// name comes last, a worktree-shaped label that reads as repo context
/// and only stands in when nothing better exists.
fn fallback_title(info: &PaneInfo, scanned: &ScannedNames) -> String {
    let scanned_name = |sid: &str| scanned.names.get(sid).cloned();
    let is_derived = |sid: &str| scanned.derived.contains(sid);
    if let Some(sid) = info.session_id.as_deref() {
        if !is_derived(sid)
            && let Some(name) = scanned_name(sid)
        {
            return name;
        }
        if let Some(title) = pane_title_fallback(&info.pane_title) {
            return title.to_string();
        }
        return scanned_name(sid).unwrap_or_default();
    }
    pane_title_fallback(&info.pane_title)
        .unwrap_or_default()
        .to_string()
}

/// The agent-published terminal title when it is one: a bare shell's
/// xterm default (`user@host: ~/dir`) is not an agent title and would
/// render as a fake preview, and a title that is nothing but a glyph
/// carries no text. `None` when the terminal title is unusable.
fn pane_title_fallback(pane_title: &str) -> Option<&str> {
    if pane_title.is_empty() || is_shell_default_title(pane_title) {
        return None;
    }
    let stripped = strip_title_glyph(pane_title);
    if stripped.is_empty() {
        None
    } else {
        Some(stripped)
    }
}

/// The xterm-style title a bare shell publishes (`user@host: ~/dir`):
/// a `user@host` prefix before the first colon, no whitespace in the
/// user part. An agent pane whose agent never wrote a title keeps its
/// shell default, which must not surface as a row preview.
fn is_shell_default_title(title: &str) -> bool {
    match (title.find('@'), title.find(':')) {
        (Some(at), Some(colon)) => {
            colon > at && !title[..at].is_empty() && !title[..at].contains(' ')
        }
        _ => false,
    }
}

/// Claude Code prefixes the session summary it publishes to
/// `#{pane_title}` with a live activity glyph (dingbats range) that
/// flips with the spinner. The row already leads with its own status
/// icon, so the glyph is noise — and unstable — and is stripped.
fn strip_title_glyph(title: &str) -> &str {
    let after_glyph = title.trim_start_matches(|c: char| matches!(c as u32, 0x2700..=0x27BF));
    after_glyph.trim_start()
}

/// The full row list: agent rows first (with the polled session titles
/// applied), then — while show-windows mode is on — the window rows in
/// tmux order behind them. [`SwitchState::refresh`] re-orders both by
/// jump recency, so the split only decides the never-jumped order.
fn build_entries(
    infos: &[PaneInfo],
    windows: &[OtherPane],
    scanned: &ScannedNames,
) -> Vec<SwitchEntry> {
    let mut entries = entries_from_infos(infos, scanned);
    entries.extend(windows.iter().map(window_entry_from_pane));
    entries
}

// ─── Recency (MRU) memory ────────────────────────────────────────────────────

/// Read the jump-recency list from the global option. Empty when unset —
/// a fresh install, or any session the switcher has not jumped in yet.
fn load_mru() -> Vec<String> {
    tmux::run_tmux(&["show-options", "-gv", MRU_OPTION])
        .map(|out| out.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default()
}

/// Persist the recency list, most recent first. Best-effort: a failed
/// write only degrades the next open's default ordering.
fn save_mru(mru: &[String]) {
    if mru.is_empty() {
        return;
    }
    let joined = mru.join(" ");
    let _ = tmux::run_tmux(&["set", "-g", MRU_OPTION, &joined]);
}

/// Record a jump: the target moves to the front, duplicates collapse,
/// and the list keeps its cap.
fn push_mru(mru: &mut Vec<String>, pane_id: &str) {
    mru.retain(|id| id != pane_id);
    mru.insert(0, pane_id.to_string());
    mru.truncate(MRU_MAX);
}

// ─── Fuzzy matching ──────────────────────────────────────────────────────────

/// Word-boundary match bonus: the query char sits at the target's start
/// or right after a non-alphanumeric separator (`/`, `-`, `_`, space...).
const BOUNDARY_BONUS: i64 = 8;
/// Consecutive-match bonus: this query char landed directly after the
/// previous one's position.
const CONSECUTIVE_BONUS: i64 = 4;
/// Gap penalty cap: each skipped target char costs one point, but a long
/// gap stops punishing after this many so one big jump cannot dominate.
const GAP_PENALTY_CAP: i64 = 6;

/// Case-fold one char for matching — ASCII and simple Unicode folds; the
/// same simplification the scorer makes.
fn fold_char(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Whether one query token appears contiguously (case-insensitively) in
/// the haystack. This is the match gate: a token like "work" must appear
/// as the letters w-o-r-k in a row — scattered letters do not count, so
/// "work" can no longer land on a title via Q**w**en → **o**n →
/// spa**rk**. An empty token matches everything.
fn haystack_contains_token(token: &[char], haystack: &[char]) -> bool {
    if token.is_empty() {
        return true;
    }
    haystack.windows(token.len()).any(|w| {
        w.iter()
            .zip(token)
            .all(|(h, q)| fold_char(*h) == fold_char(*q))
    })
}

/// Greedy subsequence score: each query char matches the earliest still-
/// available target position, then earns bonuses for boundaries and
/// streaks and pays for the gap it jumped. Case-insensitive. `None` when
/// the query is not a subsequence at all; `Some(0)` for an empty query —
/// everything matches, and the stable sort keeps collection order.
///
/// This is the ranker, not the gate: [`SwitchState::requery`] first
/// requires every query token to appear contiguously
/// ([`haystack_contains_token`]), then this scores the survivors — a
/// contiguous run beats a buried one via the boundary and streak
/// bonuses. Greedy-earliest is deliberately simple: the target is one
/// short line of fields, not a document, and the stable tiebreak (score
/// desc, then encounter order) is the behavior users expect from a
/// switcher.
fn fuzzy_score(query: &[char], target: &[char]) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let mut score = 0i64;
    let mut prev: Option<usize> = None;
    let mut ti = 0usize;
    for &qc in query {
        let ql = fold_char(qc);
        let mut hit = None;
        while ti < target.len() {
            if fold_char(target[ti]) == ql {
                hit = Some(ti);
                break;
            }
            ti += 1;
        }
        let at = hit?;
        if at == 0 || !target[at - 1].is_alphanumeric() {
            score += BOUNDARY_BONUS;
        }
        if prev.is_some_and(|p| at == p + 1) {
            score += CONSECUTIVE_BONUS;
        }
        if let Some(p) = prev {
            let gap = (at - p - 1) as i64;
            score -= gap.min(GAP_PENALTY_CAP);
        }
        prev = Some(at);
        ti = at + 1;
    }
    Some(score)
}

// ─── State ───────────────────────────────────────────────────────────────────

/// Query, entries, and the ranked view between them. `ranked` holds
/// `(entry index, score)` sorted score-descending; `selected` indexes
/// into `ranked`.
///
/// `entries` is kept in recency order (see [`SwitchState::refresh`]), so
/// an empty query — every entry matches at score 0 — displays the MRU
/// order; a typed query re-ranks by relevance on top of it.
struct SwitchState {
    query: LineEdit,
    entries: Vec<SwitchEntry>,
    ranked: Vec<(usize, i64)>,
    selected: usize,
    /// The pane the user is on right now (resolved before the TUI
    /// started). The empty-query default selection skips it — jumping
    /// there would be a no-op — which is what makes `<key> <enter>`
    /// mean "go to the last agent".
    current_pane: Option<String>,
    /// Jump recency, most recent first. Orders the list on open and is
    /// rewritten on every jump.
    mru: Vec<String>,
}

impl SwitchState {
    fn new(entries: Vec<SwitchEntry>, mru: Vec<String>, current_pane: Option<String>) -> Self {
        let mut state = Self {
            query: LineEdit::new(),
            entries: Vec::new(),
            ranked: Vec::new(),
            selected: 0,
            current_pane,
            mru,
        };
        state.refresh(entries);
        state
    }

    /// Re-rank against the current query. The gate first: every
    /// whitespace-separated query token must appear contiguously (case-
    /// folded) in an entry's haystack — see [`haystack_contains_token`].
    /// Survivors rank by the subsequence scorer, one token at a time
    /// (a token is a substring of the haystack, so the scorer always
    /// finds an embedding; the `unwrap_or(0)` only keeps the compiler
    /// honest), summed across tokens. Ties keep entry order (the sort
    /// is stable), so an empty query displays the recency order.
    fn requery(&mut self) {
        let query: Vec<char> = self.query.chars().to_vec();
        let tokens: Vec<Vec<char>> = query
            .split(|c| c.is_whitespace())
            .filter(|t| !t.is_empty())
            .map(|t| t.to_vec())
            .collect();
        let mut ranked: Vec<(usize, i64)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                tokens
                    .iter()
                    .all(|t| haystack_contains_token(t, &e.haystack))
            })
            .map(|(i, e)| {
                let score = tokens
                    .iter()
                    .map(|t| fuzzy_score(t, &e.haystack).unwrap_or(0))
                    .sum();
                (i, score)
            })
            .collect();
        ranked.sort_by_key(|(_, score)| std::cmp::Reverse(*score));
        self.ranked = ranked;
    }

    /// The query changed: re-rank and reselect. A typed query selects
    /// the top relevance match — recency says nothing about what the
    /// user is searching for. An empty (or newly cleared) query falls
    /// back to the alt-tab default.
    fn query_changed(&mut self) {
        self.requery();
        self.selected = if self.query.is_empty() {
            self.default_selection()
        } else {
            0
        };
    }

    /// The empty-query default: the first ranked entry that is not the
    /// pane the user is on — "the last agent" for the
    /// `<key> <enter> <key> <enter>` bounce. Falls back to the top when
    /// every entry is the current pane (or nothing is ranked).
    fn default_selection(&self) -> usize {
        self.ranked
            .iter()
            .position(|(i, _)| {
                Some(self.entries[*i].pane_id.as_str()) != self.current_pane.as_deref()
            })
            .unwrap_or(0)
    }

    /// The pane id behind the current selection, if any.
    fn selected_pane_id(&self) -> Option<&str> {
        self.ranked
            .get(self.selected)
            .map(|(i, _)| self.entries[*i].pane_id.as_str())
    }

    /// Swap in a fresh snapshot. Entries are (re-)ordered by jump
    /// recency — never-jumped panes keep their tmux order behind the
    /// jumped-to ones — then the selection stays pinned to its pane: the
    /// refresh may reorder or drop entries under the cursor, and an
    /// index would silently move the selection onto a different agent.
    /// No pinned pane (first load, or the selection's pane died) falls
    /// back to the alt-tab default.
    fn refresh(&mut self, entries: Vec<SwitchEntry>) {
        let pinned = self
            .ranked
            .get(self.selected)
            .map(|(i, _)| self.entries[*i].pane_id.clone());
        let mut ordered = entries;
        ordered.sort_by_key(|e| {
            self.mru
                .iter()
                .position(|id| id == &e.pane_id)
                .unwrap_or(usize::MAX)
        });
        self.entries = ordered;
        self.requery();
        self.selected = match pinned.as_deref().and_then(|id| {
            self.ranked
                .iter()
                .position(|(i, _)| self.entries[*i].pane_id == id)
        }) {
            Some(pos) => pos,
            None => self.default_selection(),
        };
    }

    /// Record a jump: push the origin pane (when it is a live agent entry)
    /// behind the target so MRU head is `[target, origin, ...]` and
    /// `<key> <enter>` bounces straight back to the origin even with 3+
    /// agents, then persist for the next open.
    fn record_jump(&mut self, pane_id: &str) {
        if let Some(origin) = self.current_pane.as_deref()
            && origin != pane_id
            && self.entries.iter().any(|e| e.pane_id == origin)
        {
            push_mru(&mut self.mru, origin);
        }
        push_mru(&mut self.mru, pane_id);
        save_mru(&self.mru);
    }

    /// Move the selection, clamping at both ends — off either edge is the
    /// neutral state, not a wraparound jump (same convention as the
    /// overview's grid).
    fn move_selection(&mut self, delta: i32) {
        let len = self.ranked.len();
        if len == 0 {
            return;
        }
        let selected = self.selected as i64 + delta as i64;
        self.selected = selected.clamp(0, len as i64 - 1) as usize;
    }
}

// ─── Keys ────────────────────────────────────────────────────────────────────

/// What one key press asks the run loop to do.
#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyOutcome {
    Continue,
    /// Leave without jumping.
    Quit,
    /// Jump to this pane, then leave.
    Jump(String),
}

fn handle_key(state: &mut SwitchState, key: KeyEvent) -> KeyOutcome {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc => KeyOutcome::Quit,
        KeyCode::Char('c') if ctrl => KeyOutcome::Quit,
        KeyCode::Enter => match state.selected_pane_id().map(str::to_string) {
            Some(pane_id) => KeyOutcome::Jump(pane_id),
            None => KeyOutcome::Continue,
        },
        KeyCode::Up => {
            state.move_selection(-1);
            KeyOutcome::Continue
        }
        KeyCode::Down => {
            state.move_selection(1);
            KeyOutcome::Continue
        }
        // Tab / Shift-Tab mirror Down / Up — the spawn-input form's field
        // navigation convention (app/input.rs). Crossterm maps Shift+Tab
        // to BackTab, so no modifier check is needed.
        KeyCode::Tab => {
            state.move_selection(1);
            KeyOutcome::Continue
        }
        KeyCode::BackTab => {
            state.move_selection(-1);
            KeyOutcome::Continue
        }
        KeyCode::Char('p') if ctrl => {
            state.move_selection(-1);
            KeyOutcome::Continue
        }
        KeyCode::Char('n') if ctrl => {
            state.move_selection(1);
            KeyOutcome::Continue
        }
        // Ctrl-J / Ctrl-K mirror Ctrl-N / Ctrl-P — hands land in
        // different places on the keyboard. Ctrl-J is byte 0x0A, which
        // crossterm maps in raw mode to Char('j') + CONTROL (Enter is
        // 0x0D — the same reasoning the todo reorder keys document in
        // app/input.rs), so it can never collide with the Enter jump.
        KeyCode::Char('k') if ctrl => {
            state.move_selection(-1);
            KeyOutcome::Continue
        }
        KeyCode::Char('j') if ctrl => {
            state.move_selection(1);
            KeyOutcome::Continue
        }
        KeyCode::Left => {
            state.query.left();
            KeyOutcome::Continue
        }
        KeyCode::Right => {
            state.query.right();
            KeyOutcome::Continue
        }
        KeyCode::Home => {
            state.query.home();
            KeyOutcome::Continue
        }
        KeyCode::End => {
            state.query.end();
            KeyOutcome::Continue
        }
        KeyCode::Backspace => {
            state.query.backspace();
            state.query_changed();
            KeyOutcome::Continue
        }
        KeyCode::Char('u') if ctrl => {
            state.query.clear();
            state.query_changed();
            KeyOutcome::Continue
        }
        KeyCode::Char('w') if ctrl => {
            state.query.pop_word();
            state.query_changed();
            KeyOutcome::Continue
        }
        // Plain typed text lands in the query — everything else (modified
        // keys the arms above did not claim) is ignored.
        KeyCode::Char(c) if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT => {
            state.query.push(c);
            state.query_changed();
            KeyOutcome::Continue
        }
        _ => KeyOutcome::Continue,
    }
}

// ─── Mouse ───────────────────────────────────────────────────────────────────

/// A left click on a results row jumps straight to its pane — the
/// sidebar's one-click agent-row convention (layout.rs routes a pane-row
/// click to activate_selected_pane), not the overview's two-step
/// select-then-activate: the popup closes on jump either way, so a
/// stray click costs no more than a stray Enter. Clicks anywhere else
/// (query line, hints, border) are inert.
fn handle_click(
    state: &mut SwitchState,
    term_w: u16,
    term_h: u16,
    column: u16,
    row: u16,
) -> KeyOutcome {
    let area = results_area(Rect::new(0, 0, term_w, term_h));
    if area.width == 0
        || area.height == 0
        || column < area.x
        || column >= area.x + area.width
        || row < area.y
        || row >= area.y + area.height
    {
        return KeyOutcome::Continue;
    }
    let y = (row - area.y) as usize;
    for (pos, y0, h) in visible_layout(state, area.height as usize) {
        if y >= y0 && y < y0 + h {
            return KeyOutcome::Jump(state.entries[state.ranked[pos].0].pane_id.clone());
        }
    }
    KeyOutcome::Continue
}

/// Mouse events: left click jumps, the wheel steps the selection — the
/// same ±1 move the arrow keys write, clamped at the ends.
fn handle_mouse(
    state: &mut SwitchState,
    mouse: MouseEvent,
    term_w: u16,
    term_h: u16,
) -> KeyOutcome {
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            handle_click(state, term_w, term_h, mouse.column, mouse.row)
        }
        MouseEventKind::ScrollUp => {
            state.move_selection(-1);
            KeyOutcome::Continue
        }
        MouseEventKind::ScrollDown => {
            state.move_selection(1);
            KeyOutcome::Continue
        }
        _ => KeyOutcome::Continue,
    }
}

// ─── Rendering ───────────────────────────────────────────────────────────────

fn draw(
    f: &mut Frame,
    state: &SwitchState,
    theme: &ColorTheme,
    icons: &StatusIcons,
    spinner_frame: usize,
) {
    let area = f.area();
    if area.width < 8 || area.height < 4 {
        return;
    }
    let block = Block::bordered()
        .title(" switch ")
        .title_style(Style::default().fg(theme.text_muted))
        .border_style(Style::default().fg(theme.border_inactive));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let query_area = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: 1,
    };
    let hints_area = Rect {
        x: inner.x,
        y: inner.y + inner.height.saturating_sub(1),
        width: inner.width,
        height: 1,
    };

    draw_input(f, state, query_area, theme);
    draw_results(f, state, results_area(area), theme, icons, spinner_frame);
    let hints = Paragraph::new(hints_text(hints_area.width as usize))
        .style(Style::default().fg(theme.text_muted));
    f.render_widget(hints, hints_area);
}

/// Pick the longest footer hint string whose display width fits inside
/// `width` so narrow popups degrade cleanly instead of clipping mid-word.
fn hints_text(width: usize) -> &'static str {
    const VARIANTS: &[&str] = &[
        "↑↓ select · click/enter jump · esc close",
        "↑↓ select · enter jump · esc close",
        "↑↓ · enter jump · esc",
        "enter · esc",
        "esc",
    ];
    VARIANTS
        .iter()
        .copied()
        .find(|s| display_width(s) <= width)
        .unwrap_or("")
}

/// The results window inside the popup frame: the bordered block minus
/// the query line (top) and the hints row (bottom). Shared by the draw
/// path and the mouse handler so a click maps onto exactly what was
/// rendered — the same geometry draw's block + hand-split rows produce.
fn results_area(term: Rect) -> Rect {
    let inner = Rect {
        x: term.x + 1,
        y: term.y + 1,
        width: term.width.saturating_sub(2),
        height: term.height.saturating_sub(2),
    };
    Rect {
        x: inner.x,
        y: inner.y + 1,
        width: inner.width,
        height: inner.height.saturating_sub(2),
    }
}

/// Compute the visible query slice and cursor column within `avail` display
/// columns using Unicode display widths. Slides `start` whenever the prefix
/// before the cursor would push the cursor (or a wide char under it) past
/// the right edge, so the cursor never overlaps the last typed character at
/// exact width and CJK/emoji widths align with the terminal.
fn input_window(chars: &[char], cursor: usize, avail: usize) -> (String, u16) {
    use unicode_width::UnicodeWidthChar;
    let char_w = |ch: char| UnicodeWidthChar::width(ch).unwrap_or(0);
    let cursor = cursor.min(chars.len());
    let cursor_slot = if cursor < chars.len() {
        char_w(chars[cursor]).max(1)
    } else {
        1
    };
    let max_prefix_w = avail.saturating_sub(cursor_slot);

    let mut start = 0usize;
    let mut prefix_w: usize = chars[..cursor].iter().copied().map(char_w).sum();
    while start < cursor && prefix_w > max_prefix_w {
        prefix_w -= char_w(chars[start]);
        start += 1;
        while start < cursor && char_w(chars[start]) == 0 {
            start += 1;
        }
    }

    let mut end = start;
    let mut visible_w = 0usize;
    while end < chars.len() {
        let cw = char_w(chars[end]);
        if visible_w + cw > avail {
            break;
        }
        visible_w += cw;
        end += 1;
    }

    let visible: String = chars[start..end].iter().collect();
    let column = prefix_w.min(avail.saturating_sub(1)) as u16;
    (visible, column)
}

/// The query line: a muted `> ` prompt glyph, the query text, and the
/// real terminal cursor. Once the query outgrows the row the visible
/// window slides so the cursor stays inside without overlapping the last
/// typed character.
fn draw_input(f: &mut Frame, state: &SwitchState, area: Rect, theme: &ColorTheme) {
    let prefix = "> ";
    let prefix_w = prefix.len() as u16;
    let avail = area.width.saturating_sub(prefix_w) as usize;
    let (visible, column) = input_window(state.query.chars(), state.query.cursor(), avail);
    let line = Line::from(vec![
        Span::styled(prefix, Style::default().fg(theme.text_muted)),
        Span::styled(visible, Style::default().fg(theme.text_active)),
    ]);
    f.render_widget(Paragraph::new(line), area);
    f.set_cursor_position(Position {
        x: area.x + prefix_w + column,
        y: area.y,
    });
}

fn draw_results(
    f: &mut Frame,
    state: &SwitchState,
    area: Rect,
    theme: &ColorTheme,
    icons: &StatusIcons,
    spinner_frame: usize,
) {
    if area.height == 0 {
        return;
    }
    if state.ranked.is_empty() {
        let message = if state.entries.is_empty() {
            "no agent panes"
        } else {
            "no match"
        };
        f.render_widget(
            Paragraph::new(message).style(Style::default().fg(theme.text_muted)),
            area,
        );
        return;
    }
    let width = area.width as usize;
    let height = area.height as usize;
    for (pos, y, h) in visible_layout(state, height) {
        let entry = &state.entries[state.ranked[pos].0];
        let is_selected = pos == state.selected;
        let bg = is_selected.then_some(theme.selection_bg);
        for (li, line) in entry_lines(entry, width, theme, icons, bg, spinner_frame)
            .into_iter()
            .enumerate()
        {
            if li >= h {
                break;
            }
            let row_y = y + li;
            if row_y >= height {
                break;
            }
            f.render_widget(
                Paragraph::new(line),
                Rect {
                    x: area.x,
                    y: area.y + row_y as u16,
                    width: area.width,
                    height: 1,
                },
            );
        }
    }
}

/// The entries visible in the results window: (ranked position, y
/// offset, height) from the scroll offset down. Every entry is
/// [`ROW_LINES`] tall; the offset is the stateless minimum that keeps
/// the selection fully inside the window — the list stays anchored at
/// the top until the selection would run off the bottom. An entry taller
/// than the window still starts at the offset and clips below.
fn visible_layout(state: &SwitchState, height: usize) -> Vec<(usize, usize, usize)> {
    if state.ranked.is_empty() {
        return Vec::new();
    }
    // The smallest offset whose selected entry's bottom edge fits:
    // (selected + 1 - offset) * ROW_LINES <= height. The list stays
    // anchored at the top until the selection would run off; an entry
    // taller than the window still starts at the offset and clips below.
    let mut offset = 0usize;
    while offset < state.selected && (state.selected + 1 - offset) * ROW_LINES > height {
        offset += 1;
    }
    let mut layout = Vec::new();
    let mut y = 0usize;
    for (pos, _) in state.ranked.iter().enumerate().skip(offset) {
        if y >= height {
            break;
        }
        layout.push((pos, y, ROW_LINES));
        y += ROW_LINES;
    }
    layout
}

/// The single line one entry renders: the status icon and content on the
/// left, the tmux session name right-aligned. An agent row's content is
/// its status icon, agent label, repo/worktree, and last prompt (the
/// session title standing in when no prompt was captured); a window row's
/// is the triangle, the program of the sidebar's window row, and its
/// args. The content takes whatever width the location leaves and
/// truncates with an ellipsis; the location itself truncates only when
/// the popup is too narrow for both. The selection bar is a row-wide
/// background, so the line pads out to the full width.
fn entry_lines(
    entry: &SwitchEntry,
    width: usize,
    theme: &ColorTheme,
    icons: &StatusIcons,
    bg: Option<Color>,
    spinner_frame: usize,
) -> Vec<Line<'static>> {
    let mut line_style = Style::default();
    if let Some(bg) = bg {
        line_style = line_style.bg(bg);
    }

    // The content: the status icon leads (color mirrors the sidebar's
    // status row, ui::panes::row::status: a Running entry rides the
    // spinner pulse, an attention flag overrides with its own ramp, the
    // plain status color is the fallback; window rows take the sidebar's
    // triangle family, ui::panes::row::window_row, instead).
    let mut pieces: Vec<(String, Style)> = Vec::new();
    match &entry.kind {
        EntryKind::Agent {
            agent,
            status,
            attention,
            prompt,
            ..
        } => {
            let running_pulse = (*status == PaneStatus::Running)
                .then(|| Color::Indexed(SPINNER_PULSE[spinner_frame % SPINNER_PULSE.len()]));
            let icon_color = running_pulse
                .or_else(|| theme.attention_color(*attention, spinner_frame))
                .unwrap_or_else(|| theme.status_color(status));
            pieces.push((
                icons.status_icon(status).to_string(),
                Style::default().fg(icon_color),
            ));
            pieces.push(("  ".to_string(), Style::default()));
            pieces.push((
                agent.label().to_string(),
                Style::default().fg(agent_color(theme, agent)),
            ));
            pieces.push(("  ".to_string(), Style::default()));
            pieces.push((
                entry.repo_label.clone(),
                Style::default().fg(theme.text_active),
            ));
            // The content text: the last prompt when one was captured,
            // the session title standing in when none was — one slot,
            // both in the inactive gray so the preview recedes behind
            // the agent label and repo. The muted step (252 against
            // active's 255) is imperceptible on the ramp, so the
            // recede has to drop to the detail-row gray to read.
            let (text, fg) = (
                if prompt.is_empty() {
                    entry.title.as_str()
                } else {
                    prompt.as_str()
                },
                theme.text_inactive,
            );
            if !text.is_empty() {
                pieces.push(("  ".to_string(), Style::default()));
                pieces.push((text.to_string(), Style::default().fg(fg)));
            }
        }
        EntryKind::Window {
            status,
            command,
            args,
        } => {
            // Hollow = idle, solid magenta = busy, solid pulsing magenta =
            // task — the same vocabulary the sidebar's rows paint, so a
            // stack of processes reads alike in both surfaces.
            let (icon, icon_color) = match status {
                WindowStatus::Idle => ("\u{25B3}", theme.status_idle),
                WindowStatus::Busy => ("\u{25B2}", theme.process),
                WindowStatus::Task => ("\u{25B2}", theme.process_pulse_color(spinner_frame)),
            };
            pieces.push((icon.to_string(), Style::default().fg(icon_color)));
            pieces.push(("  ".to_string(), Style::default()));
            pieces.push((command.clone(), Style::default().fg(theme.text_active)));
            // Two-tone like the sidebar: the interpreter bright, what it
            // runs muted.
            if let Some(args) = args
                && !args.is_empty()
            {
                pieces.push(("  ".to_string(), Style::default()));
                pieces.push((args.clone(), Style::default().fg(theme.text_muted)));
            }
        }
    }

    // The session name: right-aligned in the muted gray — one step below
    // the sidebar's window-header gray so the right edge recedes and the
    // content leads — truncated only when the popup is too narrow to keep
    // it and the minimum gap.
    let location = fit_field(&entry.location, width.saturating_sub(LOCATION_GAP));
    let location_w = display_width(&location);
    // The content budget: everything the location does not reserve,
    // minus the minimum gap between the two — the fields that cross the
    // edge take the ellipsis cut.
    let content_budget = width.saturating_sub(location_w + LOCATION_GAP);

    let mut used = 0usize;
    let mut spans = Vec::new();
    for (text, style) in pieces {
        if used >= content_budget {
            break;
        }
        let piece_width = display_width(&text);
        if used + piece_width <= content_budget {
            used += piece_width;
            spans.push(Span::styled(text, style));
        } else {
            let cut = fit_field(&text, content_budget - used);
            spans.push(Span::styled(cut, style));
            used = content_budget;
        }
    }
    // Pad out to the location's right-aligned slot, then the location.
    if used < width.saturating_sub(location_w) {
        spans.push(Span::styled(
            " ".repeat(width.saturating_sub(location_w) - used),
            Style::default(),
        ));
    }
    if location_w > 0 {
        spans.push(Span::styled(
            location,
            Style::default().fg(theme.text_inactive),
        ));
    }
    vec![Line::from(spans).style(line_style)]
}

/// Cut `text` to at most `room` display columns, ending in an ellipsis,
/// without leaving a space dangling before it. Mirrors ui::text's
/// truncate_to_width budgeting (kept content + `…` within `room`) but
/// right-trims the kept content first — a cut like "that keeps …" reads
/// sloppy; "that keeps…" is the shape a switcher row wants.
fn fit_field(text: &str, room: usize) -> String {
    if room == 0 {
        return String::new();
    }
    if display_width(text) <= room {
        return text.to_string();
    }
    let mut kept = String::new();
    let mut w = 0usize;
    for ch in text.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw + 1 > room {
            break;
        }
        kept.push(ch);
        w += cw;
    }
    format!("{}…", kept.trim_end())
}

fn agent_color(theme: &ColorTheme, agent: &AgentType) -> Color {
    match agent {
        AgentType::Claude => theme.agent_claude,
        AgentType::Codex => theme.agent_codex,
        AgentType::OpenCode => theme.agent_opencode,
        AgentType::Hermes => theme.agent_hermes,
        AgentType::Antigravity => theme.agent_antigravity,
        AgentType::Unknown => theme.text_muted,
    }
}

// ─── Run loop ────────────────────────────────────────────────────────────────

fn run_tui() -> io::Result<i32> {
    // One tmux spawn each for the palette and the icon set; the switcher
    // renders with the same status/agent colors as the sidebar.
    let theme = ColorTheme::from_tmux();
    let icons = StatusIcons::from_tmux();
    enable_raw_mode()?;
    let result = (|| -> io::Result<i32> {
        execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture)?;
        let backend = CrosstermBackend::new(io::stdout());
        let mut terminal = Terminal::new(backend)?;

        // The pane the user is on: TMUX_PANE when running inside a pane
        // (bare TUI mode), or passed through the popup's environment by
        // spawn_popup — tmux does not set TMUX_PANE for popup children,
        // so spawn_popup resolves it (from the invoking shell's own env,
        // or a probe of the pressing client) and hands it over with -e.
        // The empty-query default selection skips this pane, so it must
        // be known for the alt-tab flow.
        let current_pane = std::env::var("TMUX_PANE").ok().filter(|p| !p.is_empty());

        // Scan session stores off the UI thread so popup open stays instant
        // even if a SQLite DB is slow, and titles for Claude/Hermes/
        // Antigravity/OpenCode land as soon as the probe finishes.
        let (names_tx, names_rx) = mpsc::channel::<ScannedNames>();
        std::thread::spawn(move || {
            loop {
                if names_tx.send(session::scan_session_names()).is_err() {
                    return;
                }
                std::thread::sleep(SESSION_NAMES_REFRESH);
            }
        });
        let mut session_names: ScannedNames = ScannedNames::default();
        let mut last_infos: Vec<PaneInfo> = Vec::new();
        let mut last_windows: Vec<OtherPane> = Vec::new();

        let mut state = SwitchState::new(Vec::new(), load_mru(), current_pane);
        if let Some((infos, windows)) = collect_pane_infos() {
            last_infos = infos;
            last_windows = windows;
            while let Ok(names) = names_rx.try_recv() {
                session_names = names;
            }
            state.refresh(build_entries(&last_infos, &last_windows, &session_names));
        }
        let mut last_refresh = Instant::now();
        let started = Instant::now();

        loop {
            let mut names_updated = false;
            while let Ok(names) = names_rx.try_recv() {
                session_names = names;
                names_updated = true;
            }
            if last_refresh.elapsed() >= REFRESH {
                // A failed listing keeps the previous frame — one tmux
                // hiccup must not blank the list mid-query.
                if let Some((infos, windows)) = collect_pane_infos() {
                    last_infos = infos;
                    last_windows = windows;
                    state.refresh(build_entries(&last_infos, &last_windows, &session_names));
                } else if names_updated && !last_infos.is_empty() {
                    state.refresh(build_entries(&last_infos, &last_windows, &session_names));
                }
                last_refresh = Instant::now();
            } else if names_updated && !last_infos.is_empty() {
                state.refresh(build_entries(&last_infos, &last_windows, &session_names));
            }

            // The pulse rides wall-clock time, so the ramp stays in phase
            // no matter when a keystroke last woke the loop.
            let spinner_frame = (started.elapsed().as_millis() / PULSE_TICK.as_millis()) as usize;
            terminal.draw(|f| draw(f, &state, &theme, &icons, spinner_frame))?;

            if event::poll(PULSE_TICK)? {
                let outcome = match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        handle_key(&mut state, key)
                    }
                    Event::Mouse(mouse) => {
                        let size = terminal.size()?;
                        handle_mouse(&mut state, mouse, size.width, size.height)
                    }
                    _ => KeyOutcome::Continue,
                };
                match outcome {
                    KeyOutcome::Continue => {}
                    KeyOutcome::Quit => return Ok(0),
                    KeyOutcome::Jump(pane_id) => {
                        // Recency first (best-effort write), then the
                        // jump: the popup closes as this process exits
                        // (`-E`) and the invoking client lands on the
                        // pane — the overview's `f` path does the same.
                        state.record_jump(&pane_id);
                        tmux::select_pane(&pane_id);
                        return Ok(0);
                    }
                }
            }
        }
    })();

    execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture)?;
    disable_raw_mode()?;
    result
}

/// Popup geometry from the global options, falling back to the defaults
/// when unset or empty. Values pass through raw — tmux popup size strings
/// (percentages or column/row counts); a bogus value fails display-popup,
/// which surfaces as the command's error message.
fn popup_geometry() -> (String, String) {
    let read = |option: &str, default: &str| {
        tmux::run_tmux(&["show-options", "-gv", option])
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| default.to_string())
    };
    (
        read(SWITCH_WIDTH_OPTION, POPUP_WIDTH_DEFAULT),
        read(SWITCH_HEIGHT_OPTION, POPUP_HEIGHT_DEFAULT),
    )
}

/// The pane the popup child should consider "current": the invoking
/// shell's TMUX_PANE when present (a manual invocation from a pane), else
/// a probe of the pressing client (the keybinding path — a run-shell
/// child has no pane env of its own). `None` when neither answers; the
/// switcher then falls back to plain top-of-list selection.
fn resolve_current_pane(client: Option<&str>) -> Option<String> {
    if let Ok(pane) = std::env::var("TMUX_PANE")
        && !pane.is_empty()
    {
        return Some(pane);
    }
    client.and_then(|client| {
        let pane = tmux::display_message(client, "#{pane_id}");
        (!pane.is_empty()).then_some(pane)
    })
}

/// Open the switcher in a tmux popup. With `-E` the popup closes as soon
/// as the TUI exits, so Enter (jump) and Esc (leave) both tear the whole
/// container down. `client` targets the popup at a specific tmux client —
/// the keybinding passes `#{client_name}` at keypress time, because a
/// run-shell child has no current client of its own; without it, tmux
/// resolves the client from `TMUX_PANE` (a manual invocation from any
/// pane shell).
fn spawn_popup(client: Option<String>) -> Result<(), String> {
    if client.is_none() && std::env::var("TMUX_PANE").unwrap_or_default().is_empty() {
        return Err("--popup must be run from inside tmux".into());
    }
    let (width, height) = popup_geometry();
    let exe = std::env::current_exe().map_err(|e| format!("resolve current exe: {e}"))?;
    let cwd = std::env::current_dir().map_err(|e| format!("resolve cwd: {e}"))?;
    // Through the shared exec path so the IPC gate applies (audit
    // 2026-11-19 C3). `run_tmux_blocking` matches this call's contract:
    // display-popup's invoking process owns the popup for its lifetime,
    // so the command intentionally blocks until it closes.
    let mut args: Vec<String> = vec![
        "display-popup".into(),
        "-E".into(),
        "-w".into(),
        width,
        "-h".into(),
        height,
        "-d".into(),
        cwd.to_string_lossy().to_string(),
    ];
    // tmux does not set TMUX_PANE for popup children at all — pin the
    // resolved current pane explicitly (same pattern as the detached
    // overview popup), so the child's alt-tab default knows where the
    // user is.
    if let Some(pane) = resolve_current_pane(client.as_deref()) {
        args.push("-e".into());
        args.push(format!("TMUX_PANE={pane}"));
    }
    if let Some(client) = client {
        args.push("-t".into());
        args.push(client);
    }
    // Two positionals: tmux execs them directly, no `sh -c` (tmux
    // 3.8) — the raw path is safe, quoting would corrupt argv[0].
    args.push(exe.to_string_lossy().to_string());
    args.push("switch".into());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if tmux::run_tmux_blocking(&args).is_some() {
        Ok(())
    } else {
        Err("tmux display-popup failed".to_string())
    }
}

pub fn cmd_switch(args: &[String]) -> i32 {
    let mut popup = false;
    let mut popup_client: Option<String> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--popup" => popup = true,
            "--popup-client" => {
                let value = iter.next().map(|s| s.to_string()).unwrap_or_default();
                // A missing value or a following flag (a value starting
                // with `--`) is a caller mistake: silently consuming the
                // next flag as the client name drops it and targets a
                // client that does not exist (same shape as the
                // overview's audit 2026-11-25 L-cli-4).
                if value.is_empty() || value.starts_with("--") {
                    eprintln!("switch: --popup-client requires a client name");
                    return 2;
                }
                popup_client = Some(value);
            }
            other => {
                eprintln!("switch: unknown argument '{other}'");
                return 2;
            }
        }
    }

    if popup {
        return match spawn_popup(popup_client) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("switch: {e}");
                1
            }
        };
    }

    match run_tui() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("switch: {e}");
            1
        }
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmux::{OtherPane, PaneAttention, PermissionMode, WindowStatus, WorktreeMetadata};
    use insta::assert_snapshot;
    use ratatui::{backend::TestBackend, buffer::Buffer};

    fn make_info(agent: AgentType, status: PaneStatus, pane_id: &str) -> PaneInfo {
        PaneInfo {
            pane_id: pane_id.into(),
            pane_active: false,
            status,
            attention: PaneAttention::None,
            agent,
            path: "/home/user/project".into(),
            launch_cwd: String::new(),
            current_command: String::new(),
            prompt: String::new(),
            prompt_is_response: false,
            started_at: None,
            wait_reason: String::new(),
            permission_mode: PermissionMode::Default,
            subagents: vec![],
            pane_pid: None,
            worktree: WorktreeMetadata::default(),
            session_id: None,
            session_name: String::new(),
            tmux_session: "sess".into(),
            window_index: 1,
            window_name: "win".into(),
            sidebar_spawned: false,
            bg_shell_cmd: None,
            bg_shell_pid: None,
            pane_title: String::new(),
            flagged: false,
        }
    }

    fn make_other_pane(
        pane_id: &str,
        command: &str,
        args: Option<&str>,
        status: WindowStatus,
    ) -> OtherPane {
        OtherPane {
            session_name: "sess".into(),
            session_attached: true,
            window_id: "@1".into(),
            window_index: 0,
            window_name: "devwin".into(),
            window_active: false,
            pane_id: pane_id.into(),
            pane_active: false,
            attention: PaneAttention::None,
            path: "/home/user/project".into(),
            command: command.into(),
            command_args: args.map(str::to_string),
            pane_pid: None,
            status,
            last_cmd: None,
            last_exit: None,
            pane_title: String::new(),
            flagged: false,
        }
    }

    fn entry(pane_id: &str) -> SwitchEntry {
        entry_from_info(&make_info(AgentType::Claude, PaneStatus::Running, pane_id))
    }

    /// A state with no recency history and no known current pane.
    fn state(entries: Vec<SwitchEntry>) -> SwitchState {
        SwitchState::new(entries, Vec::new(), None)
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    fn render_frame(state: &SwitchState, w: u16, h: u16) -> String {
        render_frame_at(state, w, h, 0)
    }

    fn render_frame_at(state: &SwitchState, w: u16, h: u16, frame: usize) -> String {
        let theme = ColorTheme::default();
        let icons = StatusIcons::default();
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| draw(f, state, &theme, &icons, frame))
            .unwrap();
        buffer_to_string(terminal.backend().buffer())
    }

    /// The fg of the first results-row cell — the status icon glyph
    /// leading the row (the block border owns column 0, the query line
    /// row 1, so the icon cell is (1, 2)).
    fn icon_fg(state: &SwitchState, frame: usize) -> Color {
        let theme = ColorTheme::default();
        let icons = StatusIcons::default();
        let backend = TestBackend::new(80, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| draw(f, state, &theme, &icons, frame))
            .unwrap();
        terminal.backend().buffer()[(1, 2)].fg
    }

    fn buffer_to_string(buf: &Buffer) -> String {
        let area = buf.area;
        let mut lines = Vec::new();
        for y in area.y..area.y + area.height {
            let mut line = String::new();
            for x in area.x..area.x + area.width {
                line.push_str(buf[(x, y)].symbol());
            }
            lines.push(line.trim_end().to_string());
        }
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines.join("\n")
    }

    // ─── fuzzy_score ─────────────────────────────────────────────────

    fn score(query: &str, target: &str) -> Option<i64> {
        let query: Vec<char> = query.chars().collect();
        let target: Vec<char> = target.chars().collect();
        fuzzy_score(&query, &target)
    }

    #[test]
    fn fuzzy_score_ranks_subsequences_case_insensitively() {
        // fuzzy_score is the ranker, not the gate: requery first requires
        // every token to appear contiguously (see the gate tests), then
        // this scores survivors — so a scattered embedding still scores
        // here even though it would never survive the gate.
        assert!(score("ccs", "Claude Code session").is_some());
        assert!(score("SW", "repo switcher").is_some());
        assert!(score("z", "Claude Code session").is_none());
        // Order matters: a permutation is not a subsequence.
        assert!(score("oc", "co").is_none());
    }

    #[test]
    fn fuzzy_empty_query_matches_everything_at_zero() {
        assert_eq!(score("", "anything"), Some(0));
        assert_eq!(score("", ""), Some(0));
    }

    #[test]
    fn fuzzy_scores_consecutive_over_scattered() {
        // "ab" in "ab": boundary + consecutive = 12.
        assert_eq!(score("ab", "ab"), Some(12));
        // "ab" in "axb": boundary, then a one-char gap.
        assert_eq!(score("ab", "axb"), Some(7));
        // Same letters scattered with no boundary at all: two non-boundary
        // hits minus the two skipped chars between them.
        assert_eq!(score("ab", "xa yb"), Some(-2));
    }

    #[test]
    fn fuzzy_prefers_word_boundaries() {
        // "sw" at the start of "switcher": boundary + consecutive.
        let at_boundary = score("sw", "switcher").unwrap();
        // "sw" buried mid-word: no boundary.
        let buried = score("sw", "xxswitcher").unwrap();
        assert!(at_boundary > buried, "{at_boundary} vs {buried}");
    }

    #[test]
    fn fuzzy_gap_penalty_is_capped() {
        let small_gap = score("ab", "axb").unwrap();
        let huge_gap = score("ab", "axxxxxxxxxxxxxxxb").unwrap();
        // A longer gap scores worse, but the difference is bounded.
        assert!(huge_gap < small_gap);
        assert!(small_gap - huge_gap <= GAP_PENALTY_CAP);
    }

    // ─── ranking ─────────────────────────────────────────────────────

    fn info_with_haystack(pane_id: &str, agent: AgentType, title: &str) -> SwitchEntry {
        let mut info = make_info(agent, PaneStatus::Running, pane_id);
        info.session_name = title.into();
        entry_from_info(&info)
    }

    #[test]
    fn ranking_orders_by_score_then_entry_order() {
        // Titles only — the agent label ("claude") must not win the match
        // for every entry and flatten the ranking to a tie.
        let mut state = SwitchState::new(
            vec![
                info_with_haystack("%1", AgentType::Claude, "xwombat"),
                info_with_haystack("%2", AgentType::Codex, "wombat"),
                info_with_haystack("%3", AgentType::Hermes, "wombat"),
            ],
            Vec::new(),
            None,
        );
        state.query.set("wom");
        state.query_changed();
        // "%2" and "%3" score the same (boundary + consecutive); "%1"
        // scores lower (buried 'cl'). Ties keep entry order.
        let ids: Vec<&str> = state
            .ranked
            .iter()
            .map(|(i, _)| state.entries[*i].pane_id.as_str())
            .collect();
        assert_eq!(ids, vec!["%2", "%3", "%1"]);
    }

    #[test]
    fn empty_query_lists_everything_in_entry_order() {
        let state = state(vec![entry("%1"), entry("%2"), entry("%3")]);
        let ids: Vec<&str> = state
            .ranked
            .iter()
            .map(|(i, _)| state.entries[*i].pane_id.as_str())
            .collect();
        assert_eq!(ids, vec!["%1", "%2", "%3"]);
    }

    #[test]
    fn query_filters_non_matching_entries() {
        let mut state = SwitchState::new(
            vec![
                info_with_haystack("%1", AgentType::Claude, "alpha"),
                info_with_haystack("%2", AgentType::Codex, "beta"),
            ],
            Vec::new(),
            None,
        );
        state.query.set("alp");
        state.query_changed();
        assert_eq!(state.ranked.len(), 1);
        assert_eq!(state.selected_pane_id(), Some("%1"));
    }

    // ─── recency ordering & the alt-tab flow ─────────────────────────

    #[test]
    fn mru_orders_the_list_most_recent_first() {
        let state = SwitchState::new(
            vec![entry("%1"), entry("%2"), entry("%3")],
            vec!["%3".into(), "%1".into()],
            None,
        );
        let ids: Vec<&str> = state
            .ranked
            .iter()
            .map(|(i, _)| state.entries[*i].pane_id.as_str())
            .collect();
        // Jumped-to panes lead in recency order; never-jumped keep
        // tmux order behind them.
        assert_eq!(ids, vec!["%3", "%1", "%2"]);
    }

    #[test]
    fn default_selection_skips_the_current_pane() {
        // On %1 with no history: the alt-tab default is the next entry —
        // Enter means "go to the other agent", not "stay here".
        let state = SwitchState::new(
            vec![entry("%1"), entry("%2")],
            Vec::new(),
            Some("%1".into()),
        );
        assert_eq!(state.selected_pane_id(), Some("%2"));
    }

    #[test]
    fn default_selection_falls_back_to_top_without_a_current_pane() {
        let state = state(vec![entry("%1"), entry("%2")]);
        assert_eq!(state.selected_pane_id(), Some("%1"));
    }

    #[test]
    fn default_selection_prefers_recency_over_tmux_order() {
        // On %2, having jumped %1 last and %3 before that: the "last
        // agent" is %1, not %3 and not the tmux-order neighbor.
        let state = SwitchState::new(
            vec![entry("%1"), entry("%2"), entry("%3")],
            vec!["%1".into(), "%3".into()],
            Some("%2".into()),
        );
        assert_eq!(state.selected_pane_id(), Some("%1"));
    }

    #[test]
    fn alt_tab_flow_bounces_between_two_agents() {
        // Open 1: on %1, no history — selection is %2, Enter jumps there.
        let mut state = SwitchState::new(
            vec![entry("%1"), entry("%2")],
            Vec::new(),
            Some("%1".into()),
        );
        assert_eq!(state.selected_pane_id(), Some("%2"));
        let target = state.selected_pane_id().unwrap().to_string();
        state.record_jump(&target);

        // Open 2 (a fresh process, the persisted recency): on %2 now —
        // selection is %1, the bounce target.
        let mut state = SwitchState::new(
            vec![entry("%1"), entry("%2")],
            state.mru.clone(),
            Some("%2".into()),
        );
        assert_eq!(state.selected_pane_id(), Some("%1"));
        let target = state.selected_pane_id().unwrap().to_string();
        state.record_jump(&target);

        // Open 3: on %1 again — selection is %2. <key> <enter> toggles.
        let state = SwitchState::new(
            vec![entry("%1"), entry("%2")],
            state.mru.clone(),
            Some("%1".into()),
        );
        assert_eq!(state.selected_pane_id(), Some("%2"));
    }

    #[test]
    fn alt_tab_flow_bounces_between_last_two_with_three_agents() {
        // On %3 with 3 agents and no MRU history, jump to %2:
        // record_jump must push %3 (origin) behind %2 (target) so MRU head
        // is ["%2", "%3"], and the next open on %2 bounces back to %3
        // rather than falling through to %1.
        let mut state = SwitchState::new(
            vec![entry("%1"), entry("%2"), entry("%3")],
            Vec::new(),
            Some("%3".into()),
        );
        state.record_jump("%2");
        assert_eq!(state.mru, vec!["%2", "%3"]);

        let mut state = SwitchState::new(
            vec![entry("%1"), entry("%2"), entry("%3")],
            state.mru.clone(),
            Some("%2".into()),
        );
        assert_eq!(state.selected_pane_id(), Some("%3"));
        let target = state.selected_pane_id().unwrap().to_string();
        state.record_jump(&target);
        assert_eq!(state.mru, vec!["%3", "%2"]);

        let state = SwitchState::new(
            vec![entry("%1"), entry("%2"), entry("%3")],
            state.mru.clone(),
            Some("%3".into()),
        );
        assert_eq!(state.selected_pane_id(), Some("%2"));

        // A non-agent origin pane (not in entries) must not pollute MRU.
        let mut from_shell = SwitchState::new(
            vec![entry("%1"), entry("%2"), entry("%3")],
            Vec::new(),
            Some("%99".into()),
        );
        from_shell.record_jump("%2");
        assert_eq!(from_shell.mru, vec!["%2"]);
    }

    #[test]
    fn typed_query_selects_top_and_clearing_restores_alt_tab() {
        let mut state = SwitchState::new(
            vec![
                info_with_haystack("%1", AgentType::Claude, "alpha"),
                info_with_haystack("%2", AgentType::Codex, "beta"),
            ],
            Vec::new(),
            Some("%1".into()),
        );
        // Empty query: the alt-tab default skips the current pane.
        assert_eq!(state.selected_pane_id(), Some("%2"));
        // Typing switches to relevance ranking: top match.
        state.query.set("alp");
        state.query_changed();
        assert_eq!(state.selected_pane_id(), Some("%1"));
        // Clearing falls back to the alt-tab default again.
        state.query.clear();
        state.query_changed();
        assert_eq!(state.selected_pane_id(), Some("%2"));
    }

    #[test]
    fn push_mru_moves_to_front_dedups_and_caps() {
        let mut mru: Vec<String> = vec!["%1".into(), "%2".into()];
        push_mru(&mut mru, "%3");
        assert_eq!(mru, vec!["%3", "%1", "%2"]);
        push_mru(&mut mru, "%1");
        assert_eq!(mru, vec!["%1", "%3", "%2"]);
        let last = format!("%dup{}", MRU_MAX + 4);
        for i in 0..(MRU_MAX + 5) {
            push_mru(&mut mru, &format!("%dup{i}"));
        }
        assert_eq!(mru.len(), MRU_MAX);
        assert_eq!(mru[0], last);
    }

    // ─── entry fields ────────────────────────────────────────────────

    #[test]
    fn path_basename_takes_the_last_segment() {
        assert_eq!(path_basename("/home/u/proj"), "proj");
        assert_eq!(path_basename("/home/u/proj/"), "proj");
        assert_eq!(path_basename("proj"), "proj");
        assert_eq!(path_basename(""), "");
    }

    #[test]
    fn entry_repo_label_includes_the_worktree() {
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        info.worktree = WorktreeMetadata {
            name: "feature-x".into(),
            branch: "feat/x".into(),
        };
        let entry = entry_from_info(&info);
        assert_eq!(entry.repo_label, "project (feature-x)");
    }

    #[test]
    fn entry_title_is_the_session_name_only() {
        // The old window-name → tmux-session fallbacks are gone: the
        // location label spells out the tmux session, so the title never
        // stands in for it — it is the agent session's name, or empty.
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        let entry = entry_from_info(&info);
        assert_eq!(entry.title, "");
        info.session_name = "agent title".into();
        let entry = entry_from_info(&info);
        assert_eq!(entry.title, "agent title");
    }

    #[test]
    fn location_is_the_tmux_session_name_only() {
        // The window level was dropped: `session › index:name` made every
        // row noisy. The location label is the session name alone — an
        // unnamed window or an unnamed session no longer changes its shape.
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        assert_eq!(entry_from_info(&info).location, "sess");
        info.tmux_session = String::new();
        assert_eq!(entry_from_info(&info).location, "");
    }

    #[test]
    fn repo_label_drops_a_worktree_that_is_already_the_basename() {
        // A worktree directory's basename usually IS its worktree name —
        // `foo (foo)` is a wall of repeated text, so the parenthetical
        // only renders when the name adds something.
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        info.worktree = WorktreeMetadata {
            name: "project".into(),
            branch: "feat/x".into(),
        };
        assert_eq!(entry_from_info(&info).repo_label, "project");
        info.worktree.name = "feature-x".into();
        assert_eq!(entry_from_info(&info).repo_label, "project (feature-x)");
    }

    #[test]
    fn entry_prompt_is_collapsed_to_one_line() {
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        info.prompt = "fix  the\nlogin   bug".into();
        let entry = entry_from_info(&info);
        let EntryKind::Agent { prompt, .. } = &entry.kind else {
            panic!("agent entry expected");
        };
        assert_eq!(prompt, "fix the login bug");
    }

    #[test]
    fn entry_haystack_spans_the_searchable_fields() {
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        info.tmux_session = "sess".into();
        info.window_name = "win".into();
        info.worktree = WorktreeMetadata {
            name: "wt".into(),
            branch: "feat/wt".into(),
        };
        info.session_name = "title".into();
        info.prompt = "do the thing".into();
        let entry = entry_from_info(&info);
        let haystack: String = entry.haystack.iter().collect();
        // Exactly the rows' visible vocabulary: agent, repo (worktree),
        // the tmux session name the location label shows, and the
        // displayed text (the prompt — the title behind it is
        // row-invisible). The branch is row-invisible and unsearchable,
        // and so is the window name: the location label dropped the
        // window level, so nothing on the row spells it out.
        assert_eq!(haystack, "claude project (wt) sess do the thing");
        assert!(!haystack.contains("win"));
        // The pane id is deliberately absent: jumping needs it, matching
        // does not (a typed "%1" must not summon pane %1). The pane
        // index is a position, not a name — unsearchable like a line
        // number.
        assert!(!haystack.contains("%1"));
        assert!(!haystack.contains("feat/wt"));
    }

    #[test]
    fn query_matches_only_visible_fields() {
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        info.tmux_session = "sess".into();
        info.window_name = "win".into();
        info.worktree = WorktreeMetadata {
            name: "wt".into(),
            branch: "feat/branchy".into(),
        };
        info.session_name = "alpha".into();
        info.prompt = "the conversation mentions zebra".into();
        let mut state = SwitchState::new(vec![entry_from_info(&info)], Vec::new(), None);
        // The prompt shares the content line, so it is searchable: the
        // gate only ever matched what the row displayed.
        state.query.set("zebra");
        state.query_changed();
        assert_eq!(state.ranked.len(), 1);
        // Same for the worktree branch — the row shows the worktree
        // name, not the branch.
        state.query.set("branchy");
        state.query_changed();
        assert!(state.ranked.is_empty());
        // The title hidden behind the prompt is row-invisible: only the
        // displayed text, not the name the text picked over, matches.
        state.query.set("alpha");
        state.query_changed();
        assert!(state.ranked.is_empty(), "query 'alpha' should not match");
        // The location label's session name is visible, so it matches.
        state.query.set("sess");
        state.query_changed();
        assert_eq!(state.ranked.len(), 1, "query 'sess' should match");
        // The window name is row-invisible now — the location label
        // dropped the window level — so it does not match: a query that
        // surfaces nothing on screen must not summon the row.
        state.query.set("win");
        state.query_changed();
        assert!(state.ranked.is_empty(), "query 'win' should not match");
        // The displayed vocabulary still matches: the prompt and the
        // repo/worktree label.
        for query in ["conversation", "wt", "project"] {
            state.query.set(query);
            state.query_changed();
            assert_eq!(state.ranked.len(), 1, "query '{query}' should match");
        }
    }

    #[test]
    fn scattered_letters_do_not_match() {
        // The reported regression: query "work" kept an opencode row
        // titled "Qwen4-35B-A3B-FP8 on dgx-spark-0" — the old whole-
        // query subsequence match rode Q**w**en → **o**n → spa**rk**.
        // The gate requires "work" contiguous, so the row drops.
        let mut info = make_info(AgentType::OpenCode, PaneStatus::Running, "%1");
        info.window_name = "config".into();
        info.session_name = "Qwen4-35B-A3B-FP8 on dgx-spark-0".into();
        let mut state = SwitchState::new(vec![entry_from_info(&info)], Vec::new(), None);
        state.query.set("work");
        state.query_changed();
        assert!(state.ranked.is_empty());
        // A token that is actually in the title still matches.
        state.query.set("qwen");
        state.query_changed();
        assert_eq!(state.ranked.len(), 1);
    }

    #[test]
    fn substring_gate_matches_midword_and_case_insensitively() {
        let mut info = make_info(AgentType::OpenCode, PaneStatus::Running, "%1");
        info.session_name = "Qwen4-35B-A3B-FP8 on dgx-spark-0".into();
        let mut state = SwitchState::new(vec![entry_from_info(&info)], Vec::new(), None);
        // Mid-word, case-folded both ways.
        for query in ["PEN", "park", "FP8"] {
            state.query.set(query);
            state.query_changed();
            assert_eq!(state.ranked.len(), 1, "query '{query}' should match");
        }
    }

    #[test]
    fn multi_token_query_requires_every_token() {
        let mut work = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        work.session_name = "work-ff".into();
        let mut config = make_info(AgentType::OpenCode, PaneStatus::Running, "%2");
        config.path = "/home/user/config".into();
        config.session_name = "config review".into();
        let mut state = SwitchState::new(
            vec![entry_from_info(&work), entry_from_info(&config)],
            Vec::new(),
            None,
        );
        // Both tokens must appear in a row: only %1 has "work" and...
        // neither row has both — nothing matches.
        state.query.set("work config");
        state.query_changed();
        assert!(state.ranked.is_empty());
        // Split differently, %1 matches both tokens ("work", "ff").
        state.query.set("work ff");
        state.query_changed();
        assert_eq!(state.ranked.len(), 1);
        assert_eq!(state.selected_pane_id(), Some("%1"));
        // A whitespace-only query behaves like an empty one.
        state.query.set("   ");
        state.query_changed();
        assert_eq!(state.ranked.len(), 2);
    }

    // ─── keys ────────────────────────────────────────────────────────

    #[test]
    fn enter_jumps_to_the_selected_pane() {
        let mut state = state(vec![entry("%1"), entry("%2")]);
        state.move_selection(1);
        assert_eq!(
            handle_key(&mut state, key(KeyCode::Enter)),
            KeyOutcome::Jump("%2".into())
        );
    }

    #[test]
    fn enter_without_results_is_inert() {
        let mut state = state(vec![entry("%1")]);
        state.query.set("zzzz");
        state.query_changed();
        assert_eq!(
            handle_key(&mut state, key(KeyCode::Enter)),
            KeyOutcome::Continue
        );
    }

    #[test]
    fn esc_and_ctrl_c_quit_without_jumping() {
        let mut state = state(vec![entry("%1")]);
        assert_eq!(handle_key(&mut state, key(KeyCode::Esc)), KeyOutcome::Quit);
        assert_eq!(
            handle_key(&mut state, ctrl(KeyCode::Char('c'))),
            KeyOutcome::Quit
        );
    }

    #[test]
    fn typing_lands_in_the_query_and_resets_the_selection() {
        let mut state = state(vec![entry("%1"), entry("%2")]);
        state.move_selection(1);
        assert_eq!(
            handle_key(&mut state, key(KeyCode::Char('a'))),
            KeyOutcome::Continue
        );
        assert_eq!(state.query.content(), "a");
        assert_eq!(state.selected, 0);
    }

    #[test]
    fn arrow_keys_move_and_clamp() {
        let mut state = state(vec![entry("%1"), entry("%2")]);
        handle_key(&mut state, key(KeyCode::Down));
        assert_eq!(state.selected, 1);
        // Off the end: the neutral state, not a wraparound jump.
        handle_key(&mut state, key(KeyCode::Down));
        assert_eq!(state.selected, 1);
        handle_key(&mut state, key(KeyCode::Up));
        handle_key(&mut state, key(KeyCode::Up));
        assert_eq!(state.selected, 0);
        // Ctrl-N / Ctrl-P mirror the arrows.
        handle_key(&mut state, ctrl(KeyCode::Char('n')));
        assert_eq!(state.selected, 1);
        handle_key(&mut state, ctrl(KeyCode::Char('p')));
        assert_eq!(state.selected, 0);
        // Tab / Shift-Tab (BackTab) mirror the arrows too.
        handle_key(&mut state, key(KeyCode::Tab));
        assert_eq!(state.selected, 1);
        // Off the end: clamped, same as the arrows.
        handle_key(&mut state, key(KeyCode::Tab));
        assert_eq!(state.selected, 1);
        handle_key(&mut state, key(KeyCode::BackTab));
        handle_key(&mut state, key(KeyCode::BackTab));
        assert_eq!(state.selected, 0);
    }

    #[test]
    fn ctrl_j_and_ctrl_k_mirror_the_arrows() {
        let mut state = state(vec![entry("%1"), entry("%2")]);
        handle_key(&mut state, ctrl(KeyCode::Char('j')));
        assert_eq!(state.selected, 1);
        // Off the top: clamped, same as the arrows.
        handle_key(&mut state, ctrl(KeyCode::Char('k')));
        handle_key(&mut state, ctrl(KeyCode::Char('k')));
        assert_eq!(state.selected, 0);
        // The chords move instead of typing into the query — Ctrl-J is
        // raw-mode 0x0A and must never act as Enter or a literal 'j'.
        assert_eq!(state.query.content(), "");
        handle_key(&mut state, ctrl(KeyCode::Char('j')));
        assert_eq!(state.selected, 1);
    }

    #[test]
    fn ctrl_u_clears_and_ctrl_w_kills_a_word() {
        let mut state = state(vec![entry("%1")]);
        for c in "one two".chars() {
            state.query.push(c);
        }
        state.query_changed();
        handle_key(&mut state, ctrl(KeyCode::Char('w')));
        assert_eq!(state.query.content(), "one ");
        handle_key(&mut state, ctrl(KeyCode::Char('u')));
        assert_eq!(state.query.content(), "");
    }

    #[test]
    fn shift_modified_chars_still_type() {
        let mut state = state(vec![entry("%1")]);
        let key = KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT);
        handle_key(&mut state, key);
        assert_eq!(state.query.content(), "A");
    }

    // ─── refresh ─────────────────────────────────────────────────────

    #[test]
    fn refresh_keeps_the_selection_on_the_same_pane() {
        let mut state = state(vec![entry("%1"), entry("%2"), entry("%3")]);
        state.move_selection(2);
        // The refresh reorders and drops a pane; the selection follows
        // its pane id, not its index.
        state.refresh(vec![entry("%3"), entry("%1")]);
        assert_eq!(state.selected_pane_id(), Some("%3"));
    }

    #[test]
    fn refresh_after_a_vanished_selection_falls_back_to_default() {
        let mut state = state(vec![entry("%1"), entry("%2")]);
        state.move_selection(1);
        // The selected pane dies: the selection lands on the alt-tab
        // default (first non-current; no current known → the top).
        state.refresh(vec![entry("%1")]);
        assert_eq!(state.selected, 0);
        assert_eq!(state.selected_pane_id(), Some("%1"));
    }

    // ─── rendering (snapshots) ───────────────────────────────────────

    #[test]
    fn snapshot_populated_list_with_selection() {
        let mut claude = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        claude.session_name = "fix the switcher".into();
        claude.prompt = "add a quick switcher".into();
        let mut codex = make_info(AgentType::Codex, PaneStatus::Idle, "%2");
        codex.path = "/home/user/other-repo".into();
        codex.worktree = WorktreeMetadata {
            name: "wt".into(),
            branch: "feat/wt".into(),
        };
        codex.session_name = "build".into();
        let state = state(vec![entry_from_info(&claude), entry_from_info(&codex)]);
        assert_snapshot!(render_frame(&state, 80, 10), @"
        ┌ switch ──────────────────────────────────────────────────────────────────────┐
        │>                                                                             │
        │●  claude  project  add a quick switcher                                  sess│
        │○  codex  other-repo (wt)  build                                          sess│
        │                                                                              │
        │                                                                              │
        │                                                                              │
        │                                                                              │
        │↑↓ select · click/enter jump · esc close                                      │
        └──────────────────────────────────────────────────────────────────────────────┘
        ");
    }

    #[test]
    fn snapshot_query_narrows_and_marks_the_match() {
        let mut claude = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        claude.session_name = "fix the switcher".into();
        let mut codex = make_info(AgentType::Codex, PaneStatus::Idle, "%2");
        codex.session_name = "build".into();
        let mut state = state(vec![entry_from_info(&claude), entry_from_info(&codex)]);
        state.query.set("swi");
        state.query_changed();
        assert_snapshot!(render_frame(&state, 80, 10), @"
        ┌ switch ──────────────────────────────────────────────────────────────────────┐
        │> swi                                                                         │
        │●  claude  project  fix the switcher                                      sess│
        │                                                                              │
        │                                                                              │
        │                                                                              │
        │                                                                              │
        │                                                                              │
        │↑↓ select · click/enter jump · esc close                                      │
        └──────────────────────────────────────────────────────────────────────────────┘
        ");
    }

    #[test]
    fn snapshot_no_match_message() {
        let mut state = state(vec![entry("%1")]);
        state.query.set("zzzz");
        state.query_changed();
        assert_snapshot!(render_frame(&state, 40, 6), @"
        ┌ switch ──────────────────────────────┐
        │> zzzz                                │
        │no match                              │
        │                                      │
        │↑↓ select · enter jump · esc close    │
        └──────────────────────────────────────┘
        ");
    }

    #[test]
    fn snapshot_empty_state() {
        let state = state(Vec::new());
        assert_snapshot!(render_frame(&state, 40, 6), @"
        ┌ switch ──────────────────────────────┐
        │>                                     │
        │no agent panes                        │
        │                                      │
        │↑↓ select · enter jump · esc close    │
        └──────────────────────────────────────┘
        ");
    }

    #[test]
    fn snapshot_long_row_truncates_with_an_ellipsis() {
        let mut claude = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        claude.session_name = "a very long session title that keeps going".into();
        // The prompt shares the content line with the agent and repo, so
        // a long one takes the ellipsis cut — no wrapped detail rows.
        claude.prompt = "and a very long prompt that keeps going and going".into();
        let state = state(vec![entry_from_info(&claude)]);
        assert_snapshot!(render_frame(&state, 60, 6), @"
        ┌ switch ──────────────────────────────────────────────────┐
        │>                                                         │
        │●  claude  project  and a very long prompt that k…    sess│
        │                                                          │
        │↑↓ select · click/enter jump · esc close                  │
        └──────────────────────────────────────────────────────────┘
        ");
    }

    // ─── attention flash ─────────────────────────────────────────────

    fn entry_with_attention(status: PaneStatus, attention: PaneAttention) -> SwitchEntry {
        let mut info = make_info(AgentType::Claude, status, "%1");
        info.attention = attention;
        entry_from_info(&info)
    }

    #[test]
    fn done_attention_flashes_on_the_pulse_ramp() {
        let state = state(vec![entry_with_attention(
            PaneStatus::Idle,
            PaneAttention::Done,
        )]);
        // The icon steps through DONE_PULSE with the frame — the same
        // breathing green the sidebar's rows flash.
        assert_eq!(icon_fg(&state, 0), Color::Indexed(crate::DONE_PULSE[0]));
        assert_eq!(icon_fg(&state, 3), Color::Indexed(crate::DONE_PULSE[3]));
        assert_ne!(icon_fg(&state, 0), icon_fg(&state, 3));
    }

    #[test]
    fn notification_attention_holds_the_waiting_color() {
        let state = state(vec![entry_with_attention(
            PaneStatus::Waiting,
            PaneAttention::Notification,
        )]);
        assert_eq!(icon_fg(&state, 0), ColorTheme::default().status_waiting);
    }

    #[test]
    fn location_recedes_in_the_muted_gray() {
        // The right-aligned session name's fg is the palette's inactive
        // gray (244) — a clear step under the content's brightness, so
        // the row reads as content with a quiet tail instead of two
        // competing bright halves. The window-header gray (249) still
        // read as a competing right edge next to the near-white prompt.
        let state = state(vec![entry("%1")]);
        let theme = ColorTheme::default();
        let icons = StatusIcons::default();
        let backend = TestBackend::new(80, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| draw(f, &state, &theme, &icons, 0))
            .unwrap();
        // Row 2 is the entry's line (border 0, query 1). The location
        // "sess" (4 cols) ends at the inner edge (column 78), so it
        // starts at column 75.
        assert_eq!(terminal.backend().buffer()[(75, 2)].fg, theme.text_inactive);
    }

    #[test]
    fn plain_entries_keep_their_status_colors() {
        // Running rides the spinner pulse (frame-varying), attention-free
        // idle stays on the static idle color.
        let running = state(vec![entry_with_attention(
            PaneStatus::Running,
            PaneAttention::None,
        )]);
        assert_eq!(icon_fg(&running, 0), Color::Indexed(SPINNER_PULSE[0]));
        assert_eq!(icon_fg(&running, 1), Color::Indexed(SPINNER_PULSE[1]));
        let idle = state(vec![entry_with_attention(
            PaneStatus::Idle,
            PaneAttention::None,
        )]);
        assert_eq!(icon_fg(&idle, 3), ColorTheme::default().status_idle);
    }

    #[test]
    fn snapshot_attention_rows_look_like_the_sidebar() {
        let mut done = make_info(AgentType::Claude, PaneStatus::Idle, "%1");
        done.attention = PaneAttention::Done;
        done.session_name = "wrote the docs".into();
        let mut waiting = make_info(AgentType::Codex, PaneStatus::Waiting, "%2");
        waiting.attention = PaneAttention::Notification;
        waiting.session_name = "needs input".into();
        let state = state(vec![entry_from_info(&done), entry_from_info(&waiting)]);
        assert_snapshot!(render_frame(&state, 80, 10), @"
        ┌ switch ──────────────────────────────────────────────────────────────────────┐
        │>                                                                             │
        │○  claude  project  wrote the docs                                        sess│
        │◐  codex  project  needs input                                            sess│
        │                                                                              │
        │                                                                              │
        │                                                                              │
        │                                                                              │
        │↑↓ select · click/enter jump · esc close                                      │
        └──────────────────────────────────────────────────────────────────────────────┘
        ");
    }

    // ─── one-line rows ───────────────────────────────────────────────

    #[test]
    fn every_entry_renders_exactly_one_line() {
        // The uniform one-line shape: content left, location right. A
        // long prompt truncates with an ellipsis against the location's
        // reserved width — no wrapped detail rows pushing the list down.
        let theme = ColorTheme::default();
        let icons = StatusIcons::default();
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        info.prompt = "word ".repeat(60);
        let agent = entry_from_info(&info);
        assert_eq!(
            entry_lines(&agent, 80, &theme, &icons, None, 0).len(),
            ROW_LINES
        );
        let window =
            window_entry_from_pane(&make_other_pane("%9", "make", None, WindowStatus::Task));
        assert_eq!(
            entry_lines(&window, 80, &theme, &icons, None, 0).len(),
            ROW_LINES
        );
        // The row carries the truncated prompt (ellipsis cut), not the
        // title behind it, and the location stays right-aligned.
        let lines = entry_lines(&agent, 80, &theme, &icons, None, 0);
        let content: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            content.contains('…'),
            "long prompt must cut with an ellipsis"
        );
        assert!(
            display_width(&content) <= 80,
            "the cut content must fit the row width"
        );
        assert!(
            content.ends_with("sess"),
            "the session name must end the row"
        );
    }

    #[test]
    fn results_area_matches_the_frame_geometry() {
        // draw's block + query/hints rows: the results window starts two
        // rows down and ends two above the bottom — the icon cell the
        // color helpers read is (1, 2).
        assert_eq!(
            results_area(Rect::new(0, 0, 80, 10)),
            Rect {
                x: 1,
                y: 2,
                width: 78,
                height: 6
            }
        );
    }

    // ─── mouse ───────────────────────────────────────────────────────

    #[test]
    fn click_maps_a_row_to_its_pane() {
        let mut a = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        a.prompt = "first prompt".into();
        let mut b = make_info(AgentType::Codex, PaneStatus::Idle, "%2");
        b.prompt = "second prompt".into();
        let mut s = state(vec![entry_from_info(&a), entry_from_info(&b)]);
        // At 80x10 the results window is rows 2..8; every entry is one
        // line, so %1 owns row 2 and %2 row 3.
        assert_eq!(
            handle_click(&mut s, 80, 10, 5, 2),
            KeyOutcome::Jump("%1".into())
        );
        assert_eq!(
            handle_click(&mut s, 80, 10, 5, 3),
            KeyOutcome::Jump("%2".into())
        );
        // Query line, hints row, an empty results row, and the border
        // column are inert.
        assert_eq!(handle_click(&mut s, 80, 10, 5, 1), KeyOutcome::Continue);
        assert_eq!(handle_click(&mut s, 80, 10, 5, 6), KeyOutcome::Continue);
        assert_eq!(handle_click(&mut s, 80, 10, 5, 8), KeyOutcome::Continue);
        assert_eq!(handle_click(&mut s, 80, 10, 0, 2), KeyOutcome::Continue);
    }

    #[test]
    fn wheel_steps_the_selection() {
        let mut s = state(vec![entry("%1"), entry("%2")]);
        let ev = |kind| MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut s, ev(MouseEventKind::ScrollDown), 80, 10);
        assert_eq!(s.selected, 1);
        handle_mouse(&mut s, ev(MouseEventKind::ScrollUp), 80, 10);
        assert_eq!(s.selected, 0);
        // Clamped at the top, like the arrow keys.
        handle_mouse(&mut s, ev(MouseEventKind::ScrollUp), 80, 10);
        assert_eq!(s.selected, 0);
    }

    // ─── scroll window ───────────────────────────────────────────────

    #[test]
    fn scroll_offset_keeps_the_selection_visible() {
        // Every entry is one line in a 3-line window: all three fit, so
        // selecting %3 needs no scroll.
        let mut s = SwitchState::new(
            vec![entry("%1"), entry("%2"), entry("%3")],
            Vec::new(),
            None,
        );
        s.move_selection(2);
        assert_eq!(visible_layout(&s, 3), vec![(0, 0, 1), (1, 1, 1), (2, 2, 1)]);
        // A 1-line window with the selection on %3 scrolls past %1 and
        // %2: only %3 renders, at the top.
        assert_eq!(visible_layout(&s, 1), vec![(2, 0, 1)]);
        // Selection inside the window from the top: no scrolling.
        let s2 = SwitchState::new(vec![entry("%1"), entry("%2")], Vec::new(), None);
        assert_eq!(visible_layout(&s2, 10), vec![(0, 0, 1), (1, 1, 1)]);
    }

    #[test]
    fn snapshot_prompt_shares_the_content_line() {
        let mut claude = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        claude.session_name = "long turn".into();
        claude.prompt = "alpha beta gamma delta epsilon zeta eta theta iota kappa".into();
        let state = state(vec![entry_from_info(&claude)]);
        assert_snapshot!(render_frame(&state, 40, 8), @"
        ┌ switch ──────────────────────────────┐
        │>                                     │
        │●  claude  project  alpha bet…    sess│
        │                                      │
        │                                      │
        │                                      │
        │↑↓ select · enter jump · esc close    │
        └──────────────────────────────────────┘
        ");
    }

    #[test]
    fn input_window_handles_exact_width_and_wide_chars() {
        let chars = |s: &str| s.chars().collect::<Vec<char>>();

        // Exact-width ASCII: cursor at end must slide left by 1 so the
        // terminal cursor does not overlap the last typed character.
        assert_eq!(input_window(&chars("abcd"), 4, 5), ("abcd".into(), 4));
        assert_eq!(input_window(&chars("abcde"), 5, 5), ("bcde".into(), 4));
        // Stepping left onto 'e' shows all 5 chars with cursor on 'e'.
        assert_eq!(input_window(&chars("abcde"), 4, 5), ("abcde".into(), 4));

        // CJK double-width chars: cursor column tracks display width (4),
        // not char count (2), and slides once display width reaches `avail`.
        assert_eq!(input_window(&chars("漢字"), 2, 5), ("漢字".into(), 4));
        assert_eq!(input_window(&chars("漢字a"), 3, 5), ("字a".into(), 3));
        assert_eq!(input_window(&chars("漢字語"), 3, 5), ("字語".into(), 4));
        // Cursor positioned on a wide char keeps the whole glyph inside `avail`.
        assert_eq!(input_window(&chars("漢字語"), 2, 5), ("字語".into(), 2));

        // Emoji (width 2) behaves identically to CJK.
        assert_eq!(input_window(&chars("🚀a"), 2, 5), ("🚀a".into(), 3));
        assert_eq!(input_window(&chars("🚀🚀a"), 3, 5), ("🚀a".into(), 3));

        // Degenerate zero width never panics.
        assert_eq!(input_window(&chars("abc"), 2, 0), ("".into(), 0));
    }

    #[test]
    fn hints_text_never_exceeds_available_width() {
        for w in [0, 2, 5, 11, 21, 34, 38, 40, 80] {
            let text = hints_text(w);
            assert!(
                display_width(text) <= w,
                "hints_text({w})={text:?} overflowed width {w}"
            );
        }
        assert_eq!(hints_text(40), "↑↓ select · click/enter jump · esc close");
        assert_eq!(hints_text(38), "↑↓ select · enter jump · esc close");
    }

    // ─── field fitting ───────────────────────────────────────────────

    #[test]
    fn fit_field_trims_before_the_ellipsis() {
        // The cut would otherwise end in the second space: "ab  …".
        assert_eq!(fit_field("ab  cd", 4), "ab…");
        // Fitting text passes through untouched.
        assert_eq!(fit_field("short", 10), "short");
        // Zero room is empty, never a lone ellipsis.
        assert_eq!(fit_field("abc", 0), "");
        // A wide char that cannot fit is dropped entirely.
        assert_eq!(fit_field("漢字", 1), "…");
    }

    // ─── arg parsing ─────────────────────────────────────────────────

    #[test]
    fn popup_client_requires_a_value() {
        assert_eq!(cmd_switch(&["--popup-client".into()]), 2);
        // A following flag is not a client name (audit L-cli-4 shape).
        assert_eq!(cmd_switch(&["--popup-client".into(), "--popup".into()]), 2);
    }

    #[test]
    fn unknown_argument_exits_2() {
        assert_eq!(cmd_switch(&["--bogus".into()]), 2);
    }

    #[test]
    fn entries_from_infos_applies_polled_session_names_and_preserves_hook_titles() {
        let mut agy = make_info(AgentType::Antigravity, PaneStatus::Running, "%1");
        agy.session_id = Some("conv-agy-1".into());
        agy.window_name = "win-agy".into();

        let mut opencode = make_info(AgentType::OpenCode, PaneStatus::Idle, "%2");
        opencode.session_id = Some("ses-oc-1".into());
        opencode.session_name = "Hook Title".into();

        let mut unnamed = make_info(AgentType::Claude, PaneStatus::Idle, "%3");
        unnamed.session_id = Some("sess-missing".into());
        unnamed.window_name = "fallback-win".into();

        let mut scanned = ScannedNames::default();
        scanned
            .names
            .insert("conv-agy-1".to_string(), "Audit Antigravity".to_string());
        scanned
            .names
            .insert("ses-oc-1".to_string(), "DB Title".to_string());

        let entries = entries_from_infos(&[agy, opencode, unnamed], &scanned);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].title, "Audit Antigravity");
        let query: Vec<char> = "audit".chars().collect();
        assert!(
            fuzzy_score(&query, &entries[0].haystack).is_some(),
            "polled title must be indexed in haystack for fuzzy search"
        );
        assert_eq!(
            entries[1].title, "Hook Title",
            "hook-provided @pane_session_title must outrank polled names"
        );
        // No fallback name: the title is the agent session's name or
        // empty — and the window name no longer surfaces anywhere: the
        // location label dropped the window level, so it is row-invisible
        // (and unsearchable) like the hidden title.
        assert!(entries[2].title.is_empty());
        assert_eq!(entries[2].location, "sess");
    }

    // ─── title fallback chain ────────────────────────────────────────

    #[test]
    fn fallback_title_prefers_published_terminal_title_over_derived_store_name() {
        // The live Claude shape: the store only carries an auto-derived,
        // worktree-shaped name while the agent publishes its real
        // summary to #{pane_title} behind a status glyph — the row must
        // show the summary, glyph stripped, on the first frame.
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        info.session_id = Some("sid".into());
        info.pane_title = "✳ WE-1838 Jira ticket implementation".into();
        let mut scanned = ScannedNames::default();
        scanned.names.insert("sid".into(), "wisy-cloud-31".into());
        scanned.derived.insert("sid".into());

        let entries = entries_from_infos(&[info], &scanned);
        assert_eq!(entries[0].title, "WE-1838 Jira ticket implementation");
        // The displayed title is the searchable vocabulary.
        let query: Vec<char> = "jira".chars().collect();
        assert!(
            fuzzy_score(&query, &entries[0].haystack).is_some(),
            "the published title must be indexed in haystack for fuzzy search"
        );
    }

    #[test]
    fn fallback_title_prefers_explicit_store_name_over_published_title() {
        // A user /rename is an explicit label: it outranks whatever
        // stale summary the agent happens to publish to the title.
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        info.session_id = Some("sid".into());
        info.pane_title = "✳ stale summary".into();
        let mut scanned = ScannedNames::default();
        scanned.names.insert("sid".into(), "my rename".into());

        let entries = entries_from_infos(&[info], &scanned);
        assert_eq!(entries[0].title, "my rename");
    }

    #[test]
    fn fallback_title_ignores_shell_default_terminal_titles() {
        // A shell-published xterm title is not an agent title: the
        // derived store name (the last resort) must stand in instead.
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        info.session_id = Some("sid".into());
        info.pane_title = "greg-brandt@desktop: ~/wisy-cloud".into();
        let mut scanned = ScannedNames::default();
        scanned.names.insert("sid".into(), "wisy-cloud-31".into());
        scanned.derived.insert("sid".into());

        let entries = entries_from_infos(&[info], &scanned);
        assert_eq!(entries[0].title, "wisy-cloud-31");
    }

    #[test]
    fn fallback_title_empty_chain_is_empty() {
        let info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        let entries = entries_from_infos(&[info], &ScannedNames::default());
        assert!(entries[0].title.is_empty());
    }

    #[test]
    fn snapshot_preview_cuts_first_while_location_stays_a_block() {
        // The claude row's preview (the published title) must be the
        // first thing cut when the popup narrows, while the right-
        // aligned session name keeps its block.
        let claude_row = |pane_title: &str| {
            let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
            info.session_id = Some("sid".into());
            info.pane_title = pane_title.into();
            let mut scanned = ScannedNames::default();
            scanned.names.insert("sid".into(), "wisy-cloud-31".into());
            scanned.derived.insert("sid".into());
            entries_from_infos(&[info], &scanned)
        };
        let wide = state(claude_row(
            "✳ a long preview title that keeps going and going",
        ));
        let narrow = state(claude_row(
            "✳ a long preview title that keeps going and going",
        ));
        assert_snapshot!(render_frame(&wide, 80, 6), @"
        ┌ switch ──────────────────────────────────────────────────────────────────────┐
        │>                                                                             │
        │●  claude  project  a long preview title that keeps going and going       sess│
        │                                                                              │
        │↑↓ select · click/enter jump · esc close                                      │
        └──────────────────────────────────────────────────────────────────────────────┘
        ");
        assert_snapshot!(render_frame(&narrow, 46, 6), @"
        ┌ switch ────────────────────────────────────┐
        │>                                           │
        │●  claude  project  a long preview…    sess │
        │                                            │
        │↑↓ select · click/enter jump · esc close    │
        └────────────────────────────────────────────┘
        ");
    }

    // ─── window rows (show-windows mode) ─────────────────────────────

    #[test]
    fn shows_windows_follows_the_sidebar_state() {
        let opts = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<HashMap<String, String>>()
        };
        // The live value wins over the landing default.
        assert!(shows_windows_from_options(&opts(&[(
            tmux::SIDEBAR_SHOW_WINDOWS,
            "1"
        )])));
        assert!(!shows_windows_from_options(&opts(&[
            (tmux::SIDEBAR_SHOW_WINDOWS, "0"),
            (tmux::SIDEBAR_DEFAULT_SHOW_WINDOWS, "1"),
        ])));
        // No live value: the default a freshly opened sidebar lands on
        // decides — the same parse the sidebar applies.
        assert!(shows_windows_from_options(&opts(&[(
            tmux::SIDEBAR_DEFAULT_SHOW_WINDOWS,
            "on"
        )])));
        assert!(shows_windows_from_options(&opts(&[(
            tmux::SIDEBAR_DEFAULT_SHOW_WINDOWS,
            "TRUE"
        )])));
        // Nothing set: agents-only, the default landing.
        assert!(!shows_windows_from_options(&opts(&[])));
        // A set-but-empty live value reads off, mirroring the sidebar.
        assert!(!shows_windows_from_options(&opts(&[(
            tmux::SIDEBAR_SHOW_WINDOWS,
            ""
        )])));
    }

    #[test]
    fn window_entry_carries_the_sidebar_row_identity() {
        let pane = make_other_pane("%9", "node", Some("server.js"), WindowStatus::Task);
        let entry = window_entry_from_pane(&pane);
        assert_eq!(entry.pane_id, "%9");
        let EntryKind::Window {
            status,
            command,
            args,
        } = &entry.kind
        else {
            panic!("window entry expected");
        };
        assert_eq!(*status, WindowStatus::Task);
        assert_eq!(command, "node");
        assert_eq!(args.as_deref(), Some("server.js"));
        // The row mirrors the sidebar's window row: program and args
        // only — the repo basename is gone from it.
        assert_eq!(entry.repo_label, "");
        // The window row carries no title — the program is the identity —
        // and the location is the tmux session name alone: the window
        // level was dropped, so the window name is row-invisible and
        // stays unsearchable with it.
        assert!(entry.title.is_empty());
        assert_eq!(entry.location, "sess");
        let haystack: String = entry.haystack.iter().collect();
        assert_eq!(haystack, "node server.js sess");
    }

    #[test]
    fn window_rows_match_on_visible_fields_only() {
        let mut pane = make_other_pane("%9", "node", Some("server.js"), WindowStatus::Idle);
        pane.path = "/home/user/webapp".into();
        let mut state = state(vec![entry("%1"), window_entry_from_pane(&pane)]);
        // The row's vocabulary matches: program, args, session. ("sess"
        // is shared with the agent row's location, so it is not probed
        // here — both rows legitimately match it.)
        for query in ["node", "server.js"] {
            state.query.set(query);
            state.query_changed();
            assert_eq!(
                state.ranked.len(),
                1,
                "query '{query}' should match the window row"
            );
            assert_eq!(state.selected_pane_id(), Some("%9"));
        }
        // The cwd basename is off the row now, and the window name was
        // always row-invisible — the location label shows the session
        // only — so neither matches: nothing on the row explains a hit.
        for query in ["webapp", "devwin"] {
            state.query.set(query);
            state.query_changed();
            assert_eq!(state.selected_pane_id(), None);
        }
        // Agent rows stay matchable beside them.
        state.query.set("claude");
        state.query_changed();
        assert_eq!(state.selected_pane_id(), Some("%1"));
    }

    #[test]
    fn window_rows_jump_and_click_like_agent_rows() {
        let mut state = state(vec![
            entry("%1"),
            window_entry_from_pane(&make_other_pane(
                "%9",
                "node",
                Some("server.js"),
                WindowStatus::Busy,
            )),
        ]);
        // Down selects the window row; Enter jumps to its pane.
        handle_key(&mut state, key(KeyCode::Down));
        assert_eq!(
            handle_key(&mut state, key(KeyCode::Enter)),
            KeyOutcome::Jump("%9".into())
        );
        // A click on the row maps to the same pane (results rows 2..8:
        // every entry is one line — %1 owns row 2, the window row
        // row 3).
        assert_eq!(
            handle_click(&mut state, 80, 10, 5, 3),
            KeyOutcome::Jump("%9".into())
        );
    }

    #[test]
    fn window_triangles_paint_the_sidebar_process_family() {
        let theme = ColorTheme::default();
        // Task rides the pulsing process ramp, Busy the static magenta,
        // Idle the idle color — the sidebar's window-row vocabulary.
        let task = state(vec![window_entry_from_pane(&make_other_pane(
            "%9",
            "make",
            None,
            WindowStatus::Task,
        ))]);
        assert_eq!(icon_fg(&task, 0), theme.process_pulse_color(0));
        assert_eq!(icon_fg(&task, 2), theme.process_pulse_color(2));
        let busy = state(vec![window_entry_from_pane(&make_other_pane(
            "%9",
            "vim",
            None,
            WindowStatus::Busy,
        ))]);
        assert_eq!(icon_fg(&busy, 0), theme.process);
        let idle = state(vec![window_entry_from_pane(&make_other_pane(
            "%9",
            "zsh",
            None,
            WindowStatus::Idle,
        ))]);
        assert_eq!(icon_fg(&idle, 3), theme.status_idle);
    }

    #[test]
    fn snapshot_window_rows_join_the_agent_list() {
        let mut claude = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        claude.session_name = "fix the switcher".into();
        let state = state(vec![
            entry_from_info(&claude),
            window_entry_from_pane(&make_other_pane("%2", "zsh", None, WindowStatus::Idle)),
            window_entry_from_pane(&make_other_pane(
                "%3",
                "node",
                Some("server.js"),
                WindowStatus::Task,
            )),
        ]);
        assert_snapshot!(render_frame(&state, 80, 10), @"
        ┌ switch ──────────────────────────────────────────────────────────────────────┐
        │>                                                                             │
        │●  claude  project  fix the switcher                                      sess│
        │△  zsh                                                                    sess│
        │▲  node  server.js                                                        sess│
        │                                                                              │
        │                                                                              │
        │                                                                              │
        │↑↓ select · click/enter jump · esc close                                      │
        └──────────────────────────────────────────────────────────────────────────────┘
        ");
    }

    #[test]
    fn snapshot_window_row_truncates_with_an_ellipsis() {
        let state = state(vec![window_entry_from_pane(&make_other_pane(
            "%2",
            "node",
            Some("a very long argument string that keeps going and going"),
            WindowStatus::Busy,
        ))]);
        assert_snapshot!(render_frame(&state, 60, 6), @"
        ┌ switch ──────────────────────────────────────────────────┐
        │>                                                         │
        │▲  node  a very long argument string that keeps g…    sess│
        │                                                          │
        │↑↓ select · click/enter jump · esc close                  │
        └──────────────────────────────────────────────────────────┘
        ");
    }
}
