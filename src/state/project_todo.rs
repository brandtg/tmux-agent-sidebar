//! State for the project TODO section: the checklist file the focused
//! project keeps at its repo root (`todos.txt`, `TODO.md`, …), rendered
//! as a flat list stacked above the manual TODO panel.
//!
//! The file belongs to the project, not to the sidebar: agents and
//! editors write it too. There is no in-memory mutation path — every
//! toggle re-reads the file, verifies the line has not moved, and flips
//! the marker in place (see [`crate::project_todo`]). Change detection
//! rides the refresh tick with one `stat`, like the manual panel.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use super::{AppState, Focus};
use crate::project_todo::ProjectTodoItem;

/// Minimum gap between checklist-discovery scans of a project that has no
/// checklist yet. Discovery is a `read_dir` of the project root plus a
/// `stat` per candidate — fine on a local checkout, but the event loop
/// runs it on the render thread every tick, and a focused pane sitting in
/// a slow network mount (the 2026-12-12 CIFS freeze report: a 500GB
/// weights dir with no TODO.md to find) turned every tick into a mount
/// round-trip. The "TODO.md appears later" behavior survives; it just
/// converges on this interval instead of the tick. A project change (focus
/// moving) re-discovers immediately — see [`ProjectTodoState::refresh_at`].
const REDISCOVERY_INTERVAL: Duration = Duration::from_secs(15);

/// One item's memoized flow-wrap (see [`ProjectTodoState::wrap_cache`]).
/// Entries are keyed by the file line and re-wrapped when the text or
/// the panel width changes.
#[derive(Debug, Clone)]
struct ProjectWrapEntry {
    line: usize,
    text: String,
    width: usize,
    lines: Vec<String>,
}

/// Project TODO section state for one sidebar instance.
#[derive(Debug, Clone, Default)]
pub struct ProjectTodoState {
    pub items: Vec<ProjectTodoItem>,
    /// Selected item index into `items` (not into the visible subset).
    pub selected: usize,
    /// Panel visibility. Mirrors the shared
    /// `@sidebar_project_todos_visible` value (on by default).
    pub visible: bool,
    /// The discovered checklist file, canonicalized. `None` when the
    /// current project has none.
    pub path: Option<PathBuf>,
    /// The project directory the discovery ran against; a change here
    /// (focus moved to another repo) forces re-discovery.
    pub project_dir: Option<PathBuf>,
    /// Stamp of the file as of the last load, for the per-tick poll.
    pub file_stamp: Option<(SystemTime, u64)>,
    /// When the last no-checklist discovery scan ran. While the project
    /// has no checklist, discovery repeats only every
    /// [`REDISCOVERY_INTERVAL`] — the every-tick scan was a render-thread
    /// `read_dir` against a slow mount (the 2026-12-12 CIFS freeze
    /// report). `None` = never scanned, or the project just changed: the
    /// next refresh discovers immediately.
    last_discovery: Option<Instant>,
    /// Non-fatal read/write error, surfaced in the panel.
    pub error: Option<String>,
    /// Memoized flow-wrap keyed by (line, text): items rarely change,
    /// and the height sizing and the render both ask for the same wrap
    /// every frame (same audit J6 that motivated the manual panel's).
    wrap_cache: Option<Vec<ProjectWrapEntry>>,
    /// Yank feedback, mirroring the manual panel's `TodoState.yank_flash`:
    /// the item last copied with `y` as (index, text, stamp). The
    /// renderer lights the row's text in the accent while the stamp is
    /// inside [`ProjectTodoState::YANK_FEEDBACK_DURATION`]. The text
    /// rides along so an external write that shifts indices inside the
    /// window can't light the wrong row.
    pub(crate) yank_flash: Option<(usize, String, Instant)>,
}

impl ProjectTodoState {
    /// How long the yanked row's accent highlight stays lit after a
    /// successful copy — one second, matching the manual panel's
    /// [`crate::state::TodoState::YANK_FEEDBACK_DURATION`] and the
    /// notices popup's `[copied]` window.
    pub const YANK_FEEDBACK_DURATION: std::time::Duration = std::time::Duration::from_secs(1);

    /// Whether the yank feedback for `index` is inside its display
    /// window — and only if the item there still holds the text that
    /// was copied, so an external write that shifts indices inside the
    /// window can't light the wrong row. The render side lights the
    /// row's text in the accent while this holds.
    pub(crate) fn yank_flash_active(&self, index: usize, text: &str) -> bool {
        self.yank_flash.as_ref().is_some_and(|(idx, stamped, at)| {
            *idx == index && stamped == text && at.elapsed() < Self::YANK_FEEDBACK_DURATION
        })
    }

    /// Whether any yank feedback is still lit, whatever the row — the
    /// animation gate repaints until it lapses.
    pub(crate) fn yank_flash_showing(&self) -> bool {
        self.yank_flash
            .as_ref()
            .is_some_and(|(_, _, at)| at.elapsed() < Self::YANK_FEEDBACK_DURATION)
    }

    /// Poll for the current tick: re-discover when the focused project
    /// changed (and repeat a checklist-less discovery at most every
    /// [`REDISCOVERY_INTERVAL`], so a slow mount is not read every tick),
    /// otherwise reload when the file's stamp moved. Cheap enough for once
    /// per refresh tick (one `stat`, or one throttled `read_dir` while the
    /// project has no checklist).
    pub fn refresh(&mut self, project_dir: Option<PathBuf>, hide_completed: bool) {
        self.refresh_at(project_dir, hide_completed, Instant::now());
    }

    /// The testable core of [`Self::refresh`]: `now` is injected so the
    /// discovery throttle is exercisable without wall-clock waits.
    pub(crate) fn refresh_at(
        &mut self,
        project_dir: Option<PathBuf>,
        hide_completed: bool,
        now: Instant,
    ) {
        if project_dir != self.project_dir {
            self.project_dir = project_dir;
            self.path = None;
            self.clear_view();
            // A new project gets an immediate discovery — the throttle
            // must not delay the section on a focus change.
            self.last_discovery = None;
        }
        if self.path.is_none() {
            let due = self
                .last_discovery
                .is_none_or(|last| now.duration_since(last) >= REDISCOVERY_INTERVAL);
            if due {
                self.last_discovery = Some(now);
                let discovered = self
                    .project_dir
                    .as_deref()
                    .and_then(crate::project_todo::find_todo_file);
                if discovered.is_some() {
                    self.path = discovered;
                    self.reload(hide_completed);
                }
            }
            return;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        let stamp = crate::project_todo::stamp(&path);
        if stamp != self.file_stamp {
            self.reload(hide_completed);
        }
    }

    /// Drop everything the section would show (project switched to a
    /// dir with no checklist).
    fn clear_view(&mut self) {
        self.items.clear();
        self.file_stamp = None;
        self.error = None;
        self.selected = 0;
        self.wrap_cache = None;
    }

    /// (Re)load the discovered file. A missing file (or no discovery)
    /// is an empty list, not an error.
    fn reload(&mut self, hide_completed: bool) {
        match self.path.as_deref().map(crate::project_todo::load) {
            None => self.clear_view(),
            Some(Ok(items)) => {
                self.items = items;
                self.file_stamp = self.path.as_deref().and_then(crate::project_todo::stamp);
                self.error = None;
                self.wrap_cache = None;
                self.clamp_selection(hide_completed);
            }
            Some(Err(err)) => {
                self.wrap_cache = None;
                if err.kind() == std::io::ErrorKind::NotFound {
                    // The checklist itself vanished (deleted or renamed
                    // out from under us): show nothing rather than a
                    // permanent error row. Discovery re-runs next tick.
                    self.path = None;
                    self.clear_view();
                } else {
                    self.error = Some(format!("read failed: {err}"));
                }
            }
        }
    }

    /// Indices into `items` in display order: every open item (in file
    /// order) first, then every completed item below it. With
    /// `hide_completed` on the completed block collapses — the same
    /// rule and the same shared flag the manual panel uses.
    pub fn visible_indices(&self, hide_completed: bool) -> Vec<usize> {
        let mut visible = Vec::with_capacity(self.items.len());
        let mut done = Vec::new();
        for (i, item) in self.items.iter().enumerate() {
            if item.done {
                done.push(i);
            } else {
                visible.push(i);
            }
        }
        if !hide_completed {
            visible.extend(done);
        }
        visible
    }

    pub fn open_count(&self) -> usize {
        self.items.iter().filter(|item| !item.done).count()
    }

    pub fn total_count(&self) -> usize {
        self.items.len()
    }

    /// Keep the selection on a visible item (same audit B-20 gate as
    /// the manual panel: a stale index must never toggle a hidden line).
    pub fn clamp_selection(&mut self, hide_completed: bool) {
        let visible = self.visible_indices(hide_completed);
        if visible.is_empty() {
            self.selected = 0;
            return;
        }
        if visible.contains(&self.selected) {
            return;
        }
        self.selected = visible
            .iter()
            .copied()
            .find(|&index| index >= self.selected)
            .unwrap_or_else(|| *visible.last().expect("visible is non-empty"));
    }

    pub fn selected_visible_index(&self, hide_completed: bool) -> Option<usize> {
        let selected = self.selected;
        self.visible_indices(hide_completed)
            .into_iter()
            .find(|index| *index == selected)
    }

    /// Move the selection by `delta` visible items. Returns whether it
    /// moved.
    pub fn move_selection(&mut self, delta: isize, hide_completed: bool) -> bool {
        let visible = self.visible_indices(hide_completed);
        if visible.is_empty() {
            return false;
        }
        let position = visible
            .iter()
            .position(|&index| index == self.selected)
            .unwrap_or(0);
        let next = (position as isize + delta).clamp(0, visible.len() as isize - 1) as usize;
        if next == position {
            return false;
        }
        self.selected = visible[next];
        true
    }

    /// The display name of the backing file for the section header
    /// (`todos.md`), or `None` while no file is discovered.
    pub fn file_name(&self) -> Option<String> {
        self.path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().to_string())
    }

    /// The memoized wrap for an item, when the cache still matches its
    /// text. `None` sends the caller to a fresh `wrap_flow`.
    pub(crate) fn cached_wrap(&self, index: usize, text_width: usize) -> Option<&[String]> {
        let cache = self.wrap_cache.as_ref()?;
        let item = self.items.get(index)?;
        let entry = cache.iter().find(|entry| entry.line == item.line)?;
        if entry.text != item.text || entry.width != text_width {
            return None;
        }
        Some(entry.lines.as_slice())
    }

    /// Refill the wrap memo for the next frame (called at the end of
    /// the render pass, mirroring the manual panel's audit J6 memo).
    pub(crate) fn fill_wrap_cache(&mut self, text_width: usize, visible: &[usize]) {
        let mut cache = self.wrap_cache.take().unwrap_or_default();
        for &index in visible {
            let Some(item) = self.items.get(index) else {
                continue;
            };
            let fresh = match cache.iter().find(|entry| entry.line == item.line) {
                Some(entry) => entry.text != item.text || entry.width != text_width,
                None => true,
            };
            if fresh {
                let lines = crate::ui::text::wrap_flow(&item.text, text_width, text_width);
                match cache.iter_mut().find(|entry| entry.line == item.line) {
                    Some(entry) => {
                        entry.text = item.text.clone();
                        entry.width = text_width;
                        entry.lines = lines;
                    }
                    None => cache.push(ProjectWrapEntry {
                        line: item.line,
                        text: item.text.clone(),
                        width: text_width,
                        lines,
                    }),
                }
            }
        }
        let visible_lines: Vec<usize> = visible
            .iter()
            .filter_map(|&index| self.items.get(index).map(|item| item.line))
            .collect();
        cache.retain(|entry| visible_lines.contains(&entry.line));
        self.wrap_cache = Some(cache);
    }
}

impl AppState {
    /// The project root behind a pane id. Agent panes resolve from
    /// their live cwd first — a pane whose checkout changed (a fresh
    /// agent session started in another repo, a `cd` into one) must
    /// move the section immediately, not keep serving the launch
    /// anchor's file — then the cached git roots for that path, then
    /// the same chain for the launch anchor. Non-agent window rows
    /// resolve from their own path and git info.
    fn project_dir_for_pane_id(&self, pane_id: &str) -> Option<PathBuf> {
        if let Some(pane) = self.pane_by_id(pane_id) {
            return self.project_dir_for_paths(&pane.path, pane.grouping_anchor());
        }
        if let Some(window) = self
            .other_windows
            .values()
            .flatten()
            .find(|window| window.pane_id == pane_id)
        {
            if let Some(root) = window
                .git_info
                .worktree_root
                .as_deref()
                .or(window.git_info.repo_root.as_deref())
            {
                return Some(PathBuf::from(root));
            }
            return self.project_dir_for_paths(&window.path, &window.path);
        }
        None
    }

    /// Resolve a project root from a live path and a launch anchor:
    /// each path in turn gets the cache lookup and a `.git` marker
    /// walk, so a just-moved cwd resolves even before the background
    /// git worker has seen it. Last resort: the anchor itself, then
    /// the live path (non-git project dirs still get their file).
    ///
    /// The marker walk only runs for paths the git worker has NOT seen
    /// yet — a cache entry is the worker's authoritative answer (its
    /// `rev-parse` walked further than eight ancestors), so re-walking a
    /// known path was eight stat round-trips against a slow mount on
    /// every render-thread tick (the 2026-12-12 CIFS freeze report). A
    /// cached entry without a root means "not a repo" — the fallback
    /// below serves the raw path, exactly like a failed walk would.
    fn project_dir_for_paths(&self, live: &str, anchor: &str) -> Option<PathBuf> {
        for base in [live, anchor] {
            if base.is_empty() {
                continue;
            }
            if let Some(git) = self.git_info_cache.get(base)
                && let Some(root) = git.worktree_root.as_deref().or(git.repo_root.as_deref())
            {
                return Some(PathBuf::from(root));
            }
            if self.git_info_cache.contains_key(base) {
                // The worker answered for this path and found no root:
                // skip the walk, fall through to the anchor/live fallback.
                continue;
            }
            if let Some(root) = crate::project_todo::git_root_from(Path::new(base)) {
                return Some(root);
            }
        }
        (!anchor.is_empty())
            .then(|| PathBuf::from(anchor))
            .or_else(|| (!live.is_empty()).then(|| PathBuf::from(live)))
    }

    /// The project whose TODO file the section shows: the repo of the
    /// focused pane (agent row or the window row carrying the cursor),
    /// then the proxy focus (cursor parked on a hidden non-agent pane),
    /// then the sidebar window's real pane directory (`own_pane_cwd`,
    /// recorded every snapshot), then the sidebar cursor's group — that
    /// last one only when every other signal is gone, so a session
    /// switch never leaves a stale repo's checklist pinned to the
    /// section.
    ///
    /// The window-pane fallback is what makes a sidebar whose own pane
    /// holds the keyboard at startup (no real pane has ever been
    /// active, so `focused_pane_id` is `None`) resolve its window's
    /// project — the Intel-session case: one nvim pane on a checklist
    /// repo beside the sidebar, and session grouping's cursor fallback
    /// has no pane to key on. It also beats the cursor-group fallback
    /// in session grouping, where a group spans several projects.
    pub fn resolve_project_dir(&self) -> Option<PathBuf> {
        let key = self
            .focus_state
            .focused_pane_id
            .as_deref()
            .and_then(|id| self.project_dir_for_pane_id(id))
            .or_else(|| {
                self.focus_state
                    .proxy_focused_pane_id
                    .as_deref()
                    .and_then(|id| self.project_dir_for_pane_id(id))
            })
            .or_else(|| {
                self.own_pane_cwd
                    .as_deref()
                    .and_then(|path| self.project_dir_for_paths(path, path))
            })
            .or_else(|| {
                self.selected_group_name().and_then(|name| {
                    self.repo_groups
                        .iter()
                        .find(|group| group.name == name)
                        .map(|group| PathBuf::from(crate::group::repo_group_key(group)))
                })
            })?;
        if key.as_os_str().is_empty() {
            None
        } else {
            Some(key)
        }
    }

    /// Whether the section would render anything for the focused
    /// project: a discovered checklist file carrying items (or a
    /// surfaced error row). Mirrors the exact gate
    /// [`crate::ui::panes::project_todo::panel_height`] applies, so
    /// `T` never opens or focuses a section that draws zero rows.
    fn project_section_can_render(&self) -> bool {
        self.project_todos.path.is_some()
            && (self.project_todos.total_count() > 0 || self.project_todos.error.is_some())
    }

    /// `T` pressed with nothing to show: explain instead of opening an
    /// invisible section. Opening (and focusing) a zero-row section is
    /// how the shared flag once got stuck off — the user sees no
    /// change, presses `T` again, and the "focused → close" step
    /// persists the closure to every sidebar.
    fn flash_missing_checklist(&mut self) {
        let name = self
            .resolve_project_dir()
            .as_deref()
            .and_then(|dir| dir.file_name())
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "the focused project".to_string());
        let msg = if self.project_todos.path.is_some() {
            format!("checklist in {name} is empty")
        } else {
            format!("no checklist file in {name}")
        };
        self.set_flash(msg);
    }

    /// Three-state `T` behavior, mirroring `t` for the manual panel:
    /// hidden → open + focus; focused → close; visible → focus. Every
    /// branch skips the shared-flag write when the focused project has
    /// no renderable checklist file — the section would draw zero rows,
    /// so toggling it off would silently pin it closed for every
    /// sidebar (the user never saw it). A focused-but-invisible section
    /// just releases focus; the flash explains why. A visible section
    /// that is actually rendering closes normally.
    pub fn toggle_project_todo_panel(&mut self) {
        if !self.project_todos.visible {
            if !self.project_section_can_render() {
                self.flash_missing_checklist();
                return;
            }
            self.global.set_project_todos_visible(true);
            self.project_todos.visible = true;
            self.focus_state.focus = Focus::ProjectTodos;
            self.project_todos
                .clamp_selection(self.global.todo_hide_completed);
        } else if self.focus_state.focus == Focus::ProjectTodos {
            if !self.project_section_can_render() {
                // Nothing rendered (the project changed under the
                // focus): release the keyboard without persisting the
                // closure to every sidebar.
                self.focus_state.focus = Focus::Panes;
                return;
            }
            self.global.set_project_todos_visible(false);
            self.project_todos.visible = false;
            self.focus_state.focus = Focus::Panes;
        } else {
            if !self.project_section_can_render() {
                self.flash_missing_checklist();
                return;
            }
            self.focus_state.focus = Focus::ProjectTodos;
            self.project_todos
                .clamp_selection(self.global.todo_hide_completed);
        }
    }

    /// Adopt the shared visibility flag (written by another sidebar, or
    /// the landing default at startup). Closing the section from
    /// elsewhere must release a focus that pointed into it.
    pub fn sync_project_todos_visibility(&mut self) {
        if self.project_todos.visible == self.global.project_todos_visible {
            return;
        }
        self.project_todos.visible = self.global.project_todos_visible;
        if !self.project_todos.visible && self.focus_state.focus == Focus::ProjectTodos {
            self.focus_state.focus = Focus::Panes;
        }
        self.project_todos
            .clamp_selection(self.global.todo_hide_completed);
    }

    /// Continue a downward walk off the bottom of the agent list into
    /// the project section — the top of the bottom stack — landing on
    /// the first visible item.
    pub fn focus_project_from_panes(&mut self) -> bool {
        if !self.project_todos.visible {
            return false;
        }
        let Some(&first) = self
            .project_todos
            .visible_indices(self.global.todo_hide_completed)
            .first()
        else {
            return false;
        };
        self.project_todos.selected = first;
        self.scrolls.project_todos.follow_selection = true;
        self.focus_state.focus = Focus::ProjectTodos;
        true
    }

    /// `k` off the top of the project section (the top of the bottom
    /// stack) and onto the last agent row. No-op when the list has no
    /// rows.
    pub fn focus_panes_from_project(&mut self) -> bool {
        let Some(last) = self.layout.pane_row_targets.len().checked_sub(1) else {
            self.focus_state.focus = Focus::Panes;
            return true;
        };
        self.global.selected_pane_row = last;
        self.focus_state.focus = Focus::Panes;
        true
    }

    /// `k` off the top of the manual panel: up into the project section
    /// stacked above it when it is open and has items, landing on the
    /// last visible item (the walk comes from below).
    pub fn focus_project_from_todos(&mut self) -> bool {
        if !self.project_todos.visible {
            return false;
        }
        let Some(&last) = self
            .project_todos
            .visible_indices(self.global.todo_hide_completed)
            .last()
        else {
            return false;
        };
        self.project_todos.selected = last;
        self.scrolls.project_todos.follow_selection = true;
        self.focus_state.focus = Focus::ProjectTodos;
        true
    }

    /// Esc / `t` inside the section: release the keyboard to the agent
    /// list, leaving the section visible.
    pub fn project_escape(&mut self) {
        self.focus_state.focus = Focus::Panes;
    }

    pub fn move_project_todo_selection(&mut self, delta: isize) -> bool {
        let moved = self
            .project_todos
            .move_selection(delta, self.global.todo_hide_completed);
        if moved {
            self.scrolls.project_todos.follow_selection = true;
        }
        moved
    }

    pub fn page_project_todo_selection(&mut self, direction: isize) -> bool {
        let page = self.scrolls.project_todos.visible_height.max(1) as isize;
        let moved = self
            .project_todos
            .move_selection(direction * page, self.global.todo_hide_completed);
        if moved {
            self.scrolls.project_todos.follow_selection = true;
        }
        moved
    }

    /// Toggle the selected item's checkbox in the project file. Gated
    /// on the visible subset (audit B-20). On a write refusal (the
    /// file changed under us) the error surfaces in the panel and the
    /// next tick's reload reconciles the list.
    pub fn toggle_project_todo_selected(&mut self) {
        let Some(index) = self
            .project_todos
            .selected_visible_index(self.global.todo_hide_completed)
        else {
            return;
        };
        self.toggle_project_todo_at(index);
    }

    /// Copy the selected item's text (checkbox stripped — items never
    /// carry it) to the clipboard. A no-op with no selection (empty
    /// list, a stale index after an external write, or a hidden
    /// completed item — audit B-20): nothing to copy, no feedback. A
    /// successful copy lights the yanked row (see
    /// `ProjectTodoState::yank_flash`), the same accent flash the
    /// manual panel's `y` gives; every sink failing stays silent,
    /// matching the manual panel's and the notices popup's copy
    /// policy.
    pub fn yank_project_todo_selected(&mut self) -> bool {
        let Some(index) = self
            .project_todos
            .selected_visible_index(self.global.todo_hide_completed)
        else {
            return false;
        };
        let Some(text) = self
            .project_todos
            .items
            .get(index)
            .map(|item| item.text.clone())
        else {
            return false;
        };
        let ok = crate::clipboard::copy_to_clipboard(&text);
        self.record_project_todo_yank(index, &text, ok)
    }

    /// Stamp the yank feedback for a successful copy. Pure separation
    /// from the I/O above so the feedback policy is unit-testable
    /// without touching the real clipboard or tmux (same shape as
    /// `record_todo_yank`).
    fn record_project_todo_yank(&mut self, index: usize, text: &str, success: bool) -> bool {
        if success {
            self.project_todos.yank_flash = Some((index, text.to_string(), Instant::now()));
        }
        success
    }

    /// Toggle the item at `index` (click path and keyboard share this).
    pub fn toggle_project_todo_at(&mut self, index: usize) {
        let Some(path) = self.project_todos.path.clone() else {
            return;
        };
        let Some(item) = self.project_todos.items.get(index).cloned() else {
            return;
        };
        // A requested flip: the file is re-read inside toggle_item and
        // the line is guarded, so a stale in-memory `done` cannot
        // double-toggle — a mismatched line simply errors.
        match crate::project_todo::toggle_item(&path, &item) {
            Ok(()) => {
                self.project_todos.reload(self.global.todo_hide_completed);
                if let Some(pos) = self
                    .project_todos
                    .items
                    .iter()
                    .position(|candidate| candidate.line == item.line)
                {
                    self.project_todos.selected = pos;
                }
                self.project_todos
                    .clamp_selection(self.global.todo_hide_completed);
            }
            Err(err) => {
                // Reload first: the guard usually tripped because the
                // file moved (or vanished), and the panel should show
                // the new reality immediately rather than a stale list
                // next to the error.
                self.project_todos.reload(self.global.todo_hide_completed);
                // Keep the failure visible only while the file is still
                // there — a vanished checklist reload already cleared
                // to "nothing to show", and an error row for that would
                // contradict the section's own visibility rule.
                if self.project_todos.path.is_some() {
                    self.project_todos.error = Some(format!("write failed: {err}"));
                }
            }
        }
    }
}

/// Wrap the file logic for tests without touching the filesystem from
/// the state module's public surface.
#[cfg(test)]
impl ProjectTodoState {
    fn for_test(items: Vec<ProjectTodoItem>) -> Self {
        Self {
            items,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::group::{PaneGitInfo, RepoGroup};
    use crate::project_todo::ProjectTodoItem;
    use crate::tmux::{
        AgentType, PaneAttention, PaneInfo, PaneStatus, PermissionMode, WorktreeMetadata,
    };

    fn item(text: &str, done: bool, line: usize) -> ProjectTodoItem {
        ProjectTodoItem {
            text: text.into(),
            done,
            line,
            raw: format!("- [{}] {text}", if done { 'x' } else { ' ' }),
        }
    }

    #[test]
    fn yank_flash_guards_index_and_text() {
        // The flash only lights the row that still holds the copied
        // text — an external write that shifts indices inside the
        // feedback window must not light the wrong row.
        let mut state = AppState::new("%99".into());
        state.record_project_todo_yank(0, "first", true);
        assert!(state.project_todos.yank_flash_active(0, "first"));
        assert!(!state.project_todos.yank_flash_active(1, "first"));
        assert!(
            !state.project_todos.yank_flash_active(0, "other"),
            "a rewritten line must not light"
        );
        assert!(state.project_todos.yank_flash_showing());

        // Past the window nothing is lit.
        let lapsed = Instant::now().checked_sub(ProjectTodoState::YANK_FEEDBACK_DURATION);
        if let Some(lapsed) = lapsed {
            state.project_todos.yank_flash = Some((0, "first".into(), lapsed));
            assert!(!state.project_todos.yank_flash_active(0, "first"));
            assert!(!state.project_todos.yank_flash_showing());
        }
    }

    #[test]
    fn yank_records_the_flash_only_on_success() {
        // Pure policy: a successful copy stamps (index, text, now), a
        // failed one stays silent (every sink failing matches the
        // manual panel's copy policy). The I/O itself is never
        // exercised — a populated-list yank would shell out to real
        // tmux (and, off Linux, the OS clipboard), so the success and
        // failure paths both go through this recorder seam, same shape
        // as the manual panel's `record_todo_yank` tests.
        let mut state = AppState::new("%99".into());
        assert!(state.record_project_todo_yank(2, "ship it", true));
        assert_eq!(
            state
                .project_todos
                .yank_flash
                .as_ref()
                .map(|(i, t, _)| (*i, t.as_str())),
            Some((2, "ship it"))
        );
        assert!(!state.record_project_todo_yank(3, "other", false));
        assert_eq!(
            state
                .project_todos
                .yank_flash
                .as_ref()
                .map(|(i, t, _)| (*i, t.as_str())),
            Some((2, "ship it")),
            "a failed copy must not clobber the last successful stamp"
        );
    }

    #[test]
    fn yank_project_todo_selected_is_inert_without_a_selection() {
        // No items → the yank returns before touching the clipboard and
        // no row highlight is fabricated. (A populated-list yank would
        // shell out to real tmux, so the success path is covered by the
        // `record_project_todo_yank` policy tests above.)
        let mut state = AppState::new("%99".into());
        state.project_todos.visible = true;
        assert!(!state.yank_project_todo_selected());
        assert!(state.project_todos.yank_flash.is_none());

        // A selected index pointing past the list (stale after an
        // external write) is equally inert.
        state.project_todos.items.push(item("one", false, 0));
        state.project_todos.selected = 9;
        assert!(!state.yank_project_todo_selected());
        assert!(state.project_todos.yank_flash.is_none());
    }

    #[test]
    fn visible_indices_puts_done_below_and_collapses_on_hide() {
        let state = ProjectTodoState::for_test(vec![
            item("a", false, 0),
            item("b", true, 1),
            item("c", false, 2),
        ]);
        assert_eq!(state.visible_indices(false), vec![0, 2, 1]);
        assert_eq!(state.visible_indices(true), vec![0, 2]);
        assert_eq!(state.open_count(), 2);
        assert_eq!(state.total_count(), 3);
    }

    #[test]
    fn clamp_selection_lands_on_the_next_visible_item() {
        let mut state = ProjectTodoState::for_test(vec![item("a", false, 0), item("b", true, 1)]);
        state.selected = 1;
        state.clamp_selection(true);
        assert_eq!(state.selected, 0);
        state.selected = 1;
        state.clamp_selection(false);
        assert_eq!(state.selected, 1);
    }

    #[test]
    fn move_selection_walks_the_visible_order() {
        let mut state = ProjectTodoState::for_test(vec![
            item("a", false, 0),
            item("b", true, 1),
            item("c", false, 2),
        ]);
        state.selected = 0;
        assert!(state.move_selection(1, true));
        assert_eq!(state.selected, 2);
        assert!(!state.move_selection(1, true), "clamped at the bottom");
        // Display order with completed shown is a, c, b.
        assert!(state.move_selection(-1, false));
        assert_eq!(state.selected, 0, "up from c lands on a");
        assert!(state.move_selection(1, false));
        assert_eq!(state.selected, 2);
        assert!(state.move_selection(1, false));
        assert_eq!(
            state.selected, 1,
            "the completed block is walkable when shown"
        );
    }

    fn test_pane(id: &str, path: &str) -> PaneInfo {
        PaneInfo {
            pane_id: id.into(),
            pane_active: false,
            status: PaneStatus::Running,
            attention: PaneAttention::None,
            agent: AgentType::Claude,
            path: path.into(),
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

    fn group(name: &str, pane_paths: &[(&str, &str)]) -> RepoGroup {
        RepoGroup {
            name: name.into(),
            has_focus: false,
            panes: pane_paths
                .iter()
                .map(|(id, path)| {
                    let git = PaneGitInfo {
                        repo_root: Some((*path).into()),
                        ..Default::default()
                    };
                    (test_pane(id, path), git)
                })
                .collect(),
        }
    }

    #[test]
    fn resolve_project_dir_follows_focused_then_proxy_then_cursor() {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![
            group("alpha", &[("%1", "/repo/alpha")]),
            group("beta", &[("%2", "/repo/beta")]),
        ];
        state.layout.pane_row_targets = vec![
            super::super::RowTarget {
                pane_id: "%1".into(),
                is_window: false,
                collapsed_group: None,
            },
            super::super::RowTarget {
                pane_id: "%2".into(),
                is_window: false,
                collapsed_group: None,
            },
        ];
        state.layout.group_starts = vec![
            super::super::GroupStart {
                name: "alpha".into(),
                row_start: 0,
            },
            super::super::GroupStart {
                name: "beta".into(),
                row_start: 1,
            },
        ];

        state.focus_state.focused_pane_id = Some("%2".into());
        assert_eq!(
            state.resolve_project_dir(),
            Some(PathBuf::from("/repo/beta"))
        );

        // Focus gone: the proxy stands in.
        state.focus_state.focused_pane_id = None;
        state.focus_state.proxy_focused_pane_id = Some("%1".into());
        assert_eq!(
            state.resolve_project_dir(),
            Some(PathBuf::from("/repo/alpha"))
        );

        // Neither: the sidebar cursor's group.
        state.focus_state.proxy_focused_pane_id = None;
        state.global.selected_pane_row = 1;
        assert_eq!(
            state.resolve_project_dir(),
            Some(PathBuf::from("/repo/beta"))
        );

        // The sidebar window's real pane directory stands in before
        // the cursor group: with no focus signal and a session-grouped
        // sidebar holding keyboard focus at startup, the group fallback
        // cannot name a project (the Intel-session case).
        state.own_pane_cwd = Some("/repo/alpha".into());
        state.git_info_cache.insert(
            "/repo/alpha".into(),
            PaneGitInfo {
                repo_root: Some("/repo/alpha".into()),
                ..Default::default()
            },
        );
        state.global.selected_pane_row = 1;
        assert_eq!(
            state.resolve_project_dir(),
            Some(PathBuf::from("/repo/alpha")),
            "the window's real pane directory outranks the cursor group"
        );

        // Nothing resolvable.
        state.own_pane_cwd = None;
        state.repo_groups.clear();
        state.layout.pane_row_targets.clear();
        state.layout.group_starts.clear();
        state.global.selected_pane_row = 0;
        assert_eq!(state.resolve_project_dir(), None);
    }

    #[test]
    fn refresh_rediscovers_when_the_project_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("proj");
        fs_create(&project);
        std::fs::write(project.join("todos.txt"), "[ ] one\n[x] two\n").unwrap();

        let mut state = ProjectTodoState::default();
        state.refresh(Some(project.clone()), false);
        assert_eq!(state.total_count(), 2);
        assert_eq!(state.open_count(), 1);
        assert!(state.path.is_some());

        // A second refresh with the same dir is a no-op on stamp match.
        let stamp = state.file_stamp;
        state.refresh(Some(project.clone()), false);
        assert_eq!(state.file_stamp, stamp);

        // Focus moving to a dir without a file clears the list.
        let empty = tmp.path().join("empty");
        fs_create(&empty);
        state.refresh(Some(empty), false);
        assert_eq!(state.total_count(), 0);
        assert!(state.path.is_none());
    }

    #[test]
    fn refresh_picks_up_external_writes_and_a_deleted_file() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("proj");
        fs_create(&project);
        let file = project.join("todo.md");
        std::fs::write(&file, "- [ ] one\n").unwrap();

        let mut state = ProjectTodoState::default();
        state.refresh(Some(project.clone()), false);
        assert_eq!(state.total_count(), 1);

        // An agent rewrites the file: the next tick's stamp poll
        // reloads it.
        std::fs::write(&file, "- [ ] one\n- [x] two\n- [ ] three\n").unwrap();
        state.refresh(Some(project.clone()), false);
        assert_eq!(state.total_count(), 3);
        assert_eq!(state.open_count(), 2);

        // The file itself vanishes: the section clears without an
        // error row (a missing checklist is nothing to show).
        std::fs::remove_file(&file).unwrap();
        state.refresh(Some(project.clone()), false);
        assert_eq!(state.total_count(), 0);
        assert!(state.path.is_none());
        assert_eq!(state.error, None);
    }

    #[test]
    fn undiscovered_checklist_re_discovery_is_throttled() {
        // The 2026-12-12 CIFS freeze report: a focused pane in a non-repo
        // network dir re-ran find_todo_file (a full read_dir of the
        // project root) on every render-thread tick, forever. Discovery
        // now repeats on a fixed interval — the late-appearing TODO.md
        // still lands, just not within the tick.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let mut state = ProjectTodoState::default();
        let base = Instant::now();

        // First tick against a checklist-less dir: discovery runs and
        // finds nothing.
        state.refresh_at(Some(dir.clone()), false, base);
        assert!(state.path.is_none());
        assert!(state.last_discovery.is_some());

        // A TODO.md appears between ticks: a tick inside the throttle
        // window must not pick it up (the read_dir did not run again)...
        std::fs::write(dir.join("TODO.md"), "- [ ] thing\n").unwrap();
        state.refresh_at(Some(dir.clone()), false, base + Duration::from_secs(5));
        assert!(
            state.path.is_none(),
            "throttled tick must not re-scan the directory"
        );

        // ...once the interval lapses, discovery converges.
        state.refresh_at(
            Some(dir.clone()),
            false,
            base + Duration::from_secs(REDISCOVERY_INTERVAL.as_secs()),
        );
        assert!(
            state.path.is_some(),
            "discovery resumes after the throttle window"
        );
        assert_eq!(state.total_count(), 1);
    }

    #[test]
    fn project_change_resets_the_discovery_throttle() {
        // Focus moving to another repo must not inherit the previous
        // project's throttle window — the section updates on the first
        // tick.
        let tmp_a = tempfile::tempdir().unwrap();
        let tmp_b = tempfile::tempdir().unwrap();
        std::fs::write(tmp_b.path().join("TODO.md"), "- [ ] thing\n").unwrap();

        let mut state = ProjectTodoState::default();
        let base = Instant::now();
        // Scan A (no checklist) — stamps the throttle at base...
        state.refresh_at(Some(tmp_a.path().to_path_buf()), false, base);
        assert!(state.path.is_none());
        // ...and switching to B discovers immediately, same instant.
        state.refresh_at(Some(tmp_b.path().to_path_buf()), false, base);
        assert!(
            state.path.is_some(),
            "a project change re-discovers without waiting"
        );
    }

    #[test]
    fn project_dir_paths_skip_the_git_walk_for_cached_non_repo_paths() {
        // The 2026-12-12 CIFS freeze report: re-walking the ancestors of a
        // path the git worker already answered for cost eight stat
        // round-trips against the mount on every render-thread tick. A
        // cache entry without a root is the worker's "not a repo" answer —
        // the raw path serves as the project dir, and the walk stays
        // reserved for paths the worker has not seen.
        use crate::group::PaneGitInfo;

        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("parent");
        let child = parent.join("child");
        fs_create(&parent);
        fs_create(&child);
        // An ancestor carries a .git marker: the walk WOULD resolve to it.
        fs_create(&parent.join(".git"));

        let mut state = AppState::new("%99".into());
        let child_str = child.to_str().unwrap();

        // Worker has not seen the path: the walk runs and finds the marker.
        assert_eq!(
            state.project_dir_for_paths(child_str, child_str),
            Some(parent.clone())
        );

        // The worker answered: no root (not a repo). The walk must not run
        // again — the fallback serves the raw path.
        state
            .git_info_cache
            .insert(child_str.to_string(), PaneGitInfo::default());
        assert_eq!(
            state.project_dir_for_paths(child_str, child_str),
            Some(child.clone())
        );

        // A cached root still wins outright.
        state.git_info_cache.insert(
            child_str.to_string(),
            PaneGitInfo {
                repo_root: Some("/elsewhere".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            state.project_dir_for_paths(child_str, child_str),
            Some(PathBuf::from("/elsewhere"))
        );
    }

    fn fs_create(path: &std::path::Path) {
        std::fs::create_dir_all(path).unwrap();
    }

    #[test]
    fn toggle_project_todo_at_writes_the_file_and_reloads() {
        use crate::state::AppState;
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("proj");
        fs_create(&project);
        let file = project.join("todo.md");
        std::fs::write(&file, "# t\n- [ ] one\n- [x] two\n").unwrap();

        let mut state = AppState::new("%99".into());
        state.project_todos.path = Some(file.clone());
        state.project_todos.project_dir = Some(project.clone());
        state.project_todos.items.extend(crate::project_todo::parse(
            &std::fs::read_to_string(&file).unwrap(),
        ));
        state.project_todos.selected = 0;
        state.global.todo_hide_completed = true;

        state.toggle_project_todo_at(0);
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("- [x] one")
        );
        assert_eq!(state.project_todos.error, None);
        // hide_completed collapses `two`, so the clamp keeps the
        // selection on the now-done-but-last-open… actually `one` is
        // done and `two` is hidden: the clamp lands back on `one`.
        assert!(state.project_todos.items[state.project_todos.selected].done);
    }

    #[test]
    fn toggle_surfaces_a_write_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("todo.txt");
        std::fs::write(&file, "[ ] still here\n").unwrap();

        let mut state = AppState::new("%99".into());
        state.project_todos.path = Some(file);
        state.project_todos.items.push(item("gone", false, 99));
        state.project_todos.selected = 0;
        state.project_todos.visible = true;
        state.toggle_project_todo_selected();
        assert!(
            state
                .project_todos
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with("write failed:")),
            "{:?}",
            state.project_todos.error
        );
    }

    #[test]
    fn three_state_toggle_opens_focuses_and_closes() {
        let _tmux_down = crate::tmux::test_fail_tmux::install();
        let mut state = AppState::new("%99".into());
        state.project_todos.path = Some(std::path::PathBuf::from("/repo/todo.txt"));
        state.project_todos.items.push(item("one", false, 0));

        state.toggle_project_todo_panel();
        assert!(state.project_todos.visible);
        assert_eq!(state.focus_state.focus, Focus::ProjectTodos);

        state.toggle_project_todo_panel();
        assert!(!state.project_todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Panes);

        // Visible but unfocused: `T` focuses without closing.
        state.project_todos.visible = true;
        state.focus_state.focus = Focus::Panes;
        state.toggle_project_todo_panel();
        assert!(state.project_todos.visible);
        assert_eq!(state.focus_state.focus, Focus::ProjectTodos);
    }

    #[test]
    fn t_without_a_checklist_flashes_instead_of_opening() {
        let _tmux_down = crate::tmux::test_fail_tmux::install();
        let mut state = AppState::new("%99".into());

        // Hidden section, nothing discovered: `T` must not open (and
        // focus) a zero-row section — the next `T` would then close it
        // and persist the closure to every sidebar. The flash names
        // the focused project's repo.
        state.repo_groups = vec![group("alpha", &[("%1", "/repo/alpha")])];
        state.focus_state.focused_pane_id = Some("%1".into());
        state.toggle_project_todo_panel();
        assert!(!state.project_todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Panes);
        let (kind, msg) = state.take_flash().expect("a flash explains why");
        assert_eq!(kind, crate::state::FlashKind::Info);
        assert!(msg.contains("no checklist file"), "{msg}");
        assert!(msg.contains("alpha"), "{msg}");

        // Same gate on the visible-but-unfocused path: `T` focuses
        // only when there is something to show.
        state.project_todos.visible = true;
        state.toggle_project_todo_panel();
        assert_eq!(state.focus_state.focus, Focus::Panes);
        assert!(state.take_flash().is_some());
    }

    #[test]
    fn t_opens_when_the_project_has_a_checklist() {
        let _tmux_down = crate::tmux::test_fail_tmux::install();
        let mut state = AppState::new("%99".into());
        state.project_todos.path = Some(std::path::PathBuf::from("/repo/todo.txt"));
        state.project_todos.items.push(item("one", false, 0));

        state.toggle_project_todo_panel();
        assert!(state.project_todos.visible);
        assert_eq!(state.focus_state.focus, Focus::ProjectTodos);
        assert!(state.take_flash().is_none());
    }

    #[test]
    fn t_on_an_empty_checklist_says_so_instead_of_opening() {
        let _tmux_down = crate::tmux::test_fail_tmux::install();
        let mut state = AppState::new("%99".into());
        // A discovered file with zero parsed items renders no rows —
        // same gate as a missing file, but the flash says "empty"
        // rather than claiming the project has no checklist file.
        state.project_todos.path = Some(std::path::PathBuf::from("/repo/todo.txt"));

        state.toggle_project_todo_panel();
        assert!(!state.project_todos.visible);
        let (_, msg) = state.take_flash().expect("a flash explains why");
        assert!(msg.contains("empty"), "{msg}");
        assert!(!msg.contains("no checklist file"), "{msg}");
    }

    #[test]
    fn t_on_a_focused_section_that_rendered_nothing_releases_focus_only() {
        // The focus moved to a project without a checklist while the
        // section stayed focused (refresh cleared the list, focus did
        // not). The user cannot see the section, so `T` must not flip
        // the shared visibility flag off for every sidebar; it only
        // releases the focus back to the agent list.
        let _tmux_down = crate::tmux::test_fail_tmux::install();
        let mut state = AppState::new("%99".into());
        state.project_todos.visible = true;
        state.global.project_todos_visible = true;
        state.focus_state.focus = Focus::ProjectTodos;

        state.toggle_project_todo_panel();
        assert!(state.project_todos.visible);
        assert!(state.global.project_todos_visible);
        assert_eq!(state.focus_state.focus, Focus::Panes);
    }

    #[test]
    fn sync_releases_focus_when_another_sidebar_closes_the_section() {
        let mut state = AppState::new("%99".into());
        state.project_todos.visible = true;
        state.focus_state.focus = Focus::ProjectTodos;
        state.global.project_todos_visible = false;
        state.sync_project_todos_visibility();
        assert!(!state.project_todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Panes);
    }

    #[test]
    fn focus_project_from_todos_lands_on_the_last_visible_item() {
        let mut state = AppState::new("%99".into());
        state.project_todos.items.push(item("p1", false, 0));
        state.project_todos.items.push(item("p2", true, 1));
        state.project_todos.visible = true;
        state.global.todo_hide_completed = false;
        state.todos.selected = 0;
        state.focus_state.focus = Focus::Todos;

        assert!(state.focus_project_from_todos());
        assert_eq!(state.focus_state.focus, Focus::ProjectTodos);
        assert_eq!(
            state.project_todos.selected, 1,
            "last visible, entered from below"
        );

        // Hidden or empty: the walk does not enter.
        let mut state = AppState::new("%99".into());
        state.project_todos.items.push(item("p1", false, 0));
        assert!(!state.focus_project_from_todos(), "section hidden");
        state.project_todos.visible = true;
        state.project_todos.items.clear();
        assert!(!state.focus_project_from_todos(), "section empty");
    }

    #[test]
    fn focus_panes_from_project_lands_on_the_last_agent_row() {
        let mut state = AppState::new("%99".into());
        state.focus_state.focus = Focus::ProjectTodos;
        state.layout.pane_row_targets = vec![
            super::super::RowTarget {
                pane_id: "%1".into(),
                is_window: false,
                collapsed_group: None,
            },
            super::super::RowTarget {
                pane_id: "%2".into(),
                is_window: false,
                collapsed_group: None,
            },
        ];

        assert!(state.focus_panes_from_project());
        assert_eq!(state.focus_state.focus, Focus::Panes);
        assert_eq!(state.global.selected_pane_row, 1);
    }

    #[test]
    fn resolve_follows_a_repo_switch_inside_the_same_pane() {
        // The reported bug: an agent session restarted in another
        // checkout keeps its pane id, and the launch anchor still
        // names the old repo. The section must follow the pane's live
        // cwd, not pin the old repo's checklist.
        let tmp = tempfile::tempdir().unwrap();
        let old_repo = tmp.path().join("old-repo");
        let new_repo = tmp.path().join("new-repo");
        fs_create(&old_repo.join(".git"));
        fs_create(&new_repo.join(".git"));
        std::fs::write(old_repo.join("todos.txt"), "[ ] old work\n").unwrap();
        std::fs::write(new_repo.join("todos.txt"), "[ ] new work\n").unwrap();

        let mut state = AppState::new("%99".into());
        let mut pane = test_pane("%1", &new_repo.to_string_lossy());
        pane.launch_cwd = old_repo.to_string_lossy().into_owned();
        state.repo_groups = vec![RepoGroup {
            name: "old-repo".into(),
            has_focus: false,
            panes: vec![(pane, PaneGitInfo::default())],
        }];
        state.focus_state.focused_pane_id = Some("%1".into());
        // The git worker has not seen the new cwd (it polls anchors),
        // so only the marker walk can resolve it right now.
        state.git_info_cache.insert(
            old_repo.to_string_lossy().into_owned(),
            PaneGitInfo {
                repo_root: Some(old_repo.to_string_lossy().into_owned()),
                ..Default::default()
            },
        );

        assert_eq!(
            state.resolve_project_dir(),
            Some(new_repo),
            "live cwd wins over the stale anchor and its cached root"
        );
    }

    #[test]
    fn resolve_uses_cached_git_roots_and_window_rows() {
        // The focused pane's live path hits the git-info cache: the
        // worktree root wins over the raw path.
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![group("alpha", &[("%1", "/work/feat")])];
        state.git_info_cache.insert(
            "/work/feat".into(),
            PaneGitInfo {
                worktree_root: Some("/work/feat".into()),
                repo_root: Some("/repo/main".into()),
                ..Default::default()
            },
        );
        state.focus_state.focused_pane_id = Some("%1".into());
        assert_eq!(
            state.resolve_project_dir(),
            Some(PathBuf::from("/work/feat"))
        );

        // A non-agent window row carries the cursor: its own git info
        // resolves the project.
        let mut state = AppState::new("%99".into());
        state.focus_state.focused_pane_id = Some("%7".into());
        state.other_windows.insert(
            "repo".into(),
            vec![crate::group::OtherWindow {
                window_id: "@5".into(),
                window_index: 0,
                window_name: "shell".into(),
                window_active: true,
                session_name: "main".into(),
                session_attached: true,
                attention: crate::tmux::PaneAttention::None,
                pane_id: "%7".into(),
                pane_active: true,
                pane_pid: None,
                command: "cargo".into(),
                command_args: None,
                path: "/repo/gamma/sub".into(),
                git_info: PaneGitInfo {
                    repo_root: Some("/repo/gamma".into()),
                    ..Default::default()
                },
                status: crate::tmux::WindowStatus::Idle,
                pane_title: String::new(),
                flagged: false,
            }],
        );
        assert_eq!(
            state.resolve_project_dir(),
            Some(PathBuf::from("/repo/gamma"))
        );
    }
}
