//! The `switch` subcommand: a native quick switcher over live agent panes.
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
//! Agents only: panes whose `@pane_agent` (or foreground command, or
//! process ancestry for shimmed launchers) resolves to an `AgentType`.
//! The switcher is an alt-tab between agents, so the sidebar's show-windows
//! process rows deliberately do not join the list — that mode stays a
//! sidebar-only view. The snapshot refreshes once a second while open so an
//! agent that starts or dies mid-query still lands in (or leaves) the
//! list, and the selection stays pinned to its pane across refreshes: an
//! index would silently move it onto a different agent, the lesson the
//! overview's grid learned first.
//!
//! The status icon reads like the sidebar's rows: a Running entry rides
//! the spinner pulse and an attention flag (`@pane_attention`, the
//! done/waiting state) overrides with its own ramp, so a finished turn
//! flashes in the popup exactly as it does in the sidebar.
//!
//! Every entry is two blocks: the identity line — the status icon, the
//! agent label, and the repo/worktree on the left, the tmux session name
//! right-aligned in the muted gray — and the message content (the last
//! prompt, the session title standing in when none was captured) starting
//! on the line below, indented under the agent label and word-wrapped
//! across as many lines as it needs. A long prompt reads in full instead
//! of being cut to one line; the location only truncates when the popup
//! is too narrow to keep it. A left click on a row jumps straight to its
//! pane — the sidebar's one-click agent-row convention (click = activate;
//! the popup closes either way) — and the wheel steps the selection like
//! the arrows.
//!
//! Ordering puts the user's inbox-pinned agents first: a `@pane_flagged`
//! pin outranks everything, then among pinned entries (and separately
//! among unpinned ones) a `@pane_attention` flag (done / waiting) outranks
//! recency — so opening the switcher and pressing Enter lands on a flagged
//! agent, or failing that one that wants the user; within each group the
//! most recently jumped entry leads. Only when no agent is pinned or needs
//! attention does the list fall back to plain jump recency, and the default
//! selection is always the first ranked entry that is not the pane you are
//! on — the "last agent" — so `<key> <enter> <key> <enter>` still bounces
//! between the two agents you are working in, including between flagged
//! ones. Every jump is recorded in the `@sidebar_switch_mru` global option
//! (most recent first, capped); never-jumped panes keep tmux order behind
//! the jumped-to ones. With a query typed, ranking is relevance instead
//! (recency is no opinion about what you are searching for) — flagged and
//! attention entries lead only among equal matches — and clearing the query
//! falls back to the flagged-first default.
//!
//! Keys: type to filter, ↑/↓ (or Tab/Shift-Tab, Ctrl-N/Ctrl-P,
//! Ctrl-J/Ctrl-K) to move, Enter to jump — the popup closes and the
//! invoking client lands on the pane — Esc, Ctrl-C, or Ctrl-D on an
//! empty query to leave without jumping. Line editing is the shared
//! [`LineEdit`] vocabulary (arrows, home/end, Ctrl-U clear, Ctrl-W kill word).
//! The jump consumes the target's `@pane_attention` flag (`select_pane`
//! unsets it before selecting), so the done/waiting cue clears even when
//! the sidebar is closed — the sidebar itself is otherwise what consumes
//! the flag on focus.

use std::collections::HashSet;
use std::io;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::SPINNER_PULSE;
use crate::line_edit::LineEdit;
use crate::session::{self, ScannedNames};
use crate::tmux::{self, AgentType, PaneAttention, PaneInfo, PaneStatus};
use crate::ui::colors::ColorTheme;
use crate::ui::icons::StatusIcons;
use crate::ui::text::{display_width, elapsed_label, wrap_flow};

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

/// Popup geometry defaults: compact and centered (tmux centers when -x/-y
/// are omitted). A quick switcher is a dialog, not a dashboard — the
/// overview owns the fullscreen end of the spectrum, and a dialog that
/// covers most of the screen stops feeling like one. Overridable with the
/// `@sidebar_switch_width` / `@sidebar_switch_height` global options
/// (tmux popup size strings: percentages or column/row counts).
const POPUP_WIDTH_DEFAULT: &str = "50%";
const POPUP_HEIGHT_DEFAULT: &str = "50%";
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

/// Left-edge marker for flagged ("inbox pin") entries — matches the
/// sidebar's `┃` gutter (`ui::panes::row`).
const FLAG_MARKER: &str = "┃";
/// Display width reserved for the flag gutter: the marker column plus its
/// trailing space.
const FLAG_GUTTER_WIDTH: usize = 2;
/// Gap left between wrapped preview text and the right-aligned session-label
/// column when the popup is wide enough to reserve that column.
const LOCATION_GAP: usize = 3;
/// Minimum content column width kept before dropping the reserved session
/// margin on narrow popups.
const MIN_CONTENT_WIDTH: usize = 24;
/// Maximum number of wrapped preview lines shown per entry. Longer prompts
/// truncate with `…` on the last visible line so one entry never crowds out
/// the rest of the list.
const MAX_PREVIEW_LINES: usize = 2;
/// Blank rows inserted between consecutive entries for vertical breathing room.
const ENTRY_GAP: usize = 0;

/// One switcher row: the identity the jump needs (the pane id) plus the
/// agent's state and the renderable fields; the searchable set is the
/// row's visible vocabulary only (see [`SwitchEntry::haystack`]).
struct SwitchEntry {
    pane_id: String,
    /// The agent in the pane and its live state — the same fields the
    /// sidebar's row renders, so the popup's icon and label read exactly
    /// like the sidebar's.
    agent: AgentType,
    status: PaneStatus,
    /// The `@pane_attention` flag from the snapshot — drives the icon's
    /// done/waiting flash, exactly like the sidebar's rows. It also ranks
    /// the entry within its flag group (see [`SwitchState::refresh`]).
    attention: PaneAttention,
    /// The `@pane_flagged` inbox pin from the snapshot — renders the
    /// orange `┃` left-gutter marker on the identity line, matching the
    /// sidebar's rows. It also ranks the entry: flagged agents lead the
    /// list regardless of attention or recency (see
    /// [`SwitchState::refresh`]).
    flagged: bool,
    /// When the current run started (unix seconds), for the compact elapsed
    /// cue next to the session name on running entries.
    started_at: Option<u64>,
    /// The tmux session name, right-aligned at the top of the entry block
    /// in the muted gray: the pane's place in tmux's own hierarchy. The
    /// window level was dropped — `session › index:name` on every row read
    /// as noise, and the session is the identity that survives a jump. The
    /// same shape on every row is what makes the right edge scannable.
    location: String,
    /// Repo basename, plus the worktree name in parens when the pane has
    /// one — the same identity the sidebar's row leads with.
    repo_label: String,
    /// The agent session's title, shown as the content text only when no
    /// prompt text was captured. The chain that picks it (hook-provided
    /// name → explicit store name → agent-published terminal title →
    /// derived store name) lives in [`fallback_title`]. The old window-
    /// name/tmux-session fallbacks are gone: the entry spells the session
    /// out, so the title never has to stand in for it.
    title: String,
    /// Last prompt/response text the hook layer captured, whitespace-
    /// collapsed to one line. It is the row's message content (the session
    /// title standing in when none was captured), rendered on the line
    /// below the identity and wrapped across as many lines as it needs.
    prompt: String,
    /// Everything searchable as one char sequence: exactly the row's
    /// visible vocabulary — agent label, repo/worktree label, the tmux
    /// session name the location label shows, and the content text (the
    /// displayed prompt, or the title standing in for it). A name the
    /// content line did not pick (the title behind a prompt) is row-
    /// invisible and stays unsearchable — matching it would drop rows in
    /// for reasons nothing on screen explains. The pane index is a
    /// position, not a name, and stays unsearchable like a line number.
    /// Matching is a contiguous-substring gate against this — a query
    /// only keeps rows it visibly matches (see [`SwitchState::requery`]).
    haystack: Vec<char>,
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
        agent: info.agent.clone(),
        status: info.status.clone(),
        attention: info.attention,
        flagged: info.flagged,
        started_at: info.started_at,
        location,
        repo_label,
        title,
        prompt,
        haystack,
    }
}

/// One fresh `list-panes -a` pass, flattened to deduplicated agent panes
/// in tmux's own session → window → pane order. `None` when the listing
/// spawn failed — the caller keeps its previous frame.
fn collect_pane_infos() -> Option<Vec<PaneInfo>> {
    let listing = tmux::fetch_pane_listing()?;
    let process_snapshot = tmux::process_snapshot_for_panes(&listing);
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
    Some(infos)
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

/// The full row list: the agent rows, with the polled session titles
/// applied. [`SwitchState::refresh`] re-orders them by attention and jump
/// recency, so this only decides the never-jumped order (tmux order).
fn build_entries(infos: &[PaneInfo], scanned: &ScannedNames) -> Vec<SwitchEntry> {
    entries_from_infos(infos, scanned)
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

/// Split a raw query slice into non-empty whitespace-delimited tokens.
fn query_tokens(query: &[char]) -> Vec<Vec<char>> {
    query
        .split(|c| c.is_whitespace())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_vec())
        .collect()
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
        let tokens = query_tokens(self.query.chars());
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
    /// pane the user is on. The ranking leads with the agents that need
    /// attention, so this is the attention-needing agent to jump to next;
    /// when nothing needs attention the ranking falls back to recency and
    /// this is the "last agent" for the `<key> <enter> <key> <enter>`
    /// bounce. Falls back to the top when every entry is the current pane
    /// (or nothing is ranked).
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

    /// Swap in a fresh snapshot. Entries are (re-)ordered with the
    /// user-flagged agents first, then among each flag group the agents
    /// that need attention, then by jump recency — never-jumped panes keep
    /// their tmux order behind the jumped-to ones — then the selection
    /// stays pinned to its pane: the refresh may reorder or drop entries
    /// under the cursor, and an index would silently move the selection
    /// onto a different agent. No pinned pane (first load, or the
    /// selection's pane died) falls back to the flagged-first default.
    fn refresh(&mut self, entries: Vec<SwitchEntry>) {
        let pinned = self
            .ranked
            .get(self.selected)
            .map(|(i, _)| self.entries[*i].pane_id.clone());
        let mut ordered = entries;
        // Flagged first: an inbox-pinned entry (key `false`) outranks an
        // unpinned one (key `true`) regardless of attention or recency, so
        // the next Enter lands on a flagged agent. Within each group,
        // attention comes next (`false` beats `true`), then recency; the
        // stable sort keeps tmux order for the never-jumped tail.
        ordered.sort_by_key(|e| {
            (
                !e.flagged,
                e.attention == PaneAttention::None,
                self.mru
                    .iter()
                    .position(|id| id == &e.pane_id)
                    .unwrap_or(usize::MAX),
            )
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
        KeyCode::Char('d') if ctrl && state.query.is_empty() => KeyOutcome::Quit,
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
/// (query line, hints) are inert.
fn handle_click(
    state: &mut SwitchState,
    icons: &StatusIcons,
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
    for (pos, y0, h) in visible_layout(state, icons, area.width as usize, area.height as usize) {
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
    icons: &StatusIcons,
    mouse: MouseEvent,
    term_w: u16,
    term_h: u16,
) -> KeyOutcome {
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            handle_click(state, icons, term_w, term_h, mouse.column, mouse.row)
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
    // No inner frame: the tmux popup already draws a border around this
    // area. Content keeps one blank column on each side but runs flush
    // to the top and bottom edges — the query line sits directly under
    // the border, the hints directly above it.
    let inner = Rect {
        x: area.x + 1,
        y: area.y,
        width: area.width.saturating_sub(2),
        height: area.height,
    };

    let query_area = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: 1,
    };
    let divider_area = Rect {
        x: inner.x,
        y: inner.y + 1,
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
    f.render_widget(
        Paragraph::new("─".repeat(divider_area.width as usize))
            .style(Style::default().fg(theme.border_inactive)),
        divider_area,
    );
    draw_results(f, state, results_area(area), theme, icons, spinner_frame);
    let hints = Paragraph::new(hints_text(hints_area.width as usize))
        .style(Style::default().fg(theme.text_muted));
    f.render_widget(hints, hints_area);
}

/// Pick the longest footer hint string whose display width fits inside
/// `width` so narrow popups degrade cleanly instead of clipping mid-word.
fn hints_text(width: usize) -> &'static str {
    const VARIANTS: &[&str] = &[
        "↑↓ select · enter jump · esc/ctrl-d close",
        "↑↓ select · enter jump · esc close",
        "↑↓ · enter · esc/ctrl-d",
        "enter · esc",
        "esc",
    ];
    VARIANTS
        .iter()
        .copied()
        .find(|s| display_width(s) <= width)
        .unwrap_or("")
}

/// The results window inside the popup: the area inset one column each
/// side (padding against the tmux popup's own border) minus the query
/// line (top), the divider rule beneath it, and the hints row (bottom).
/// Shared by the draw path and the mouse handler so a click maps onto
/// exactly what was rendered — the same geometry draw's frame +
/// hand-split rows produce.
fn results_area(term: Rect) -> Rect {
    Rect {
        x: term.x + 1,
        y: term.y + 2,
        width: term.width.saturating_sub(2),
        height: term.height.saturating_sub(3),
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

/// Quiet right-aligned count for the query bar: `N/M` while filtering,
/// `N agent(s)` when unfiltered, empty when there are no agent panes.
fn match_count_label(state: &SwitchState) -> String {
    if state.entries.is_empty() {
        return String::new();
    }
    if !state.query.is_empty() {
        return format!("{}/{}", state.ranked.len(), state.entries.len());
    }
    let total = state.entries.len();
    if total == 1 {
        "1 agent".to_string()
    } else {
        format!("{total} agents")
    }
}

/// The query line: a muted `> ` prompt glyph, the query text, a quiet
/// right-aligned match count, and the real terminal cursor. Once the query
/// outgrows the available width the visible window slides so the cursor
/// stays inside without overlapping the last typed character or count.
fn draw_input(f: &mut Frame, state: &SwitchState, area: Rect, theme: &ColorTheme) {
    let prefix = "> ";
    let prefix_w = prefix.len() as u16;
    let count = match_count_label(state);
    let count_w = display_width(&count);
    let show_count = count_w > 0 && area.width as usize > prefix_w as usize + count_w + 2;
    let reserved_right = if show_count { count_w + 1 } else { 0 };
    let avail = (area.width.saturating_sub(prefix_w) as usize).saturating_sub(reserved_right);
    let (visible, column) = input_window(state.query.chars(), state.query.cursor(), avail);
    let mut spans = vec![
        Span::styled(prefix, Style::default().fg(theme.text_muted)),
        Span::styled(visible.clone(), Style::default().fg(theme.text_active)),
    ];
    if show_count {
        let used = prefix_w as usize + display_width(&visible);
        let pad = (area.width as usize).saturating_sub(used + count_w);
        if pad > 0 {
            spans.push(Span::raw(" ".repeat(pad)));
        }
        spans.push(Span::styled(
            count,
            Style::default().fg(theme.text_inactive),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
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
    let tokens = query_tokens(state.query.chars());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    for (pos, y, h) in visible_layout(state, icons, width, height) {
        let entry = &state.entries[state.ranked[pos].0];
        let is_selected = pos == state.selected;
        let bg = is_selected.then_some(theme.selection_bg);
        for (li, line) in entry_lines(entry, width, theme, icons, bg, spinner_frame, &tokens, now)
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
/// offset, height) from the scroll offset down. Entries wrap to as many
/// lines as their content needs, so heights vary; the offset is the
/// stateless minimum that keeps the selection fully inside the window —
/// the list stays anchored at the top until the selection would run off
/// the bottom. An entry taller than the window still starts at the offset
/// and clips below.
fn visible_layout(
    state: &SwitchState,
    icons: &StatusIcons,
    width: usize,
    height: usize,
) -> Vec<(usize, usize, usize)> {
    if state.ranked.is_empty() {
        return Vec::new();
    }
    let heights: Vec<usize> = state
        .ranked
        .iter()
        .map(|(i, _)| entry_height(&state.entries[*i], width, icons))
        .collect();
    // The smallest offset whose selected entry's bottom edge fits: the sum
    // of the heights from the offset through the selection. The list stays
    // anchored at the top until the selection would run off; an entry
    // taller than the window still starts at the offset and clips below.
    let mut offset = 0usize;
    while offset < state.selected
        && heights[offset..=state.selected].iter().sum::<usize>()
            + ENTRY_GAP * (state.selected - offset)
            > height
    {
        offset += 1;
    }
    let mut layout = Vec::new();
    let mut y = 0usize;
    for (pos, _) in state.ranked.iter().enumerate().skip(offset) {
        if y >= height {
            break;
        }
        let h = heights[pos];
        layout.push((pos, y, h));
        y += h + ENTRY_GAP;
    }
    layout
}

/// Split `text` into styled spans where any case-insensitive contiguous
/// occurrence of a query token receives `match_style` and everything else
/// keeps `base_style`.
fn highlight_spans(
    text: &str,
    tokens: &[Vec<char>],
    base_style: Style,
    match_style: Style,
) -> Vec<Span<'static>> {
    if text.is_empty() || tokens.is_empty() {
        return vec![Span::styled(text.to_string(), base_style)];
    }
    let chars: Vec<char> = text.chars().collect();
    let folded: Vec<char> = chars.iter().copied().map(fold_char).collect();
    let mut matched = vec![false; chars.len()];
    for token in tokens {
        if token.is_empty() || token.len() > folded.len() {
            continue;
        }
        let q: Vec<char> = token.iter().copied().map(fold_char).collect();
        for start in 0..=folded.len() - q.len() {
            if folded[start..start + q.len()] == q[..] {
                for m in &mut matched[start..start + q.len()] {
                    *m = true;
                }
            }
        }
    }
    if !matched.iter().any(|&m| m) {
        return vec![Span::styled(text.to_string(), base_style)];
    }
    let mut spans = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let is_match = matched[i];
        let mut j = i + 1;
        while j < chars.len() && matched[j] == is_match {
            j += 1;
        }
        let segment: String = chars[i..j].iter().collect();
        spans.push(Span::styled(
            segment,
            if is_match { match_style } else { base_style },
        ));
        i = j;
    }
    spans
}

/// Compact state/recency cue displayed just before the session label on the
/// right edge of an entry's identity line.
fn status_cue(entry: &SwitchEntry, theme: &ColorTheme, now: u64) -> Option<(String, Color)> {
    match entry.attention {
        PaneAttention::Done => Some(("done".to_string(), theme.status_running)),
        PaneAttention::Notification => Some(("waiting".to_string(), theme.status_waiting)),
        PaneAttention::None => match entry.status {
            PaneStatus::Waiting => Some(("waiting".to_string(), theme.status_waiting)),
            PaneStatus::Error => Some(("error".to_string(), theme.status_error)),
            PaneStatus::Running | PaneStatus::Background => {
                let elapsed = elapsed_label(entry.started_at, now);
                (!elapsed.is_empty()).then_some((elapsed, theme.text_inactive))
            }
            PaneStatus::Idle | PaneStatus::Unknown => None,
        },
    }
}

/// The lines one entry renders: the identity line — the status icon, the
/// agent label, and the repo/worktree on the left, the tmux session name
/// right-aligned in `text_muted` (with an optional compact status/recency
/// cue just before it) — then the message content (the last prompt, or the
/// session title standing in when none was captured) on the line below,
/// indented under the agent label and word-wrapped up to
/// [`MAX_PREVIEW_LINES`] lines. The selection bar is a per-line background
/// with a subtle left-edge accent marker when unflagged.
#[allow(clippy::too_many_arguments)]
fn entry_lines(
    entry: &SwitchEntry,
    width: usize,
    theme: &ColorTheme,
    icons: &StatusIcons,
    bg: Option<Color>,
    spinner_frame: usize,
    tokens: &[Vec<char>],
    now: u64,
) -> Vec<Line<'static>> {
    let mut line_style = Style::default();
    if let Some(bg) = bg {
        line_style = line_style.bg(bg);
    }
    let is_selected = bg.is_some();
    let match_style = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);

    // The identity line: the flag gutter leads (`┃` in the flag color
    // when pinned, accent color when selected and unflagged, blank
    // otherwise — matching the sidebar's rows), then the status icon,
    // agent label, repo/worktree, padding, and right-aligned session.
    let (marker_char, marker_style) = if entry.flagged {
        (FLAG_MARKER, Style::default().fg(theme.flag))
    } else if is_selected {
        (FLAG_MARKER, Style::default().fg(theme.accent))
    } else {
        (" ", Style::default())
    };
    let running_pulse = (entry.status == PaneStatus::Running)
        .then(|| Color::Indexed(SPINNER_PULSE[spinner_frame % SPINNER_PULSE.len()]));
    let icon_color = running_pulse
        .or_else(|| theme.attention_color(entry.attention, spinner_frame))
        .unwrap_or_else(|| theme.status_color(&entry.status));
    let identity_width = FLAG_GUTTER_WIDTH
        + display_width(icons.status_icon(&entry.status))
        + 2
        + display_width(entry.agent.label())
        + 2
        + display_width(&entry.repo_label);
    // The session name: right-aligned at the end of the identity line in
    // `text_muted` — clearly brighter than the preview text below so the
    // RHS label never blends into wrapped prompt lines — truncated only
    // when the popup is too narrow to keep it after the identity.
    let location = fit_field(&entry.location, width.saturating_sub(identity_width));
    let location_w = display_width(&location);
    let cue = status_cue(entry, theme, now).filter(|(label, _)| {
        let sep_w = if location_w > 0 { 3 } else { 0 };
        identity_width + display_width(label) + sep_w + location_w < width
    });
    let cue_w = cue
        .as_ref()
        .map(|(label, _)| display_width(label) + if location_w > 0 { 3 } else { 0 })
        .unwrap_or(0);
    let right_w = cue_w + location_w;
    let mut spans = vec![
        Span::styled(marker_char, marker_style),
        Span::styled(" ", Style::default()),
        Span::styled(
            icons.status_icon(&entry.status).to_string(),
            Style::default().fg(icon_color),
        ),
        Span::styled("  ", Style::default()),
        Span::styled(
            entry.agent.label().to_string(),
            Style::default().fg(agent_color(theme, &entry.agent)),
        ),
        Span::styled("  ", Style::default()),
    ];
    spans.extend(highlight_spans(
        &entry.repo_label,
        tokens,
        Style::default().fg(theme.text_active),
        match_style,
    ));
    if identity_width < width.saturating_sub(right_w) {
        spans.push(Span::styled(
            " ".repeat(width - identity_width - right_w),
            Style::default(),
        ));
    }
    if let Some((cue_text, cue_color)) = cue {
        spans.push(Span::styled(cue_text, Style::default().fg(cue_color)));
        if location_w > 0 {
            spans.push(Span::styled(
                " · ",
                Style::default().fg(theme.text_inactive),
            ));
        }
    }
    if location_w > 0 {
        spans.extend(highlight_spans(
            &location,
            tokens,
            Style::default().fg(theme.text_muted),
            match_style,
        ));
    }
    let mut lines = vec![Line::from(spans).style(line_style)];

    // The message content: indented under the agent label — the status
    // icon plus its spacer — so the entry reads as identity on top with
    // the message below it, each line padded to the full width so the
    // selection bar stays solid. Unflagged selected entries carry the
    // left-edge accent marker down through their preview lines too.
    let indent = content_indent(entry, icons);
    let show_accent_bar = is_selected && !entry.flagged;
    for chunk in content_lines(entry, width, icons) {
        let used = indent + display_width(&chunk);
        let mut spans = if show_accent_bar {
            vec![
                Span::styled(FLAG_MARKER, Style::default().fg(theme.accent)),
                Span::styled(" ".repeat(indent.saturating_sub(1)), Style::default()),
            ]
        } else {
            vec![Span::styled(" ".repeat(indent), Style::default())]
        };
        spans.extend(highlight_spans(
            &chunk,
            tokens,
            Style::default().fg(theme.text_inactive),
            match_style,
        ));
        if used < width {
            spans.push(Span::styled(" ".repeat(width - used), Style::default()));
        }
        lines.push(Line::from(spans).style(line_style));
    }

    lines
}

/// The indent the message content sits at: the flag gutter plus the
/// status icon and its spacer, so the content starts under the agent
/// label — the entry reads as identity on top with the message below it.
fn content_indent(entry: &SwitchEntry, icons: &StatusIcons) -> usize {
    FLAG_GUTTER_WIDTH + display_width(icons.status_icon(&entry.status)) + 2
}

/// The message content of an entry at `width`: the last prompt when one
/// was captured, the session title standing in when none was — word-wrapped
/// at the content's indent across as many lines as it needs. The renderer
/// and the height counter share this so the two can never drift.
fn content_lines(entry: &SwitchEntry, width: usize, icons: &StatusIcons) -> Vec<String> {
    let text = if entry.prompt.is_empty() {
        entry.title.as_str()
    } else {
        entry.prompt.as_str()
    };
    if text.is_empty() {
        return Vec::new();
    }
    let avail = width.saturating_sub(content_indent(entry, icons));
    let loc_w = display_width(&entry.location);
    let reserved = if loc_w > 0 && avail >= loc_w + LOCATION_GAP + MIN_CONTENT_WIDTH {
        loc_w + LOCATION_GAP
    } else {
        0
    };
    let budget = avail.saturating_sub(reserved);
    let mut lines = wrap_flow(text, budget, budget);
    if lines.len() > MAX_PREVIEW_LINES {
        lines.truncate(MAX_PREVIEW_LINES);
        if let Some(last) = lines.last_mut() {
            let trimmed = last.trim_end();
            *last = if display_width(trimmed) < budget {
                format!("{trimmed}…")
            } else {
                fit_field(trimmed, budget)
            };
        }
    }
    lines
}

/// How many lines the entry occupies at `width` — the identity line plus
/// the wrapped content (the identity alone when there is no content). The
/// results layout and the click mapping use this to stack entries of
/// varying height.
fn entry_height(entry: &SwitchEntry, width: usize, icons: &StatusIcons) -> usize {
    1 + content_lines(entry, width, icons).len()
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

        let mut state = SwitchState::new(Vec::new(), load_mru(), current_pane);
        if let Some(infos) = collect_pane_infos() {
            last_infos = infos;
            while let Ok(names) = names_rx.try_recv() {
                session_names = names;
            }
            state.refresh(build_entries(&last_infos, &session_names));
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
                if let Some(infos) = collect_pane_infos() {
                    last_infos = infos;
                    state.refresh(build_entries(&last_infos, &session_names));
                } else if names_updated && !last_infos.is_empty() {
                    state.refresh(build_entries(&last_infos, &session_names));
                }
                last_refresh = Instant::now();
            } else if names_updated && !last_infos.is_empty() {
                state.refresh(build_entries(&last_infos, &session_names));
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
                        handle_mouse(&mut state, &icons, mouse, size.width, size.height)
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
    use crate::tmux::{PaneAttention, PermissionMode, WorktreeMetadata};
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

    /// The fg of the first results-row status icon glyph (the one-column
    /// padding owns column 0, the flag gutter owns columns 1..=2, and the
    /// query line owns row 0, so the icon cell is (3, 1)).
    fn icon_fg(state: &SwitchState, frame: usize) -> Color {
        let theme = ColorTheme::default();
        let icons = StatusIcons::default();
        let backend = TestBackend::new(80, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| draw(f, state, &theme, &icons, frame))
            .unwrap();
        terminal.backend().buffer()[(1 + FLAG_GUTTER_WIDTH as u16, 2)].fg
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

    // ─── attention-first ordering ────────────────────────────────────

    fn entry_at_with_attention(pane_id: &str, attention: PaneAttention) -> SwitchEntry {
        let mut info = make_info(AgentType::Claude, PaneStatus::Idle, pane_id);
        info.attention = attention;
        entry_from_info(&info)
    }

    fn entry_at_with_flag(pane_id: &str, attention: PaneAttention, flagged: bool) -> SwitchEntry {
        let mut info = make_info(AgentType::Claude, PaneStatus::Idle, pane_id);
        info.attention = attention;
        info.flagged = flagged;
        entry_from_info(&info)
    }

    fn ranked_ids(state: &SwitchState) -> Vec<&str> {
        state
            .ranked
            .iter()
            .map(|(i, _)| state.entries[*i].pane_id.as_str())
            .collect()
    }

    #[test]
    fn attention_entries_rank_first_regardless_of_recency() {
        // %1 was jumped most recently but carries no attention; %2 is older
        // but flagged. The flagged entry leads no matter what recency says.
        let state = SwitchState::new(
            vec![
                entry_at_with_attention("%1", PaneAttention::None),
                entry_at_with_attention("%2", PaneAttention::Done),
                entry_at_with_attention("%3", PaneAttention::None),
            ],
            vec!["%1".into(), "%3".into()],
            None,
        );
        assert_eq!(ranked_ids(&state), vec!["%2", "%1", "%3"]);
    }

    #[test]
    fn attention_group_is_ordered_by_recency() {
        // Both flagged: recency (%3 jumped last) orders them within the
        // attention group.
        let state = SwitchState::new(
            vec![
                entry_at_with_attention("%2", PaneAttention::Done),
                entry_at_with_attention("%3", PaneAttention::Notification),
            ],
            vec!["%3".into(), "%2".into()],
            None,
        );
        assert_eq!(ranked_ids(&state), vec!["%3", "%2"]);
    }

    #[test]
    fn default_selection_lands_on_an_attention_entry() {
        // On %1 (unflagged) with %2 flagged and %3 not: the default selection
        // is the flagged %2 — the agent that wants the user, not the recency
        // head.
        let state = SwitchState::new(
            vec![
                entry_at_with_attention("%1", PaneAttention::None),
                entry_at_with_attention("%2", PaneAttention::Done),
                entry_at_with_attention("%3", PaneAttention::None),
            ],
            Vec::new(),
            Some("%1".into()),
        );
        assert_eq!(state.selected_pane_id(), Some("%2"));
    }

    #[test]
    fn default_selection_falls_back_to_recency_when_no_attention() {
        // Nothing flagged: the "last agent" recency default applies — on %2,
        // having jumped %1 last, the selection is %1.
        let state = SwitchState::new(
            vec![
                entry_at_with_attention("%1", PaneAttention::None),
                entry_at_with_attention("%2", PaneAttention::None),
            ],
            vec!["%1".into()],
            Some("%2".into()),
        );
        assert_eq!(state.selected_pane_id(), Some("%1"));
    }

    #[test]
    fn default_selection_skips_a_flagged_current_pane() {
        // On %1 which is flagged, with %2 also flagged: the selection skips
        // the current pane and lands on the next flagged agent.
        let state = SwitchState::new(
            vec![
                entry_at_with_attention("%1", PaneAttention::Done),
                entry_at_with_attention("%2", PaneAttention::Notification),
            ],
            Vec::new(),
            Some("%1".into()),
        );
        assert_eq!(state.selected_pane_id(), Some("%2"));
    }

    // ─── inbox-flag-first ordering ───────────────────────────────────

    #[test]
    fn flagged_entries_rank_ahead_of_attention_and_recency() {
        // %1 needs attention and was jumped most recently, but %2 carries
        // the user's inbox pin: the pin leads, then attention, then recency.
        let state = SwitchState::new(
            vec![
                entry_at_with_flag("%1", PaneAttention::Done, false),
                entry_at_with_flag("%2", PaneAttention::None, true),
                entry_at_with_flag("%3", PaneAttention::None, false),
            ],
            vec!["%1".into(), "%3".into()],
            None,
        );
        assert_eq!(ranked_ids(&state), vec!["%2", "%1", "%3"]);
    }

    #[test]
    fn flagged_group_is_ordered_by_attention_then_recency() {
        // Within the flagged group attention still beats recency, and
        // recency breaks ties.
        let state = SwitchState::new(
            vec![
                entry_at_with_flag("%1", PaneAttention::None, true),
                entry_at_with_flag("%2", PaneAttention::Done, true),
                entry_at_with_flag("%3", PaneAttention::None, true),
            ],
            vec!["%3".into(), "%1".into()],
            None,
        );
        assert_eq!(ranked_ids(&state), vec!["%2", "%3", "%1"]);
    }

    #[test]
    fn default_selection_toggles_between_flagged_agents() {
        // On flagged %1 with flagged %2 and unflagged %3: the default
        // selection is the other highest-priority flagged agent (%2), and
        // after jumping there the next open preselects %1 again — the
        // alt-tab bounce is preserved within the flagged group.
        let entries = || {
            vec![
                entry_at_with_flag("%1", PaneAttention::None, true),
                entry_at_with_flag("%2", PaneAttention::None, true),
                entry_at_with_flag("%3", PaneAttention::Done, false),
            ]
        };
        let mut state = SwitchState::new(entries(), vec!["%1".into()], Some("%1".into()));
        assert_eq!(state.selected_pane_id(), Some("%2"));

        state.record_jump("%2");
        let replay = SwitchState::new(entries(), state.mru, Some("%2".into()));
        assert_eq!(replay.selected_pane_id(), Some("%1"));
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
        assert_eq!(entry.prompt, "fix the login bug");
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
    fn ctrl_d_quits_only_when_query_is_empty() {
        let mut s = state(vec![entry("%1")]);
        assert_eq!(
            handle_key(&mut s, ctrl(KeyCode::Char('d'))),
            KeyOutcome::Quit
        );

        s.query.push('a');
        assert_eq!(
            handle_key(&mut s, ctrl(KeyCode::Char('d'))),
            KeyOutcome::Continue
        );
        assert_eq!(s.query.chars(), &['a']);

        s.query.clear();
        assert_eq!(
            handle_key(&mut s, ctrl(KeyCode::Char('d'))),
            KeyOutcome::Quit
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
        >                                                                     2 agents
        ──────────────────────────────────────────────────────────────────────────────
        ┃ ●  claude  project                                                      sess
        ┃    add a quick switcher
          ○  codex  other-repo (wt)                                               sess
             build



        ↑↓ select · enter jump · esc/ctrl-d close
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
        > swi                                                                      1/2
        ──────────────────────────────────────────────────────────────────────────────
        ┃ ●  claude  project                                                      sess
        ┃    fix the switcher





        ↑↓ select · enter jump · esc/ctrl-d close
        ");
    }

    #[test]
    fn snapshot_no_match_message() {
        let mut state = state(vec![entry("%1")]);
        state.query.set("zzzz");
        state.query_changed();
        assert_snapshot!(render_frame(&state, 40, 6), @"
        > zzzz                             0/1
        ──────────────────────────────────────
        no match


        ↑↓ select · enter jump · esc close
        ");
    }

    #[test]
    fn snapshot_empty_state() {
        let state = state(Vec::new());
        assert_snapshot!(render_frame(&state, 40, 6), @"
        >
        ──────────────────────────────────────
        no agent panes


        ↑↓ select · enter jump · esc close
        ");
    }

    #[test]
    fn snapshot_long_prompt_wraps_below_the_identity_line() {
        let mut claude = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        claude.session_name = "a very long session title that keeps going".into();
        // The prompt wraps across lines on its own row below the identity
        // instead of truncating; the session name stays right-aligned on
        // the identity line.
        claude.prompt =
            "and a very long prompt that keeps going and going and going and going".into();
        let state = state(vec![entry_from_info(&claude)]);
        assert_snapshot!(render_frame(&state, 60, 6), @"
        >                                                  1 agent
        ──────────────────────────────────────────────────────────
        ┃ ●  claude  project                                  sess
        ┃    and a very long prompt that keeps going and
        ┃    going and going and going
        ↑↓ select · enter jump · esc/ctrl-d close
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
    fn location_stands_out_from_preview_text() {
        // The right-aligned session name uses `text_muted` (252) so it
        // reads clearly brighter than the preview text below
        // (`text_inactive`, 244) without competing with the bright repo
        // label (`text_active`, 255).
        let state = state(vec![entry("%1")]);
        let theme = ColorTheme::default();
        let icons = StatusIcons::default();
        let backend = TestBackend::new(80, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| draw(f, &state, &theme, &icons, 0))
            .unwrap();
        // Row 2 is the entry's line (query 0, divider 1). The location
        // "sess" (4 cols) ends at the inner edge (column 78), so it starts
        // at column 75.
        assert_eq!(terminal.backend().buffer()[(75, 2)].fg, theme.text_muted);
    }

    #[test]
    fn preview_wraps_before_session_label_column() {
        let icons = StatusIcons::default();
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        info.tmux_session = "WE-1946 - Catalog Index".into();
        info.prompt =
            "I added four links to WE-2042 and WE-2043 in Jira and updated the graph file to show them."
                .into();
        let entry = entry_from_info(&info);
        let width = 80;
        let lines = content_lines(&entry, width, &icons);
        assert!(lines.len() >= 2, "long prompt should wrap across lines");
        let indent = content_indent(&entry, &icons);
        let max_allowed = width - display_width(&entry.location) - LOCATION_GAP;
        for line in &lines {
            assert!(
                indent + display_width(line) <= max_allowed,
                "wrapped line {line:?} encroached into session-label column (used {} > {max_allowed})",
                indent + display_width(line)
            );
        }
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
        >                                                                     2 agents
        ──────────────────────────────────────────────────────────────────────────────
        ┃ ○  claude  project                                               done · sess
        ┃    wrote the docs
          ◐  codex  project                                             waiting · sess
             needs input



        ↑↓ select · enter jump · esc/ctrl-d close
        ");
    }

    // ─── the identity line and the content line ─────────────────────

    #[test]
    fn content_sits_on_its_own_line_below_the_identity() {
        let theme = ColorTheme::default();
        let icons = StatusIcons::default();
        // A long prompt wraps below the identity up to MAX_PREVIEW_LINES
        // and truncates with `…`, and the height counter agrees with the
        // renderer.
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        info.prompt = "word ".repeat(60);
        let agent = entry_from_info(&info);
        let lines = entry_lines(&agent, 80, &theme, &icons, None, 0, &[], 0);
        assert_eq!(
            lines.len(),
            1 + MAX_PREVIEW_LINES,
            "a long prompt must cap at MAX_PREVIEW_LINES preview lines"
        );
        assert_eq!(lines.len(), entry_height(&agent, 80, &icons));
        // The identity line carries everything but the message content:
        // the session name ends it, and the content never joins it.
        let first: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            first.ends_with("sess"),
            "the session name must end the identity line"
        );
        assert!(
            !first.contains("word"),
            "the message content must stay off the identity line"
        );
        // Capped content ends with an ellipsis and no rendered line
        // exceeds the width.
        let full: String = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .map(|s| s.content.as_ref())
            .collect();
        assert!(
            full.contains('…'),
            "capped long content must end with an ellipsis"
        );
        for line in &lines {
            let width: usize = line.spans.iter().map(|s| display_width(&s.content)).sum();
            assert!(width <= 80, "a rendered line must fit the width");
        }

        // An entry with content takes exactly two lines: the identity,
        // then the message. An entry with no content at all stays one
        // line.
        let mut short_info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        short_info.prompt = "short".into();
        let short = entry_from_info(&short_info);
        assert_eq!(
            entry_lines(&short, 80, &theme, &icons, None, 0, &[], 0).len(),
            2
        );
        assert_eq!(entry_height(&short, 80, &icons), 2);
        let bare = entry("%1");
        assert_eq!(
            entry_lines(&bare, 80, &theme, &icons, None, 0, &[], 0).len(),
            1
        );
        assert_eq!(entry_height(&bare, 80, &icons), 1);
    }

    #[test]
    fn results_area_matches_the_frame_geometry() {
        // draw's frame + query/divider/hints rows: the results window
        // starts two rows down and ends one above the bottom — the icon
        // cell the color helpers read is (1, 2).
        assert_eq!(
            results_area(Rect::new(0, 0, 80, 10)),
            Rect {
                x: 1,
                y: 2,
                width: 78,
                height: 7
            }
        );
    }

    // ─── mouse ───────────────────────────────────────────────────────

    #[test]
    fn click_maps_a_row_to_its_pane() {
        let icons = StatusIcons::default();
        let mut a = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        a.prompt = "first prompt".into();
        let mut b = make_info(AgentType::Codex, PaneStatus::Idle, "%2");
        b.prompt = "second prompt".into();
        let mut s = state(vec![entry_from_info(&a), entry_from_info(&b)]);
        // At 80x10 the results window is rows 2..9 (query 0, divider 1);
        // both prompts are short, so every entry is two lines — %1 owns
        // rows 2-3 and %2 rows 4-5, the content line belonging to its
        // entry's block.
        assert_eq!(
            handle_click(&mut s, &icons, 80, 10, 5, 2),
            KeyOutcome::Jump("%1".into())
        );
        assert_eq!(
            handle_click(&mut s, &icons, 80, 10, 5, 3),
            KeyOutcome::Jump("%1".into())
        );
        assert_eq!(
            handle_click(&mut s, &icons, 80, 10, 5, 4),
            KeyOutcome::Jump("%2".into())
        );
        assert_eq!(
            handle_click(&mut s, &icons, 80, 10, 5, 5),
            KeyOutcome::Jump("%2".into())
        );
        // Query line, divider row, hints row, an empty results row, and
        // the padding column are inert.
        assert_eq!(
            handle_click(&mut s, &icons, 80, 10, 5, 0),
            KeyOutcome::Continue
        );
        assert_eq!(
            handle_click(&mut s, &icons, 80, 10, 5, 1),
            KeyOutcome::Continue
        );
        assert_eq!(
            handle_click(&mut s, &icons, 80, 10, 5, 6),
            KeyOutcome::Continue
        );
        assert_eq!(
            handle_click(&mut s, &icons, 80, 10, 5, 9),
            KeyOutcome::Continue
        );
        assert_eq!(
            handle_click(&mut s, &icons, 80, 10, 0, 2),
            KeyOutcome::Continue
        );
    }

    #[test]
    fn wheel_steps_the_selection() {
        let icons = StatusIcons::default();
        let mut s = state(vec![entry("%1"), entry("%2")]);
        let ev = |kind| MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut s, &icons, ev(MouseEventKind::ScrollDown), 80, 10);
        assert_eq!(s.selected, 1);
        handle_mouse(&mut s, &icons, ev(MouseEventKind::ScrollUp), 80, 10);
        assert_eq!(s.selected, 0);
        // Clamped at the top, like the arrow keys.
        handle_mouse(&mut s, &icons, ev(MouseEventKind::ScrollUp), 80, 10);
        assert_eq!(s.selected, 0);
    }

    // ─── scroll window ───────────────────────────────────────────────

    #[test]
    fn scroll_offset_keeps_the_selection_visible() {
        let icons = StatusIcons::default();
        // Every entry is one line in a 3-line window: all three fit, so
        // selecting %3 needs no scroll.
        let mut s = SwitchState::new(
            vec![entry("%1"), entry("%2"), entry("%3")],
            Vec::new(),
            None,
        );
        s.move_selection(2);
        assert_eq!(
            visible_layout(&s, &icons, 78, 3),
            vec![(0, 0, 1), (1, 1, 1), (2, 2, 1)]
        );
        // A 1-line window with the selection on %3 scrolls past %1 and
        // %2: only %3 renders, at the top.
        assert_eq!(visible_layout(&s, &icons, 78, 1), vec![(2, 0, 1)]);
        // Selection inside the window from the top: no scrolling.
        let s2 = SwitchState::new(vec![entry("%1"), entry("%2")], Vec::new(), None);
        assert_eq!(
            visible_layout(&s2, &icons, 78, 10),
            vec![(0, 0, 1), (1, 1, 1)]
        );
        // Variable heights stack: a wrapped entry occupies its full line
        // count, and a tall selection in a short window scrolls past the
        // entries above it.
        let mut long = make_info(AgentType::Claude, PaneStatus::Running, "%7");
        long.prompt = "word ".repeat(20);
        let e7 = entry_from_info(&long);
        let h7 = entry_height(&e7, 78, &icons);
        assert!(h7 >= 2, "the fixture must wrap to multiple lines");
        let mut s3 = SwitchState::new(vec![entry("%1"), e7], Vec::new(), None);
        s3.move_selection(1);
        assert_eq!(visible_layout(&s3, &icons, 78, 1), vec![(1, 0, h7)]);
    }

    #[test]
    fn snapshot_prompt_wraps_across_lines() {
        // A prompt wider than the popup wraps onto continuation lines
        // under the content indent, below the identity line — the session
        // name stays held at its top-right corner.
        let mut claude = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        claude.session_name = "long turn".into();
        claude.prompt = "alpha beta gamma delta epsilon zeta eta theta iota kappa".into();
        let state = state(vec![entry_from_info(&claude)]);
        assert_snapshot!(render_frame(&state, 40, 8), @"
        >                              1 agent
        ──────────────────────────────────────
        ┃ ●  claude  project              sess
        ┃    alpha beta gamma delta
        ┃    epsilon zeta eta theta…


        ↑↓ select · enter jump · esc close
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
        for w in [0, 2, 5, 11, 21, 24, 34, 41, 80] {
            let text = hints_text(w);
            assert!(
                display_width(text) <= w,
                "hints_text({w})={text:?} overflowed width {w}"
            );
        }
        assert_eq!(hints_text(41), "↑↓ select · enter jump · esc/ctrl-d close");
        assert_eq!(hints_text(34), "↑↓ select · enter jump · esc close");
        assert_eq!(hints_text(24), "↑↓ · enter · esc/ctrl-d");
    }

    #[test]
    fn highlight_spans_marks_multiple_tokens_case_insensitively() {
        let base = Style::default().fg(Color::Indexed(244));
        let hit = Style::default()
            .fg(Color::Indexed(153))
            .add_modifier(Modifier::BOLD);
        let tokens = query_tokens(&"wisy 1946".chars().collect::<Vec<_>>());
        let spans = highlight_spans("WE-1946 in Wisy-Cloud", &tokens, base, hit);
        let rendered: Vec<(&str, Style)> = spans
            .iter()
            .map(|s| (s.content.as_ref(), s.style))
            .collect();
        assert_eq!(
            rendered,
            vec![
                ("WE-", base),
                ("1946", hit),
                (" in ", base),
                ("Wisy", hit),
                ("-Cloud", base),
            ]
        );
    }

    #[test]
    fn selected_unflagged_entry_shows_accent_bar_on_left_edge() {
        let mut info = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        info.prompt = "selected preview".into();
        let s = state(vec![entry_from_info(&info)]);
        let theme = ColorTheme::default();
        let icons = StatusIcons::default();
        let backend = TestBackend::new(60, 6);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &s, &theme, &icons, 0)).unwrap();
        let buf = terminal.backend().buffer();
        assert_eq!(buf[(1, 2)].symbol(), FLAG_MARKER);
        assert_eq!(buf[(1, 2)].fg, theme.accent);
        assert_eq!(buf[(1, 3)].symbol(), FLAG_MARKER);
        assert_eq!(buf[(1, 3)].fg, theme.accent);
    }

    #[test]
    fn match_count_label_reflects_empty_and_filtered_states() {
        assert_eq!(match_count_label(&state(vec![])), "");
        assert_eq!(match_count_label(&state(vec![entry("%1")])), "1 agent");
        let mut s = state(vec![entry("%1"), entry("%2"), entry("%3")]);
        assert_eq!(match_count_label(&s), "3 agents");
        s.query.push('z');
        s.query_changed();
        assert_eq!(match_count_label(&s), "0/3");
    }

    #[test]
    fn status_cue_formats_attention_states_and_running_elapsed() {
        let theme = ColorTheme::default();
        let mut done = make_info(AgentType::Claude, PaneStatus::Idle, "%1");
        done.attention = PaneAttention::Done;
        assert_eq!(
            status_cue(&entry_from_info(&done), &theme, 100),
            Some(("done".into(), theme.status_running))
        );
        let mut waiting = make_info(AgentType::Codex, PaneStatus::Waiting, "%2");
        assert_eq!(
            status_cue(&entry_from_info(&waiting), &theme, 100),
            Some(("waiting".into(), theme.status_waiting))
        );
        waiting.attention = PaneAttention::Notification;
        assert_eq!(
            status_cue(&entry_from_info(&waiting), &theme, 100),
            Some(("waiting".into(), theme.status_waiting))
        );
        let err = make_info(AgentType::Claude, PaneStatus::Error, "%3");
        assert_eq!(
            status_cue(&entry_from_info(&err), &theme, 100),
            Some(("error".into(), theme.status_error))
        );
        let mut running = make_info(AgentType::Claude, PaneStatus::Running, "%4");
        running.started_at = Some(100);
        assert_eq!(
            status_cue(&entry_from_info(&running), &theme, 225),
            Some(("2m5s".into(), theme.text_inactive))
        );
        let idle = make_info(AgentType::Claude, PaneStatus::Idle, "%5");
        assert_eq!(status_cue(&entry_from_info(&idle), &theme, 225), None);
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
    fn snapshot_preview_sits_below_the_identity_line() {
        // The claude row's preview (the published title, standing in for
        // a prompt) sits on its own line below the identity, wrapping when
        // the popup narrows, while the right-aligned session name keeps
        // its place on the identity line.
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
        >                                                                      1 agent
        ──────────────────────────────────────────────────────────────────────────────
        ┃ ●  claude  project                                                      sess
        ┃    a long preview title that keeps going and going

        ↑↓ select · enter jump · esc/ctrl-d close
        ");
        assert_snapshot!(render_frame(&narrow, 46, 6), @"
        >                                    1 agent
        ────────────────────────────────────────────
        ┃ ●  claude  project                    sess
        ┃    a long preview title that keeps
        ┃    going and going
        ↑↓ select · enter jump · esc/ctrl-d close
        ");
    }

    // ─── flagged gutter marker ───────────────────────────────────────

    #[test]
    fn flagged_entry_renders_flag_marker_on_identity_line_only() {
        let mut flagged = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        flagged.flagged = true;
        flagged.prompt = "come back to this".into();
        let mut plain = make_info(AgentType::Codex, PaneStatus::Idle, "%2");
        plain.prompt = "not pinned".into();
        let s = state(vec![entry_from_info(&flagged), entry_from_info(&plain)]);

        assert_snapshot!(render_frame(&s, 80, 8), @"
        >                                                                     2 agents
        ──────────────────────────────────────────────────────────────────────────────
        ┃ ●  claude  project                                                      sess
             come back to this
          ○  codex  project                                                       sess
             not pinned

        ↑↓ select · enter jump · esc/ctrl-d close
        ");

        let theme = ColorTheme::default();
        let icons = StatusIcons::default();
        let backend = TestBackend::new(80, 8);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &s, &theme, &icons, 0)).unwrap();
        let buf = terminal.backend().buffer();

        // Flagged + selected identity line: orange `┃` with selection bg
        // (query 0, divider 1).
        assert_eq!(buf[(1, 2)].symbol(), FLAG_MARKER);
        assert_eq!(buf[(1, 2)].fg, theme.flag);
        assert_eq!(buf[(1, 2)].bg, theme.selection_bg);
        // Content line stays blank in the gutter (matching the sidebar).
        assert_eq!(buf[(1, 3)].symbol(), " ");
        // Unflagged row keeps a blank gutter.
        assert_eq!(buf[(1, 4)].symbol(), " ");
        assert_ne!(buf[(1, 4)].fg, theme.flag);
    }

    #[test]
    fn flagged_unselected_entry_renders_flag_marker_without_selection_bg() {
        let mut plain = make_info(AgentType::Claude, PaneStatus::Running, "%1");
        plain.prompt = "first".into();
        let mut flagged = make_info(AgentType::Codex, PaneStatus::Idle, "%2");
        flagged.flagged = true;
        flagged.prompt = "pinned".into();
        // Flagged entries rank first, so the pinned row leads the list; move
        // the selection down onto the plain row to observe it unselected.
        let mut s = state(vec![entry_from_info(&plain), entry_from_info(&flagged)]);
        s.move_selection(1);

        let theme = ColorTheme::default();
        let icons = StatusIcons::default();
        let backend = TestBackend::new(80, 8);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &s, &theme, &icons, 0)).unwrap();
        let buf = terminal.backend().buffer();

        // Row 2 is the first (unselected, flagged) entry's identity line
        // (query 0, divider 1).
        assert_eq!(buf[(1, 2)].symbol(), FLAG_MARKER);
        assert_eq!(buf[(1, 2)].fg, theme.flag);
        assert_ne!(buf[(1, 2)].bg, theme.selection_bg);
    }
}
