use indexmap::IndexMap;

use crate::git::run_git;
use crate::tmux::{OtherPane, PaneInfo, WindowStatus};

/// Marker prefixed to a non-main worktree group's display name. It rides
/// inside `RepoGroup::name`, so repo-filter substring matches keep working
/// on the bare name.
const WORKTREE_MARK: &str = "⎇ ";

/// Per-pane git metadata resolved from the pane's working directory.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PaneGitInfo {
    pub repo_root: Option<String>,
    pub branch: Option<String>,
    pub is_worktree: bool,
    pub worktree_name: Option<String>,
    /// The pane's own worktree toplevel (`git rev-parse --show-toplevel`),
    /// populated only when `is_worktree` — a main checkout leaves it `None`
    /// so "has a worktree_root" stays equivalent to "is not the main
    /// worktree". `repo_root` keeps pointing at the shared main root.
    pub worktree_root: Option<String>,
    /// Uncommitted changes (staged + unstaged + untracked) counted from
    /// `git status --porcelain`. 0 until the resolver has answered, which
    /// is indistinguishable from "clean" for one refresh cycle.
    pub dirty_count: usize,
    /// `(ahead, behind)` versus the upstream of HEAD. `None` when the
    /// branch has no upstream (or the count could not be resolved).
    pub ahead_behind: Option<(usize, usize)>,
}

impl PaneGitInfo {
    /// `true` when the entry carries any git info at all. Everything a
    /// non-repo (or a failed probe) produces is empty; the git-info
    /// worker stretches the re-probe TTL for these, and the shared
    /// git-info store applies the same rule to its freshness check.
    pub fn has_git_info(&self) -> bool {
        self.repo_root.is_some()
            || self.branch.is_some()
            || self.is_worktree
            || self.ahead_behind.is_some()
    }
}

/// A group of panes working in the same repository (or directory).
#[derive(Debug, Clone)]
pub struct RepoGroup {
    /// Display name: repo directory basename for main checkouts, raw path
    /// for non-git, `⎇ <name>` (with a parenthesized repo when the name
    /// doesn't carry it) for linked worktrees
    pub name: String,
    /// Whether any pane in the group belongs to the focused (active) window
    pub has_focus: bool,
    /// Panes in this group, with their git info
    pub panes: Vec<(PaneInfo, PaneGitInfo)>,
}

/// A non-agent window attached to a repo group.
///
/// Currently rendered as a single compact line in both compact and expanded
/// modes. In a future extension, expanded mode can render a multi-line card
/// (similar in height to agent rows, 2-3 lines) displaying full uncontracted
/// arguments, working directory (`path`), and explicit `window_name`.
#[derive(Debug, Clone)]
pub struct OtherWindow {
    pub window_id: String,
    pub window_index: i64,
    pub window_name: String,
    pub window_active: bool,
    pub session_name: String,
    pub session_attached: bool,
    pub attention: crate::tmux::PaneAttention,
    pub pane_id: String,
    pub pane_active: bool,
    pub pane_pid: Option<u32>,
    pub command: String,
    /// Cleaned foreground arguments (e.g. `server.js`, `run dev`, `test`),
    /// or `None` if the command is bare or arguments could not be resolved.
    pub command_args: Option<String>,
    /// Live cwd of the active pane. The git-info cache is keyed by this
    /// exact path, so it rides along when `app.rs` feeds the git worker.
    pub path: String,
    pub git_info: PaneGitInfo,
    pub status: WindowStatus,
    /// Remote-published terminal title (`#{pane_title}`), empty when
    /// none. Matched against the sidebar search query.
    pub pane_title: String,
    /// User "inbox pin" (`@sidebar_flagged`), rendered as the orange
    /// gutter marker on the window row.
    pub flagged: bool,
}

/// Repo key for a group, mirroring the key `group_panes_by_repo` assigned:
/// the first pane's worktree root (linked worktrees group separately),
/// else its repo root, else its grouping anchor.
pub fn repo_group_key(group: &RepoGroup) -> String {
    group
        .panes
        .iter()
        .find_map(|(_, git)| git.worktree_root.clone().or(git.repo_root.clone()))
        .or_else(|| {
            group
                .panes
                .first()
                .map(|(pane, _)| pane.grouping_anchor().to_string())
        })
        .unwrap_or_default()
}

/// Bucket non-agent panes by repo key, one [`OtherWindow`] per pane.
/// Every pane running in a repo window gets its own row so two programs
/// split across panes are tracked independently — including panes that
/// share a window with an agent: an agent row represents the agent, not
/// its window, so a side-by-side tests pane still shows its own command
/// and ports. Windows in a repo with no agent are still returned; the
/// caller only renders keys that match an existing group.
pub fn group_other_windows_by_repo(
    other_panes: &[OtherPane],
    git_info_cache: &std::collections::HashMap<String, PaneGitInfo>,
) -> IndexMap<String, Vec<OtherWindow>> {
    let mut out: IndexMap<String, Vec<OtherWindow>> = IndexMap::new();
    let mut seen_panes: std::collections::HashSet<(String, String)> =
        std::collections::HashSet::new();
    for pane in other_panes {
        // Grouped sessions can emit the same pane line twice.
        if !seen_panes.insert((pane.window_id.clone(), pane.pane_id.clone())) {
            continue;
        }
        let git_info = git_info_cache.get(&pane.path).cloned().unwrap_or_default();
        let key = git_info
            .worktree_root
            .clone()
            .or(git_info.repo_root.clone())
            .unwrap_or_else(|| pane.path.clone());
        out.entry(key).or_default().push(OtherWindow {
            window_id: pane.window_id.clone(),
            window_index: pane.window_index,
            window_name: pane.window_name.clone(),
            window_active: pane.window_active,
            session_name: pane.session_name.clone(),
            session_attached: pane.session_attached,
            attention: pane.attention,
            pane_id: pane.pane_id.clone(),
            pane_active: pane.pane_active,
            pane_pid: pane.pane_pid,
            command: pane.command.clone(),
            command_args: pane.command_args.clone(),
            path: pane.path.clone(),
            git_info,
            // Precomputed at parse time with the process snapshot, so a
            // script running under a shell foreground arrives as `Task`.
            status: pane.status,
            pane_title: pane.pane_title.clone(),
            flagged: pane.flagged,
        });
    }

    for windows in out.values_mut() {
        windows.sort_by_key(|w| (w.session_name.clone(), w.window_index));
    }
    out
}

/// Bucket non-agent panes by tmux session name, one [`OtherWindow`] per
/// pane. The session-mode counterpart of [`group_other_windows_by_repo`]:
/// sessions exist independently of any agent, so every non-agent pane is
/// returned and agent-less sessions surface through their windows (the
/// caller only renders keys that match an existing group).
pub fn group_other_windows_by_session(
    other_panes: &[OtherPane],
    git_info_cache: &std::collections::HashMap<String, PaneGitInfo>,
) -> IndexMap<String, Vec<OtherWindow>> {
    let mut out: IndexMap<String, Vec<OtherWindow>> = IndexMap::new();
    let mut seen_panes: std::collections::HashSet<(String, String)> =
        std::collections::HashSet::new();
    for pane in other_panes {
        // Grouped sessions can emit the same pane line twice.
        if !seen_panes.insert((pane.window_id.clone(), pane.pane_id.clone())) {
            continue;
        }
        let git_info = git_info_cache.get(&pane.path).cloned().unwrap_or_default();
        out.entry(pane.session_name.clone())
            .or_default()
            .push(OtherWindow {
                window_id: pane.window_id.clone(),
                window_index: pane.window_index,
                window_name: pane.window_name.clone(),
                window_active: pane.window_active,
                session_name: pane.session_name.clone(),
                session_attached: pane.session_attached,
                attention: pane.attention,
                pane_id: pane.pane_id.clone(),
                pane_active: pane.pane_active,
                pane_pid: pane.pane_pid,
                command: pane.command.clone(),
                command_args: pane.command_args.clone(),
                path: pane.path.clone(),
                git_info,
                // Precomputed at parse time with the process snapshot, so a
                // script running under a shell foreground arrives as `Task`.
                status: pane.status,
                pane_title: pane.pane_title.clone(),
                flagged: pane.flagged,
            });
    }

    for windows in out.values_mut() {
        windows.sort_by_key(|w| (w.session_name.clone(), w.window_index));
    }
    out
}

/// Resolve git info for a single pane path.
pub fn resolve_pane_git_info(path: &str) -> PaneGitInfo {
    resolve_pane_git_info_with(path, run_git)
}

/// Injectable core of [`resolve_pane_git_info`]: `git` receives the same
/// `(&path, &args)` calls [`run_git`] makes, so tests can count (or fake)
/// the probes without spawning real git — the seam shape
/// `port_scan_loop_with` uses in `app/workers.rs`.
pub(crate) fn resolve_pane_git_info_with<G>(path: &str, mut git: G) -> PaneGitInfo
where
    G: FnMut(&str, &[&str]) -> Option<String>,
{
    if path.is_empty() {
        return PaneGitInfo::default();
    }

    // Single git call for all four values (one line per arg)
    let combined = git(
        path,
        &[
            "rev-parse",
            "--abbrev-ref",
            "HEAD",
            "--git-common-dir",
            "--git-dir",
            "--show-toplevel",
        ],
    );
    let combined_answered = combined.is_some();
    let (branch, git_common_dir, git_dir, toplevel) = match combined {
        Some(output) => {
            let mut lines = output.lines();
            let b = lines.next().map(|s| s.to_string());
            let c = lines.next().map(|s| s.to_string());
            let d = lines.next().map(|s| s.to_string());
            let t = lines.next().map(|s| s.to_string());
            (b, c, d, t)
        }
        None => (None, None, None, None),
    };

    // The toplevel fallback, resolved once and reused below: an empty repo
    // (`--abbrev-ref HEAD` fails, `--show-toplevel` answers) must not pay
    // the spawn twice.
    let toplevel = match toplevel {
        Some(t) => Some(t),
        None => git(path, &["rev-parse", "--show-toplevel"]),
    };

    // Not a repo — or a filesystem too sick to answer one: every probe
    // below would fail the same way, so stop here. Before the 2026-12-12
    // CIFS freeze fix this resolver ran the health probes unconditionally,
    // so a pane sitting in a non-repo network mount cost four doomed git
    // spawns per TTL cycle — including the `git status --porcelain`
    // observed against a 500GB weights dir, forever. With the early
    // return the non-repo path costs exactly two rev-parse probes.
    if !combined_answered && toplevel.is_none() {
        return PaneGitInfo::default();
    }

    let is_worktree = match (&git_common_dir, &git_dir) {
        (Some(common), Some(dir)) => {
            let common_path = resolve_git_path(path, common);
            let dir_path = resolve_git_path(path, dir);
            common_path != dir_path
        }
        _ => false,
    };

    // --git-common-dir returns the .git dir of the main worktree;
    // its parent is the repo root, so worktrees share the same group key.
    let repo_root = git_common_dir
        .as_ref()
        .and_then(|common| {
            let abs = resolve_git_path(path, common);
            abs.parent().map(|p| p.to_string_lossy().to_string())
        })
        .or_else(|| toplevel.clone());

    // The pane's own checkout root, only meaningful for linked worktrees:
    // a main checkout leaves it None so "is_worktree" and "has a
    // worktree_root" stay equivalent.
    let worktree_root = if is_worktree { toplevel } else { None };

    // Working-tree health rendered on the agent row's branch line. Both
    // queries are local git (no network) and bounded by the shared
    // subprocess timeout; they run on the resolver worker thread,
    // TTL-gated like the branch probe.
    let dirty_count = git(path, &["status", "--porcelain"])
        .map(|output| {
            output
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count()
        })
        .unwrap_or(0);
    let ahead_behind = git(
        path,
        &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
    )
    .and_then(|output| {
        let parts: Vec<&str> = output.split_whitespace().collect();
        if parts.len() == 2 {
            Some((parts[0].parse().unwrap_or(0), parts[1].parse().unwrap_or(0)))
        } else {
            None
        }
    });

    PaneGitInfo {
        repo_root,
        branch,
        is_worktree,
        worktree_name: None,
        worktree_root,
        dirty_count,
        ahead_behind,
    }
}

/// Per-pane git metadata shared by both grouping modes: cache lookup by
/// the pane's grouping anchor, then hook-provided worktree overrides.
/// The cache is authoritative — a miss falls back to default info (no
/// git subprocess is ever spawned on the render thread here).
fn pane_git_info(
    pane: &crate::tmux::PaneInfo,
    git_info_cache: &std::collections::HashMap<String, PaneGitInfo>,
) -> PaneGitInfo {
    let mut git_info = git_info_cache
        .get(pane.grouping_anchor())
        .cloned()
        .unwrap_or_default();

    // Override with hook-provided worktree info (Claude Code
    // provides this; Codex does not, so the git-command base
    // remains as fallback).
    if !pane.worktree.name.is_empty() {
        git_info.worktree_name = Some(pane.worktree.name.clone());
        git_info.is_worktree = true;
    }
    if !pane.worktree.branch.is_empty() {
        git_info.branch = Some(pane.worktree.branch.clone());
        git_info.is_worktree = true;
    }
    git_info
}

/// The key under which a group's non-agent window panes are bucketed in
/// `AppState::other_windows` — mirroring how the active grouping mode
/// bucketed them: the repo root / grouping anchor in repo mode, the tmux
/// session name in session mode (where it equals the display name).
pub fn group_window_key(group_by: crate::state::GroupBy, group: &RepoGroup) -> String {
    match group_by {
        crate::state::GroupBy::Repo => repo_group_key(group),
        crate::state::GroupBy::Session => group.name.clone(),
    }
}

/// One row of a group's rendered list: either an agent pane or a
/// non-agent window pane.
#[derive(Debug, Clone, Copy)]
pub enum GroupRow<'a> {
    Agent(&'a (PaneInfo, PaneGitInfo)),
    Window(&'a OtherWindow),
}

impl<'a> GroupRow<'a> {
    /// `(tmux_session, window_index)` of the row's window — the same
    /// key [`ordered_group_rows`] sorts by, so consecutive rows sharing
    /// it belong to one window. The window header level
    /// (`@sidebar_session_windows` / `@sidebar_worktree_windows`) is
    /// emitted wherever this key changes. Takes `self` (Copy) so the
    /// returned name borrows the row's referent, not the `GroupRow`
    /// temporary.
    pub fn window_key(self) -> (&'a str, i64) {
        match self {
            GroupRow::Agent((pane, _)) => (pane.tmux_session.as_str(), pane.window_index),
            GroupRow::Window(w) => (w.session_name.as_str(), w.window_index),
        }
    }

    /// The row's window name (`#{window_name}`), for the window header
    /// line.
    pub fn window_name(self) -> &'a str {
        match self {
            GroupRow::Agent((pane, _)) => pane.window_name.as_str(),
            GroupRow::Window(w) => w.window_name.as_str(),
        }
    }
}

/// Interleave a group's agent panes and non-agent window rows in
/// session → window → pane order, so each window's processes sit next
/// to its agent instead of pooling below the whole group.
///
/// Both inputs must be in pane-encounter order within each window:
/// `RepoGroup::panes` is pushed in tmux line order and
/// [`group_other_windows_by_repo`] / [`group_other_windows_by_session`]
/// sort by (session, window index), which is stable, so pane order
/// inside a window survives. The stable sort by
/// `(session, window_index, agents_first)` then yields exactly:
/// windows in session-name order, then window-index order; within a
/// window the agent panes (in pane order) first, then the non-agent
/// rows (in pane order). Rows carrying no window position (unit-test
/// panes) keep their input order, agents before windows.
///
/// The rows borrow the referents (`'a`), not the holding vectors
/// (`'s`), so a [`GroupRowPlan`] can own the filtered vectors and the
/// row order together.
pub fn ordered_group_rows<'s, 'a>(
    panes: &'s [&'a (PaneInfo, PaneGitInfo)],
    windows: &'s [&'a OtherWindow],
) -> Vec<GroupRow<'a>> {
    let mut rows: Vec<GroupRow<'a>> = panes.iter().copied().map(GroupRow::Agent).collect();
    rows.extend(windows.iter().copied().map(GroupRow::Window));
    rows.sort_by_key(|row| match row {
        GroupRow::Agent((pane, _)) => (pane.tmux_session.as_str(), pane.window_index, 0u8),
        GroupRow::Window(w) => (w.session_name.as_str(), w.window_index, 1u8),
    });
    rows
}

/// One group's visibility decision — the single source of the
/// row-index contract between the two consumers that must agree exactly:
/// the cursor's target list (`AppState::rebuild_row_targets`) and the
/// render pass (`ui::panes::row_collector::collect`). The cursor index
/// is a position into the list the renderer draws, and `line_to_row`
/// maps screen lines back into that same coordinate space, so the four
/// rules — repo filter, fold, search (a group-name hit keeps the whole
/// group, otherwise each row's own fields decide), and the group's
/// window bucket under [`group_window_key`] when `show_windows` is on —
/// have to be applied identically, or the selection renders on one row
/// and activates another while clicks land on the pane above the
/// pointer, silently. Both sides carried their own lowering of this
/// query, and a change to one kept the other's tests green (audit
/// 2026-11-21 F-10).
#[derive(Debug)]
pub struct GroupRowPlan<'a> {
    /// The repo filter keeps the group at all (header and rows).
    pub passes_repo_filter: bool,
    /// The group is folded to its header row. The renderer still draws
    /// the header — with the fold badge summarizing the filtered rows —
    /// while the target list drops the group entirely.
    pub collapsed: bool,
    /// Agents surviving the search filter, in pane-encounter order.
    pub filtered_panes: Vec<&'a (PaneInfo, PaneGitInfo)>,
    /// The group's non-agent window rows surviving the search filter;
    /// empty while `show_windows` is off. The fold badge's window
    /// segment reads this directly.
    pub matched_windows: Vec<&'a OtherWindow>,
    /// The agreed row order: [`ordered_group_rows`] over the two vectors
    /// above. This is the coordinate space both consumers share.
    pub rows: Vec<GroupRow<'a>>,
}

/// Everything a [`GroupRowPlan`] needs beyond the group itself and the
/// row matchers — built once per pass by each consumer.
#[derive(Debug)]
pub struct RowPlanContext<'f> {
    pub repo_filter: &'f crate::state::RepoFilter,
    pub collapsed_groups: &'f std::collections::HashSet<String>,
    pub group_by: crate::state::GroupBy,
    pub show_windows: bool,
    pub all_windows: &'f IndexMap<String, Vec<OtherWindow>>,
}

/// Compute a [`GroupRowPlan`] for one group. The caller supplies the
/// group-name search hit and the per-row matchers — both consumers pass
/// the same lowered query through the `AppState::search_matches_*`
/// helpers — so this function stays free of search state.
pub fn plan_group_rows<'a, P, W>(
    group: &'a RepoGroup,
    ctx: &RowPlanContext<'a>,
    group_name_hit: bool,
    pane_matches: P,
    window_matches: W,
) -> GroupRowPlan<'a>
where
    P: Fn(&PaneInfo, &PaneGitInfo) -> bool,
    W: Fn(&OtherWindow) -> bool,
{
    let filtered_panes: Vec<_> = group
        .panes
        .iter()
        .filter(|(pane, git)| group_name_hit || pane_matches(pane, git))
        .collect();
    let matched_windows: Vec<_> = if ctx.show_windows {
        ctx.all_windows
            .get(&group_window_key(ctx.group_by, group))
            .map(|windows| {
                windows
                    .iter()
                    .filter(|window| group_name_hit || window_matches(window))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let rows = ordered_group_rows(&filtered_panes, &matched_windows);
    GroupRowPlan {
        passes_repo_filter: ctx.repo_filter.matches_group(&group.name),
        collapsed: ctx.collapsed_groups.contains(&group.name),
        filtered_panes,
        matched_windows,
        rows,
    }
}

/// Last path segment of `path`, or the whole path when it has no
/// separator. Also used by the spawn flow to name a window-row group
/// when no agent-pane group matches the row's repo key.
pub(crate) fn path_basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Display name for a repo group keyed by `group_key`: the plain
/// basename for main checkouts and non-git paths, and for a pane in a
/// linked worktree `⎇ <name>` — `<name>` from the hook when provided,
/// else the worktree directory's basename, with the repo basename
/// appended in parens when the name doesn't already carry it (Greg's
/// `<repo>-m<N>` worktrees stay short; `fix-auth` of repo `flapjack`
/// renders as `⎇ fix-auth (flapjack)`).
fn repo_group_display_name(group_key: &str, git_info: &PaneGitInfo) -> String {
    match &git_info.worktree_root {
        None => path_basename(group_key).to_string(),
        Some(root) => {
            let name = git_info
                .worktree_name
                .clone()
                .unwrap_or_else(|| path_basename(root).to_string());
            match git_info.repo_root.as_deref().map(path_basename) {
                Some(repo_base) if !name.starts_with(repo_base) => {
                    format!("{WORKTREE_MARK}{name} ({repo_base})")
                }
                _ => format!("{WORKTREE_MARK}{name}"),
            }
        }
    }
}

/// Case-insensitive sort key for group display names, with the worktree
/// marker stripped so `⎇`-titled worktree groups interleave alphabetically
/// next to their repo instead of clumping apart (U+2387 sorts above
/// letters).
fn display_sort_key(name: &str) -> String {
    name.strip_prefix(WORKTREE_MARK)
        .unwrap_or(name)
        .to_lowercase()
}

/// Group all panes across all sessions by repo. Each linked worktree is
/// its own group (keyed by the pane's own toplevel), while a repo's main
/// checkout groups by the main root. Returns groups sorted by display
/// name (case-insensitive, `⎇` marker excluded from the sort key), so
/// the order is stable regardless of which pane is encountered first.
///
/// Git metadata comes from `git_info`, the path→[`PaneGitInfo`] cache owned
/// by the background `git_info_poll_loop`. A path missing from the cache
/// (first tick of a new pane, before the worker has answered) falls back to
/// default info, which groups the pane under its raw directory name until
/// the next tick regroups it by repo root — no git subprocess is ever
/// spawned on the render thread here.
pub fn group_panes_by_repo(
    sessions: &[crate::tmux::SessionInfo],
    git_info_cache: &std::collections::HashMap<String, PaneGitInfo>,
) -> Vec<RepoGroup> {
    let mut groups: IndexMap<String, RepoGroup> = IndexMap::new();

    for session in sessions {
        for window in &session.windows {
            for pane in &window.panes {
                let git_info = pane_git_info(pane, git_info_cache);

                let group_key = git_info
                    .worktree_root
                    .clone()
                    .or(git_info.repo_root.clone())
                    .unwrap_or_else(|| pane.grouping_anchor().to_string());

                let display_name = repo_group_display_name(&group_key, &git_info);

                let has_focus = window.window_active && pane.pane_active;

                let group = groups.entry(group_key).or_insert_with(|| RepoGroup {
                    name: display_name,
                    has_focus: false,
                    panes: Vec::new(),
                });

                if has_focus {
                    group.has_focus = true;
                }

                group.panes.push((pane.clone(), git_info));
            }
        }
    }

    let mut result: Vec<RepoGroup> = groups.into_values().collect();
    result.sort_by_key(|a| display_sort_key(&a.name));
    result
}

/// Group all agent panes by tmux session name, one group per session,
/// sorted alphabetically (case-insensitive) like
/// [`group_panes_by_repo`]. Git metadata is still resolved per pane so
/// rows keep their branch labels; only the bucketing changes.
///
/// With `include_agentless` set, sessions hosting no agent panes get an
/// empty group too — that is the `w`-mode session-manager view, where
/// their plain windows render as non-agent rows. The agent-less session
/// names come from `other_panes` (the parse drops sessions without agent
/// panes from `sessions`); a session whose only pane is the sidebar still
/// yields no group entries and stays hidden. Without the flag, agent-less
/// sessions are dropped, matching the repo mode's agents-only behavior.
pub fn group_panes_by_session(
    sessions: &[crate::tmux::SessionInfo],
    other_panes: &[OtherPane],
    git_info_cache: &std::collections::HashMap<String, PaneGitInfo>,
    include_agentless: bool,
) -> Vec<RepoGroup> {
    let mut groups: IndexMap<String, RepoGroup> = IndexMap::new();

    for session in sessions {
        let mut group = RepoGroup {
            name: session.session_name.clone(),
            has_focus: false,
            panes: Vec::new(),
        };
        for window in &session.windows {
            for pane in &window.panes {
                if window.window_active && pane.pane_active {
                    group.has_focus = true;
                }
                group
                    .panes
                    .push((pane.clone(), pane_git_info(pane, git_info_cache)));
            }
        }
        if group.panes.is_empty() && !include_agentless {
            continue;
        }
        groups.insert(session.session_name.clone(), group);
    }

    if include_agentless {
        for pane in other_panes {
            let entry = groups
                .entry(pane.session_name.clone())
                .or_insert_with(|| RepoGroup {
                    name: pane.session_name.clone(),
                    has_focus: false,
                    panes: Vec::new(),
                });
            // Non-agent panes count for the group's focus highlight in
            // session mode: the session the user is working in lights up
            // even when they sit in a plain shell.
            if pane.window_active && pane.pane_active {
                entry.has_focus = true;
            }
        }
    }

    let mut result: Vec<RepoGroup> = groups.into_values().collect();
    result.sort_by_key(|a| a.name.to_lowercase());
    result
}

/// Resolve a possibly-relative git path to an absolute canonical path.
fn resolve_git_path(base: &str, git_path: &str) -> std::path::PathBuf {
    let p = if std::path::Path::new(git_path).is_absolute() {
        std::path::PathBuf::from(git_path)
    } else {
        std::path::PathBuf::from(base).join(git_path)
    };
    p.canonicalize().unwrap_or(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmux::PaneAttention;
    use std::collections::HashMap;
    use std::path::Path;

    #[test]
    fn resolve_git_info_returns_none_for_empty_path() {
        let info = resolve_pane_git_info("");
        assert!(info.branch.is_none());
        assert!(!info.is_worktree);
        assert!(info.repo_root.is_none());
    }

    #[test]
    fn resolve_git_info_for_real_repo() {
        // Smoke test against this checkout. Must hold in main checkouts
        // and worktrees alike: repo_root intentionally resolves to the
        // shared main-repo root, which differs from CARGO_MANIFEST_DIR
        // when this crate itself is built in a linked worktree. The
        // exact main-vs-worktree expectations live in the hermetic
        // fixture tests below.
        let info = resolve_pane_git_info(env!("CARGO_MANIFEST_DIR"));
        assert!(info.repo_root.is_some(), "should detect git repo");
        assert!(info.branch.is_some(), "should detect branch");
    }

    #[test]
    fn resolve_git_info_non_repo_skips_the_health_probes() {
        // Regression for the 2026-12-12 CIFS freeze report: a pane sitting
        // in a non-repo directory (a CIFS model-weights mount) cost four
        // git spawns per TTL cycle — the combined rev-parse, the toplevel
        // fallback, `git status --porcelain`, and `git rev-list` — because
        // the health probes ran unconditionally even after rev-parse had
        // already proved the path is not a repo. The doomed `git status`
        // against the weights dir was the visible symptom.
        let calls: std::cell::RefCell<Vec<Vec<String>>> = std::cell::RefCell::new(Vec::new());
        let info = resolve_pane_git_info_with("/mnt/nas/cache/models", |_, args| {
            calls
                .borrow_mut()
                .push(args.iter().map(|a| a.to_string()).collect());
            // Nothing answers: not a repo (or an unreachable filesystem).
            None
        });
        assert_eq!(
            info,
            PaneGitInfo::default(),
            "an unanswerable path carries no git info"
        );
        assert_eq!(
            calls.borrow().len(),
            2,
            "a non-repo path costs exactly two probes (the combined \
             rev-parse plus the --show-toplevel discriminator), got {calls:?}"
        );
        assert!(
            calls
                .borrow()
                .iter()
                .all(|call| call.first().map(String::as_str) == Some("rev-parse")),
            "no status/rev-list probe may run against a non-repo: {calls:?}"
        );
    }

    #[test]
    fn resolve_git_info_real_repo_still_probes_health() {
        // The early return must not starve real repos: with the combined
        // rev-parse answering, the dirty-count and ahead/behind probes
        // still run and populate the entry.
        let calls: std::cell::RefCell<Vec<Vec<String>>> = std::cell::RefCell::new(Vec::new());
        let info = resolve_pane_git_info_with("/repo", |_, args| {
            calls
                .borrow_mut()
                .push(args.iter().map(|a| a.to_string()).collect());
            match args.first().copied().unwrap_or("") {
                // branch, common-dir, git-dir, toplevel
                "rev-parse" => Some("main\n.git\n.git\n/repo\n".into()),
                "status" => Some(" M file.rs\n?? other\n".into()),
                "rev-list" => Some("2 1\n".into()),
                _ => None,
            }
        });
        assert_eq!(info.branch.as_deref(), Some("main"));
        assert_eq!(info.repo_root.as_deref(), Some("/repo"));
        assert!(!info.is_worktree);
        assert_eq!(info.dirty_count, 2);
        assert_eq!(info.ahead_behind, Some((2, 1)));
        let calls_seen = calls.borrow();
        let probes: Vec<&str> = calls_seen.iter().map(|c| c[0].as_str()).collect();
        assert!(
            probes.contains(&"status"),
            "status must still run: {probes:?}"
        );
        assert!(
            probes.contains(&"rev-list"),
            "rev-list must still run: {probes:?}"
        );
    }

    #[test]
    fn resolve_git_info_empty_repo_still_probes_health() {
        // A repo with no commits: `--abbrev-ref HEAD` fails, so the
        // combined rev-parse exits non-zero — but the toplevel
        // discriminator answers, so the path IS a repo and the health
        // probes must still run. The early return is for confirmed
        // non-repos only.
        let calls: std::cell::RefCell<Vec<Vec<String>>> = std::cell::RefCell::new(Vec::new());
        let info = resolve_pane_git_info_with("/empty-repo", |_, args| {
            calls
                .borrow_mut()
                .push(args.iter().map(|a| a.to_string()).collect());
            match args.first().copied().unwrap_or("") {
                // The 6-arg combined form fails; the 2-arg discriminator answers.
                // (No trailing newline: run_git trims it — the mock mirrors.)
                "rev-parse" if args.len() > 2 => None,
                "rev-parse" => Some("/empty-repo".into()),
                // status empty, rev-list: no HEAD — both fail like git.
                _ => None,
            }
        });
        assert_eq!(info.repo_root.as_deref(), Some("/empty-repo"));
        assert_eq!(info.branch, None);
        assert_eq!(info.dirty_count, 0);
        let calls_seen = calls.borrow();
        let probes: Vec<&str> = calls_seen.iter().map(|c| c[0].as_str()).collect();
        assert_eq!(
            probes.len(),
            4,
            "the full probe set runs for an empty repo: {probes:?}"
        );
    }

    #[test]
    fn worktree_and_main_share_same_repo_root() {
        // Linked worktrees must resolve to the main repo's root so panes
        // from both checkouts collapse into one group, while the main
        // checkout itself is not flagged as a worktree. Exercised on a
        // hermetic fixture because CARGO_MANIFEST_DIR is only a main
        // checkout in the primary clone — a worktree build would fail
        // the !is_worktree assertion.
        let (_tmp, main, worktree) = temp_repo_with_worktree();

        let main_info = resolve_pane_git_info(main.to_str().unwrap());
        assert!(
            !main_info.is_worktree,
            "main checkout should not be detected as worktree"
        );
        assert!(main_info.branch.is_some());
        let main_root =
            std::fs::canonicalize(main_info.repo_root.expect("main repo root")).unwrap();

        let wt_info = resolve_pane_git_info(worktree.to_str().unwrap());
        assert!(wt_info.is_worktree, "linked worktree must be detected");
        let wt_root =
            std::fs::canonicalize(wt_info.repo_root.expect("worktree repo root")).unwrap();

        assert_eq!(
            wt_root, main_root,
            "worktree and main must share the same repo root"
        );
    }

    #[test]
    fn linked_worktree_resolves_own_worktree_root() {
        // A linked worktree carries its own toplevel in `worktree_root`
        // while `repo_root` keeps pointing at the main checkout — the
        // split Task B2 keys worktree groups off.
        let (_tmp, main, worktree) = temp_repo_with_worktree();

        let info = resolve_pane_git_info(worktree.to_str().unwrap());
        assert!(info.is_worktree, "fixture must be a linked worktree");
        assert_eq!(
            std::fs::canonicalize(info.worktree_root.expect("worktree root")).unwrap(),
            std::fs::canonicalize(&worktree).unwrap(),
            "worktree_root must be the worktree's own toplevel"
        );
        assert_eq!(
            std::fs::canonicalize(info.repo_root.expect("main repo root")).unwrap(),
            std::fs::canonicalize(&main).unwrap(),
            "repo_root must stay the main checkout's root"
        );
    }

    #[test]
    fn main_checkout_has_no_worktree_root() {
        // `worktree_root` is populated only for non-main worktrees; a main
        // checkout keeps it None with `repo_root` unchanged.
        let (_tmp, main, _worktree) = temp_repo_with_worktree();

        let info = resolve_pane_git_info(main.to_str().unwrap());
        assert!(!info.is_worktree, "main checkout must not be flagged");
        assert!(
            info.worktree_root.is_none(),
            "main checkout must not get a worktree_root"
        );
        assert_eq!(
            std::fs::canonicalize(info.repo_root.expect("main repo root")).unwrap(),
            std::fs::canonicalize(&main).unwrap()
        );
    }

    /// Build a hermetic git fixture: a main repo with one commit plus a
    /// linked worktree, both inside one temp dir, with explicit names so
    /// tests can exercise the display-name rules (`<repo>`-prefixed
    /// worktree basenames vs unrelated ones). Returns
    /// `(temp_dir, main_repo_path, worktree_path)`; the temp dir cleans
    /// itself up on drop.
    fn temp_repo_with_named_worktree(
        repo_name: &str,
        worktree_name: &str,
    ) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        fn git_ok(dir: &Path, args: &[&str]) {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .expect("spawn git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        let tmp = tempfile::tempdir().expect("temp dir");
        let main = tmp.path().join(repo_name);
        let worktree = tmp.path().join(worktree_name);

        git_ok(tmp.path(), &["init", "-q", main.to_str().unwrap()]);
        git_ok(
            &main,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "--no-verify",
                "-m",
                "init",
            ],
        );
        git_ok(
            &main,
            &["worktree", "add", "-q", worktree.to_str().unwrap()],
        );

        (tmp, main, worktree)
    }

    /// The default fixture: repo `main-repo` with a linked worktree
    /// `linked-wt` (a basename unrelated to the repo).
    fn temp_repo_with_worktree() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        temp_repo_with_named_worktree("main-repo", "linked-wt")
    }

    // ─── resolve_git_path tests ─────────────────────────────────────

    #[test]
    fn resolve_git_path_absolute() {
        let result = resolve_git_path("/base", "/absolute/path");
        assert_eq!(result, std::path::PathBuf::from("/absolute/path"));
    }

    #[test]
    fn resolve_git_path_relative() {
        let result = resolve_git_path("/base/dir", "relative");
        assert_eq!(result, std::path::PathBuf::from("/base/dir/relative"));
    }

    // ─── group_panes_by_repo tests ──────────────────────────────────

    fn test_pane(id: &str, path: &str) -> PaneInfo {
        PaneInfo {
            pane_id: id.into(),
            pane_active: false,
            status: crate::tmux::PaneStatus::Running,
            attention: PaneAttention::None,
            agent: crate::tmux::AgentType::Claude,
            path: path.into(),
            launch_cwd: String::new(),
            current_command: String::new(),
            prompt: String::new(),
            prompt_is_response: false,
            started_at: None,
            wait_reason: String::new(),
            permission_mode: crate::tmux::PermissionMode::Default,
            subagents: vec![],
            pane_pid: None,
            worktree: crate::tmux::WorktreeMetadata::default(),
            session_id: None,
            session_name: String::new(),
            tmux_session: String::new(),
            window_index: 0,
            window_name: String::new(),
            sidebar_spawned: false,
            bg_shell_cmd: None,
            bg_shell_pid: None,
            pane_title: String::new(),
            flagged: false,
        }
    }

    fn test_window(panes: Vec<PaneInfo>, active: bool) -> crate::tmux::WindowInfo {
        crate::tmux::WindowInfo {
            window_id: "@0".into(),
            window_name: "test".into(),
            window_active: active,
            auto_rename: false,
            panes,
        }
    }

    fn test_session(windows: Vec<crate::tmux::WindowInfo>) -> crate::tmux::SessionInfo {
        crate::tmux::SessionInfo {
            session_name: "main".into(),
            windows,
        }
    }

    #[test]
    fn group_panes_empty_sessions() {
        let groups = group_panes_by_repo(&[], &HashMap::new());
        assert!(groups.is_empty());
    }

    /// Build a single hermetic git repo at `<tmp>/<name>` with one commit.
    fn temp_git_repo(tmp: &Path, name: &str) -> std::path::PathBuf {
        let repo = tmp.join(name);
        std::fs::create_dir_all(&repo).expect("mkdir repo");
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "init",
                "-q",
            ])
            .output()
            .expect("spawn git init");
        assert!(
            output.status.success(),
            "git init failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        repo
    }

    /// Build a git-info cache with freshly resolved entries for `paths`,
    /// mirroring what `git_info_poll_loop` would have delivered for them.
    fn cache_with(paths: &[&str]) -> HashMap<String, PaneGitInfo> {
        paths
            .iter()
            .map(|path| (path.to_string(), resolve_pane_git_info(path)))
            .collect()
    }

    #[test]
    fn group_panes_anchor_keeps_launch_repo_when_agent_moves() {
        // Regression for the live-cwd regroup bug: an agent launched in
        // repo A that cd-s into repo B mid-session must stay grouped under
        // A. The anchor (`@pane_launch_cwd`) wins over the live path.
        let tmp = tempfile::tempdir().expect("temp dir");
        let intel_eng = temp_git_repo(tmp.path(), "intel-eng");
        let wisy_cloud = temp_git_repo(tmp.path(), "wisy-cloud");

        let mut pane = test_pane("%1", wisy_cloud.to_str().unwrap());
        pane.launch_cwd = intel_eng.to_str().unwrap().to_string();

        let sessions = vec![test_session(vec![test_window(vec![pane], true)])];
        let groups = group_panes_by_repo(&sessions, &cache_with(&[intel_eng.to_str().unwrap()]));

        assert_eq!(
            groups.len(),
            1,
            "anchored pane must not spawn a second group"
        );
        assert_eq!(
            groups[0].name, "intel-eng",
            "group must stay at the launch repo, not the agent's live cwd"
        );
    }

    #[test]
    fn group_panes_without_anchor_uses_live_path() {
        // No anchor (hooks never fired): grouping behaves exactly as
        // before, keying off the live cwd.
        let tmp = tempfile::tempdir().expect("temp dir");
        let repo_a = temp_git_repo(tmp.path(), "repo-a");
        let repo_b = temp_git_repo(tmp.path(), "repo-b");

        let pane = test_pane("%1", repo_b.to_str().unwrap());

        let sessions = vec![test_session(vec![test_window(vec![pane], true)])];
        let groups = group_panes_by_repo(&sessions, &cache_with(&[repo_b.to_str().unwrap()]));

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "repo-b");
        assert_ne!(repo_a, repo_b, "sanity: fixtures are distinct repos");
    }

    #[test]
    fn group_panes_anchored_and_unanchored_same_repo_merge() {
        // A pane anchored at repo A and a pane still sitting in repo A
        // must collapse into one group.
        let tmp = tempfile::tempdir().expect("temp dir");
        let repo = temp_git_repo(tmp.path(), "shared");

        let mut anchored = test_pane("%1", "/somewhere/else");
        anchored.launch_cwd = repo.to_str().unwrap().to_string();
        let live = test_pane("%2", repo.to_str().unwrap());

        let sessions = vec![test_session(vec![test_window(vec![anchored, live], true)])];
        let groups = group_panes_by_repo(&sessions, &cache_with(&[repo.to_str().unwrap()]));

        assert_eq!(groups.len(), 1, "anchor resolves to the same repo root");
        assert_eq!(groups[0].panes.len(), 2);
    }

    #[test]
    fn group_panes_same_repo() {
        // Two panes in the same real repo should be grouped together
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        let pane1 = test_pane("%1", manifest_dir);
        let pane2 = test_pane("%2", manifest_dir);

        let sessions = vec![test_session(vec![test_window(vec![pane1, pane2], true)])];
        let groups = group_panes_by_repo(&sessions, &HashMap::new());

        assert_eq!(groups.len(), 1, "same repo path should produce one group");
        assert_eq!(groups[0].panes.len(), 2);
        assert_eq!(groups[0].panes[0].0.pane_id, "%1");
        assert_eq!(groups[0].panes[1].0.pane_id, "%2");
    }

    #[test]
    fn group_panes_non_git_path_uses_raw_path() {
        // A non-git path should use the raw path as the group key
        let pane = test_pane("%1", "/tmp/no-git-here");

        let sessions = vec![test_session(vec![test_window(vec![pane], true)])];
        let groups = group_panes_by_repo(&sessions, &HashMap::new());

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "no-git-here");
    }

    #[test]
    fn group_panes_display_name_is_basename() {
        // The group key is the repo root, so the display name is the
        // main repo's basename. A hermetic fixture keeps the expected
        // value stable: in a worktree checkout of this crate the
        // manifest-dir basename is not the repo-root basename.
        let (_tmp, main, _worktree) = temp_repo_with_worktree();
        let pane = test_pane("%1", main.to_str().unwrap());

        let mut cache = HashMap::new();
        cache.insert(
            main.to_str().unwrap().to_string(),
            resolve_pane_git_info(main.to_str().unwrap()),
        );
        let sessions = vec![test_session(vec![test_window(vec![pane], true)])];
        let groups = group_panes_by_repo(&sessions, &cache);

        assert_eq!(groups.len(), 1);
        let expected_name = main.file_name().unwrap().to_string_lossy();
        assert_eq!(
            groups[0].name, expected_name,
            "display name should be repo basename"
        );
    }

    #[test]
    fn group_panes_worktree_splits_from_main_repo_with_glyph_title() {
        // Worktree-aware grouping: a pane in the main checkout and a pane
        // in a linked worktree of the same repo land in two distinct
        // groups; the worktree group is titled with the branch glyph while
        // the main group keeps the plain repo basename.
        let (_tmp, main, worktree) = temp_repo_with_worktree();

        let sessions = vec![test_session(vec![test_window(
            vec![
                test_pane("%1", main.to_str().unwrap()),
                test_pane("%2", worktree.to_str().unwrap()),
            ],
            true,
        )])];
        let groups = group_panes_by_repo(
            &sessions,
            &cache_with(&[main.to_str().unwrap(), worktree.to_str().unwrap()]),
        );

        assert_eq!(groups.len(), 2, "worktree must split from its main repo");
        let main_group = groups
            .iter()
            .find(|g| g.name == "main-repo")
            .expect("main checkout keeps the plain repo basename");
        let wt_group = groups
            .iter()
            .find(|g| g.name.starts_with(WORKTREE_MARK))
            .expect("worktree group is glyph-marked");
        assert_eq!(main_group.panes[0].0.pane_id, "%1");
        assert_eq!(wt_group.panes[0].0.pane_id, "%2");
    }

    #[test]
    fn group_panes_worktree_title_stays_short_when_repo_prefixed() {
        // Greg's <repo>-m<N> convention: the worktree basename already
        // carries the repo, so the title stays `⎇ <basename>` with no
        // parenthesized repo.
        let (_tmp, _main, worktree) = temp_repo_with_named_worktree("tzcalc", "tzcalc-m10");

        let sessions = vec![test_session(vec![test_window(
            vec![test_pane("%1", worktree.to_str().unwrap())],
            true,
        )])];
        let groups = group_panes_by_repo(&sessions, &cache_with(&[worktree.to_str().unwrap()]));

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "⎇ tzcalc-m10");
    }

    #[test]
    fn group_panes_worktree_title_appends_unrelated_repo_name() {
        // A worktree directory named independently of the repo keeps the
        // repo association visible: `⎇ <name> (<repo basename>)`.
        let (_tmp, _main, worktree) = temp_repo_with_named_worktree("flapjack", "fix-auth");

        let sessions = vec![test_session(vec![test_window(
            vec![test_pane("%1", worktree.to_str().unwrap())],
            true,
        )])];
        let groups = group_panes_by_repo(&sessions, &cache_with(&[worktree.to_str().unwrap()]));

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "⎇ fix-auth (flapjack)");
    }

    #[test]
    fn group_panes_worktree_title_prefers_hook_provided_name() {
        // Hook-provided worktree names win over the directory basename and
        // get the repo parenthetical when unrelated to the repo.
        let (_tmp, _main, worktree) = temp_repo_with_worktree();
        let mut pane = test_pane("%1", worktree.to_str().unwrap());
        pane.worktree.name = "custom-name".into();

        let sessions = vec![test_session(vec![test_window(vec![pane], true)])];
        let groups = group_panes_by_repo(&sessions, &cache_with(&[worktree.to_str().unwrap()]));

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "⎇ custom-name (main-repo)");
    }

    #[test]
    fn group_panes_sort_strips_worktree_glyph_so_worktrees_interleave() {
        // `⎇`-titled groups sort by the name after the glyph: `aaa-m1`
        // lands between `aaa` and `mmm` instead of clumping apart (U+2387
        // sorts above letters).
        let (tmp, main, worktree) = temp_repo_with_named_worktree("aaa", "aaa-m1");
        let plain = tmp.path().join("mmm");
        std::fs::create_dir_all(&plain).expect("mkdir plain dir");

        let sessions = vec![test_session(vec![test_window(
            vec![
                test_pane("%1", main.to_str().unwrap()),
                test_pane("%2", worktree.to_str().unwrap()),
                test_pane("%3", plain.to_str().unwrap()),
            ],
            true,
        )])];
        let groups = group_panes_by_repo(
            &sessions,
            &cache_with(&[main.to_str().unwrap(), worktree.to_str().unwrap()]),
        );

        let names: Vec<&str> = groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, vec!["aaa", "⎇ aaa-m1", "mmm"]);
    }

    #[test]
    fn group_panes_uses_cached_git_info_without_resolving() {
        // The cache is authoritative: a hit is consumed as-is (branch
        // surfaced on the pane), a miss falls back to default info and
        // groups by the raw path instead of spawning git.
        let pane = test_pane("%1", "/tmp/whatever");

        let mut cache = HashMap::new();
        cache.insert(
            "/tmp/whatever".to_string(),
            PaneGitInfo {
                repo_root: Some("/repos/shared".into()),
                branch: Some("cached-branch".into()),
                is_worktree: false,
                worktree_name: None,
                ..Default::default()
            },
        );
        let sessions = vec![test_session(vec![test_window(vec![pane], true)])];
        let groups = group_panes_by_repo(&sessions, &cache);

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "shared");
        assert_eq!(groups[0].panes[0].1.branch, Some("cached-branch".into()));
    }

    #[test]
    fn group_panes_has_focus_from_active_window_and_pane() {
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        let mut pane = test_pane("%1", manifest_dir);
        pane.pane_active = true;

        let sessions = vec![test_session(vec![test_window(vec![pane], true)])];
        let groups = group_panes_by_repo(&sessions, &HashMap::new());

        assert!(
            groups[0].has_focus,
            "active pane in active window should set has_focus"
        );
    }

    #[test]
    fn group_panes_no_focus_when_window_inactive() {
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        let mut pane = test_pane("%1", manifest_dir);
        pane.pane_active = true;

        let sessions = vec![test_session(vec![test_window(vec![pane], false)])]; // window_active=false
        let groups = group_panes_by_repo(&sessions, &HashMap::new());

        assert!(
            !groups[0].has_focus,
            "active pane in inactive window should not set has_focus"
        );
    }

    #[test]
    fn group_panes_empty_path_pane() {
        let pane = test_pane("%1", "");

        let sessions = vec![test_session(vec![test_window(vec![pane], true)])];
        let groups = group_panes_by_repo(&sessions, &HashMap::new());

        // Empty path pane should still be grouped (by empty key)
        assert_eq!(groups.len(), 1);
    }

    #[test]
    fn group_panes_multiple_sessions() {
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        let pane1 = test_pane("%1", manifest_dir);
        let pane2 = test_pane("%2", "/tmp/other-project");

        let sessions = vec![
            test_session(vec![test_window(vec![pane1], true)]),
            crate::tmux::SessionInfo {
                session_name: "other".into(),
                windows: vec![test_window(vec![pane2], false)],
            },
        ];
        let groups = group_panes_by_repo(&sessions, &HashMap::new());

        assert_eq!(
            groups.len(),
            2,
            "different repos across sessions should produce separate groups"
        );
    }

    #[test]
    fn group_panes_same_repo_across_sessions_merge_into_one_group() {
        // Regression for the `state.sessions` field removal: panes that
        // live in different tmux sessions but share the same repo path
        // must still collapse into a single `RepoGroup`. This is what
        // makes the sidebar usable across multi-session workflows.
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        let pane_session_a = test_pane("%1", manifest_dir);
        let pane_session_b = test_pane("%2", manifest_dir);

        let sessions = vec![
            crate::tmux::SessionInfo {
                session_name: "alpha".into(),
                windows: vec![test_window(vec![pane_session_a], true)],
            },
            crate::tmux::SessionInfo {
                session_name: "beta".into(),
                windows: vec![test_window(vec![pane_session_b], false)],
            },
        ];
        let groups = group_panes_by_repo(&sessions, &HashMap::new());

        assert_eq!(
            groups.len(),
            1,
            "panes in the same repo across sessions must merge into one group"
        );
        assert_eq!(groups[0].panes.len(), 2);
        let pane_ids: Vec<&str> = groups[0]
            .panes
            .iter()
            .map(|(p, _)| p.pane_id.as_str())
            .collect();
        assert!(pane_ids.contains(&"%1"));
        assert!(pane_ids.contains(&"%2"));
    }

    #[test]
    fn group_panes_sorted_by_name_case_insensitive() {
        // Groups should be sorted alphabetically regardless of encounter order
        let pane1 = test_pane("%1", "/tmp/zzz");
        let pane2 = test_pane("%2", "/tmp/Aaa");
        let pane3 = test_pane("%3", "/tmp/mmm");
        let pane4 = test_pane("%4", "/tmp/zzz");

        let sessions = vec![test_session(vec![test_window(
            vec![pane1, pane2, pane3, pane4],
            true,
        )])];
        let groups = group_panes_by_repo(&sessions, &HashMap::new());

        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].name, "Aaa");
        assert_eq!(groups[1].name, "mmm");
        assert_eq!(groups[2].name, "zzz");
        assert_eq!(groups[2].panes.len(), 2, "zzz should have 2 panes");
    }

    // ─── group_panes_by_session ─────────────────────────────────────

    fn named_session(
        name: &str,
        windows: Vec<crate::tmux::WindowInfo>,
    ) -> crate::tmux::SessionInfo {
        crate::tmux::SessionInfo {
            session_name: name.into(),
            windows,
        }
    }

    #[test]
    fn group_panes_by_session_buckets_by_tmux_session_name() {
        // The bucket key is the tmux session name only — the agent's own
        // session title (Claude /rename etc.) must not leak into it.
        let mut pane = test_pane("%1", "/tmp/a");
        pane.session_name = "fix-csv-aliases".into();

        let sessions = vec![
            named_session("alpha", vec![test_window(vec![pane], true)]),
            named_session(
                "beta",
                vec![test_window(vec![test_pane("%2", "/tmp/b")], false)],
            ),
        ];
        let groups = group_panes_by_session(&sessions, &[], &HashMap::new(), false);

        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, "alpha");
        assert_eq!(groups[1].name, "beta");
        assert_eq!(
            group_window_key(crate::state::GroupBy::Session, &groups[1]),
            "beta",
            "session mode keys the window section by the group's session name"
        );
    }

    #[test]
    fn group_panes_by_session_keeps_same_repo_sessions_separate() {
        // Repo mode merges same-repo panes across sessions; session mode
        // must not — the tmux session is the bucket.
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        let sessions = vec![
            named_session(
                "alpha",
                vec![test_window(vec![test_pane("%1", manifest_dir)], true)],
            ),
            named_session(
                "beta",
                vec![test_window(vec![test_pane("%2", manifest_dir)], false)],
            ),
        ];
        let groups = group_panes_by_session(&sessions, &[], &HashMap::new(), false);

        assert_eq!(groups.len(), 2, "session mode does not merge by repo");
        assert!(groups.iter().all(|g| g.panes.len() == 1));
    }

    #[test]
    fn group_panes_by_session_agentless_sessions_follow_include_flag() {
        // The parse drops sessions without agent panes from `sessions`,
        // so agent-less sessions are only visible through their non-agent
        // panes. `include_agentless` (the w-mode session-manager view)
        // turns them into empty groups; the default drops them.
        let sessions = vec![named_session(
            "alpha",
            vec![test_window(vec![test_pane("%1", "/tmp/a")], true)],
        )];
        let agentless_shell = other_pane("@5", "%5", "/repo", "zsh", true); // session "main"

        let without = group_panes_by_session(
            &sessions,
            std::slice::from_ref(&agentless_shell),
            &HashMap::new(),
            false,
        );
        assert_eq!(
            without.len(),
            1,
            "w off keeps agent-less sessions out of the list"
        );

        let with = group_panes_by_session(
            &sessions,
            std::slice::from_ref(&agentless_shell),
            &HashMap::new(),
            true,
        );
        assert_eq!(with.len(), 2, "w on adds the agent-less session");
        let solo = with.iter().find(|g| g.name == "main").unwrap();
        assert!(solo.panes.is_empty(), "the agent-less group has no agents");
    }

    #[test]
    fn group_panes_by_session_focus_from_agent_and_window_panes() {
        let mut pane = test_pane("%1", "/tmp/a");
        pane.pane_active = true;
        let sessions = vec![named_session("alpha", vec![test_window(vec![pane], true)])];
        let mut shell = other_pane("@9", "%9", "/repo", "zsh", true);
        shell.session_name = "solo".into();
        shell.window_active = true;

        let groups = group_panes_by_session(&sessions, &[shell], &HashMap::new(), true);

        assert!(
            groups.iter().find(|g| g.name == "alpha").unwrap().has_focus,
            "an active agent pane marks its session focused"
        );
        assert!(
            groups.iter().find(|g| g.name == "solo").unwrap().has_focus,
            "an active non-agent pane marks its session focused too"
        );
    }

    #[test]
    fn group_panes_by_session_keeps_git_info_for_row_labels() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let repo = temp_git_repo(tmp.path(), "intel-eng");
        let pane = test_pane("%1", repo.to_str().unwrap());

        let sessions = vec![named_session("alpha", vec![test_window(vec![pane], true)])];
        let groups = group_panes_by_session(
            &sessions,
            &[],
            &cache_with(&[repo.to_str().unwrap()]),
            false,
        );

        // repo_root is canonicalized on resolve, so on macOS the tempdir's
        // /var/folders prefix reads back as /private/var/folders.
        let expected = std::fs::canonicalize(&repo).unwrap();
        assert_eq!(groups[0].name, "alpha");
        assert_eq!(
            groups[0].panes[0].1.repo_root.as_deref(),
            Some(expected.to_str().unwrap()),
            "branch labels still resolve; only the bucketing changes"
        );
    }

    // ─── group_other_windows_by_repo ────────────────────────────────

    fn other_pane(
        window_id: &str,
        pane_id: &str,
        path: &str,
        command: &str,
        pane_active: bool,
    ) -> OtherPane {
        OtherPane {
            session_name: "main".into(),
            session_attached: true,
            window_id: window_id.into(),
            window_index: 0,
            window_name: "win".into(),
            window_active: false,
            pane_id: pane_id.into(),
            pane_active,
            attention: crate::tmux::PaneAttention::None,
            path: path.into(),
            command: command.into(),
            command_args: None,
            pane_pid: None,
            status: crate::tmux::classify_window_status(command),
            last_cmd: None,
            last_exit: None,
            pane_title: String::new(),
            flagged: false,
        }
    }

    fn cache_with_repo(path: &str, root: &str) -> HashMap<String, PaneGitInfo> {
        let mut cache = HashMap::new();
        cache.insert(
            path.to_string(),
            PaneGitInfo {
                repo_root: Some(root.into()),
                ..Default::default()
            },
        );
        cache
    }

    #[test]
    fn group_other_windows_buckets_by_repo_and_includes_agent_window_siblings() {
        let shell = other_pane("@5", "%5", "/repo", "zsh", true);
        let agent_sibling = other_pane("@6", "%6", "/repo", "zsh", true);
        let cache = cache_with_repo("/repo", "/repo");
        // @6 also hosts an agent pane, but an agent row represents the
        // agent, not its window: the side-by-side shell split keeps its
        // own row so its command and ports stay visible. Agent panes
        // themselves are excluded upstream at parse time, never here.

        let grouped = group_other_windows_by_repo(&[shell, agent_sibling], &cache);

        let windows = grouped.get("/repo").expect("repo bucket");
        assert_eq!(windows.len(), 2, "both non-agent panes get a row");
        assert!(windows.iter().any(|w| w.window_id == "@5"));
        assert!(windows.iter().any(|w| w.window_id == "@6"));
    }

    #[test]
    fn group_other_windows_emits_one_row_per_pane() {
        // Every pane of a non-agent window gets its own row, so two
        // programs running in two splits are tracked independently.
        let inactive = other_pane("@5", "%5", "/repo", "zsh", false);
        let active = other_pane("@5", "%6", "/repo", "cargo", true);
        let cache = cache_with_repo("/repo", "/repo");

        let grouped = group_other_windows_by_repo(&[inactive, active], &cache);

        let windows = grouped.get("/repo").expect("repo bucket");
        assert_eq!(
            windows.len(),
            2,
            "one row per pane, not one representative per window"
        );
        let active_row = windows
            .iter()
            .find(|w| w.pane_id == "%6")
            .expect("active pane row");
        assert!(active_row.pane_active);
        assert_eq!(active_row.command, "cargo");
        assert_eq!(active_row.status, WindowStatus::Task);
        assert!(windows.iter().any(|w| w.pane_id == "%5"));
    }

    #[test]
    fn group_other_windows_dedups_grouped_session_lines() {
        // Grouped sessions can emit the same pane line twice; the pane id
        // must be deduped so one pane never renders two rows.
        let pane = other_pane("@5", "%5", "/repo", "zsh", true);
        let cache = cache_with_repo("/repo", "/repo");

        let grouped = group_other_windows_by_repo(&[pane.clone(), pane], &cache);

        assert_eq!(grouped.get("/repo").expect("repo bucket").len(), 1);
    }

    #[test]
    fn group_other_windows_carries_flag_to_window_row() {
        // The `f`-key pin lives on the pane option; the grouped
        // `OtherWindow` row must inherit it so the orange marker can
        // render on non-agent rows too.
        let mut flagged = other_pane("@5", "%5", "/repo", "zsh", true);
        flagged.flagged = true;

        let grouped = group_other_windows_by_repo(&[flagged], &HashMap::new());

        let row = &grouped.get("/repo").expect("repo bucket")[0];
        assert!(row.flagged);
    }

    #[test]
    fn group_other_windows_sorts_by_session_then_window() {
        // Rows order by (session, window index) so the sidebar mirrors
        // the tmux window order; status is no longer a sort key and the
        // stable sort keeps pane-encounter order inside a window.
        let mut later_idle = other_pane("@2", "%1", "/repo", "zsh", true); // session "main", index 1
        later_idle.window_index = 1;
        let earlier_task = other_pane("@1", "%2", "/repo", "cargo", true); // session "main", index 0
        let mut other_session = other_pane("@3", "%3", "/repo", "cargo", true);
        other_session.session_name = "alpha".into();

        let cache = cache_with_repo("/repo", "/repo");
        let grouped =
            group_other_windows_by_repo(&[later_idle, earlier_task, other_session], &cache);

        let windows = grouped.get("/repo").expect("repo bucket");
        assert_eq!(windows.len(), 3);
        // "alpha" sorts before "main" even though its window index is higher.
        assert_eq!(windows[0].session_name, "alpha");
        assert_eq!(windows[1].window_index, 0);
        assert_eq!(windows[2].window_index, 1);
    }

    #[test]
    fn group_other_windows_split_main_and_worktree_buckets() {
        // A worktree's dev-server panes bucket into the worktree's own
        // root, not the shared main repo root, so they land in the
        // worktree's group next to its agent.
        let (_tmp, main, worktree) = temp_repo_with_worktree();
        let main_shell = other_pane("@1", "%1", main.to_str().unwrap(), "zsh", true);
        let wt_shell = other_pane("@2", "%2", worktree.to_str().unwrap(), "zsh", true);

        let grouped = group_other_windows_by_repo(
            &[main_shell, wt_shell],
            &cache_with(&[main.to_str().unwrap(), worktree.to_str().unwrap()]),
        );

        let wt_key = resolve_pane_git_info(worktree.to_str().unwrap())
            .worktree_root
            .expect("fixture worktree root");
        assert_eq!(
            grouped.len(),
            2,
            "main and worktree must not share a bucket"
        );
        assert!(
            grouped.contains_key(&wt_key),
            "worktree shell buckets by its own root, not the main repo root"
        );
    }

    // ─── ordered_group_rows ─────────────────────────────────────────

    fn agent_pane(id: &str, session: &str, window_index: i64) -> (PaneInfo, PaneGitInfo) {
        let mut pane = test_pane(id, "/repo");
        pane.tmux_session = session.into();
        pane.window_index = window_index;
        (pane, PaneGitInfo::default())
    }

    fn other_window(pane_id: &str, session: &str, window_index: i64) -> OtherWindow {
        OtherWindow {
            window_id: format!("@{pane_id}"),
            window_index,
            window_name: "win".into(),
            window_active: false,
            session_name: session.into(),
            session_attached: true,
            attention: crate::tmux::PaneAttention::None,
            pane_id: pane_id.into(),
            pane_active: true,
            pane_pid: None,
            command: "cargo".into(),
            command_args: None,
            path: "/repo".into(),
            git_info: PaneGitInfo::default(),
            status: WindowStatus::Task,
            pane_title: String::new(),
            flagged: false,
        }
    }

    fn row_ids<'a>(rows: &[GroupRow<'a>]) -> Vec<&'a str> {
        rows.iter()
            .map(|row| match row {
                GroupRow::Agent((pane, _)) => pane.pane_id.as_str(),
                GroupRow::Window(w) => w.pane_id.as_str(),
            })
            .collect()
    }

    #[test]
    fn ordered_group_rows_interleaves_agents_before_their_window_panes() {
        // The w-mode view: an agent plus two sibling server panes in one
        // window, then a second agent in the next window. The list must
        // read (agent, server1, server2, agent2), not (agent, agent2,
        // server1, server2).
        let panes = [agent_pane("%1", "main", 0), agent_pane("%2", "main", 1)];
        let windows = [
            other_window("%10", "main", 0),
            other_window("%11", "main", 0),
            other_window("%12", "main", 1),
        ];
        let pane_refs: Vec<_> = panes.iter().collect();
        let window_refs: Vec<_> = windows.iter().collect();

        let rows = ordered_group_rows(&pane_refs, &window_refs);
        assert_eq!(row_ids(&rows), vec!["%1", "%10", "%11", "%2", "%12"]);
    }

    #[test]
    fn ordered_group_rows_orders_windows_by_session_then_index() {
        // A process-only window keeps its slot in the window order even
        // though it contributes no agent row, and within a session
        // windows order by index: beta's window 1 precedes its window 5.
        let panes = [agent_pane("%1", "beta", 5), agent_pane("%2", "alpha", 0)];
        let windows = [
            other_window("%10", "beta", 1),
            other_window("%11", "alpha", 0),
        ];
        let pane_refs: Vec<_> = panes.iter().collect();
        let window_refs: Vec<_> = windows.iter().collect();

        let rows = ordered_group_rows(&pane_refs, &window_refs);
        assert_eq!(row_ids(&rows), vec!["%2", "%11", "%10", "%1"]);
    }

    #[test]
    fn plan_group_rows_keeps_the_whole_group_on_a_name_hit() {
        // Audit 2026-11-21 F-10: the four rules of the row-index
        // contract live here, once. A group-name hit keeps every row
        // regardless of the per-row matchers.
        let group = RepoGroup {
            name: "backend".into(),
            has_focus: false,
            panes: vec![
                agent_pane("%1", "backend", 0),
                agent_pane("%2", "backend", 1),
            ],
        };
        let filter = crate::state::RepoFilter::All;
        let collapsed = std::collections::HashSet::new();
        let windows: IndexMap<String, Vec<OtherWindow>> = IndexMap::new();

        let plan = plan_group_rows(
            &group,
            &RowPlanContext {
                repo_filter: &filter,
                collapsed_groups: &collapsed,
                group_by: crate::state::GroupBy::Session,
                show_windows: false,
                all_windows: &windows,
            },
            true,
            |_, _| false,
            |_| false,
        );
        assert!(plan.passes_repo_filter);
        assert!(!plan.collapsed);
        assert_eq!(row_ids(&plan.rows), vec!["%1", "%2"]);
    }

    #[test]
    fn plan_group_rows_filters_rows_buckets_windows_and_flags_the_fold() {
        // A group-name miss falls back to each row's own fields; the
        // window set comes from the group's `group_window_key` bucket
        // under `show_windows`; the fold flag is part of the plan so
        // both consumers read the same answer.
        let group = RepoGroup {
            name: "backend".into(),
            has_focus: false,
            panes: vec![
                agent_pane("%1", "backend", 0),
                agent_pane("%2", "backend", 1),
            ],
        };
        let mut windows: IndexMap<String, Vec<OtherWindow>> = IndexMap::new();
        windows.insert("backend".into(), vec![other_window("%10", "backend", 0)]);
        let filter = crate::state::RepoFilter::All;
        let mut collapsed = std::collections::HashSet::new();
        collapsed.insert("backend".to_string());

        let plan = plan_group_rows(
            &group,
            &RowPlanContext {
                repo_filter: &filter,
                collapsed_groups: &collapsed,
                group_by: crate::state::GroupBy::Session,
                show_windows: true,
                all_windows: &windows,
            },
            false,
            |pane, _| pane.pane_id == "%2",
            |_| true,
        );
        assert!(plan.collapsed);
        assert_eq!(plan.filtered_panes.len(), 1);
        // The agreed order: window 0 (the non-agent row) before
        // window 1's surviving agent.
        assert_eq!(row_ids(&plan.rows), vec!["%10", "%2"]);
    }

    #[test]
    fn plan_group_rows_respects_show_windows_off_and_the_repo_filter() {
        let group = RepoGroup {
            name: "backend".into(),
            has_focus: false,
            panes: vec![agent_pane("%1", "backend", 0)],
        };
        let mut windows: IndexMap<String, Vec<OtherWindow>> = IndexMap::new();
        windows.insert("backend".into(), vec![other_window("%10", "backend", 0)]);
        let filter = crate::state::RepoFilter::Repo("other".into());
        let collapsed = std::collections::HashSet::new();

        let plan = plan_group_rows(
            &group,
            &RowPlanContext {
                repo_filter: &filter,
                collapsed_groups: &collapsed,
                group_by: crate::state::GroupBy::Session,
                show_windows: false,
                all_windows: &windows,
            },
            false,
            |_, _| true,
            |_| true,
        );
        assert!(
            !plan.passes_repo_filter,
            "a repo filter naming another group drops it wholesale"
        );
        assert!(
            plan.matched_windows.is_empty(),
            "no window rows while show_windows is off"
        );
    }

    #[test]
    fn ordered_group_rows_without_window_position_keeps_input_order() {
        // Unit-test panes carry no window position; all rows share the
        // empty key, so the stable sort preserves input order — agents
        // first, then windows.
        let panes = [agent_pane("%1", "", 0), agent_pane("%2", "", 0)];
        let windows = [other_window("%10", "", 0)];
        let pane_refs: Vec<_> = panes.iter().collect();
        let window_refs: Vec<_> = windows.iter().collect();

        let rows = ordered_group_rows(&pane_refs, &window_refs);
        assert_eq!(row_ids(&rows), vec!["%1", "%2", "%10"]);
    }

    #[test]
    fn group_row_window_key_and_name_agree_across_both_row_kinds() {
        // The session-mode window header is emitted wherever
        // `window_key` changes, so an agent row and the `OtherWindow`
        // rows of the same window must report the same key — and the
        // header must be able to take the window name from either kind.
        let mut panes = [agent_pane("%1", "main", 3)];
        panes[0].0.window_name = "api".into();
        let windows = [other_window("%10", "main", 3)];
        let pane_refs: Vec<_> = panes.iter().collect();
        let window_refs: Vec<_> = windows.iter().collect();

        let rows = ordered_group_rows(&pane_refs, &window_refs);
        let keys: Vec<(&str, i64)> = rows.iter().map(|row| row.window_key()).collect();
        assert_eq!(keys, vec![("main", 3), ("main", 3)]);
        assert_eq!(rows[0].window_name(), "api", "agent rows read PaneInfo");
        assert_eq!(rows[1].window_name(), "win", "window rows read OtherWindow");
    }

    #[test]
    fn group_other_windows_non_git_path_keys_by_raw_path() {
        let shell = other_pane("@5", "%5", "/tmp/no-git", "zsh", true);

        let grouped = group_other_windows_by_repo(&[shell], &HashMap::new());

        assert!(grouped.contains_key("/tmp/no-git"));
    }

    // ─── group_other_windows_by_session ─────────────────────────────

    #[test]
    fn group_other_windows_by_session_buckets_by_tmux_session() {
        let mut alpha = other_pane("@5", "%5", "/repo", "zsh", true);
        alpha.session_name = "alpha".into();
        let mut beta = other_pane("@6", "%6", "/repo", "cargo", true);
        beta.session_name = "beta".into();

        let grouped = group_other_windows_by_session(&[alpha, beta], &HashMap::new());

        assert_eq!(grouped.get("alpha").expect("alpha bucket").len(), 1);
        let beta_windows = grouped.get("beta").expect("beta bucket");
        assert_eq!(beta_windows.len(), 1);
        assert_eq!(beta_windows[0].command, "cargo");
    }

    #[test]
    fn group_other_windows_by_session_dedups_grouped_session_lines() {
        let mut pane = other_pane("@5", "%5", "/repo", "zsh", true);
        pane.session_name = "alpha".into();

        let grouped = group_other_windows_by_session(&[pane.clone(), pane], &HashMap::new());

        assert_eq!(grouped.get("alpha").expect("alpha bucket").len(), 1);
    }

    #[test]
    fn repo_group_key_prefers_repo_root_then_anchor() {
        let mut cache = HashMap::new();
        cache.insert(
            "/work/dir".to_string(),
            PaneGitInfo {
                repo_root: Some("/repos/shared".into()),
                ..Default::default()
            },
        );
        let sessions = vec![test_session(vec![test_window(
            vec![test_pane("%1", "/work/dir")],
            true,
        )])];
        let groups = group_panes_by_repo(&sessions, &cache);
        assert_eq!(repo_group_key(&groups[0]), "/repos/shared");

        let sessions = vec![test_session(vec![test_window(
            vec![test_pane("%1", "/tmp/plain")],
            true,
        )])];
        let groups = group_panes_by_repo(&sessions, &HashMap::new());
        assert_eq!(repo_group_key(&groups[0]), "/tmp/plain");

        // Worktree-aware mirror: a pane whose git info resolved a
        // worktree root keys by that root, not the shared main repo root.
        let mut cache = HashMap::new();
        cache.insert(
            "/work/dir".to_string(),
            PaneGitInfo {
                repo_root: Some("/repos/shared".into()),
                worktree_root: Some("/repos/shared-wt".into()),
                is_worktree: true,
                ..Default::default()
            },
        );
        let sessions = vec![test_session(vec![test_window(
            vec![test_pane("%1", "/work/dir")],
            true,
        )])];
        let groups = group_panes_by_repo(&sessions, &cache);
        assert_eq!(
            repo_group_key(&groups[0]),
            "/repos/shared-wt",
            "worktree groups key by the worktree root"
        );
    }
}
