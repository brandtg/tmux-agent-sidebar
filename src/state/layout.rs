use super::{
    AppState, DetachConfirmChoice, Focus, RemoveConfirmChoice, RepoFilter, SpawnField,
    SpawnModalAction,
};
use crate::tmux::PaneAttention;
// Shared with the render side so the animation gate and the `[copied]`
// render window can never drift apart.
use crate::ui::notices::COPIED_FEEDBACK_DURATION;

/// Columns reserved at the header row's left edge for the `☰`
/// overview-grid button: the glyph itself is East-Asian-Wide (two cells
/// per unicode-width) plus one trailing space. Rendered — and
/// clickable — in every header state (toolbar, search input, chyron
/// banner). See [`AppState::spawn_overview_popup`].
pub const OVERVIEW_BUTTON_WIDTH: u16 = 3;

/// Rows the repo popup's footer reserves at the bottom of its inner
/// area: a divider, then the Help entry (M-03 2026-12-08: on a phone
/// keyboard `?` — Shift+/ — is unreachable, so the dropdown is help's
/// tappable path). Shared with the click mapping so the renderer and
/// the hit-test can never disagree about where the list ends.
pub const REPO_MENU_FOOTER_ROWS: usize = 2;

#[derive(Debug, Clone)]
pub struct RowTarget {
    pub pane_id: String,
    /// `true` when this row is a non-agent window rather than an agent
    /// pane. `pane_id` is the window's active pane either way. Used by
    /// activation to jump without summoning a sidebar into the window.
    pub is_window: bool,
}

/// One tappable option row inside the remove-confirm dialog (M-03
/// 2026-12-08): the row's screen rect and the choice a tap fires, with
/// key parity (`y` / `c` / `n`).
#[derive(Debug, Clone)]
pub struct RemoveConfirmTarget {
    pub rect: ratatui::layout::Rect,
    pub choice: RemoveConfirmChoice,
}

/// One tappable region inside the spawn modal (M-03 2026-12-08): an
/// action-row button, or a field row (tap = focus, and on
/// REPO/MODE/AGENT also cycle forward).
#[derive(Debug, Clone)]
pub struct SpawnModalTarget {
    pub rect: ratatui::layout::Rect,
    pub action: SpawnModalAction,
}

/// One tappable choice row inside the mobile-client detach confirm
/// dialog (the header's `⚠` warning): the row's screen rect and the
/// choice a tap fires, with key parity (`y` / `n`). Same per-frame
/// contract as `remove_confirm_targets`.
#[derive(Debug, Clone)]
pub struct ClientDetachTarget {
    pub rect: ratatui::layout::Rect,
    pub choice: DetachConfirmChoice,
}

/// Click target for a detach action in the header menu's Connections
/// section. `tty` names the client the row detaches; `None` marks the
/// section's detach-all-mobile action row. Same per-frame contract as
/// the notices section's copy targets: rewritten while the menu renders,
/// unreachable once it closes.
#[derive(Debug, Clone)]
pub struct ConnectionClickTarget {
    pub area: ratatui::layout::Rect,
    pub tty: Option<String>,
}

impl ConnectionClickTarget {
    pub fn contains(&self, row: u16, col: u16) -> bool {
        point_in_rect(row, col, self.area)
    }
}

/// One visible group header in the rendered list: the group's name and
/// the index of its first selectable row in `pane_row_targets`. Used by
/// `[` / `]` group jumps and by collapse (a collapsed group has no rows,
/// so it is not recorded here).
#[derive(Debug, Clone)]
pub struct GroupStart {
    pub name: String,
    pub row_start: usize,
}

/// Click target for the `+` button rendered at the right edge of each
/// repo-group header in the agents panel. Clicking it opens the spawn
/// modal prefilled for that repo. `session_name` is the tmux session
/// the group's panes live in (the focused pane's session, else the
/// first pane's) — the spawn must create its window in the group's
/// session, not the sidebar's.
#[derive(Debug, Clone)]
pub struct RepoSpawnTarget {
    pub rect: ratatui::layout::Rect,
    pub repo_name: String,
    pub repo_root: String,
    pub session_name: String,
}

/// Click target for the red `×` rendered next to the branch of a
/// sidebar-spawned pane. Clicking it opens the close-pane confirmation
/// for that specific pane.
#[derive(Debug, Clone)]
pub struct SpawnRemoveTarget {
    pub rect: ratatui::layout::Rect,
    pub pane_id: String,
}

/// Click target for a group header row in the agents panel. The whole
/// row folds/unfolds the group; the `+` spawn button and `×` remove
/// marker are matched first in `handle_mouse_click` and win the click
/// when their slice of the row is hit.
#[derive(Debug, Clone)]
pub struct GroupHeaderTarget {
    pub rect: ratatui::layout::Rect,
    pub group_name: String,
}

/// Click target for a window header row (`index:name`) rendered under
/// the group title when the session-mode `@sidebar_session_windows` or
/// its repo-mode counterpart `@sidebar_worktree_windows` is on. The
/// whole row jumps the tmux client to that window.
#[derive(Debug, Clone)]
pub struct WindowHeaderTarget {
    pub rect: ratatui::layout::Rect,
    pub session_name: String,
    pub window_index: i64,
}

/// Click target for one rendered TODO item. `rect` spans every wrapped
/// line of the item for hit-testing. A click on `checkbox_rect` (the
/// marker column of the item's first visible line) toggles the
/// checkbox; a click on the rest of `rect` selects the item and — when
/// it is already selected — opens the editor (Google Tasks'
/// click-the-text-to-edit convention).
#[derive(Debug, Clone)]
pub struct TodoRowTarget {
    pub rect: ratatui::layout::Rect,
    /// `None` when the item's first line is scrolled out of view, in
    /// which case every visible line is the text target.
    pub checkbox_rect: Option<ratatui::layout::Rect>,
    pub index: usize,
}

/// Ephemeral render output cached for click hit-testing.
///
/// Every field here is **rewritten on every frame** by the UI layer and
/// only read by event handlers (mouse/keyboard) before the next render.
/// Bundling them under `state.layout` makes the "frame-scoped vs
/// persistent state" boundary visible at a glance, since the rest of
/// `AppState` only holds data that survives across frames.
#[derive(Debug, Clone, Default)]
pub struct FrameLayout {
    /// Filtered pane list, in the order the UI rendered them. Index
    /// matches `GlobalState::selected_pane_row`.
    pub pane_row_targets: Vec<RowTarget>,
    /// Visible group headers in render order, with the first selectable
    /// row index of each. Collapsed groups contribute no rows and are
    /// therefore absent. Used by `[` / `]` and collapse.
    pub group_starts: Vec<GroupStart>,
    /// Maps each rendered text line in the agents panel back to a row in
    /// `pane_row_targets`. `None` for header/blank lines that should not
    /// route clicks to a pane.
    pub line_to_row: Vec<Option<usize>>,
    /// X column of the merged menu button in the header row. `None`
    /// before the first render. Used for click hit-testing.
    pub menu_button_col: Option<u16>,
    /// Tappable option rows inside the remove-confirm dialog (M-03
    /// 2026-12-08), one per rendered `[y]`/`[c]`/`[n]` row. Rewritten
    /// every frame the dialog renders; routing is gated on
    /// `is_remove_confirm_open`, so stale entries after a close are
    /// unreachable.
    pub remove_confirm_targets: Vec<RemoveConfirmTarget>,
    /// Tappable choice rows inside the mobile-client detach confirm
    /// dialog (the header's `⚠` warning), one per rendered `[y]`/`[n]`
    /// row. Same per-frame contract as `remove_confirm_targets`.
    pub client_detach_targets: Vec<ClientDetachTarget>,
    /// Tappable regions inside the spawn modal (M-03 2026-12-08): the
    /// `[ Spawn ]` / `[ Cancel ]` action buttons plus one target per
    /// field row. Same per-frame contract as `remove_confirm_targets`.
    pub spawn_modal_targets: Vec<SpawnModalTarget>,
    /// Click regions for the detach actions in the header menu's
    /// Connections section: one per rendered `[detach]` row plus the
    /// section's detach-all-mobile row. Rewritten while the menu
    /// renders; cleared when the section is absent or the menu closes.
    pub connection_targets: Vec<ConnectionClickTarget>,
    /// Screen row of the single header row (toolbar, or the chyron
    /// while it overlays the toolbar). Defaults to 0 for callers that
    /// have not rendered a frame yet.
    pub toolbar_row: u16,
    /// Width the chyron banner may occupy as of the last render: the
    /// header row minus the overview button's columns and the right
    /// corner's (the menu button, plus the mobile-client warning glyph
    /// when it shows). The chyron's ticker math (display window, scroll
    /// target) must use exactly the width the renderer scrolls the
    /// banner against — measuring against the full row closed the
    /// display window before an overflowing banner finished scrolling
    /// (audit 2026-11-25 H-UI-1). `None` before the first frame.
    pub banner_width: Option<u16>,
    /// Click regions for the `[+]` spawn button rendered at the right
    /// edge of each repo-group header. One entry per visible repo group.
    pub repo_spawn_targets: Vec<RepoSpawnTarget>,
    /// Click regions for the red `×` remove marker rendered next to the
    /// branch of each sidebar-spawned pane. One entry per visible row.
    pub spawn_remove_targets: Vec<SpawnRemoveTarget>,
    /// Click regions for group header rows: clicking anywhere on a
    /// header toggles that group's collapsed state. One entry per
    /// rendered header, expanded or collapsed.
    pub group_header_targets: Vec<GroupHeaderTarget>,
    /// Click regions for window header rows (`index:name` under a
    /// group title): clicking anywhere on one switches the tmux client
    /// to that window. One entry per rendered header.
    pub window_header_targets: Vec<WindowHeaderTarget>,
    /// Click regions for rendered TODO items, one per visible item.
    pub todo_row_targets: Vec<TodoRowTarget>,
    /// Click region for the inline "add TODO" input line, when open.
    pub todo_input_rect: Option<ratatui::layout::Rect>,
    /// The TODO panel's on-screen area (zero-height when hidden). Used to
    /// route mouse-wheel scrolling to the panel instead of the agent list.
    pub todo_area: ratatui::layout::Rect,
    /// Click regions for rendered project TODO items, one per visible
    /// item of the project section stacked above the manual panel.
    pub project_todo_row_targets: Vec<TodoRowTarget>,
    /// The project TODO section's on-screen area (zero-height when
    /// hidden or the project has no checklist file).
    pub project_todo_area: ratatui::layout::Rect,
    /// The flash banner's on-screen rect, recorded by the render pass on
    /// every frame where one is painted. The banner `Clear`s and repaints
    /// its row, so click targets underneath must go inert for the
    /// banner's lifetime (audit 2026-11-19 B2). `None` when the last
    /// frame painted no banner.
    pub flash_rect: Option<ratatui::layout::Rect>,
}

pub(super) fn point_in_rect(row: u16, col: u16, rect: ratatui::layout::Rect) -> bool {
    rect.contains(ratatui::layout::Position { x: col, y: row })
}

impl AppState {
    /// Whether anything on screen is mid-animation and needs the 200ms
    /// spinner tick to keep repainting (audit B-50): a running agent's
    /// spinner pulse, a done-but-unseen attention pulse, a non-agent
    /// task/process pulse, a chyron banner inside its display window,
    /// the feedback flash banner, the notices `[copied]` label, a todo
    /// row's yank highlight, and the spawn/remove modals' working
    /// indicator. When none of these hold, the event loop skips the
    /// timer-driven redraw and idles at the refresh cadence instead of
    /// repainting a static frame at 5 Hz.
    pub(crate) fn has_active_animation(&self) -> bool {
        // Agent rows: the running spinner pulses via SPINNER_PULSE, and
        // a done-but-unseen flag pulses via DONE_PULSE (both fed by
        // `spinner_frame`).
        let agent_animating = self.repo_groups.iter().any(|group| {
            group.panes.iter().any(|(pane, _)| {
                pane.status == crate::tmux::PaneStatus::Running
                    || pane.attention == PaneAttention::Done
            })
        });
        // Non-agent window rows: a Task-classified foreground command
        // and a pending finished flash both pulse via PROCESS_PULSE.
        let window_animating = self.other_windows.values().flatten().any(|window| {
            window.status == crate::tmux::WindowStatus::Task
                || window.attention == PaneAttention::Done
                || self
                    .pane_states
                    .get(&window.pane_id)
                    .is_some_and(|runtime| runtime.window_finished.is_some())
        });
        let chyron_showing = self.chyron.is_showing(self);
        let banner_showing = self.flash_showing();
        let copied_showing = self
            .notices
            .copied_at
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() < COPIED_FEEDBACK_DURATION);
        // A yanked todo row's accent highlight repaints until it lapses.
        let todo_yank_showing = self.todos.yank_flash_showing();
        let project_todo_yank_showing = self.project_todos.yank_flash_showing();
        let modal_working = self.is_spawn_input_working() || self.is_remove_confirm_working();
        agent_animating
            || window_animating
            || chyron_showing
            || banner_showing
            || copied_showing
            || todo_yank_showing
            || project_todo_yank_showing
            || modal_working
    }

    pub fn rebuild_row_targets(&mut self) {
        // Reset stale repo filter if the repo no longer exists. The local
        // reset must happen here — the list this frame renders is wrong
        // otherwise — but the shared write is deferred to the snapshot
        // fold / reload branch (see `flush_pending_repo_filter_reset`):
        // this builder also runs from per-keystroke paths, and a tmux
        // write from here lets one instance's momentarily-empty grouping
        // flip the shared filter for everyone, per rebuild (audit
        // 2026-11-21 F-2). Fresh sidebar instances still land clean, one
        // tick later. Uses the same match rule as the renderer
        // (`matches_group`) so a bare name typed for a `⎇`-titled
        // worktree group is not mistaken for stale.
        let stale = matches!(self.global.repo_filter, RepoFilter::Repo(_))
            && !self
                .repo_groups
                .iter()
                .any(|g| self.global.repo_filter.matches_group(&g.name));
        // The startup git-info cold window holds the reset off (audit
        // B-15): with no resolved git metadata yet, worktree and subdir
        // panes group under their raw cwd basenames, which cannot match
        // a filter naming the repo — treating that as stale made every
        // freshly opened sidebar wipe the shared `@sidebar_repo_filter`
        // to All and broadcast the wipe to every open one. The hold
        // releases when the git-info worker's first reply merges; a
        // filter that genuinely names a dead repo resets on the first
        // fold after that.
        if stale && !self.global.repo_filter_reset_held() {
            self.global.repo_filter = RepoFilter::All;
            self.global.mark_repo_filter_reset_pending();
        }

        // Remember which pane the cursor was on before the target list is
        // rebuilt, so a rebuild that still contains it can keep the cursor
        // there instead of clamping to an unrelated index.
        let previous_pane_id = self
            .layout
            .pane_row_targets
            .get(self.global.selected_pane_row)
            .map(|target| target.pane_id.clone());
        // Also remember where in its group that pane sat: when the pane
        // is gone after the rebuild, the cursor re-anchors by position
        // within the same group instead of clamping to the global last
        // row — which can be a different group entirely and made the
        // selection drift (and later snap back down when the pane
        // returned) on every row removal outside a search.
        let previous_anchor = self.current_group_index().map(|index| {
            let group = &self.layout.group_starts[index];
            (
                group.name.clone(),
                self.global.selected_pane_row - group.row_start,
            )
        });

        self.layout.pane_row_targets.clear();
        self.layout.group_starts.clear();
        // Lowered once for the whole pass, mirroring row_collector::collect
        // (audit 2026-11-19 B6).
        let query_lower = self.search.lowercased_query();
        // Single source for the four row-index rules, shared with
        // `row_collector::collect` (audit 2026-11-21 F-10).
        let plan_ctx = crate::group::RowPlanContext {
            repo_filter: &self.global.repo_filter,
            collapsed_groups: &self.global.collapsed_groups,
            group_by: self.global.group_by,
            show_windows: self.global.show_windows,
            all_windows: &self.other_windows,
        };
        // The two exits must agree on `collapsed_cursor_group` (audit
        // 2026-11-21 F-13). The park exists so `z` can resolve a fold
        // when every row is hidden *behind folds* — see the empty-list
        // exit below for when it survives.
        for group in &self.repo_groups {
            // The per-row matchers are the same `search_matches_*` the
            // renderer passes, over the same lowered query.
            let plan = crate::group::plan_group_rows(
                group,
                &plan_ctx,
                self.search_matches_group(&query_lower, group),
                |pane, git| self.search_matches_pane(&query_lower, pane, git),
                |window| self.search_matches_window(&query_lower, window),
            );
            if !plan.passes_repo_filter {
                continue;
            }
            // Collapsed groups render their header but no rows. They are
            // not selectable and contribute nothing to the target list or
            // the header counts.
            if plan.collapsed {
                continue;
            }
            // The agreed row order — `ordered_group_rows` over the
            // plan's filtered sets — is the coordinate space both this
            // builder and `row_collector::collect` use, so the selection
            // index and the rendered `row_index` cannot drift.
            let rows = plan.rows;
            if rows.is_empty() {
                continue;
            }
            self.layout.group_starts.push(GroupStart {
                name: group.name.clone(),
                row_start: self.layout.pane_row_targets.len(),
            });
            for row in rows {
                let target = match row {
                    crate::group::GroupRow::Agent((pane, _)) => RowTarget {
                        pane_id: pane.pane_id.clone(),
                        is_window: false,
                    },
                    crate::group::GroupRow::Window(window) => RowTarget {
                        pane_id: window.pane_id.clone(),
                        is_window: true,
                    },
                };
                self.layout.pane_row_targets.push(target);
            }
        }

        let len = self.layout.pane_row_targets.len();
        if len == 0 {
            // No rows to select — reset the cursor so a later, larger view
            // cannot inherit a stale index and auto-scroll down to it. The
            // parked group survives only while it still names a group this
            // view can reopen: it must be folded and still pass the repo
            // filter. Requiring the filter pass keeps both ends honest —
            // collapsing the filtered-in group with `z` used to have its
            // park wiped by the *other* repos' filter misses, killing `z`
            // (audit B-36); a park naming a group the filter hides points
            // into a list that is not coming back on this view (audit
            // 2026-11-21 F-13), and a search that emptied every passing
            // group is not fold-made either.
            self.global.selected_pane_row = 0;
            let park_reopenable = self.collapsed_cursor_group.as_ref().is_some_and(|name| {
                self.global.collapsed_groups.contains(name)
                    && self.global.repo_filter.matches_group(name)
            });
            if !park_reopenable {
                self.collapsed_cursor_group = None;
            }
            return;
        }
        // The cursor ends up on a visible row from here on, so a group
        // parked behind the folds is no longer needed.
        self.collapsed_cursor_group = None;
        // Keep the cursor on the same pane when it survives the rebuild
        // (search typing, status changes, refreshes). During an active
        // search, a cursor whose pane fell out of the result set moves to
        // the first match instead of clamping to the last row, which is
        // where the old clamp left it.
        if let Some(previous) = previous_pane_id
            && let Some(index) = self
                .layout
                .pane_row_targets
                .iter()
                .position(|target| target.pane_id == previous)
        {
            self.global.selected_pane_row = index;
            return;
        }
        if self.search.has_query() {
            self.global.selected_pane_row = 0;
        } else if let Some((group_name, offset)) = previous_anchor
            && let Some(start) = self
                .layout
                .group_starts
                .iter()
                .position(|group| group.name == group_name)
        {
            // The cursor's pane is gone but its group survived: hold the
            // cursor's old position within that group, clamped to the
            // group's new size. Clamping to the global last row instead
            // used to walk the cursor into a later group, and the pane's
            // later return then re-anchored the selection back down —
            // the very surprise the pane-id re-anchor was built to kill,
            // surviving via the row-removal path.
            let group_start = self.layout.group_starts[start].row_start;
            let group_len = self
                .layout
                .group_starts
                .get(start + 1)
                .map(|group| group.row_start)
                .unwrap_or(len)
                .saturating_sub(group_start)
                .max(1);
            self.global.selected_pane_row = group_start + offset.min(group_len - 1);
        } else if self.global.selected_pane_row >= len {
            self.global.selected_pane_row = len - 1;
        }
    }

    pub fn is_group_collapsed(&self, name: &str) -> bool {
        self.global.collapsed_groups.contains(name)
    }

    /// Index into `layout.group_starts` of the group containing the
    /// current selection, or `None` when the list is empty.
    fn current_group_index(&self) -> Option<usize> {
        self.layout
            .group_starts
            .iter()
            .rposition(|group| group.row_start <= self.global.selected_pane_row)
    }

    /// Name of the group containing the current selection. When every
    /// row is hidden behind collapsed headers the cursor has no visible
    /// group; the parked group (see `collapsed_cursor_group`) stands in
    /// so `z` keeps toggling the fold that swallowed the cursor.
    pub fn selected_group_name(&self) -> Option<String> {
        if let Some(index) = self.current_group_index() {
            return self
                .layout
                .group_starts
                .get(index)
                .map(|group| group.name.clone());
        }
        self.collapsed_cursor_group.clone()
    }

    /// Select the first row. Returns whether the selection moved.
    pub fn select_first_row(&mut self) -> bool {
        if self.layout.pane_row_targets.is_empty() || self.global.selected_pane_row == 0 {
            return false;
        }
        self.global.selected_pane_row = 0;
        self.selection_moved_by_user();
        true
    }

    /// Select the last row. Returns whether the selection moved.
    pub fn select_last_row(&mut self) -> bool {
        let Some(last) = self.layout.pane_row_targets.len().checked_sub(1) else {
            return false;
        };
        if self.global.selected_pane_row == last {
            return false;
        }
        self.global.selected_pane_row = last;
        self.selection_moved_by_user();
        true
    }

    /// Jump to the first row of the next visible group. No wrap: the last
    /// group is the end of the list.
    pub fn jump_to_next_group(&mut self) -> bool {
        let Some(current) = self.current_group_index() else {
            return false;
        };
        let Some(next) = self.layout.group_starts.get(current + 1) else {
            return false;
        };
        if self.global.selected_pane_row == next.row_start {
            return false;
        }
        self.global.selected_pane_row = next.row_start;
        self.selection_moved_by_user();
        true
    }

    /// Jump to the first row of the previous visible group. No wrap.
    pub fn jump_to_previous_group(&mut self) -> bool {
        let Some(current) = self.current_group_index() else {
            return false;
        };
        let Some(previous) = current
            .checked_sub(1)
            .and_then(|i| self.layout.group_starts.get(i))
        else {
            return false;
        };
        if self.global.selected_pane_row == previous.row_start {
            return false;
        }
        self.global.selected_pane_row = previous.row_start;
        self.selection_moved_by_user();
        true
    }

    /// Cycle to the next row carrying an attention flag, wrapping around
    /// the list. Returns false when no other row needs attention.
    pub fn jump_to_next_attention(&mut self) -> bool {
        let len = self.layout.pane_row_targets.len();
        if len == 0 {
            return false;
        }
        // One lookup map instead of per-row scans: window rows resolved
        // their attention by linearly sweeping every `other_windows`
        // entry for *each* candidate row — O(rows × windows) per
        // keypress (audit 2026-11-16 J6). The agent half did the same
        // through `pane_by_id`'s linear sweep per candidate row —
        // O(rows × panes) (audit 2026-11-19 A7) — so both halves read
        // one map each.
        let window_attention: std::collections::HashMap<&str, PaneAttention> = self
            .other_windows
            .values()
            .flat_map(|windows| windows.iter())
            .map(|window| (window.pane_id.as_str(), window.attention))
            .collect();
        let agent_attention: std::collections::HashMap<&str, PaneAttention> = self
            .repo_groups
            .iter()
            .flat_map(|group| group.panes.iter())
            .map(|(pane, _)| (pane.pane_id.as_str(), pane.attention))
            .collect();
        let current = self.global.selected_pane_row.min(len - 1);
        for offset in 1..len {
            let index = (current + offset) % len;
            let Some(target) = self.layout.pane_row_targets.get(index) else {
                continue;
            };
            let attention = if target.is_window {
                window_attention
                    .get(target.pane_id.as_str())
                    .copied()
                    .unwrap_or(PaneAttention::None)
            } else {
                agent_attention
                    .get(target.pane_id.as_str())
                    .copied()
                    .unwrap_or(PaneAttention::None)
            };
            if attention != PaneAttention::None {
                self.global.selected_pane_row = index;
                self.selection_moved_by_user();
                return true;
            }
        }
        false
    }

    /// Bookkeeping every user-driven selection move shares: the render's
    /// auto-scroll follows the selection again, and (while a search is
    /// not being navigated) the pre-search restore point is superseded —
    /// `g`/`G`/`[`/`]`/`a` used to skip it, letting a later Esc teleport
    /// back to a row the user had long walked away from (audit B-58).
    fn selection_moved_by_user(&mut self) {
        self.scrolls.panes.follow_selection = true;
        self.supersede_pre_search_cursor();
    }

    /// Fold or unfold every group from one key: with every visible group
    /// expanded, `Z` collapses them all; the moment any of them is
    /// collapsed — none or N-1 expanded — it expands everything back.
    /// Only visible groups count: stale persisted names and groups the
    /// repo filter hides are not part of the list. The cursor's group is
    /// parked on the collapse path so `z` reopens it from the
    /// fully-folded list, and the expand path lands the cursor on the
    /// parked group's first row (vim's za/zR behavior). Returns false
    /// when there is no visible group to act on.
    pub fn toggle_all_groups(&mut self) -> bool {
        let visible: std::collections::HashSet<String> = self
            .repo_groups
            .iter()
            .filter(|group| self.global.repo_filter.matches_group(&group.name))
            .map(|group| group.name.clone())
            .collect();
        if visible.is_empty() {
            return false;
        }
        let all_expanded = visible
            .iter()
            .all(|name| !self.global.collapsed_groups.contains(name));
        if all_expanded {
            if let Some(name) = self.selected_group_name() {
                self.collapsed_cursor_group = Some(name);
            }
            self.global.collapsed_groups.extend(visible);
            self.global.queue_collapsed_save();
            self.rebuild_row_targets();
            return true;
        }
        let parked = self.collapsed_cursor_group.clone();
        self.global.collapsed_groups.clear();
        self.global.queue_collapsed_save();
        self.rebuild_row_targets();
        if let Some(name) = parked
            && let Some(start) = self
                .layout
                .group_starts
                .iter()
                .find(|group| group.name == name)
        {
            self.global.selected_pane_row = start.row_start;
        }
        true
    }

    /// Collapse or expand the group containing the current selection.
    /// After collapsing, the old selection pane is gone, so the rebuild
    /// keeps the cursor at the same index — which is now the first row of
    /// the next group (or the last row when the collapsed group was last).
    pub fn toggle_selected_group_collapse(&mut self) -> bool {
        let Some(name) = self.selected_group_name() else {
            return false;
        };
        self.toggle_group_collapse(&name)
    }

    /// Collapse or expand a named group. The click path lands here
    /// straight from the header's hit rect (see
    /// [`GroupHeaderTarget`]); the keyboard path resolves the
    /// selection's group first, via
    /// [`Self::toggle_selected_group_collapse`]. The rebuild shifts the
    /// cursor the same way the keyboard path does.
    pub fn toggle_group_collapse(&mut self, name: &str) -> bool {
        let collapsing = !self.global.collapsed_groups.contains(name);
        // When the fold takes the cursor's own group, remember it: with
        // no visible row left, the cursor has no group to resolve
        // against and `z` would go dead (the pre-park bug behind
        // "collapse everything and the keyboard stops working").
        if collapsing && self.selected_group_name().as_deref() == Some(name) {
            self.collapsed_cursor_group = Some(name.to_string());
        }
        // Reopening the parked group moves the cursor onto the fold's
        // first line — vim's `za` on a closed fold — instead of the
        // rebuild's clamp to the last row of the list.
        let reopen_parked = !collapsing
            && self.current_group_index().is_none()
            && self.collapsed_cursor_group.as_deref() == Some(name);
        if !self.global.collapsed_groups.remove(name) {
            self.global.collapsed_groups.insert(name.to_string());
        }
        self.global.queue_collapsed_save();
        self.rebuild_row_targets();
        if reopen_parked
            && let Some(start) = self
                .layout
                .group_starts
                .iter()
                .find(|group| group.name == name)
        {
            self.global.selected_pane_row = start.row_start;
        }
        true
    }

    /// Handle a mouse scroll event. `delta` is expressed in full-size row
    /// lines (one wheel notch = 3 lines = one agent row). A compact row is
    /// a single line, so in compact mode a notch collapses to one line —
    /// otherwise each notch skips three panes. When the pointer sits over
    /// the TODO panel, the same delta scrolls that panel instead.
    pub fn handle_mouse_scroll(&mut self, delta: isize, row: u16) {
        // A modal owns the screen while it is open: wheel events must
        // not move the hidden background list — the viewport would drift
        // with no visible cause and stay wrong after the popup closes
        // (audit 2026-11-25 M-inp-1). The help overlay is the one modal
        // with scrollable content, so the wheel scrolls it like j/k.
        if self.is_help_open() {
            self.scroll_help(delta);
            return;
        }
        if self.is_popup_open() {
            return;
        }
        if self.project_todos.visible
            && point_in_rect(
                row,
                self.layout.project_todo_area.x,
                self.layout.project_todo_area,
            )
        {
            // Same wheel contract as the manual panel: the viewport is
            // the user's until a selection move re-arms follow.
            self.scrolls.project_todos.follow_selection = false;
            self.scrolls.project_todos.scroll(delta);
            return;
        }
        if self.todos.visible && point_in_rect(row, self.layout.todo_area.x, self.layout.todo_area)
        {
            // A wheel scroll is the user's viewport, not a selection
            // move: stop the render's auto-scroll from snapping the
            // viewport back to the selection until a selection move
            // re-arms it (audit B-17).
            self.scrolls.todos.follow_selection = false;
            self.scrolls.todos.scroll(delta);
            return;
        }
        let lines = if self.effective_compact() {
            delta.signum()
        } else {
            delta
        };
        // Same for the agent list (audit B-17).
        self.scrolls.panes.follow_selection = false;
        self.scrolls.panes.scroll(lines);
    }

    /// Handle a mouse click on the chyron row (the panel's top row).
    /// The event names a pane: the click selects that pane's row and
    /// the render's auto-scroll brings it into view. It does not jump
    /// into the pane — Enter/Right remain the explicit jump, matching
    /// list-row clicks. A blank chyron (nothing has fired) is inert.
    pub fn handle_chyron_click(&mut self) {
        let Some(event) = self.chyron.current.clone() else {
            return;
        };
        if let Some(row_index) = self
            .layout
            .pane_row_targets
            .iter()
            .position(|target| target.pane_id == event.pane_id)
        {
            // The click hands the keyboard to the agents panel: close
            // the TODO edit / add line the way every other focus change
            // does, or the editor stays visibly open and blocks `u` /
            // Ctrl-z while its keys went elsewhere (audit B-38).
            self.todos.editing = None;
            self.todos.adding = None;
            self.todos.adding_list = None;
            self.global.selected_pane_row = row_index;
            self.selection_moved_by_user();
            self.focus_state.focus = Focus::Panes;
            self.global.queue_cursor_save();
        }
    }

    /// Handle a mouse click on the toolbar row. The merged menu button
    /// (`— ▾` / `ⓘ ▾`) is the row's only click target on the right edge;
    /// while the chyron shows, the whole row selects the event's pane
    /// instead (see [`Self::handle_mouse_click`]).
    pub fn handle_secondary_header_click(&mut self, col: u16) {
        if self
            .layout
            .menu_button_col
            .is_some_and(|menu_button_col| col >= menu_button_col)
        {
            self.toggle_repo_popup();
        }
    }

    /// Open the experimental overview grid popup (the header row's `☰`
    /// glyph and the sidebar's `o` key both land here). Fire-and-forget:
    /// a detached tmux client owns the popup, and failures surface in
    /// the flash banner.
    pub fn spawn_overview_popup(&mut self) {
        if let Err(e) = crate::cli::spawn_overview_popup_detached() {
            self.set_flash_error(format!("overview: {e}"));
        }
    }

    /// Handle mouse click in agents panel. Maps screen row to agent row
    /// via line_to_row (adjusted for scroll offset) and activates that pane.
    /// Row 0 is the single header row: while the chyron shows it selects
    /// the event's pane, otherwise it routes toolbar clicks (the merged
    /// menu button). Rows below map into the scrollable list.
    pub fn handle_mouse_click(&mut self, row: u16, col: u16) {
        // Any click hands the keyboard back: list mode (docs/
        // hotkey-mnemonics.md scheme C) is a keyboard-only layer — the
        // click drops it and acts normally.
        if self.todos.list_mode {
            self.todos.list_mode = false;
        }
        if self.is_repo_popup_open() {
            if let Some(area) = self.repo_popup_area()
                && point_in_rect(row, col, area)
            {
                // Skip clicks on the popup chrome (top border). Rows in
                // the notices section are click-to-copy via the copy
                // targets; rows in the Connections section are
                // click-to-detach via the connection targets (matched
                // first: the section header's detach-all-mobile row, or
                // a single client's row — the tty clones out before the
                // mutable detach call); rows in the repo list select +
                // confirm; the footer's Help row opens the help overlay
                // (M-03 2026-12-08: the menu is help's tappable path
                // now that the toolbar carries no `?`).
                if let Some(action) = self.connection_action_at(row, col) {
                    match action {
                        Some(tty) => self.detach_client(&tty),
                        None => self.detach_mobile_clients(),
                    }
                    return;
                }
                if let Some(agent) = self.notices_copy_target_at(row, col).map(str::to_string) {
                    self.copy_notices_prompt(&agent);
                    return;
                }
                if row > area.y {
                    let repo_start = self.repo_popup_repo_start() as usize;
                    let inner_row = (row - area.y - 1) as usize;
                    let inner_height = (area.height as usize).saturating_sub(2);
                    // The footer owns the inner area's last rows: the
                    // Help entry opens help, everything mapped into the
                    // footer (the divider, the bottom border) is inert.
                    if inner_row + REPO_MENU_FOOTER_ROWS >= inner_height {
                        if inner_row == inner_height.saturating_sub(1) {
                            self.open_help_popup();
                        }
                        return;
                    }
                    if inner_row >= repo_start {
                        let item_index = inner_row - repo_start;
                        // Rows the renderer reserved for the `N more ↓`
                        // scroll indicator are not repo rows (audit
                        // 2026-11-25 M-UI-3); the mapping must mirror
                        // the render geometry exactly — including the
                        // one-row window where the list keeps its only
                        // row and the indicator stands down (B-62), and
                        // the footer rows the list never renders into.
                        let visible_rows = inner_height
                            .saturating_sub(repo_start)
                            .saturating_sub(REPO_MENU_FOOTER_ROWS);
                        let overflowing = self.repo_names().len() > visible_rows;
                        let repo_rows = if overflowing && visible_rows > 1 {
                            visible_rows - 1
                        } else {
                            visible_rows
                        };
                        if item_index < repo_rows {
                            let absolute = self.repo_popup_scroll() + item_index;
                            if absolute < self.repo_names().len() {
                                self.set_repo_popup_selected(absolute);
                                self.confirm_repo_popup();
                            }
                        }
                    }
                }
                return;
            }
            self.close_repo_popup();
            return;
        }
        if self.is_help_open() {
            // The overlay spans the whole sidebar, so every click lands
            // "inside" it — and the old inside-is-inert rule made it
            // unclosable by mouse (M-03 2026-12-08): the only exits were
            // Esc and `?`, keys a phone does not have. It has no
            // clickable content, so any tap dismisses it — the
            // click-outside-to-close convention the other popups follow,
            // with no outside left to click.
            self.close_help_popup();
            return;
        }
        if self.is_todo_move_popup_open() {
            if let Some(area) = self.todo_move_popup_area()
                && point_in_rect(row, col, area)
            {
                // Rows below the top border are list rows (scroll +
                // inner row); when the list overflows the window, the
                // renderer reserves the last row for the scroll
                // indicator and that row is not a list row — the same
                // mapping the repo popup's click handler mirrors. A
                // click on a list row selects and confirms.
                if row > area.y {
                    let names = self.todo_move_targets().len();
                    let inner_row = (row - area.y - 1) as usize;
                    let visible_rows = (area.height as usize).saturating_sub(2);
                    let overflowing = names > visible_rows;
                    let list_rows = if overflowing && visible_rows > 1 {
                        visible_rows - 1
                    } else {
                        visible_rows
                    };
                    if inner_row < list_rows {
                        let absolute = self.todo_move_popup_scroll() + inner_row;
                        if absolute < names {
                            self.set_todo_move_popup_selected(absolute);
                            self.confirm_todo_move_popup();
                        }
                    }
                }
                return;
            }
            self.close_todo_move_popup();
            return;
        }
        if self.is_spawn_input_open() {
            if let Some(area) = self.spawn_input_popup_area()
                && point_in_rect(row, col, area)
            {
                // Inside the modal only the recorded targets act — the
                // action-row buttons and the field rows (M-03
                // 2026-12-08); everything else stays inert. While the
                // spawn runs on its worker thread the taps stand down,
                // same contract as the keyboard path (only Esc passes).
                if self.is_spawn_input_working() {
                    return;
                }
                if let Some(action) = self
                    .layout
                    .spawn_modal_targets
                    .iter()
                    .find(|t| point_in_rect(row, col, t.rect))
                    .map(|t| t.action)
                {
                    match action {
                        SpawnModalAction::Confirm => self.confirm_spawn_input(),
                        SpawnModalAction::Cancel => self.close_spawn_input(),
                        SpawnModalAction::Field(field) => {
                            self.spawn_input_select_field(field);
                            if field != SpawnField::Name {
                                // One tap = one `→`: focus the field and
                                // advance its value. NAME is a text
                                // input — the tap only moves the cursor
                                // there.
                                self.spawn_input_cycle(1);
                            }
                        }
                    }
                }
                return;
            }
            self.close_spawn_input();
            return;
        }
        if self.is_remove_confirm_open() {
            if let Some(area) = self.remove_confirm_popup_area()
                && point_in_rect(row, col, area)
            {
                // The option rows are tappable with key parity (M-03
                // 2026-12-08); the rest of the dialog stays inert. While
                // the removal runs the taps stand down, same contract as
                // the keyboard path (only Esc passes).
                if self.is_remove_confirm_working() {
                    return;
                }
                if let Some(choice) = self
                    .layout
                    .remove_confirm_targets
                    .iter()
                    .find(|t| point_in_rect(row, col, t.rect))
                    .map(|t| t.choice)
                {
                    match choice {
                        RemoveConfirmChoice::WindowAndWorktree => {
                            self.confirm_remove(crate::worktree::RemoveMode::WindowAndWorktree)
                        }
                        RemoveConfirmChoice::WindowOnly => {
                            self.confirm_remove(crate::worktree::RemoveMode::WindowOnly)
                        }
                        RemoveConfirmChoice::Cancel => self.close_remove_confirm(),
                    }
                }
                return;
            }
            self.close_remove_confirm();
            return;
        }
        if self.is_client_detach_confirm_open() {
            if let Some(area) = self.client_detach_confirm_popup_area()
                && point_in_rect(row, col, area)
            {
                // Same contract as the remove-confirm dialog: the
                // option rows are tappable with key parity, the rest of
                // the dialog stays inert.
                if let Some(choice) = self
                    .layout
                    .client_detach_targets
                    .iter()
                    .find(|t| point_in_rect(row, col, t.rect))
                    .map(|t| t.choice)
                {
                    match choice {
                        DetachConfirmChoice::Detach => self.confirm_client_detach(),
                        DetachConfirmChoice::Cancel => self.close_client_detach_confirm(),
                    }
                }
                return;
            }
            self.close_client_detach_confirm();
            return;
        }

        // The flash banner Clear-paints over the panel's bottom row for
        // its ~4s lifetime; the targets under it must not fire. Clicking
        // the banner text used to toggle the invisible todo item (or
        // activate the hidden agent row) beneath it (audit 2026-11-19
        // B2). Checked before the toolbar row so a banner on a
        // one-row-tall panel still wins.
        if self.flash_showing()
            && self
                .layout
                .flash_rect
                .is_some_and(|rect| point_in_rect(row, col, rect))
        {
            return;
        }

        // The single header row hosts the toolbar, or the chyron while
        // one is showing. Row defaults match the normal layout for
        // callers (tests) that have not rendered a frame yet. The `☰`
        // overview button owns the row's first columns in every state —
        // clicking it opens the grid. Over the banner, the button's
        // corner columns still route to the toolbar handler — the menu
        // button never stops being clickable; anything else on the row
        // selects the event's pane.
        let toolbar_row = self.layout.toolbar_row;
        if toolbar_row == row {
            let over_button = self
                .layout
                .menu_button_col
                .is_some_and(|menu_button_col| col >= menu_button_col);
            if col < OVERVIEW_BUTTON_WIDTH {
                self.spawn_overview_popup();
            } else if !over_button
                && self
                    .warning_button_col()
                    .is_some_and(|warning_col| col >= warning_col)
            {
                // The mobile-client warning pair (glyph + trailing
                // space): the click opens the detach confirmation
                // dialog — the detach itself only runs on confirm, so a
                // stray tap never drops a client. Like the menu button,
                // it stays clickable while the chyron shows over the
                // row.
                self.open_client_detach_confirm();
            } else if self.chyron.is_showing(self) && !over_button {
                self.handle_chyron_click();
            } else {
                self.handle_secondary_header_click(col);
            }
            return;
        }

        // Check the `+` spawn buttons before the pane-row fallback so a
        // click on the button doesn't also shift the pane selection.
        if let Some((_, repo_root, session_name, anchor_y)) = self
            .layout
            .repo_spawn_targets
            .iter()
            .find(|t| point_in_rect(row, col, t.rect))
            .map(|t| {
                (
                    t.repo_name.clone(),
                    t.repo_root.clone(),
                    t.session_name.clone(),
                    t.rect.y,
                )
            })
        {
            self.open_spawn_input_for_repo(
                crate::group::path_basename(&repo_root).to_string(),
                repo_root,
                session_name,
                Some(anchor_y),
                String::new(),
                false,
            );
            return;
        }

        // Check the red `×` remove markers next to spawn-created branches.
        if let Some(pane_id) = self
            .layout
            .spawn_remove_targets
            .iter()
            .find(|t| point_in_rect(row, col, t.rect))
            .map(|t| t.pane_id.clone())
        {
            self.open_remove_confirm_for_pane(pane_id);
            return;
        }

        // Check group header rows next: a click anywhere on a header
        // toggles that group's fold (same state the `z` key writes). The
        // `+` / `×` targets above are matched first and keep their slice
        // of the header row.
        if let Some(name) = self
            .layout
            .group_header_targets
            .iter()
            .find(|t| point_in_rect(row, col, t.rect))
            .map(|t| t.group_name.clone())
        {
            self.toggle_group_collapse(&name);
            // The header lives in the agents panel, so the click acts
            // from Panes focus — a recovery click must not leave the
            // fold keys dead one press later. The TODO panel keeps the
            // keyboard while an edit or add is open, though: silently
            // abandoning it would be worse than the extra Esc.
            if self.todos.editing.is_none() && self.todos.adding.is_none() {
                self.focus_state.focus = Focus::Panes;
            }
            self.global.queue_cursor_save();
            return;
        }

        // Window header rows next (`index:name` under a group title):
        // a click jumps the tmux client to the window the header names,
        // same full-row convention as the fold target above. They never
        // share a row with the `+` / `×` markers, so ordering against
        // those is only about keeping the precedence readable.
        if let Some((session_name, window_index)) = self
            .layout
            .window_header_targets
            .iter()
            .find(|t| point_in_rect(row, col, t.rect))
            .map(|t| (t.session_name.clone(), t.window_index))
        {
            self.jump_to_window(&session_name, window_index);
            // Same Panes-focus rule as the group header above: the
            // click acted inside the agents panel. No cursor save, and
            // no cursor move to save — window headers are client
            // navigation, not selection; the destination window's
            // sidebar owns and reconciles its own cursor
            // (docs/state-management.md; audit 2026-11-21 F-14).
            if self.todos.editing.is_none() && self.todos.adding.is_none() {
                self.focus_state.focus = Focus::Panes;
            }
            return;
        }

        // The TODO panel sits below the list area, so its screen rows would
        // otherwise fall through to the pane-row mapping. Claim every click
        // inside the panel: the checkbox column toggles, the item text
        // selects (a second click on the selection opens the editor), the
        // open input line re-opens insert mode, and header/empty space is
        // inert.
        if self.todos.visible && point_in_rect(row, col, self.layout.todo_area) {
            // A click that hands the keyboard to the TODO panel must
            // first close the `/` input line: the panel would otherwise
            // own the keystrokes while the header still renders a
            // live-looking search box (audit 2026-11-25 M-inp-2). The
            // query stays applied — the click is a focus change, not a
            // filter change.
            self.finish_search();
            if let Some(rect) = self.layout.todo_input_rect
                && point_in_rect(row, col, rect)
            {
                // Insert mode already owns the line: a click inside it
                // must not reset the buffer.
                if !self.todos.input_open() {
                    self.begin_todo_add();
                }
                return;
            }
            // An edit owns the keyboard; clicks elsewhere in the panel
            // must not toggle a different item underneath it. The add
            // draft and the new-list name line are the same: a click
            // would silently discard them (audit B-38).
            if self.todos.input_open() {
                return;
            }
            if let Some(target) = self
                .layout
                .todo_row_targets
                .iter()
                .find(|t| point_in_rect(row, col, t.rect))
            {
                // The marker column is a checklist click; the text only
                // selects, and a click on the already-selected item opens
                // the editor — two-step so a stray click never edits by
                // surprise (the first click also focuses the panel, which
                // is the second click's precondition).
                let on_checkbox = target
                    .checkbox_rect
                    .is_some_and(|rect| point_in_rect(row, col, rect));
                let already_selected = self.todos.selected == target.index;
                self.todos.selected = target.index;
                self.focus_state.focus = Focus::Todos;
                // A click is a selection move: the render's auto-scroll
                // follows it again (audit B-17).
                self.scrolls.todos.follow_selection = true;
                if on_checkbox {
                    self.toggle_todo_selected();
                } else if already_selected {
                    self.begin_todo_edit();
                }
            }
            return;
        }

        // The project TODO section, stacked directly above the manual
        // panel: same claiming contract. The checkbox column toggles
        // the file line; the text selects (the section has no editor,
        // so a second click does nothing more).
        if self.project_todos.visible && point_in_rect(row, col, self.layout.project_todo_area) {
            self.finish_search();
            // An open add draft or edit in the manual panel owns the
            // keyboard: a click must not silently discard it (audit
            // B-38, same rule as clicks inside the manual panel).
            if self.todos.input_open() {
                return;
            }
            if let Some(target) = self
                .layout
                .project_todo_row_targets
                .iter()
                .find(|t| point_in_rect(row, col, t.rect))
            {
                let on_checkbox = target
                    .checkbox_rect
                    .is_some_and(|rect| point_in_rect(row, col, rect));
                self.project_todos.selected = target.index;
                self.focus_state.focus = Focus::ProjectTodos;
                self.scrolls.project_todos.follow_selection = true;
                if on_checkbox {
                    self.toggle_project_todo_at(target.index);
                }
            }
            return;
        }

        // The list starts below the single header row. The header's
        // screen row is `layout.toolbar_row` — 0 today only because the
        // panel always occupies the whole terminal; deriving the offset
        // keeps every click landing on its row if the panel ever gains a
        // top offset (audit 2026-11-25 L-state-3, which hardcoded the
        // `saturating_sub(1)`).
        let header_rows = self.layout.toolbar_row.saturating_add(1);
        let line_index = row.saturating_sub(header_rows) as usize + self.scrolls.panes.offset;
        if let Some(Some(agent_row)) = self.layout.line_to_row.get(line_index) {
            // M-02 2026-12-08: in popup mode the first tap on a row only
            // selects it. A mistap must not eject the user from the
            // sidebar — inside a popup re-entry costs a key press, and
            // the jump (a switch-client chain) closes the popup outright.
            // Tapping the already-selected row, or pressing Enter, jumps.
            // Desktop keeps the documented click-to-select-and-jump
            // convention.
            let already_selected = self.global.selected_pane_row == *agent_row
                && self.focus_state.focus == Focus::Panes;
            self.global.selected_pane_row = *agent_row;
            self.global.queue_cursor_save();
            // The click acted inside the agents panel, so it takes the
            // focus like the header paths do — unless the TODO edit /
            // add line owns the keyboard, which a click must not
            // silently abandon (same guard as the group-header path).
            if !self.todos.input_open() {
                self.focus_state.focus = Focus::Panes;
            }
            // A click is a selection move: the render's auto-scroll
            // follows it again (audit B-17).
            self.scrolls.panes.follow_selection = true;
            if self.popup_mode && !already_selected {
                return;
            }
            self.activate_selected_pane();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::group::{PaneGitInfo, RepoGroup};
    use crate::state::PopupState;
    use crate::tmux::{
        AgentType, PaneAttention, PaneInfo, PaneStatus, PermissionMode, WorktreeMetadata,
    };
    use crate::todo::TodoItem;
    use ratatui::layout::Rect;

    /// A minimal idle agent pane for group fixtures.
    fn idle_pane(id: &str) -> PaneInfo {
        PaneInfo {
            pane_id: id.into(),
            pane_active: false,
            status: PaneStatus::Idle,
            attention: PaneAttention::None,
            agent: AgentType::Claude,
            path: "/tmp/repo".into(),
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

    /// Two groups with one agent pane each, targets rebuilt — the
    /// minimal state for header-click routing tests.
    fn two_group_state() -> AppState {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![
            RepoGroup {
                name: "backend".into(),
                has_focus: false,
                panes: vec![(idle_pane("%1"), PaneGitInfo::default())],
            },
            RepoGroup {
                name: "frontend".into(),
                has_focus: false,
                panes: vec![(idle_pane("%2"), PaneGitInfo::default())],
            },
        ];
        state.rebuild_row_targets();
        state
    }

    #[test]
    fn a_click_on_the_flash_banner_row_is_inert() {
        // Audit 2026-11-19 B2: the banner Clear-paints over the panel's
        // bottom row for ~4s while the targets under it stay registered —
        // the click used to reach the invisible item underneath.
        let mut state = two_group_state();
        state.set_flash("worktree created");
        state.layout.flash_rect = Some(Rect::new(0, 2, 40, 1));
        state.layout.group_header_targets = vec![GroupHeaderTarget {
            rect: Rect::new(0, 2, 40, 1),
            group_name: "backend".into(),
        }];

        state.handle_mouse_click(2, 7);

        assert!(
            !state.is_group_collapsed("backend"),
            "a click on the banner row must not reach the covered target"
        );

        // Once the banner's window passes, the same row routes again —
        // the deadline check, not the stale rect, gates the routing.
        state.flash = None;
        state.handle_mouse_click(2, 7);
        assert!(state.is_group_collapsed("backend"));
    }

    #[test]
    fn a_click_drops_list_mode() {
        // List mode (docs/hotkey-mnemonics.md scheme C) is a
        // keyboard-only layer: any click hands the keyboard back and
        // acts normally.
        let mut state = two_group_state();
        state.todos.list_mode = true;

        state.handle_mouse_click(2, 7);

        assert!(!state.todos.list_mode);
    }

    #[test]
    fn clicking_a_group_header_toggles_its_fold() {
        let mut state = two_group_state();
        assert_eq!(state.layout.pane_row_targets.len(), 2);
        // Simulate the frame's hit rect for the first header row (as
        // `click_targets::materialize` writes it): full-width, one row.
        state.layout.group_header_targets = vec![GroupHeaderTarget {
            rect: Rect::new(0, 2, 40, 1),
            group_name: "backend".into(),
        }];

        state.handle_mouse_click(2, 7);

        assert!(state.is_group_collapsed("backend"));
        assert_eq!(
            state
                .layout
                .pane_row_targets
                .iter()
                .map(|t| t.pane_id.as_str())
                .collect::<Vec<_>>(),
            vec!["%2"],
            "the fold rebuilds the target list"
        );

        // The collapsed header re-registers as a target on the next
        // frame; clicking it again expands the group.
        state.handle_mouse_click(2, 7);
        assert!(!state.is_group_collapsed("backend"));
        assert_eq!(state.layout.pane_row_targets.len(), 2);
    }

    #[test]
    fn a_stale_repo_filter_reset_defers_its_shared_write() {
        // Audit 2026-11-21 F-2: the rebuild resets the filter locally so
        // this frame's list is right, but the tmux write is deferred to
        // the flush on the shared-state owners' ticks — a rebuild from a
        // keystroke or a snapshot fold must not spawn a `set -g` on the
        // spot, and repeated rebuilds of one reset must not queue a
        // write each.
        let mut state = two_group_state();
        state.global.repo_filter = RepoFilter::Repo("ghost".into());

        state.rebuild_row_targets();
        assert_eq!(state.global.repo_filter, RepoFilter::All);
        assert!(state.global.has_pending_repo_filter_reset());

        // Neighboring rebuilds (collapse toggles, search edits) re-run
        // the builder, but the already-reset filter is not stale again,
        // so the pending marker rides unchanged until an owner flushes.
        state.rebuild_row_targets();
        state.rebuild_row_targets();
        assert!(state.global.has_pending_repo_filter_reset());

        state.global.flush_pending_repo_filter_reset();
        assert!(!state.global.has_pending_repo_filter_reset());
    }

    #[test]
    fn the_startup_git_info_hold_defers_the_stale_filter_reset() {
        // Audit B-15: during the startup git-info cold window, worktree
        // and subdir panes group under raw cwd basenames that cannot
        // match a filter naming the repo — treating that as stale wiped
        // the shared `@sidebar_repo_filter` on every newly opened
        // sidebar. While the hold is on, the reset waits.
        let mut state = two_group_state();
        state.global.hold_repo_filter_reset();
        state.global.repo_filter = RepoFilter::Repo("worktree-repo".into());

        state.rebuild_row_targets();

        assert_eq!(
            state.global.repo_filter,
            RepoFilter::Repo("worktree-repo".into()),
            "the held reset must not wipe the filter"
        );
        assert!(!state.global.has_pending_repo_filter_reset());

        // The hold releases when the first git-info reply merges: the
        // same stale filter resets on the next rebuild.
        state.global.release_repo_filter_reset_hold();
        state.rebuild_row_targets();
        assert_eq!(state.global.repo_filter, RepoFilter::All);
        assert!(state.global.has_pending_repo_filter_reset());
    }

    #[test]
    fn a_matching_repo_filter_is_left_alone_by_the_rebuild() {
        let mut state = two_group_state();
        state.global.repo_filter = RepoFilter::Repo("backend".into());

        state.rebuild_row_targets();

        assert_eq!(state.global.repo_filter, RepoFilter::Repo("backend".into()));
        assert!(!state.global.has_pending_repo_filter_reset());
        // A flush with nothing pending is inert.
        state.global.flush_pending_repo_filter_reset();
        assert!(!state.global.has_pending_repo_filter_reset());
    }

    #[test]
    fn a_fold_emptied_list_keeps_the_parked_group() {
        // Audit 2026-11-21 F-13: the fold-made empty list is exactly
        // what the park survives for — `z` still resolves the fold.
        let mut state = two_group_state();
        state.collapsed_cursor_group = Some("backend".into());
        state.global.collapsed_groups.insert("backend".into());
        state.global.collapsed_groups.insert("frontend".into());

        state.rebuild_row_targets();

        assert!(state.layout.pane_row_targets.is_empty());
        assert_eq!(state.collapsed_cursor_group.as_deref(), Some("backend"));
    }

    #[test]
    fn a_search_emptied_list_clears_the_parked_group() {
        let mut state = two_group_state();
        state.collapsed_cursor_group = Some("backend".into());
        state.search.query = "zzz-no-match".into();

        state.rebuild_row_targets();

        assert!(state.layout.pane_row_targets.is_empty());
        assert_eq!(
            state.collapsed_cursor_group, None,
            "a park whose group is filtered away, not folded, is stale"
        );
    }

    #[test]
    fn park_survives_when_its_group_folds_and_still_passes_the_filter() {
        let mut state = two_group_state();
        state.collapsed_cursor_group = Some("backend".into());
        state.global.collapsed_groups.insert("backend".into());
        // frontend is filtered out while backend sits folded: backend
        // itself still passes the filter and folding it is what emptied
        // the list, so the park stays alive — `z` reopens it. The other
        // repos' filter misses used to poison the emptiness check and
        // clear the park, killing `z` (audit B-36).
        state.global.repo_filter = RepoFilter::Repo("backend".into());

        state.rebuild_row_targets();

        assert!(state.layout.pane_row_targets.is_empty());
        assert_eq!(state.collapsed_cursor_group.as_deref(), Some("backend"));

        // And the park still resolves: `z` reopens the folded group.
        assert!(state.toggle_selected_group_collapse());
        assert!(!state.layout.pane_row_targets.is_empty());
        assert!(!state.is_group_collapsed("backend"));
    }

    #[test]
    fn park_behind_the_filter_is_cleared() {
        let mut state = two_group_state();
        state.collapsed_cursor_group = Some("frontend".into());
        state.global.collapsed_groups.insert("backend".into());
        state.global.collapsed_groups.insert("frontend".into());
        // frontend is folded but the filter hides it (backend passes and
        // is what keeps the filter live — a filter naming a dead repo
        // would reset here): the parked name points into a list this
        // view will not show, so it is stale (audit 2026-11-21 F-13)
        // and must not survive.
        state.global.repo_filter = RepoFilter::Repo("backend".into());

        state.rebuild_row_targets();

        assert!(state.layout.pane_row_targets.is_empty());
        assert_eq!(state.collapsed_cursor_group, None);
    }

    #[test]
    fn an_empty_grouping_clears_the_parked_group() {
        let mut state = two_group_state();
        state.collapsed_cursor_group = Some("backend".into());
        state.repo_groups.clear();

        state.rebuild_row_targets();

        assert_eq!(
            state.collapsed_cursor_group, None,
            "with no groups there is no fold for the park to resolve"
        );
    }

    #[test]
    fn a_pane_row_click_takes_panes_focus() {
        // Audit B-38: the click selected the row and activated the pane
        // but left the focus where it was.
        let mut state = two_group_state();
        state.layout.toolbar_row = 0;
        state.layout.line_to_row = vec![Some(0), Some(1)];
        state.focus_state.focus = Focus::Todos;

        state.handle_mouse_click(1, 5);

        assert_eq!(state.global.selected_pane_row, 0);
        assert_eq!(state.focus_state.focus, Focus::Panes);
    }

    #[test]
    fn a_desktop_pane_row_click_jumps_immediately() {
        // The documented convention: click to select and jump. Only
        // popup mode defers the jump to a second tap (M-02 2026-12-08).
        let mut state = two_group_state();
        state.layout.toolbar_row = 0;
        state.layout.line_to_row = vec![Some(0), Some(1)];
        state.focus_state.focused_pane_id = None;

        state.handle_mouse_click(2, 5);

        assert_eq!(state.global.selected_pane_row, 1);
        assert_eq!(
            state.focus_state.focused_pane_id.as_deref(),
            Some("%2"),
            "the jump's optimistic focus update ran on the first click"
        );
    }

    #[test]
    fn a_popup_pane_row_click_selects_before_it_jumps() {
        // M-02 2026-12-08: one tap on an agent row must not eject the
        // user from the popup. First tap selects; tapping the
        // already-selected row jumps.
        let mut state = two_group_state();
        state.popup_mode = true;
        state.layout.toolbar_row = 0;
        state.layout.line_to_row = vec![Some(0), Some(1)];
        state.focus_state.focused_pane_id = None;

        // First tap on a row that is not selected: select only.
        state.handle_mouse_click(2, 5);
        assert_eq!(state.global.selected_pane_row, 1);
        assert_eq!(state.focus_state.focus, Focus::Panes);
        assert_eq!(
            state.focus_state.focused_pane_id, None,
            "the first tap must not jump"
        );

        // Second tap on the now-selected row: jump.
        state.handle_mouse_click(2, 5);
        assert_eq!(
            state.focus_state.focused_pane_id.as_deref(),
            Some("%2"),
            "the second tap jumps"
        );
    }

    #[test]
    fn a_popup_pane_row_click_after_a_focus_change_still_selects_first() {
        // The already-selected guard requires Panes focus: after the
        // keyboard moved focus to a TODO panel, the first tap re-selects
        // (and re-takes focus) instead of jumping from a stale match.
        let mut state = two_group_state();
        state.popup_mode = true;
        state.layout.toolbar_row = 0;
        state.layout.line_to_row = vec![Some(0), Some(1)];
        state.global.selected_pane_row = 1;
        state.focus_state.focus = Focus::Todos;
        state.focus_state.focused_pane_id = None;

        state.handle_mouse_click(2, 5);

        assert_eq!(state.focus_state.focus, Focus::Panes);
        assert_eq!(
            state.focus_state.focused_pane_id, None,
            "no jump while the row was not selected under Panes focus"
        );
    }

    #[test]
    fn a_pane_row_click_keeps_a_todo_edit_open() {
        // Same guard as the group-header path: the edit/add line owns
        // the keyboard — the click must not silently abandon it.
        let mut state = two_group_state();
        state.layout.toolbar_row = 0;
        state.layout.line_to_row = vec![Some(0), Some(1)];
        state.todos.set_items(vec![TodoItem {
            text: "task".into(),
            done: false,
        }]);
        state.todos.selected = 0;
        state.begin_todo_edit();
        state.focus_state.focus = Focus::Todos;

        state.handle_mouse_click(1, 5);

        assert_eq!(state.focus_state.focus, Focus::Todos);
        assert!(state.todos.editing.is_some(), "the edit stays open");
    }

    #[test]
    fn a_chyron_click_closes_a_todo_edit() {
        // Audit B-38: the click moved focus to Panes but left the
        // editor visibly open, blocking `u` / Ctrl-z.
        let mut state = two_group_state();
        state.chyron.current = Some(crate::state::ChyronEvent {
            pane_id: "%1".into(),
            kind: crate::state::ChyronKind::Done,
            label: "backend".into(),
            shown_at: std::time::Instant::now(),
        });
        state.todos.set_items(vec![TodoItem {
            text: "task".into(),
            done: false,
        }]);
        state.todos.selected = 0;
        state.begin_todo_edit();

        state.handle_chyron_click();

        assert!(
            state.todos.editing.is_none(),
            "the edit closes with the focus"
        );
        assert_eq!(state.focus_state.focus, Focus::Panes);
        assert_eq!(
            state.global.selected_pane_row, 0,
            "the event's pane is selected"
        );
    }

    #[test]
    fn a_todo_row_click_keeps_an_open_add_draft() {
        // Audit B-38: clicking a selected TODO while an add draft was
        // open ran begin_todo_edit, silently discarding the draft.
        let mut state = two_group_state();
        state.todos.set_items(vec![TodoItem {
            text: "task".into(),
            done: false,
        }]);
        state.todos.visible = true;
        state.layout.todo_area = Rect::new(0, 5, 40, 3);
        state.begin_todo_add();
        for c in "draft text".chars() {
            state.todo_input_push_char(c);
        }
        state.layout.todo_row_targets = vec![TodoRowTarget {
            rect: Rect::new(0, 6, 40, 1),
            checkbox_rect: None,
            index: 0,
        }];

        state.handle_mouse_click(6, 10);

        assert_eq!(
            state.todos.adding.as_deref(),
            Some("draft text"),
            "the draft survives the click"
        );
        assert!(state.todos.editing.is_none());
    }

    #[test]
    fn header_click_folds_session_groups_too() {
        // The fold state is keyed by group name, and session grouping
        // names groups by tmux session — the same click path must fold
        // there, leaving the other sessions' rows untouched.
        let mut state = two_group_state();
        state.global.group_by = crate::state::GroupBy::Session;
        state.rebuild_row_targets();
        state.layout.group_header_targets = vec![GroupHeaderTarget {
            rect: Rect::new(0, 2, 40, 1),
            group_name: "frontend".into(),
        }];

        state.handle_mouse_click(2, 0);

        assert!(state.is_group_collapsed("frontend"));
        assert_eq!(
            state
                .layout
                .pane_row_targets
                .iter()
                .map(|t| t.pane_id.as_str())
                .collect::<Vec<_>>(),
            vec!["%1"],
            "the backend session keeps its row"
        );
    }

    #[test]
    fn header_click_leaves_the_spawn_button_in_charge_of_its_slice() {
        // The `+` spawn button is matched before header targets; when
        // both rects cover the click, the button wins and the fold
        // state is untouched.
        let mut state = two_group_state();
        state.layout.group_header_targets = vec![GroupHeaderTarget {
            rect: Rect::new(0, 2, 40, 1),
            group_name: "backend".into(),
        }];
        state.layout.repo_spawn_targets = vec![RepoSpawnTarget {
            rect: Rect::new(38, 2, 1, 1),
            repo_name: "backend".into(),
            repo_root: "/tmp/repo".into(),
            session_name: "sess".into(),
        }];

        state.handle_mouse_click(2, 38);

        assert!(
            state.is_spawn_input_open(),
            "the spawn modal opened instead of folding"
        );
        assert!(!state.is_group_collapsed("backend"));
    }

    /// A visible TODO panel with pre-registered click targets, as
    /// `render_todo_panel` would write them: two open items on rows 2-3,
    /// all inside `todo_area` (rows 2-5). Row 5 is left for the input
    /// rect.
    fn todo_click_state() -> AppState {
        let mut state = AppState::new("%99".into());
        state.todos.set_items(vec![
            TodoItem {
                text: "Buy milk".into(),
                done: false,
            },
            TodoItem {
                text: "Write the report".into(),
                done: false,
            },
        ]);
        state.todos.visible = true;
        state.layout.todo_area = Rect::new(0, 2, 30, 4);
        state.layout.todo_row_targets = vec![
            TodoRowTarget {
                rect: Rect::new(0, 2, 30, 1),
                checkbox_rect: Some(Rect::new(0, 2, 4, 1)),
                index: 0,
            },
            TodoRowTarget {
                rect: Rect::new(0, 3, 30, 1),
                checkbox_rect: Some(Rect::new(0, 3, 4, 1)),
                index: 1,
            },
        ];
        state
    }

    #[test]
    fn todo_checkbox_click_toggles_the_item() {
        let mut state = todo_click_state();

        state.handle_mouse_click(2, 1); // the marker column of item 0

        assert!(state.todos.items()[0].done, "the checkbox click toggles");
        assert_eq!(state.focus_state.focus, Focus::Todos);
        assert!(
            state.todos.editing.is_none(),
            "a checkbox click must not open the editor"
        );
        assert_eq!(
            state.todos.selected, 0,
            "the completed section is visible by default, so the item \
            stays put and keeps the selection (Space behaves the same)"
        );
    }

    #[test]
    fn todo_text_click_selects_without_toggling() {
        let mut state = todo_click_state();

        state.handle_mouse_click(3, 5); // the text of item 1

        assert_eq!(state.todos.selected, 1);
        assert_eq!(state.focus_state.focus, Focus::Todos);
        assert!(!state.todos.items()[1].done, "a text click must not toggle");
        assert!(
            state.todos.editing.is_none(),
            "the first click only selects"
        );
    }

    #[test]
    fn todo_second_text_click_on_the_selection_opens_the_editor() {
        let mut state = todo_click_state();

        state.handle_mouse_click(3, 5); // select item 1
        state.handle_mouse_click(3, 5); // click it again

        let edit = state
            .todos
            .editing
            .as_ref()
            .expect("the second click opens the editor");
        assert_eq!(edit.index, 1);
        assert_eq!(
            edit.input, "Write the report",
            "the editor prefills the item's text"
        );
    }

    #[test]
    fn todo_checkbox_click_unchecks_a_done_item() {
        let mut state = todo_click_state();
        state.global.todo_hide_completed = false; // section expanded
        state.todos.lists[0].items[0].done = true;

        state.handle_mouse_click(2, 3);

        assert!(
            !state.todos.items()[0].done,
            "the done block toggles from the mouse"
        );
        assert_eq!(
            state.todos.selected, 0,
            "unchecking keeps the selection on the item, now in the open block"
        );
    }

    #[test]
    fn todo_second_text_click_on_a_done_item_does_not_edit() {
        let mut state = todo_click_state();
        state.global.todo_hide_completed = false; // done block clickable
        state.todos.lists[0].items[0].done = true;
        state.todos.selected = 1;

        state.handle_mouse_click(2, 5); // select the done item's text
        state.handle_mouse_click(2, 5); // click it again

        assert_eq!(state.todos.selected, 0, "the click still selects");
        assert!(
            state.todos.editing.is_none(),
            "the done block is a graveyard: no editor on struck-through text"
        );
    }

    /// A visible project section with pre-registered targets as
    /// `render_project_todo_panel` would write them. The stack runs
    /// project section above the manual panel: project area rows 2-5
    /// (items on rows 3-4), manual panel rows 6-9 (items on rows 7-8).
    fn project_click_state() -> AppState {
        let mut state = todo_click_state();
        state.project_todos.visible = true;
        state.project_todos.path = Some(std::path::PathBuf::from("/repo/todos.txt"));
        state.project_todos.items = vec![
            crate::project_todo::ProjectTodoItem {
                text: "refactor parser".into(),
                done: false,
                line: 0,
                raw: "- [ ] refactor parser".into(),
            },
            crate::project_todo::ProjectTodoItem {
                text: "add tests".into(),
                done: false,
                line: 1,
                raw: "- [ ] add tests".into(),
            },
        ];
        state.layout.project_todo_area = Rect::new(0, 2, 30, 4);
        state.layout.project_todo_row_targets = vec![
            TodoRowTarget {
                rect: Rect::new(0, 3, 30, 1),
                checkbox_rect: Some(Rect::new(0, 3, 4, 1)),
                index: 0,
            },
            TodoRowTarget {
                rect: Rect::new(0, 4, 30, 1),
                checkbox_rect: Some(Rect::new(0, 4, 4, 1)),
                index: 1,
            },
        ];
        // The shared `todo_click_state` fixture parks the manual panel
        // at rows 2-5; below the project section it lives at rows 6-9.
        state.layout.todo_area = Rect::new(0, 6, 30, 4);
        state.layout.todo_row_targets = vec![
            TodoRowTarget {
                rect: Rect::new(0, 7, 30, 1),
                checkbox_rect: Some(Rect::new(0, 7, 4, 1)),
                index: 0,
            },
            TodoRowTarget {
                rect: Rect::new(0, 8, 30, 1),
                checkbox_rect: Some(Rect::new(0, 8, 4, 1)),
                index: 1,
            },
        ];
        state
    }

    #[test]
    fn project_checkbox_click_toggles_the_file_line() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("todos.txt");
        std::fs::write(&file, "- [ ] refactor parser\n- [ ] add tests\n").unwrap();

        let mut state = project_click_state();
        state.project_todos.path = Some(file.clone());
        state.project_todos.project_dir = Some(tmp.path().to_path_buf());

        state.handle_mouse_click(3, 2); // the marker column of item 0

        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("- [x] refactor parser"),
            "the checkbox click edits the project's file"
        );
        assert_eq!(state.focus_state.focus, Focus::ProjectTodos);
        assert_eq!(state.project_todos.selected, 0);
    }

    #[test]
    fn project_text_click_selects_without_toggling() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("todos.txt");
        std::fs::write(&file, "- [ ] refactor parser\n- [ ] add tests\n").unwrap();

        let mut state = project_click_state();
        state.project_todos.path = Some(file.clone());
        state.project_todos.project_dir = Some(tmp.path().to_path_buf());

        state.handle_mouse_click(4, 10); // the text of item 1

        assert_eq!(state.project_todos.selected, 1);
        assert_eq!(state.focus_state.focus, Focus::ProjectTodos);
        assert!(
            !state.project_todos.items[1].done,
            "a text click must not toggle"
        );
        assert!(
            !std::fs::read_to_string(&file).unwrap().contains("[x]"),
            "the file is untouched"
        );
    }

    #[test]
    fn wheel_over_the_project_section_scrolls_it_not_the_list() {
        let mut state = project_click_state();
        state.scrolls.project_todos.total_lines = 10;
        state.scrolls.project_todos.visible_height = 3;
        state.scrolls.todos.total_lines = 10;
        state.scrolls.todos.visible_height = 3;
        state.scrolls.panes.total_lines = 10;
        state.scrolls.panes.visible_height = 3;

        state.handle_mouse_scroll(1, 4); // inside project_todo_area

        assert_eq!(state.scrolls.project_todos.offset, 1);
        assert_eq!(state.scrolls.panes.offset, 0, "the list does not move");
        assert!(
            !state.scrolls.project_todos.follow_selection,
            "the wheel hands the viewport to the user (audit B-17)"
        );

        state.handle_mouse_scroll(1, 7); // inside todo_area: the manual panel
        assert_eq!(state.scrolls.todos.offset, 1);
        assert_eq!(state.scrolls.project_todos.offset, 1);
    }

    #[test]
    fn todo_clicks_stay_inert_while_an_edit_is_open() {
        let mut state = todo_click_state();
        state.todos.selected = 0;
        state.focus_state.focus = Focus::Todos;
        state.begin_todo_edit();

        state.handle_mouse_click(3, 5); // another item's text
        state.handle_mouse_click(2, 0); // even the edited item's checkbox

        assert_eq!(state.todos.selected, 0, "the selection must not move");
        assert_eq!(
            state.todos.editing.as_ref().map(|e| e.index),
            Some(0),
            "the open edit must stay"
        );
        assert!(
            !state.todos.items()[0].done,
            "nothing toggles underneath the edit"
        );
        assert!(!state.todos.items()[1].done);
    }

    #[test]
    fn todo_input_line_click_begins_adding() {
        let mut state = todo_click_state();
        state.layout.todo_input_rect = Some(Rect::new(0, 5, 30, 1));

        state.handle_mouse_click(5, 1);

        assert_eq!(
            state.todos.adding.as_deref(),
            Some(""),
            "clicking the input line opens insert mode"
        );
        assert_eq!(state.focus_state.focus, Focus::Todos);
    }

    #[test]
    fn todo_input_line_click_keeps_the_buffer_while_adding() {
        let mut state = todo_click_state();
        state.begin_todo_add();
        for c in "draft".chars() {
            state.todo_input_push_char(c);
        }
        state.layout.todo_input_rect = Some(Rect::new(0, 5, 30, 1));

        state.handle_mouse_click(5, 1);

        assert_eq!(
            state.todos.adding.as_deref(),
            Some("draft"),
            "a click inside the input line must not reset the buffer"
        );
    }

    #[test]
    fn todo_input_line_click_stays_inert_while_an_edit_is_open() {
        let mut state = todo_click_state();
        state.todos.selected = 0;
        state.begin_todo_edit();
        state.layout.todo_input_rect = Some(Rect::new(0, 5, 30, 1));

        state.handle_mouse_click(5, 1);

        assert!(state.todos.editing.is_some(), "the edit survives the click");
        assert!(
            state.todos.adding.is_none(),
            "the input must not open underneath the edit"
        );
    }

    // ─── Wheel over popups (audit 2026-11-25 M-inp-1) ─────────────────

    #[test]
    fn wheel_over_an_open_modal_does_not_scroll_the_hidden_list() {
        // The spawn modal covers the screen; wheel events behind it
        // moved scrolls.panes with no visible cause, and the viewport
        // stayed wrong after the popup closed.
        let mut state = todo_click_state();
        state.open_spawn_input_for_repo(
            "alpha".into(),
            "/tmp/alpha".into(),
            "sess".into(),
            None,
            String::new(),
            false,
        );
        state.scrolls.panes.offset = 4;

        state.handle_mouse_scroll(3, 0);
        state.handle_mouse_scroll(-3, 0);

        assert_eq!(
            state.scrolls.panes.offset, 4,
            "the background list must not move under a modal"
        );
    }

    #[test]
    fn wheel_scrolls_the_help_overlay_while_it_is_open() {
        let mut state = todo_click_state();
        state.toggle_help_popup();
        state.set_help_metrics(30, 10);

        state.handle_mouse_scroll(3, 0);

        assert_eq!(state.help_scroll(), 3, "one notch scrolls like j ×3");
        state.handle_mouse_scroll(-3, 0);
        assert_eq!(state.help_scroll(), 0, "clamped at the top");
    }

    #[test]
    fn wheel_still_scrolls_the_todo_panel_without_a_popup() {
        // The modal guard must not eat the pre-existing wheel target.
        let mut state = todo_click_state();
        state.scrolls.todos.visible_height = 2;
        state.scrolls.todos.total_lines = 10;

        state.handle_mouse_scroll(3, 3);

        assert_eq!(state.scrolls.todos.offset, 3);
    }

    // ─── Search vs. click focus changes (audit 2026-11-25 M-inp-2) ────

    #[test]
    fn clicking_a_todo_row_closes_the_live_search_input() {
        // Search active + click a todo item used to leave the header
        // rendering a live-looking `/query█` line while every keystroke
        // actually edited the todo panel.
        let mut state = todo_click_state();
        state.open_search();
        state.search_push_char('m');

        state.handle_mouse_click(3, 5); // item 1's text

        assert_eq!(state.focus_state.focus, Focus::Todos);
        assert!(
            !state.search.is_active(),
            "the input line closes when the panel takes the keyboard"
        );
        assert!(
            state.search.has_query(),
            "the query stays applied — the click is a focus change, not a filter change"
        );
    }

    #[test]
    fn clicking_the_menu_button_closes_the_live_search_input() {
        let mut state = todo_click_state();
        state.open_search();
        state.search_push_char('x');
        state.layout.menu_button_col = Some(20);

        state.handle_mouse_click(0, 20);

        assert!(state.is_repo_popup_open());
        assert!(
            !state.search.is_active(),
            "the dropdown must not open over a keyboard-dead search box"
        );
    }

    #[test]
    fn clicking_the_spawn_button_closes_the_live_search_input() {
        let mut state = todo_click_state();
        state.open_search();
        state
            .layout
            .repo_spawn_targets
            .push(crate::state::RepoSpawnTarget {
                repo_name: "alpha".into(),
                repo_root: "/tmp/alpha".into(),
                session_name: "sess".into(),
                rect: Rect::new(0, 1, 3, 1),
            });

        state.handle_mouse_click(1, 1);

        assert!(state.is_spawn_input_open());
        assert!(!state.search.is_active());
    }

    #[test]
    fn clicking_the_remove_marker_closes_the_live_search_input() {
        // The × target routes to open_remove_confirm_for_pane, which
        // ends the search line before the dialog claims the keyboard.
        // In the test env the dialog itself cannot open (spawn markers
        // read through real tmux), so the routing is asserted by the
        // refusal flash.
        let mut state = todo_click_state();
        state.open_search();
        state
            .layout
            .spawn_remove_targets
            .push(crate::state::SpawnRemoveTarget {
                rect: Rect::new(0, 1, 3, 1),
                pane_id: "%1".into(),
            });

        state.handle_mouse_click(1, 1);

        assert!(
            !state.is_remove_confirm_open(),
            "no markers in the test env"
        );
        assert!(
            state
                .flash
                .as_ref()
                .is_some_and(|f| f.text.contains("not spawned")),
            "the click routed to the remove-confirm flow"
        );
        assert!(!state.search.is_active());
    }

    // ─── Repo popup click mapping through the scroll window ──────────

    fn repo_popup_click_state() -> AppState {
        let mut state = AppState::new("%99".into());
        state.repo_groups = [
            "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel",
        ]
        .iter()
        .map(|name| RepoGroup {
            name: (*name).into(),
            has_focus: false,
            panes: vec![],
        })
        .collect();
        // A clamped popup: inner height 8, nine repos → the renderer
        // would show five rows (inner minus the footer's divider + Help,
        // M-03 2026-12-08) plus the indicator (M-UI-3 geometry).
        state.popup = PopupState::Repo {
            scroll: 2,
            selected: 2,
            area: Some(Rect::new(0, 1, 20, 10)),
            repo_start: 0,
        };
        state
    }

    #[test]
    fn repo_popup_click_maps_through_the_scroll_window() {
        // Inner row 3 (item_index 3) with scroll 2 is absolute repo 5 —
        // "echo" — not the item the unscrolled mapping would have
        // picked.
        let mut state = repo_popup_click_state();

        state.handle_mouse_click(1 + 1 + 3, 5);

        assert_eq!(
            state.global.repo_filter,
            crate::state::RepoFilter::Repo("echo".into()),
            "the click selects the absolute repo behind the window"
        );
        assert!(!state.is_repo_popup_open(), "confirm applies and closes");
    }

    #[test]
    fn clicking_the_scroll_indicator_row_is_inert() {
        // The indicator row is not a repo row: selecting through it
        // would apply a filter the user never saw highlighted.
        let mut state = repo_popup_click_state();

        state.handle_mouse_click(1 + 1 + 5, 5); // item_index 5 = the indicator row

        assert!(state.is_repo_popup_open(), "nothing applied");
        assert_eq!(state.global.repo_filter, crate::state::RepoFilter::All);
    }

    #[test]
    fn clicking_the_repo_menu_help_row_opens_the_help_overlay() {
        // The footer's Help entry is the menu's tappable path to the
        // help overlay (M-03 2026-12-08 — the toolbar carries no `?`).
        let mut state = repo_popup_click_state();

        state.handle_mouse_click(1 + 1 + 7, 5); // inner row 7 = the Help row

        assert!(state.is_help_open(), "the Help row opens the overlay");
        assert!(
            !state.is_repo_popup_open(),
            "the menu does not stay open behind the overlay"
        );
        assert_eq!(
            state.global.repo_filter,
            crate::state::RepoFilter::All,
            "no filter change fired"
        );
    }

    #[test]
    fn clicking_the_repo_menu_divider_is_inert() {
        let mut state = repo_popup_click_state();

        state.handle_mouse_click(1 + 1 + 6, 5); // inner row 6 = the divider

        assert!(state.is_repo_popup_open(), "the divider closes nothing");
        assert!(!state.is_help_open());
        assert_eq!(state.global.repo_filter, crate::state::RepoFilter::All);
    }

    // ─── Mobile-client warning + Connections detach clicks ───────────

    fn state_with_mobile_client() -> AppState {
        let mut state = AppState::new("%99".into());
        state.clients.push(crate::tmux::ClientInfo {
            tty: "/dev/pts/35".into(),
            width: 60,
            height: 20,
            session: "work".into(),
            termname: "xterm-256color".into(),
            control_mode: false,
        });
        state.layout.menu_button_col = Some(20);
        state
    }

    #[test]
    fn clicking_the_warning_glyph_opens_the_detach_confirm() {
        let mut state = state_with_mobile_client();

        // Col 19 sits inside the warning pair's zone ([18, 20)); the
        // menu button itself owns col 20.
        state.handle_mouse_click(0, 19);

        // The click asks first: the dialog pins the mobile clients and
        // nothing detaches yet — the glyph alone never said what it
        // would do, so a stray tap must not drop a client.
        assert!(state.is_client_detach_confirm_open());
        match &state.popup {
            PopupState::ClientDetachConfirm { ttys, .. } => {
                assert_eq!(ttys, &vec!["/dev/pts/35".to_string()])
            }
            _ => panic!("expected the detach confirm dialog"),
        }
        assert!(state.flash.is_none(), "no detach fired");
    }

    #[test]
    fn confirming_the_detach_confirm_dialog_detaches_the_pinned_clients() {
        let mut state = state_with_mobile_client();
        state.popup = PopupState::ClientDetachConfirm {
            ttys: vec!["/dev/pts/35".into()],
            area: Some(Rect::new(0, 5, 40, 6)),
        };
        state
            .layout
            .client_detach_targets
            .push(crate::state::ClientDetachTarget {
                rect: Rect::new(10, 6, 5, 1),
                choice: crate::state::DetachConfirmChoice::Detach,
            });

        state.handle_mouse_click(6, 12);

        // Under `cargo test` the tmux IPC gate is closed, so the detach
        // fails — the flash proves the tap routed to the detach action,
        // the client stays listed, and the dialog closed either way.
        let flash = state.flash.as_ref().expect("detach flash");
        assert!(flash.text.starts_with("Failed to detach mobile clients"));
        assert_eq!(state.clients.len(), 1);
        assert!(!state.is_client_detach_confirm_open());
    }

    #[test]
    fn canceling_or_clicking_outside_closes_the_detach_confirm() {
        // The `[n]` row cancels…
        let mut state = state_with_mobile_client();
        state.popup = PopupState::ClientDetachConfirm {
            ttys: vec!["/dev/pts/35".into()],
            area: Some(Rect::new(0, 5, 40, 6)),
        };
        state
            .layout
            .client_detach_targets
            .push(crate::state::ClientDetachTarget {
                rect: Rect::new(10, 7, 5, 1),
                choice: crate::state::DetachConfirmChoice::Cancel,
            });
        state.handle_mouse_click(7, 12);
        assert!(!state.is_client_detach_confirm_open());
        assert!(state.flash.is_none(), "no detach fired");

        // …as does a click anywhere outside the dialog.
        let mut state = state_with_mobile_client();
        state.popup = PopupState::ClientDetachConfirm {
            ttys: vec!["/dev/pts/35".into()],
            area: Some(Rect::new(0, 5, 40, 6)),
        };
        state.handle_mouse_click(0, 5);
        assert!(!state.is_client_detach_confirm_open());
    }

    #[test]
    fn clicking_the_menu_button_still_opens_the_menu_with_a_warning() {
        // The warning glyph widens the header corner; the menu button
        // keeps its own column and its own action.
        let mut state = state_with_mobile_client();

        state.handle_mouse_click(0, 20);

        assert!(state.is_repo_popup_open());
        assert!(state.flash.is_none(), "no detach fired");
    }

    #[test]
    fn clicking_a_connection_detach_target_detaches_that_client() {
        let mut state = state_with_mobile_client();
        state.popup = PopupState::Repo {
            scroll: 0,
            selected: 0,
            area: Some(Rect::new(0, 1, 30, 10)),
            repo_start: 0,
        };
        state
            .layout
            .connection_targets
            .push(crate::state::ConnectionClickTarget {
                area: Rect::new(16, 5, 14, 1),
                tty: Some("/dev/pts/35".into()),
            });

        state.handle_mouse_click(5, 20);

        let flash = state.flash.as_ref().expect("detach flash");
        assert!(flash.text.contains("/dev/pts/35"));
        assert_eq!(state.clients.len(), 1);
        assert!(state.is_repo_popup_open(), "the menu stays open");
    }

    #[test]
    fn clicking_the_detach_mobile_row_detaches_all_mobile_clients() {
        let mut state = state_with_mobile_client();
        state.popup = PopupState::Repo {
            scroll: 0,
            selected: 0,
            area: Some(Rect::new(0, 1, 30, 10)),
            repo_start: 0,
        };
        // The section header's action row carries no tty.
        state
            .layout
            .connection_targets
            .push(crate::state::ConnectionClickTarget {
                area: Rect::new(16, 3, 14, 1),
                tty: None,
            });

        state.handle_mouse_click(3, 20);

        let flash = state.flash.as_ref().expect("detach flash");
        assert!(flash.text.contains("mobile clients"));
        assert_eq!(state.clients.len(), 1);
    }

    #[test]
    fn connection_click_targets_do_not_route_outside_the_popup() {
        // Stale targets after a close are unreachable — the routing is
        // gated on the popup being open (same contract as the notices
        // copy targets).
        let mut state = state_with_mobile_client();
        state
            .layout
            .connection_targets
            .push(crate::state::ConnectionClickTarget {
                area: Rect::new(16, 5, 14, 1),
                tty: Some("/dev/pts/35".into()),
            });

        state.handle_mouse_click(5, 20);

        assert!(state.flash.is_none(), "no detach fired");
    }
}
