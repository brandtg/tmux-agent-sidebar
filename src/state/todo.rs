use std::path::PathBuf;
use std::time::{Instant, SystemTime};

use super::{AppState, Focus, PopupOpResult, PopupState, TodoScope};
use crate::todo::{DEFAULT_LIST_NAME, TodoItem, TodoList};

/// One delete / clear-completed in the undo history. `items` keeps each
/// removed item with its index into `TodoState.items` at the moment of
/// the removal, so entries compose in LIFO order (each restore puts the
/// file back to the state the next-older entry expects). `landed` says
/// whether the removal reached the backing file: a failed-persistence
/// delete / clear removes the items from memory only — the file still
/// holds them — so the undo must not write, or `update_in` would insert
/// a second copy of items the file never lost.
#[derive(Debug, Clone)]
pub struct TodoUndo {
    pub items: Vec<(usize, TodoItem)>,
    pub landed: bool,
    /// The display name of the list the removal came from, when the
    /// removal must restore into that specific list. Set only by the
    /// cross-list move (`m`): the move can empty the source's implicit
    /// group, which vanishes from the file and makes `adopt` clamp the
    /// active list elsewhere — restoring into "whatever is active now"
    /// would land the item in the wrong list. `None` (delete / clear-
    /// completed) restores into the active list, as before: those
    /// cannot switch lists without the switch clearing the history.
    pub source: Option<String>,
    /// Set when the removal was a cross-list move (`m`): the display
    /// name of the list the item was appended to. The restore takes the
    /// appended copy back out of that list (last section with the name;
    /// last text match within it — the move appended at the end) before
    /// putting the item back, so `u` reverses the whole move instead of
    /// duplicating the item into both lists. Name, not index: the move
    /// may have emptied the source's implicit group, which vanishes
    /// from the file and shifts every index the restore would use.
    pub moved_to: Option<String>,
    /// Set when the removal was a whole-list delete (`l` → `d`): the
    /// list's original slot and full contents (header + items). The
    /// restore re-inserts it at that slot (clamped) and makes it
    /// active again.
    pub removed_list: Option<(usize, TodoList)>,
}

/// Outcome of an undo attempt. Only [`TodosUndo::NoStash`] stays silent
/// (`u` with an empty history is not an error); a stale-history refuse
/// is surfaced so the key does not appear dead while the "u to undo"
/// message may still be on screen (audit 2026-11-25 L-inp-1).
pub(crate) enum TodosUndo {
    Restored,
    NoStash,
    Stale,
}

/// In-progress text edit for one item, opened with `e`. The buffer is
/// rendered in place of the item's own text; `cursor` is a char index
/// into `input`. `original_text` is the item's text as of the moment
/// the edit opened: an external reload re-anchors the edit by it, and
/// the commit refuses to write when the item at `index` no longer holds
/// it — a shifted list must never take the buffer's text (audit
/// 2026-11-19 B3: a stale index used to overwrite whatever item had
/// moved into place).
#[derive(Debug, Clone)]
pub struct TodoEdit {
    pub index: usize,
    pub input: String,
    pub cursor: usize,
    pub original_text: String,
}

/// The inline list-name line's buffer (`c` create / `r` rename inside
/// list mode). The marker rendered for both is `#` — the header the
/// file gains either way; `rename` selects what Enter commits and
/// prefills the text.
#[derive(Debug, Clone)]
pub struct TodoListInput {
    pub text: String,
    /// Rename the active list (opened prefilled by `r` in list mode)
    /// instead of creating a new one after the file's last (`c`, empty
    /// buffer).
    pub rename: bool,
}

/// Manual TODO lists state for one sidebar instance.
///
/// The lists themselves are shared across instances through the file
/// backing `dir` (one file, several `# name` sections); `visible`
/// follows the shared panel state when the scope is global (the
/// default), and `active`, `selected`, plus the add-line buffer stay
/// per-instance. `dir` is `None` in unit-test builds (and when no
/// state directory is available), which keeps every mutation in
/// memory so the tests never touch the user's real list.
#[derive(Debug, Clone, Default)]
pub struct TodoState {
    /// Every list in the file, in file order. The implicit group of
    /// items before the first `#` header is `named: false` and reports
    /// the `default` name.
    pub lists: Vec<TodoList>,
    /// Index into `lists` of the list this instance is viewing and
    /// editing. Per-instance, like `selected`; preserved by name
    /// across external reloads when the file still contains it.
    pub active: usize,
    /// Selected item index into the active list's items (not into the
    /// visible subset).
    pub selected: usize,
    /// Panel visibility. Mirrors the shared `@sidebar_todo_visible` value
    /// when the panel scope is global (the default), so opening the panel
    /// in one tmux session shows it in every other one; with a local
    /// scope every sidebar starts hidden and owns its own state.
    pub visible: bool,
    /// `Some(input)` while the inline add line owns the keyboard.
    pub adding: Option<String>,
    /// `Some(input)` while the inline new-list line owns the keyboard
    /// (opened with `c` to create, `r` to rename the active list, both
    /// inside list mode): the buffer for a list name. Mutually exclusive
    /// with `adding` and `editing` — every open closes the others, and
    /// Enter commits through [`TodoState::create_list`] or
    /// [`TodoState::rename_list`] depending on [`TodoListInput::rename`].
    pub adding_list: Option<TodoListInput>,
    /// Cursor into the open inline input (`adding` or `adding_list`)
    /// as a char index (mirrors `TodoEdit::cursor`, covering the char
    /// it sits on when rendering). Only meaningful while either buffer
    /// is `Some`; every open resets it to 0.
    pub adding_cursor: usize,
    /// `Some(edit)` while the selected item's text is being edited.
    pub editing: Option<TodoEdit>,
    /// True while the transient list-operations mode owns the keyboard
    /// (entered with `l` under Todos focus — docs/hotkey-mnemonics.md
    /// scheme C). Inside it `c` / `r` / `m` / `d` create, rename, move,
    /// and delete lists, `j` / `k` / Tab cycle, and Esc leaves. Every
    /// hand-off (the name line, the move picker) clears it, as does any
    /// click; the mode never outlives the Todos focus.
    pub list_mode: bool,
    /// Stamp of the file as of the last load, used to detect edits made
    /// by another sidebar instance.
    pub file_stamp: Option<(SystemTime, u64)>,
    /// Non-fatal persistence error, surfaced in the panel.
    pub error: Option<String>,
    /// Directory backing the list. `None` means in-memory only.
    pub dir: Option<PathBuf>,
    /// The undo history: every delete / clear-completed this instance
    /// made, newest last, kept for the lifetime of the process. `u`
    /// pops the newest entry and restores it; a write by another
    /// instance invalidates the whole history (the entries are relative
    /// to this instance's own mutation sequence), so
    /// `refresh_if_changed` clears it when it reloads an external
    /// change.
    pub undo_stack: Vec<TodoUndo>,
    /// True while a resume launch (`r`) runs on the popup-op worker:
    /// the window burst lands a second or two later, so a second press
    /// before the result arrives would launch a duplicate window
    /// (audit 2026-11-25 M-state-2). Cleared in
    /// `AppState::flash_resume_result`, which receives the result
    /// whatever it is. Silent no-op while set, like the spawn/remove
    /// working guards.
    pub resume_in_flight: bool,
    /// True while the list-mode `e` editor launch runs on the
    /// popup-op worker: a second press before the result arrives would
    /// open a second editor window on the same file (same guard shape
    /// as [`Self::resume_in_flight`]). Cleared in
    /// `AppState::flash_editor_result`, which receives the result
    /// whatever it is. Silent no-op while set, like the resume latch.
    pub editor_in_flight: bool,
    /// Yank feedback: the item last copied with `y` as
    /// (index, text, stamp). The renderer lights the row's text in the
    /// accent while the stamp is inside
    /// [`TodoState::YANK_FEEDBACK_DURATION`] — color in place of the
    /// old bottom-row `copied` banner, which cleared and repainted the
    /// sidebar's last row and covered the final task. The text rides
    /// along so an external edit that shifts indices inside the window
    /// can't light the wrong row.
    pub(crate) yank_flash: Option<(usize, String, Instant)>,
    /// Memoized flow-wrap of the visible items at the panel's text
    /// width, filled by the render pass and consumed by the height
    /// sizing on the next frame. Both used to wrap every item and run
    /// the two-regex resume recognition per frame — twice per frame,
    /// once for sizing and once for drawing (audit 2026-11-16 J6).
    /// Validated by comparing the cached source text, so no mutation
    /// site needs an explicit invalidation.
    wrap_cache: Option<TodoWrapCache>,
    /// Same memo for the buffer being edited (audit 2026-11-25 L-UI-7):
    /// the height sizing and the body render wrapped the same live
    /// buffer twice per frame, on every keystroke. Keyed by index,
    /// cursor, buffer, and both widths — compared at read time, so a
    /// keystroke invalidates without any mutation-site plumbing.
    edit_wrap_cache: Option<TodoEditWrapCache>,
}

/// One item's memoized wrap (see [`TodoState::wrap_cache`]).
#[derive(Debug, Clone)]
struct TodoWrapCache {
    text_width: usize,
    entries: Vec<TodoWrapEntry>,
}

/// The edited buffer's memoized `wrap_with_cursor` output (see
/// [`TodoState::edit_wrap_cache`]).
#[derive(Debug, Clone)]
struct TodoEditWrapCache {
    index: usize,
    cursor: usize,
    input: String,
    text_width: usize,
    row_width: usize,
    lines: Vec<(String, Option<usize>)>,
}

#[derive(Debug, Clone)]
struct TodoWrapEntry {
    index: usize,
    text: String,
    lines: Vec<String>,
    is_resume: bool,
}

impl TodoState {
    /// How long the yanked row's accent highlight stays lit after a
    /// successful copy — one second, matching the notices popup's
    /// `[copied]` feedback window.
    pub const YANK_FEEDBACK_DURATION: std::time::Duration = std::time::Duration::from_secs(1);

    /// Whether the yank feedback for `index` is inside its display
    /// window — and only if the item there still holds the text that
    /// was copied, so an external edit that shifts indices inside the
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

    /// Point this instance at a state directory and load its lists.
    /// Passing `None` keeps the lists in memory.
    pub fn attach(&mut self, dir: Option<PathBuf>) {
        self.dir = dir;
        self.reload();
    }

    /// The active list's items — every read-side helper (selection,
    /// counts, wrap caches) is scoped to this slice, so the panel shows
    /// and edits one list at a time.
    pub fn items(&self) -> &[TodoItem] {
        self.lists
            .get(self.active)
            .map(|list| list.items.as_slice())
            .unwrap_or(&[])
    }

    /// The active list's display name: its header text, or `default`
    /// for the implicit unnamed group (and for a file with no lists).
    pub fn active_name(&self) -> &str {
        self.lists
            .get(self.active)
            .map(TodoList::display_name)
            .unwrap_or(DEFAULT_LIST_NAME)
    }

    /// Whether the panel has more than one list to cycle through.
    pub fn multiple_lists(&self) -> bool {
        self.lists.len() > 1
    }

    /// Whether any inline text input — an open edit, the add line, or
    /// the new-list name line — owns the keyboard. Every site that
    /// must not stomp on a live buffer (click focus changes, the `u`
    /// undo arm, group-header focus moves) gates on this instead of
    /// re-listing the buffers.
    pub fn input_open(&self) -> bool {
        self.editing.is_some() || self.adding.is_some() || self.adding_list.is_some()
    }

    /// The open inline input as (`marker`, `buffer`): the item add line
    /// (`+`) or the list-name line (`#` — the same marker the file
    /// gains, for create and rename alike). At most one is open; the
    /// render draws whichever this returns with the marker as its
    /// prefix.
    pub(crate) fn open_inline_input(&self) -> Option<(char, &str)> {
        if let Some(input) = &self.adding {
            Some(('+', input))
        } else if let Some(input) = &self.adding_list {
            Some(('#', &input.text))
        } else {
            None
        }
    }

    /// Create a new named list appended after the file's last list and
    /// make it the active one. Whitespace-only names create nothing and
    /// return `false` (the caller closes the input line either way —
    /// an empty name reads as "never mind", like the add line's empty
    /// Enter). Names are free-form: the same name may exist twice (the
    /// file format keeps same-named sections distinct), a name cannot
    /// contain a newline (the input line cannot receive one), and the
    /// empty named section survives rewrites, so the list stays
    /// cycleable before its first item lands.
    ///
    /// The undo history is dropped like [`Self::cycle_list`]: its
    /// stashed indices are relative to the previously active list's
    /// items, and a restore after the switch would resurrect them into
    /// the wrong list. The selection resets to 0 (the new list is
    /// empty).
    pub fn create_list(&mut self, name: String) -> bool {
        let name = name.trim().to_string();
        if name.is_empty() {
            return false;
        }
        let new_list = TodoList {
            name: name.clone(),
            named: true,
            items: Vec::new(),
        };
        match self.dir.clone() {
            None => {
                self.lists.push(new_list);
                self.active = self.lists.len() - 1;
            }
            Some(dir) => {
                match crate::todo::update_in(&dir, |lists| {
                    lists.push(TodoList {
                        name: name.clone(),
                        named: true,
                        items: Vec::new(),
                    });
                }) {
                    Ok(lists) => {
                        self.adopt(lists);
                        // `adopt` re-anchors by name, which with a
                        // duplicate name lands on the first section;
                        // the created one is the file's last.
                        self.active = self.lists.len().saturating_sub(1);
                        self.file_stamp = crate::todo::stamp_in(&dir);
                        self.error = None;
                    }
                    Err(err) => {
                        self.lists.push(new_list);
                        self.active = self.lists.len() - 1;
                        self.error = Some(format!("save failed: {err}"));
                    }
                }
            }
        }
        self.undo_stack.clear();
        self.selected = 0;
        true
    }

    /// Rename the active list in place: the section keeps its position,
    /// items, and count — only the header text changes (and an implicit
    /// default group gains its `#` header, which also makes it survive
    /// emptying). Renaming to the current name is a no-op. The section
    /// count and order are untouched, so the active index stays valid —
    /// `adopt` would re-anchor by the old name and clamp, so the write
    /// replaces `lists` directly. A concurrent edit that moved a
    /// different list into the active slot (the file no longer holds
    /// the old name there) refuses and returns `false` — the same
    /// guard-as-the-edit-commit rule.
    pub fn rename_list(&mut self, name: String) -> bool {
        let name = name.trim().to_string();
        if name.is_empty() {
            return false;
        }
        self.ensure_active_list();
        let active = self.active;
        let old_name = self.lists[active].display_name().to_string();
        if old_name == name {
            return true;
        }
        match self.dir.clone() {
            None => {
                let list = &mut self.lists[active];
                list.name = name;
                list.named = true;
                true
            }
            Some(dir) => {
                let mut wrote = false;
                match crate::todo::update_in(&dir, |lists| {
                    if let Some(list) = lists.get_mut(active)
                        && list.display_name() == old_name
                    {
                        list.name = name.clone();
                        list.named = true;
                        wrote = true;
                    }
                }) {
                    Ok(lists) => {
                        self.lists = lists;
                        self.file_stamp = crate::todo::stamp_in(&dir);
                        self.error = None;
                        wrote
                    }
                    Err(err) => {
                        let list = &mut self.lists[active];
                        list.name = name;
                        list.named = true;
                        self.error = Some(format!("save failed: {err}"));
                        true
                    }
                }
            }
        }
    }

    /// Delete the active list — its header and every item in it — and
    /// persist the removal. The section slides out: whatever followed it
    /// takes its slot, and the active index clamps when the file runs
    /// out (deleting the last list is allowed; the panel falls back to
    /// the implicit default). A concurrent edit that moved a different
    /// list into the active slot (the file no longer holds the old name
    /// there) refuses and returns `false` — the same guard-as-the-rename
    /// rule. The undo history is dropped like [`Self::cycle_list`]: its
    /// Delete the active list — header and items alike. Clears older
    /// item-level undo entries (which belonged to lists whose indices
    /// shifted) and pushes a single list-delete undo entry so `u` /
    /// `Ctrl-z` brings the whole list back at its original slot.
    pub fn delete_list(&mut self, hide_completed: bool) -> bool {
        if self.lists.is_empty() {
            return false;
        }
        if self.active >= self.lists.len() {
            self.active = 0;
        }
        let active = self.active;
        let old_name = self.lists[active].display_name().to_string();
        let (removed_list, landed) = match self.dir.clone() {
            None => (Some(self.lists.remove(active)), true),
            Some(dir) => {
                let mut removed = None;
                match crate::todo::update_in(&dir, |lists| {
                    if let Some(list) = lists.get(active)
                        && list.display_name() == old_name
                    {
                        removed = Some(lists.remove(active));
                    }
                }) {
                    Ok(lists) => {
                        // The fresh file wins wholesale, like the rename
                        // write: the section count shifted, so an index
                        // re-anchor would be meaningless anyway.
                        self.lists = lists;
                        self.file_stamp = crate::todo::stamp_in(&dir);
                        self.error = None;
                        (removed, true)
                    }
                    Err(err) => {
                        // Persistence failed: the delete lands in memory
                        // only, like the item delete's failed write.
                        let removed = if active < self.lists.len() {
                            Some(self.lists.remove(active))
                        } else {
                            None
                        };
                        self.error = Some(format!("save failed: {err}"));
                        (removed, false)
                    }
                }
            }
        };
        let Some(removed_list) = removed_list else {
            return false;
        };
        // Slide: the list that followed takes the slot; the last list
        // gone clamps the index onto what remains.
        self.active = self.active.min(self.lists.len().saturating_sub(1));
        self.undo_stack.clear();
        self.undo_stack.push(TodoUndo {
            items: Vec::new(),
            landed,
            source: None,
            moved_to: None,
            removed_list: Some((active, removed_list)),
        });
        self.clamp_selection(hide_completed);
        true
    }

    /// Make sure a list exists to mutate: a fresh (or wiped) file
    /// parses to no lists, and the first item lands in the implicit
    /// default group.
    fn ensure_active_list(&mut self) {
        if self.lists.is_empty() {
            self.lists.push(TodoList {
                name: DEFAULT_LIST_NAME.into(),
                named: false,
                items: Vec::new(),
            });
        }
        if self.active >= self.lists.len() {
            self.active = 0;
        }
    }

    /// Replace the active list's items in memory. Test-fixture helper
    /// (render and state tests build fixtures this way) and the
    /// in-memory bootstrap for dir-less instances; it never touches
    /// the backing file.
    #[cfg(test)]
    pub(crate) fn set_items(&mut self, items: Vec<TodoItem>) {
        self.ensure_active_list();
        self.lists[self.active].items = items;
    }

    /// Take a freshly loaded file: store the lists, keep the active
    /// list by name when the file still contains it (an external edit
    /// may have added or removed sections), else clamp to the first.
    fn adopt(&mut self, lists: Vec<TodoList>) {
        let previous = self.active_name().to_string();
        self.lists = lists;
        self.active = self
            .lists
            .iter()
            .position(|list| list.display_name() == previous)
            .unwrap_or(0);
    }

    /// Load the on-disk lists, recording the stamp. A missing file is
    /// no lists, not an error.
    pub fn reload(&mut self) {
        let Some(dir) = self.dir.clone() else {
            return;
        };
        match crate::todo::load_in(&dir) {
            Ok(lists) => {
                self.adopt(lists);
                self.file_stamp = crate::todo::stamp_in(&dir);
                self.error = None;
            }
            Err(err) => {
                self.error = Some(format!("read failed: {err}"));
            }
        }
    }

    /// Reload when another instance changed the file. Cheap enough to run
    /// once per refresh tick: one `stat` per second. An external change
    /// also clears the undo history: the stashed indices are relative to
    /// this instance's own mutation sequence, and a file another
    /// instance rewrote no longer matches them (restoring over newer
    /// external state would resurrect stale data).
    pub fn refresh_if_changed(&mut self, hide_completed: bool) {
        let Some(dir) = self.dir.clone() else {
            return;
        };
        let stamp = crate::todo::stamp_in(&dir);
        if stamp == self.file_stamp {
            return;
        }
        self.file_stamp = stamp;
        self.undo_stack.clear();
        match crate::todo::load_in(&dir) {
            Ok(lists) => {
                self.adopt(lists);
                self.error = None;
                self.reanchor_edit();
                self.clamp_selection(hide_completed);
            }
            Err(err) => {
                self.error = Some(format!("read failed: {err}"));
            }
        }
    }

    /// Re-point the open edit at the item it started from after an
    /// external reload replaced `items`. The buffer's `original_text`
    /// locates the item in the fresh list: still under the edit's index
    /// means nothing moved; exactly one carrier elsewhere re-anchors the
    /// index; zero carriers (the item was deleted or rewritten) or
    /// several (ambiguous duplicates) close the edit rather than commit
    /// onto a guessed row (audit 2026-11-19 B3).
    fn reanchor_edit(&mut self) {
        let Some(edit) = self.editing.as_ref() else {
            return;
        };
        if self
            .items()
            .get(edit.index)
            .is_some_and(|item| item.text == edit.original_text)
        {
            return;
        }
        let matches: Vec<usize> = self
            .items()
            .iter()
            .enumerate()
            .filter(|(_, item)| item.text == edit.original_text)
            .map(|(index, _)| index)
            .collect();
        match matches[..] {
            [index] => {
                if let Some(edit) = self.editing.as_mut() {
                    edit.index = index;
                }
            }
            _ => self.editing = None,
        }
    }

    /// Indices into the active list's items in display order: every
    /// open item (in item order) first, then every completed item (in
    /// item order) below it. With `hide_completed` on the completed
    /// section is collapsed and only the open block is returned.
    pub fn visible_indices(&self, hide_completed: bool) -> Vec<usize> {
        let items = self.items();
        let mut visible = Vec::with_capacity(items.len());
        let mut done = Vec::new();
        for (i, item) in items.iter().enumerate() {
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
        self.items().iter().filter(|item| !item.done).count()
    }

    /// The memoized wrap for a visible item, when the cache matches this
    /// width and the item's current text. `None` sends the caller to the
    /// fresh `wrap_flow`/`recognize_resume` computation.
    pub(crate) fn cached_wrap(&self, index: usize, text_width: usize) -> Option<(&[String], bool)> {
        let cache = self.wrap_cache.as_ref()?;
        if cache.text_width != text_width {
            return None;
        }
        let entry = cache.entries.iter().find(|entry| entry.index == index)?;
        if entry.text != self.items()[index].text {
            return None;
        }
        Some((entry.lines.as_slice(), entry.is_resume))
    }

    /// Re-wrap only the visible items the cache doesn't already hold at
    /// this width (called at the end of the render pass; the height
    /// sizing consumes it next frame). Each entry self-validates by text
    /// equality against `items` and the wrap width, so a clean frame
    /// wraps nothing — the old unconditional rebuild cloned and
    /// re-wrapped every visible item at 5 Hz (audit B-33).
    pub(crate) fn fill_wrap_cache(&mut self, text_width: usize, visible: &[usize]) {
        // Detect misses without cloning any text: entries validate
        // against `items` in place.
        let width_changed = self
            .wrap_cache
            .as_ref()
            .is_none_or(|cache| cache.text_width != text_width);
        let misses: Vec<usize> = if width_changed {
            visible.to_vec()
        } else {
            let cache = self.wrap_cache.as_ref().expect("width matches");
            visible
                .iter()
                .copied()
                .filter(|&index| {
                    cache
                        .entries
                        .iter()
                        .find(|entry| entry.index == index)
                        .is_none_or(|entry| entry.text != self.items()[index].text)
                })
                .collect()
        };
        if width_changed {
            self.wrap_cache = Some(TodoWrapCache {
                text_width,
                entries: Vec::new(),
            });
        }
        // Clone the texts up front: the cache borrow below is live for
        // the whole loop, so `self.items()` cannot be read inside it.
        let texts: Vec<String> = misses
            .iter()
            .map(|&index| self.items()[index].text.clone())
            .collect();
        if let Some(cache) = self.wrap_cache.as_mut() {
            for (index, text) in misses.into_iter().zip(texts) {
                let is_resume = crate::park::recognize_resume(&text).is_some();
                let lines = crate::ui::text::wrap_flow(&text, text_width, text_width);
                match cache.entries.iter_mut().find(|entry| entry.index == index) {
                    Some(entry) => {
                        entry.is_resume = is_resume;
                        entry.lines = lines;
                        entry.text = text;
                    }
                    None => cache.entries.push(TodoWrapEntry {
                        index,
                        text,
                        lines,
                        is_resume,
                    }),
                }
            }
            // Membership change: entries for items that left the visible
            // subset are dead weight.
            cache.entries.retain(|entry| visible.contains(&entry.index));
        }
    }

    /// The edited buffer's cached wrap when the key matches; `None`
    /// sends the caller to a fresh `wrap_with_cursor` (height sizing).
    pub(crate) fn cached_edit_wrap(
        &self,
        index: usize,
        cursor: usize,
        input: &str,
        text_width: usize,
        row_width: usize,
    ) -> Option<&[(String, Option<usize>)]> {
        let cache = self.edit_wrap_cache.as_ref()?;
        if cache.index != index
            || cache.cursor != cursor
            || cache.text_width != text_width
            || cache.row_width != row_width
            || cache.input != input
        {
            return None;
        }
        Some(cache.lines.as_slice())
    }

    /// Store the edited buffer's wrap the render pass just computed, so
    /// the next frame's height sizing reuses it instead of re-wrapping.
    pub(crate) fn fill_edit_wrap_cache(
        &mut self,
        index: usize,
        cursor: usize,
        input: &str,
        text_width: usize,
        row_width: usize,
        lines: Vec<(String, Option<usize>)>,
    ) {
        self.edit_wrap_cache = Some(TodoEditWrapCache {
            index,
            cursor,
            input: input.to_string(),
            text_width,
            row_width,
            lines,
        });
    }

    pub fn total_count(&self) -> usize {
        self.items().len()
    }

    /// Keep the selection on a visible item. When the selected item was
    /// hidden (completed while the completed section is collapsed,
    /// deleted, or removed by an external edit), move to the nearest
    /// visible item at or after the old position, falling back to the
    /// last one.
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

    /// The selected index when it points at an item the panel actually
    /// shows: `None` on an empty view (or a selection left pointing at a
    /// completed item the collapsed view hides). Every selected-item
    /// mutation gates on this — indexing the active list's items by
    /// `self.selected` directly let `x`/`d`/`Space`/`y`/`r` silently
    /// delete, toggle, yank, or launch hidden completed items on a
    /// visually empty panel (audit B-20).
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

    /// Switch to the next (`delta: 1`) or previous (`delta: -1`) list,
    /// wrapping around. A no-op while there is only one list. The undo
    /// history is dropped on a switch: its stashed indices are relative
    /// to the list the removal happened in, and restoring them into
    /// another list would resurrect items in the wrong place. Returns
    /// whether the list changed.
    pub fn cycle_list(&mut self, delta: isize, hide_completed: bool) -> bool {
        if !self.multiple_lists() {
            return false;
        }
        let len = self.lists.len() as isize;
        let next = (self.active as isize + delta).rem_euclid(len) as usize;
        if next == self.active {
            return false;
        }
        self.active = next;
        self.undo_stack.clear();
        self.clamp_selection(hide_completed);
        true
    }

    /// Toggle the checkbox of the item at `index` (into the active
    /// list), persisting first when a backing directory exists. On a
    /// persistence failure the change still lands in memory so the UI
    /// stays responsive, and the error is surfaced in the panel.
    pub fn toggle(&mut self, index: usize, hide_completed: bool) {
        let active = self.active;
        match self.dir.clone() {
            None => {
                if let Some(item) = self
                    .lists
                    .get_mut(active)
                    .and_then(|list| list.items.get_mut(index))
                {
                    item.done = !item.done;
                }
            }
            Some(dir) => match crate::todo::update_in(&dir, |lists| {
                if let Some(item) = lists.get_mut(active).and_then(|l| l.items.get_mut(index)) {
                    item.done = !item.done;
                }
            }) {
                Ok(lists) => {
                    self.adopt(lists);
                    self.file_stamp = crate::todo::stamp_in(&dir);
                    self.error = None;
                }
                Err(err) => {
                    if let Some(item) = self
                        .lists
                        .get_mut(active)
                        .and_then(|list| list.items.get_mut(index))
                    {
                        item.done = !item.done;
                    }
                    self.error = Some(format!("save failed: {err}"));
                }
            },
        }
        self.clamp_selection(hide_completed);
    }

    /// The file-side list to mutate inside an `update_in` closure,
    /// bootstrapping the implicit default group when the file has no
    /// lists yet (a fresh file parses to none, and an add must land
    /// somewhere). Only `add` uses this; the index-guarded mutations
    /// skip instead of landing on a clamped, possibly wrong list when a
    /// concurrent edit restructured the file.
    fn file_list(lists: &mut Vec<TodoList>, active: usize) -> Option<&mut TodoList> {
        if lists.is_empty() {
            lists.push(TodoList {
                name: DEFAULT_LIST_NAME.into(),
                named: false,
                items: Vec::new(),
            });
        }
        let index = active.min(lists.len() - 1);
        lists.get_mut(index)
    }

    /// Append an item to the active list and select it.
    pub fn add(&mut self, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.ensure_active_list();
        let active = self.active;
        let item = TodoItem { text, done: false };
        match self.dir.clone() {
            None => self.lists[active].items.push(item),
            Some(dir) => match crate::todo::update_in(&dir, |lists| {
                if let Some(list) = Self::file_list(lists, active) {
                    list.items.push(item.clone());
                }
            }) {
                Ok(lists) => {
                    self.adopt(lists);
                    self.file_stamp = crate::todo::stamp_in(&dir);
                    self.error = None;
                }
                Err(err) => {
                    self.lists[active].items.push(item);
                    self.error = Some(format!("save failed: {err}"));
                }
            },
        }
        self.selected = self.items().len().saturating_sub(1);
    }

    /// Delete every completed item of the active list (both visible and
    /// hidden), recording them in the undo history with their indices at
    /// removal time. Returns the removed items in file order; empty when
    /// there was nothing to clear (and no entry was recorded).
    pub fn clear_completed(&mut self, hide_completed: bool) -> Vec<(usize, TodoItem)> {
        if !self.items().iter().any(|item| item.done) {
            return Vec::new();
        }
        self.ensure_active_list();
        let active = self.active;
        let mut landed = false;
        let removed = match self.dir.clone() {
            None => {
                landed = true;
                let removed = Self::completed_entries(&self.lists[active].items);
                self.lists[active].items.retain(|item| !item.done);
                removed
            }
            Some(dir) => {
                let mut disk = Vec::new();
                match crate::todo::update_in(&dir, |lists| {
                    if let Some(list) = lists.get_mut(active) {
                        disk = Self::completed_entries(&list.items);
                        list.items.retain(|item| !item.done);
                    }
                }) {
                    Ok(lists) => {
                        self.adopt(lists);
                        self.file_stamp = crate::todo::stamp_in(&dir);
                        self.error = None;
                        landed = true;
                        disk
                    }
                    Err(err) => {
                        // Persistence failed: apply the clear in memory
                        // only — the file still holds the completed
                        // items, so the undo must restore memory-only
                        // instead of writing a second copy back.
                        let removed = Self::completed_entries(&self.lists[active].items);
                        self.lists[active].items.retain(|item| !item.done);
                        self.error = Some(format!("save failed: {err}"));
                        removed
                    }
                }
            }
        };
        if !removed.is_empty() {
            self.stash(removed.clone(), landed);
        }
        self.clamp_selection(hide_completed);
        removed
    }

    /// Replace the text of the item at `index` (into the active list),
    /// persisting first. Whitespace-only text is ignored.
    /// `expected_original` guards the shared file against a shifted
    /// list: when the item at `index` no longer holds the text the edit
    /// started from, the write is refused and `false` returned — the
    /// commit must never land on whatever moved into place (audit
    /// 2026-11-19 B3).
    pub fn set_text(&mut self, index: usize, text: String, expected_original: &str) -> bool {
        let text = text.trim().to_string();
        if text.is_empty() || index >= self.items().len() {
            return false;
        }
        self.ensure_active_list();
        let active = self.active;
        match self.dir.clone() {
            None => {
                if self
                    .lists
                    .get(active)
                    .and_then(|list| list.items.get(index))
                    .is_none_or(|item| item.text != expected_original)
                {
                    return false;
                }
                self.lists[active].items[index].text = text;
                true
            }
            Some(dir) => {
                let mut wrote = false;
                match crate::todo::update_in(&dir, |lists| {
                    if let Some(item) = lists
                        .get_mut(active)
                        .and_then(|list| list.items.get_mut(index))
                    {
                        if item.text == expected_original {
                            item.text = text.clone();
                            wrote = true;
                        }
                    }
                }) {
                    Ok(lists) => {
                        self.adopt(lists);
                        self.file_stamp = crate::todo::stamp_in(&dir);
                        self.error = None;
                        wrote
                    }
                    Err(err) => {
                        if self
                            .lists
                            .get(active)
                            .and_then(|list| list.items.get(index))
                            .is_some_and(|item| item.text == expected_original)
                        {
                            self.lists[active].items[index].text = text;
                            wrote = true;
                        }
                        self.error = Some(format!("save failed: {err}"));
                        wrote
                    }
                }
            }
        }
    }

    /// Delete the item at `index` (into the active list), recording it
    /// in the undo history. Returns the deleted item, or `None` when
    /// nothing was deleted (bad index, or a concurrent edit that already
    /// removed the file slot) — no history entry is recorded in that
    /// case.
    pub fn delete(&mut self, index: usize, hide_completed: bool) -> Option<TodoItem> {
        if index >= self.items().len() {
            return None;
        }
        self.ensure_active_list();
        let active = self.active;
        let mut landed = false;
        let removed = match self.dir.clone() {
            None => {
                landed = true;
                Some((index, self.lists[active].items.remove(index)))
            }
            Some(dir) => {
                let mut removed = None;
                match crate::todo::update_in(&dir, |lists| {
                    if let Some(list) = lists.get_mut(active)
                        && index < list.items.len()
                    {
                        removed = Some((index, list.items.remove(index)));
                    }
                }) {
                    Ok(lists) => {
                        // A concurrent edit that shrank the file skips
                        // the removal; the fresh file wins (no undo).
                        self.adopt(lists);
                        self.file_stamp = crate::todo::stamp_in(&dir);
                        self.error = None;
                        landed = true;
                        removed
                    }
                    Err(err) => {
                        // Persistence failed: the delete lands in memory
                        // only — the file still holds the item, so the
                        // undo must restore memory-only instead of
                        // writing a second copy back (`TodoUndo::landed`).
                        let item = self.lists[active].items.remove(index);
                        self.error = Some(format!("save failed: {err}"));
                        Some((index, item))
                    }
                }
            }
        };
        // A concurrent edit that shrank the file skipped the removal and
        // left a shorter list behind; keep the selection pinned before
        // either return — the `?` included.
        if let Some((index, item)) = removed {
            // Advance within the completed block when a completed item
            // goes: the completed item that now holds its block rank
            // (the next one) takes the selection, so repeated `x` walks
            // the block instead of jumping onto an open item when the
            // block runs out (2026-11-28 lost-todos report). Open items
            // keep the old nearest-at-or-after clamp.
            if item.done {
                self.select_completed_neighbor(index, hide_completed);
            } else {
                self.clamp_selection(hide_completed);
            }
            self.stash(vec![(index, item.clone())], landed);
            return Some(item);
        }
        self.clamp_selection(hide_completed);
        None
    }

    /// Keep the selection inside the completed block after deleting the
    /// completed item at `deleted`: select the completed item that now
    /// holds its block rank (the next one in display order), the last
    /// completed item when the deleted one was the last, or fall back to
    /// the ordinary clamp when no completed items remain (or the
    /// completed section is collapsed, where completed items are not
    /// selectable anyway).
    fn select_completed_neighbor(&mut self, deleted: usize, hide_completed: bool) {
        if hide_completed {
            self.clamp_selection(hide_completed);
            return;
        }
        // Rank of the deleted item among the completed items that came
        // before it — the position it held in the completed block.
        let items = self.items();
        let rank = items[..deleted.min(items.len())]
            .iter()
            .filter(|item| item.done)
            .count();
        let done: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.done)
            .map(|(index, _)| index)
            .collect();
        match done.get(rank).or_else(|| done.last()) {
            Some(&index) => self.selected = index,
            None => self.clamp_selection(hide_completed),
        }
    }

    /// Record a destructive action's removals in the undo history: the
    /// entries are relative to this instance's own mutation sequence, so
    /// a later write by another instance invalidates all of them (see
    /// `refresh_if_changed` and the fresh-stat check in `undo`).
    /// `landed` says whether the removal reached the backing file (see
    /// [`TodoUndo::landed`]).
    fn stash(&mut self, items: Vec<(usize, TodoItem)>, landed: bool) {
        self.undo_stack.push(TodoUndo {
            items,
            landed,
            source: None,
            moved_to: None,
            removed_list: None,
        });
    }

    /// Pop the newest entry from the undo history and restore its items.
    /// The history is kept for the lifetime of the process — no time
    /// window — but it only covers this instance's own mutations: when
    /// the file changed underneath (a write by another instance that the
    /// refresh tick has not picked up yet; the freshness check stats the
    /// file fresh rather than trusting the per-tick `self.file_stamp`
    /// cache, which can lag the disk by up to one refresh tick), the
    /// whole history is dropped and [`TodosUndo::Stale`] returned rather
    /// than resurrecting items over newer external state.
    ///
    /// The items go back to the positions they held at the moment of
    /// their removal: entries are applied in descending index order,
    /// each at its original index minus the count of still-missing
    /// earlier entries in the same stash (every earlier removed item
    /// shifted the slot left by one). Entries compose in LIFO order: the
    /// newest restore puts the file back to the state the next-older
    /// entry's indices expect. Mutations that are not undoable
    /// themselves (toggles, adds, edits, moves) may shift an older
    /// entry's landing slot slightly; insertion never overwrites, so no
    /// item can be lost by a restore.
    ///
    /// When the removal reached the file the restore persists through
    /// `update_in` like every other mutation; on a persistence failure
    /// the restore still lands in memory and the error is surfaced in
    /// the panel. When the removal never reached the file
    /// (failed persistence) the file still holds the items — a reload
    /// restores them without duplicating, whether memory still misses
    /// them or already matches the file again.
    pub(crate) fn undo(&mut self, hide_completed: bool) -> TodosUndo {
        if self.undo_stack.is_empty() {
            return TodosUndo::NoStash;
        }
        if let Some(dir) = self.dir.clone()
            && crate::todo::stamp_in(&dir) != self.file_stamp
        {
            self.undo_stack.clear();
            return TodosUndo::Stale;
        }
        let undo = self.undo_stack.pop().expect("the stack is non-empty");
        if let Some((slot, list)) = undo.removed_list {
            let mut restored_at = slot;
            let mut restore_list = |lists: &mut Vec<TodoList>| {
                let position = slot.min(lists.len());
                restored_at = position;
                lists.insert(position, list.clone());
            };
            match self.dir.clone() {
                None => restore_list(&mut self.lists),
                Some(dir) if undo.landed => match crate::todo::update_in(&dir, &mut restore_list) {
                    Ok(lists) => {
                        self.lists = lists;
                        self.file_stamp = crate::todo::stamp_in(&dir);
                        self.error = None;
                    }
                    Err(err) => {
                        restore_list(&mut self.lists);
                        self.error = Some(format!("save failed: {err}"));
                    }
                },
                Some(dir) => match crate::todo::load_in(&dir) {
                    Ok(lists) => {
                        self.lists = lists;
                        self.file_stamp = crate::todo::stamp_in(&dir);
                        self.error = None;
                        restored_at = slot.min(self.lists.len().saturating_sub(1));
                    }
                    Err(err) => {
                        restore_list(&mut self.lists);
                        self.error = Some(format!("save failed: {err}"));
                    }
                },
            }
            self.active = restored_at.min(self.lists.len().saturating_sub(1));
            self.selected = 0;
            self.clamp_selection(hide_completed);
            return TodosUndo::Restored;
        }
        self.ensure_active_list();
        let active = self.active;
        let mut entries = undo.items;
        entries.sort_unstable_by_key(|(index, _)| *index);
        let restore = |lists: &mut Vec<TodoList>| {
            // Resolve the list the entries restore into: by the stashed
            // source name when it still exists, else bootstrap the
            // implicit default group at the head (the unnamed group
            // vanishes from the file when it empties — no header to
            // keep it — and a restore must be able to recreate it, same
            // must-land semantics as `add`). Entries stashed without a
            // source name restore into the active list, as before.
            let source = match &undo.source {
                Some(name) => {
                    if let Some(position) =
                        lists.iter().rposition(|list| list.display_name() == name)
                    {
                        Some(&mut lists[position])
                    } else if name.as_str() == DEFAULT_LIST_NAME {
                        lists.insert(
                            0,
                            TodoList {
                                name: DEFAULT_LIST_NAME.into(),
                                named: false,
                                items: Vec::new(),
                            },
                        );
                        Some(&mut lists[0])
                    } else {
                        None
                    }
                }
                None => Self::file_list(lists, active),
            };
            let Some(list) = source else {
                return;
            };
            for (rank, (index, item)) in entries.iter().enumerate().rev() {
                // `rank` stashed entries sit earlier in the original
                // order and are still missing, each shifting this slot
                // left by one.
                let position = (index - rank).min(list.items.len());
                list.items.insert(position, item.clone());
            }
            // Reverse the move's other half: take the appended copy back
            // out of the target list. The move appended at the end, so
            // the last text match is the copy; one already gone (deleted
            // from the target by hand) just restores into the source.
            if let Some(name) = &undo.moved_to
                && let Some(position) = lists.iter().rposition(|list| list.display_name() == name)
            {
                let target_list = &mut lists[position];
                for (_, item) in &entries {
                    if let Some(position) =
                        target_list.items.iter().rposition(|i| i.text == item.text)
                    {
                        target_list.items.remove(position);
                    }
                }
            }
        };
        match self.dir.clone() {
            None => restore(&mut self.lists),
            // The removal reached the file: the restore is a write like
            // any other mutation.
            Some(dir) if undo.landed => match crate::todo::update_in(&dir, restore) {
                Ok(lists) => {
                    self.adopt(lists);
                    self.file_stamp = crate::todo::stamp_in(&dir);
                    self.error = None;
                }
                Err(err) => {
                    restore(&mut self.lists);
                    self.error = Some(format!("save failed: {err}"));
                }
            },
            // The removal never reached the file: the file is the source
            // of truth and never lost the items, so reading it back
            // restores them (and retires a stale save error) without
            // ever writing a second copy.
            Some(_) => {
                self.reload();
            }
        }
        self.clamp_selection(hide_completed);
        TodosUndo::Restored
    }

    /// The completed items with their indices into the active list's
    /// items.
    fn completed_entries(items: &[TodoItem]) -> Vec<(usize, TodoItem)> {
        items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.done)
            .map(|(index, item)| (index, item.clone()))
            .collect()
    }

    /// Move the item at `index` one position up or down **within the open
    /// block of the active list**: it swaps with its open neighbor in
    /// file order, so a completed item may sit between them, but the
    /// moved item never enters or crosses the completed block (done
    /// items are a graveyard, not reorderable work). A move of a
    /// completed item, a bad index, or a move at the block boundary is a
    /// no-op.
    ///
    /// Persists through `update_in` when a backing directory exists; on a
    /// persistence failure the swap still lands in memory and the error is
    /// surfaced in the panel (same policy as [`Self::delete`]). Returns
    /// the item's new index when it moved. Selection is index-based, so a
    /// concurrent edit from another instance can drift the mapping; that
    /// is accepted for now (no stable IDs in the file format).
    pub fn move_item(&mut self, index: usize, delta: isize) -> Option<usize> {
        let open: Vec<usize> = self
            .items()
            .iter()
            .enumerate()
            .filter(|(_, item)| !item.done)
            .map(|(i, _)| i)
            .collect();
        // `pos` is the item's rank in the open block; `None` means the
        // index is bad or points at a completed item.
        let pos = open.iter().position(|&i| i == index)?;
        let target = pos as isize + delta;
        if target < 0 || target >= open.len() as isize {
            return None;
        }
        let partner = open[target as usize];
        self.ensure_active_list();
        let active = self.active;
        let moved = match self.dir.clone() {
            None => {
                self.lists[active].items.swap(index, partner);
                true
            }
            Some(dir) => {
                let swapped = &mut false;
                match crate::todo::update_in(&dir, |lists| {
                    if let Some(list) = lists.get_mut(active)
                        && index < list.items.len()
                        && partner < list.items.len()
                    {
                        list.items.swap(index, partner);
                        *swapped = true;
                    }
                }) {
                    Ok(lists) => {
                        // A concurrent edit that shrank the file skips the
                        // swap; the fresh file then wins (the move is lost).
                        self.adopt(lists);
                        self.file_stamp = crate::todo::stamp_in(&dir);
                        self.error = None;
                        *swapped
                    }
                    Err(err) => {
                        self.lists[active].items.swap(index, partner);
                        self.error = Some(format!("save failed: {err}"));
                        true
                    }
                }
            }
        };
        moved.then_some(partner)
    }

    /// Move the item at `index` (into the active list) to the end of the
    /// list at `target`, persisting through `update_in`. `expected_text`
    /// guards the shared file against a shifted list: when the item at
    /// `index` no longer holds the text the picker opened with, the move
    /// is refused and `false` returned — a concurrent rewrite must never
    /// send the wrong item to another list (same rule as the edit
    /// commit, audit 2026-11-19 B3). A bad index, a target equal to the
    /// active list, or a target the file no longer holds also refuse.
    ///
    /// The removal is recorded in the undo history (landed), so `u`
    /// puts the item back into the active list — the move stays on the
    /// active list, and a list switch drops the history before the
    /// restore could land anywhere else. The selection clamps to a
    /// visible item after the removal.
    pub fn move_item_to_list(
        &mut self,
        index: usize,
        expected_text: &str,
        target: usize,
        hide_completed: bool,
    ) -> bool {
        if target == self.active || target >= self.lists.len() || index >= self.items().len() {
            return false;
        }
        self.ensure_active_list();
        let active = self.active;
        let mut removed = None;
        match self.dir.clone() {
            None => {
                let list = &mut self.lists[active];
                if list
                    .items
                    .get(index)
                    .is_none_or(|item| item.text != expected_text)
                {
                    return false;
                }
                removed = Some((index, list.items.remove(index)));
                self.lists[target]
                    .items
                    .push(removed.as_ref().expect("just removed").1.clone());
            }
            Some(dir) => match crate::todo::update_in(&dir, |lists| {
                if target >= lists.len() {
                    return;
                }
                let Some(list) = lists.get_mut(active) else {
                    return;
                };
                if index >= list.items.len() || list.items[index].text != expected_text {
                    return;
                }
                let item = list.items.remove(index);
                removed = Some((index, item.clone()));
                lists[target].items.push(item);
            }) {
                Ok(lists) => {
                    self.adopt(lists);
                    self.file_stamp = crate::todo::stamp_in(&dir);
                    self.error = None;
                }
                Err(err) => {
                    // Persistence failed: the move lands in memory only
                    // (same policy as delete) — the file still holds the
                    // item in the source list, so the undo must restore
                    // memory-only instead of writing a second copy back.
                    let list = &mut self.lists[active];
                    if list
                        .items
                        .get(index)
                        .is_none_or(|item| item.text != expected_text)
                    {
                        return false;
                    }
                    removed = Some((index, list.items.remove(index)));
                    self.lists[target]
                        .items
                        .push(removed.as_ref().expect("just removed").1.clone());
                    self.error = Some(format!("save failed: {err}"));
                }
            },
        }
        match removed {
            Some((index, item)) => {
                let source_name = self.lists[active].display_name().to_string();
                let target_name = self.lists[target].display_name().to_string();
                self.undo_stack.push(TodoUndo {
                    items: vec![(index, item)],
                    landed: true,
                    source: Some(source_name),
                    moved_to: Some(target_name),
                    removed_list: None,
                });
                self.clamp_selection(hide_completed);
                true
            }
            None => {
                self.clamp_selection(hide_completed);
                false
            }
        }
    }
}

/// Char-level edits shared by the add line and an open edit. Cursors
/// are char indices into the buffer (never byte offsets), clamped to
/// the buffer's length before use.
///
/// The edits splice the String at a byte offset derived from the cursor
/// instead of collecting the buffer into a `Vec<char>` and rebuilding it
/// per keystroke (audit 2026-11-25 L-inp-2).
fn char_index_to_byte(input: &str, index: usize) -> usize {
    input
        .char_indices()
        .nth(index)
        .map(|(byte, _)| byte)
        .unwrap_or(input.len())
}

fn insert_char_at(input: &mut String, cursor: &mut usize, c: char) {
    let at = char_index_to_byte(input, *cursor);
    input.insert(at, c);
    *cursor += 1;
}

fn pop_char_before(input: &mut String, cursor: &mut usize) {
    let at = char_index_to_byte(input, *cursor);
    if at > 0 {
        let prev = input[..at]
            .char_indices()
            .next_back()
            .map(|(byte, _)| byte)
            .unwrap_or(0);
        input.replace_range(prev..at, "");
        *cursor -= 1;
    }
}

fn pop_char_at(input: &mut String, cursor: &mut usize) {
    let at = char_index_to_byte(input, *cursor);
    if let Some(ch) = input[at..].chars().next() {
        input.replace_range(at..at + ch.len_utf8(), "");
        // The cursor stays: the next char slides under it.
    }
}

fn pop_word_before(input: &mut String, cursor: &mut usize) {
    let end = char_index_to_byte(input, *cursor);
    let prefix = &input[..end];
    // Trim trailing whitespace, then the word before it — the same two
    // scans the char-vector version did, over the prefix slice.
    let trimmed = prefix.trim_end();
    let cut_byte = trimmed
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map(|(byte, c)| byte + c.len_utf8())
        .unwrap_or(0);
    if cut_byte < end {
        input.replace_range(cut_byte..end, "");
        *cursor = input[..cut_byte].chars().count();
    }
}

impl AppState {
    /// Three-state `t` behavior:
    /// 1. Panel hidden → open it and focus the list.
    /// 2. Panel visible and focused → close it, returning focus to the
    ///    agent list.
    /// 3. Panel visible but the agent list (or filter bar) has focus →
    ///    focus the TODO list without closing it.
    pub fn toggle_todo_panel(&mut self) {
        if !self.todos.visible {
            self.set_todo_visible(true);
            self.todos.adding = None;
            self.todos.adding_list = None;
            self.todos.editing = None;
            self.focus_state.focus = Focus::Todos;
            self.todos.clamp_selection(self.global.todo_hide_completed);
        } else if self.focus_state.focus == Focus::Todos {
            self.set_todo_visible(false);
            self.todos.adding = None;
            self.todos.adding_list = None;
            self.todos.editing = None;
            self.focus_state.focus = Focus::Panes;
        } else {
            self.focus_state.focus = Focus::Todos;
            self.todos.clamp_selection(self.global.todo_hide_completed);
        }
    }

    /// Open or close the TODO panel, writing the shared visibility flag
    /// when the panel scope is global so every other sidebar follows.
    fn set_todo_visible(&mut self, visible: bool) {
        self.todos.visible = visible;
        if self.global.todo_scope == TodoScope::Global {
            self.global.set_todo_visible(visible);
        }
    }

    /// Adopt a panel-visibility change made by another sidebar (or the
    /// landing default at startup) when the scope is global. Closing the
    /// panel from elsewhere must also release a local focus/edit that
    /// pointed into it.
    pub fn sync_todo_visibility(&mut self) {
        if self.global.todo_scope != TodoScope::Global
            || self.todos.visible == self.global.todo_visible
        {
            return;
        }
        self.todos.visible = self.global.todo_visible;
        if !self.todos.visible {
            self.todos.adding = None;
            self.todos.adding_list = None;
            self.todos.editing = None;
            if self.focus_state.focus == Focus::Todos {
                self.focus_state.focus = Focus::Panes;
            }
        }
        self.todos.clamp_selection(self.global.todo_hide_completed);
    }

    /// Esc inside the panel — vim's insert-mode exit: an open edit saves
    /// its text and an open add line commits its buffer (what was typed
    /// stays), and with neither open focus hands back to the agent list,
    /// leaving the panel visible.
    pub fn todo_escape(&mut self) {
        if self.todos.editing.is_some() {
            self.commit_todo_edit();
        } else if self.todos.adding.is_some() {
            self.commit_todo_add_and_close();
        } else if self.todos.adding_list.is_some() {
            self.commit_todo_add_list_and_close();
        } else {
            self.focus_state.focus = Focus::Panes;
        }
    }

    pub fn move_todo_selection(&mut self, delta: isize) -> bool {
        let moved = self
            .todos
            .move_selection(delta, self.global.todo_hide_completed);
        if moved {
            self.scrolls.todos.follow_selection = true;
        }
        moved
    }

    /// Tab / Shift+Tab: cycle to the next (`delta: 1`) or previous
    /// (`delta: -1`) list. A no-op with fewer than two lists (Tab stays
    /// inert, as before the feature). The viewport restarts at the top
    /// of the new list — a stale offset into another list's rows would
    /// show a blank or misplaced window for a frame.
    pub fn cycle_todo_list(&mut self, delta: isize) -> bool {
        let moved = self
            .todos
            .cycle_list(delta, self.global.todo_hide_completed);
        if moved {
            self.scrolls.todos.offset = 0;
            self.scrolls.todos.follow_selection = true;
        }
        moved
    }

    /// Move the selected item one position up or down within the open
    /// block; the selection follows it. A no-op for a completed
    /// selection, an empty list, or a boundary position.
    pub fn move_todo_selected(&mut self, delta: isize) -> bool {
        match self.todos.move_item(self.todos.selected, delta) {
            Some(new_index) => {
                self.todos.selected = new_index;
                // A selection move: re-arm the render's auto-scroll
                // (audit B-17).
                self.scrolls.todos.follow_selection = true;
                true
            }
            None => {
                // No-op, or a concurrent edit invalidated the move: keep
                // the selection on a visible item either way.
                self.todos.clamp_selection(self.global.todo_hide_completed);
                false
            }
        }
    }

    /// Continue a downward walk from the agent list into the TODO panel:
    /// focus the panel landing on the first visible item. Only works when
    /// the panel is already visible and has items to show — a hidden
    /// panel stays hidden (the walk simply stops at the end of the list).
    pub fn focus_todo_from_panes(&mut self) -> bool {
        if !self.todos.visible {
            return false;
        }
        let Some(&first) = self
            .todos
            .visible_indices(self.global.todo_hide_completed)
            .first()
        else {
            return false;
        };
        self.todos.selected = first;
        self.todos.adding = None;
        self.todos.adding_list = None;
        self.todos.editing = None;
        self.todos.list_mode = false;
        self.scrolls.todos.follow_selection = true;
        self.focus_state.focus = Focus::Todos;
        true
    }

    /// Continue an upward walk from the top of the TODO list into the
    /// agent list: focus the list landing on the last agent row. No-op
    /// when the list has no rows.
    pub fn focus_panes_from_todos(&mut self) -> bool {
        let Some(last) = self.layout.pane_row_targets.len().checked_sub(1) else {
            return false;
        };
        self.global.selected_pane_row = last;
        self.focus_state.focus = Focus::Panes;
        true
    }

    pub fn page_todo_selection(&mut self, direction: isize) -> bool {
        let page = self.scrolls.todos.visible_height.max(1) as isize;
        let moved = self
            .todos
            .move_selection(direction * page, self.global.todo_hide_completed);
        if moved {
            self.scrolls.todos.follow_selection = true;
        }
        moved
    }

    pub fn toggle_todo_selected(&mut self) {
        // Gate on the visible subset: with hide_completed collapsed the
        // completed block, a stale selection must not resurrect hidden
        // items (audit B-20).
        let Some(index) = self
            .todos
            .selected_visible_index(self.global.todo_hide_completed)
        else {
            return;
        };
        self.todos.toggle(index, self.global.todo_hide_completed);
    }

    /// Delete the selected item. No banner: the list changing is the
    /// feedback, and the undo history is documented under `?` (`u` /
    /// Ctrl-z). The deletion stays undoable for the lifetime of the
    /// process.
    pub fn delete_todo_selected(&mut self) {
        // Same visible-subset gate as the toggle (audit B-20).
        let Some(index) = self
            .todos
            .selected_visible_index(self.global.todo_hide_completed)
        else {
            return;
        };
        self.todos.delete(index, self.global.todo_hide_completed);
    }

    /// Copy the selected item's text (checkbox stripped — items never
    /// carry it) to the clipboard. A no-op with no selection (empty
    /// list, a stale index after an external edit, or a hidden completed
    /// item — audit B-20): nothing to copy, no feedback. A successful
    /// copy lights the yanked row (see `TodoState::yank_flash`); every
    /// sink failing stays silent, matching the notices popup's copy
    /// policy.
    pub fn yank_todo_selected(&mut self) -> bool {
        let Some(index) = self
            .todos
            .selected_visible_index(self.global.todo_hide_completed)
        else {
            return false;
        };
        let Some(text) = self.todos.items().get(index).map(|item| item.text.clone()) else {
            return false;
        };
        let ok = crate::clipboard::copy_to_clipboard(&text);
        self.record_todo_yank(index, &text, ok)
    }

    /// Stamp the yank feedback for a successful copy. Pure separation
    /// from the I/O above so the feedback policy is unit-testable
    /// without touching the real clipboard or tmux (same shape as
    /// `record_notices_copy_result`).
    fn record_todo_yank(&mut self, index: usize, text: &str, success: bool) -> bool {
        if success {
            self.todos.yank_flash = Some((index, text.to_string(), Instant::now()));
        }
        success
    }

    /// `r` on the selected item: relaunch a recognized resume command
    /// (`claude --resume <id>`, `codex resume <id>`, `opencode -s <id>`)
    /// in a new window of the sidebar's own tmux session, at the
    /// resolved cwd. Unrecognized items flash `not a resume command`
    /// and stay untouched; recognized items are never modified either
    /// way — the todo is a pointer, not a task.
    pub fn resume_todo_selected(&mut self) {
        // One launch at a time: the result clears the latch in
        // `flash_resume_result` (audit 2026-11-25 M-state-2). Silent,
        // like the spawn/remove working guards. Checked before the
        // recognition flash so a pressed-while-in-flight `r` neither
        // flashes nor queues a second op.
        if self.todos.resume_in_flight {
            return;
        }
        // Hidden completed items are not launchable either — same gate
        // as the other selected-item mutations (audit B-20).
        let Some(index) = self
            .todos
            .selected_visible_index(self.global.todo_hide_completed)
        else {
            return;
        };
        let Some(item) = self.todos.items().get(index) else {
            return;
        };
        let text = item.text.clone();
        let Some(reference) = crate::park::recognize_resume(&text) else {
            self.set_chyron_error("not a resume command");
            return;
        };
        let Some(session) = crate::tmux::pane_session_name(&self.tmux_pane) else {
            self.set_chyron_error("could not resolve tmux session");
            return;
        };
        let agent = reference.agent.clone();
        let id = reference.id.clone();
        // Both paths dispatch to the popup-op worker and report through
        // the flash banner. The hint path resolves and launches on the
        // worker so the window-creation tmux spawns never stall the
        // input thread (audit 2026-11-16 J5); the no-hint path keeps its
        // store probe on the worker too so a wedged sqlite probe cannot
        // stall the render loop. The latch is only armed when the
        // dispatch actually happened (no channel → no result → nothing
        // to clear it).
        match &reference.cwd_hint {
            Some(hint) => {
                let home = std::env::var("HOME").ok();
                let hint = hint.clone();
                if self.start_background_op(move || {
                    PopupOpResult::Resume(match crate::park::expand_home(&hint, home.as_deref()) {
                        // Both outcomes are banner text: `resumed
                        // <agent> <id8>` or the failure.
                        Some(cwd) => crate::park::launch_with_cwd(&session, &cwd, &agent, &id),
                        None => Err(crate::park::no_cwd_error(&id)),
                    })
                }) {
                    self.todos.resume_in_flight = true;
                }
            }
            None => {
                if self.start_background_op(move || {
                    PopupOpResult::Resume(crate::park::resolve_and_launch(&session, &agent, &id))
                }) {
                    self.todos.resume_in_flight = true;
                }
            }
        }
    }

    /// Both resume outcomes are chyron messages — `resumed <agent>
    /// <id8>` on success, the failure message otherwise — so one sink
    /// takes them both. Used by the inline (hint) launch and by the
    /// worker result's apply step. Also clears the in-flight latch:
    /// whatever the outcome, the launch is over (audit 2026-11-25
    /// M-state-2).
    pub(super) fn flash_resume_result(&mut self, result: Result<String, String>) {
        self.todos.resume_in_flight = false;
        match result {
            Ok(flash) => self.set_chyron_info(flash),
            Err(err) => self.set_chyron_error(err),
        }
    }

    /// The editor launch's outcome, same one-sink shape as resume: the
    /// chyron text on success, the failure message otherwise. Clears
    /// the in-flight latch whatever the outcome — the launch is over.
    pub(super) fn flash_editor_result(&mut self, result: Result<String, String>) {
        self.todos.editor_in_flight = false;
        match result {
            Ok(flash) => self.set_chyron_info(flash),
            Err(err) => self.set_chyron_error(err),
        }
    }

    /// `e` inside list mode: open the shared list file in `$EDITOR`.
    /// The editor takes a new foreground window of the sidebar's own
    /// tmux session — the resume flow's create-then-type pattern, on
    /// the worker so the tmux calls never stall the input thread — and
    /// the refresh tick reloads the file when the editor saves it (the
    /// external-change reload re-anchors the lists by name). One
    /// launch at a time: a second press before the result arrives
    /// would open a second editor on the same file.
    pub fn open_todo_file_in_editor(&mut self) {
        if self.todos.editor_in_flight {
            return;
        }
        let Some(dir) = self.todos.dir.clone() else {
            self.set_chyron_error("todo: no list file to open");
            return;
        };
        let path = dir.join(crate::todo::FILE_NAME);
        let Some(editor) = std::env::var("EDITOR")
            .ok()
            .filter(|v| !v.trim().is_empty())
        else {
            self.set_chyron_error("todo: $EDITOR is not set");
            return;
        };
        let Some(session) = crate::tmux::pane_session_name(&self.tmux_pane) else {
            self.set_chyron_error("could not resolve tmux session");
            return;
        };
        // The latch arms only when the dispatch actually happened (no
        // channel → no result → nothing to clear it), like the resume
        // latch.
        if self.start_background_op(move || {
            PopupOpResult::EditorOpen(open_editor_window(&session, &path, &editor))
        }) {
            self.todos.editor_in_flight = true;
        }
    }

    /// `p` on the selected item: open the spawn modal (`n`) with the
    /// item's text pre-filled as the task name. Confirming spawns the
    /// agent as usual and — because the modal was seeded — types the
    /// text into the agent's input box without submitting it, so the
    /// user reviews and presses Enter themselves. The todo is a
    /// pointer, never modified (same principle as `r`).
    pub fn spawn_todo_selected(&mut self) {
        // Hidden completed items are not actionable either — same gate
        // as the other selected-item mutations (audit B-20).
        let Some(index) = self
            .todos
            .selected_visible_index(self.global.todo_hide_completed)
        else {
            return;
        };
        let Some(text) = self.todos.items().get(index).map(|item| item.text.clone()) else {
            return;
        };
        self.open_spawn_input_from_selection_with(text, true);
    }

    /// `m` on the selected item: open the "move to list" picker over
    /// the file's other lists. Silent no-op gates, matching the other
    /// selected-item mutations: no visible selection, nothing to move.
    /// With a single list there is nothing to pick — a chyron error
    /// says so instead of eating the key. The picker claims the keyboard, so a
    /// live `/` input line closes first (the query stays applied; same
    /// rule as every popup opener).
    pub fn open_todo_move_popup(&mut self) {
        let Some(index) = self
            .todos
            .selected_visible_index(self.global.todo_hide_completed)
        else {
            return;
        };
        let Some(item) = self.todos.items().get(index).map(|item| item.text.clone()) else {
            return;
        };
        if self.todo_move_targets().is_empty() {
            self.set_chyron_error("no other list to move to");
            return;
        }
        self.finish_search();
        self.popup = PopupState::TodoMoveList {
            item_index: index,
            expected_text: item,
            selected: 0,
            scroll: 0,
            area: None,
        };
    }

    /// Enter in the move picker: send the pinned item to the end of the
    /// highlighted list and announce the destination in the chyron
    /// (with the undo hint — the move is a removal from this list, and
    /// `u` reverses it). A refusal (concurrent edit moved or rewrote
    /// the item) surfaces the same "changed elsewhere" error the edit
    /// commit uses.
    pub fn confirm_todo_move_popup(&mut self) {
        let (item_index, expected_text, selected) = match &self.popup {
            PopupState::TodoMoveList {
                item_index,
                expected_text,
                selected,
                ..
            } => (*item_index, expected_text.clone(), *selected),
            _ => return,
        };
        let Some(&target) = self.todo_move_targets().get(selected) else {
            self.popup = PopupState::None;
            return;
        };
        let target_name = self
            .todos
            .lists
            .get(target)
            .map(|list| list.display_name().to_string())
            .unwrap_or_default();
        self.popup = PopupState::None;
        if self.todos.move_item_to_list(
            item_index,
            &expected_text,
            target,
            self.global.todo_hide_completed,
        ) {
            self.set_chyron_info(format!("moved to {target_name} · u to undo"));
        } else {
            self.set_chyron_error("todo: item changed elsewhere — move discarded");
        }
    }

    pub fn close_todo_move_popup(&mut self) {
        if matches!(self.popup, PopupState::TodoMoveList { .. }) {
            self.popup = PopupState::None;
        }
    }

    /// Clear the completed section, keeping every removed item undoable
    /// with `u` for the lifetime of the process.
    pub fn clear_completed_todos(&mut self) {
        let removed = self.todos.clear_completed(self.global.todo_hide_completed);
        if removed.is_empty() {
            return;
        }
        self.set_chyron_info(format!("cleared {} completed · u to undo", removed.len()));
    }

    /// Pop the newest delete / clear-completed from the undo history and
    /// restore it. A silent no-op when the history is empty; a
    /// changed-elsewhere refuse surfaces a chyron error instead of
    /// silently eating the key while the "u to undo" message may still
    /// be on screen (audit 2026-11-25 L-inp-1).
    pub fn undo_todo_last(&mut self) -> bool {
        match self.todos.undo(self.global.todo_hide_completed) {
            TodosUndo::Restored => true,
            TodosUndo::NoStash => false,
            TodosUndo::Stale => {
                self.set_chyron_error("undo cleared — the list changed elsewhere");
                // The message must render now: returning false
                // deferred the redraw to the next tick, leaving the
                // dead key looking live for up to 200ms (audit B-58).
                true
            }
        }
    }

    /// Open the inline add line, focusing the panel first.
    pub fn begin_todo_add(&mut self) {
        self.set_todo_visible(true);
        self.focus_state.focus = Focus::Todos;
        self.todos.editing = None;
        self.todos.adding_list = None;
        self.todos.adding = Some(String::new());
        self.todos.adding_cursor = 0;
    }

    /// Commit the add line and immediately start a fresh one so several
    /// items can be entered in a row (Google Tasks style). An empty
    /// input ends the streak instead — there is nothing to create, so
    /// Enter finishes and insert mode closes, exactly like Esc on an
    /// empty line.
    pub fn commit_todo_add(&mut self) {
        let Some(input) = self.todos.adding.take() else {
            return;
        };
        if input.trim().is_empty() {
            return;
        }
        self.todos.add(input);
        self.todos.clamp_selection(self.global.todo_hide_completed);
        self.todos.adding = Some(String::new());
        self.todos.adding_cursor = 0;
    }

    /// Esc on the add line: commit the buffered text (vim's insert-mode
    /// exit — what was typed stays) and close insert mode. An empty
    /// buffer has nothing to create and just closes the line.
    pub fn commit_todo_add_and_close(&mut self) {
        let Some(input) = self.todos.adding.take() else {
            return;
        };
        if input.trim().is_empty() {
            return;
        }
        self.todos.add(input);
        self.todos.clamp_selection(self.global.todo_hide_completed);
    }

    /// `L` under Todos focus: enter the transient list-operations mode
    /// (docs/hotkey-mnemonics.md scheme C). The mode owns the keyboard
    /// like a popup: inside it `c` / `r` / `m` / `d` create, rename,
    /// move, and delete lists, `j` / `k` / Tab cycle, and Esc leaves.
    /// Re-entering while the mode is open is a no-op — like every
    /// popup opener here, the opener key does not toggle.
    pub fn enter_todo_list_mode(&mut self) {
        self.set_todo_visible(true);
        self.focus_state.focus = Focus::Todos;
        self.todos.list_mode = true;
    }

    /// Leave list mode, handing the keyboard back to the panel's normal
    /// keys. The mode's own actions that open another surface (the name
    /// line, the move picker) clear it on hand-off; Esc is the explicit
    /// way out, and any click drops it too.
    pub fn exit_todo_list_mode(&mut self) {
        self.todos.list_mode = false;
    }

    /// `d` inside list mode: delete the active list — header and items
    /// alike — persisting the removal. The chyron names the list; the
    /// undo history does not cover list deletion (it is dropped with
    /// the list), matching the cycle/create policy. A refusal (a
    /// concurrent edit moved a different list into the slot) surfaces
    /// the same "changed elsewhere" error the rename commit uses.
    pub fn delete_todo_list(&mut self) {
        let Some(name) = self
            .todos
            .lists
            .get(self.todos.active)
            .map(|list| list.display_name().to_string())
        else {
            self.set_chyron_error("todo: no list to delete");
            return;
        };
        if !self.todos.delete_list(self.global.todo_hide_completed) {
            self.set_chyron_error("todo: list changed elsewhere — delete discarded");
            return;
        }
        // The list's rows are gone: restart the viewport at the top of
        // whatever list slid into the slot, like a list switch.
        self.scrolls.todos.offset = 0;
        self.scrolls.todos.follow_selection = true;
        self.set_chyron_info(format!("deleted list {name} — u to undo"));
    }

    /// Open the inline new-list line, focusing the panel first. The
    /// buffer starts empty — the list does not exist yet, so there is
    /// nothing to prefill.
    pub fn begin_todo_add_list(&mut self) {
        self.set_todo_visible(true);
        self.focus_state.focus = Focus::Todos;
        self.todos.editing = None;
        self.todos.adding = None;
        self.todos.adding_cursor = 0;
        self.todos.adding_list = Some(TodoListInput {
            text: String::new(),
            rename: false,
        });
    }

    /// `r` in list mode: rename the active list inline. The `#` line
    /// opens prefilled with the list's current name, cursor at the end;
    /// Enter (or Esc) commits — the same insert-mode rule as the other
    /// lines. Renaming the implicit default group gives it its `#`
    /// header (which also makes it survive emptying).
    pub fn begin_todo_rename(&mut self) {
        self.set_todo_visible(true);
        self.focus_state.focus = Focus::Todos;
        self.todos.editing = None;
        self.todos.adding = None;
        let text = self.todos.active_name().to_string();
        self.todos.adding_cursor = text.chars().count();
        self.todos.adding_list = Some(TodoListInput { text, rename: true });
    }

    /// Enter on the list-name line: create commits the new list
    /// (appended after the file's last, made active) and opens a fresh
    /// add line — a new list is made to fill it, Google Tasks style.
    /// Rename commits the new header text; it opens nothing (a rename
    /// is a single action, not a streak). An empty name has nothing to
    /// commit and just closes the line. Either way the viewport resets
    /// like a list switch when the list actually changed: a stale
    /// offset into the old rows would show a misplaced window for a
    /// frame.
    pub fn commit_todo_add_list(&mut self) {
        let Some(input) = self.todos.adding_list.take() else {
            return;
        };
        if input.rename {
            let empty = input.text.trim().is_empty();
            let changed = !empty && self.todos.rename_list(input.text);
            if changed {
                self.scrolls.todos.offset = 0;
                self.scrolls.todos.follow_selection = true;
            } else if !empty {
                self.set_chyron_error("todo: list changed elsewhere — rename discarded");
            }
            return;
        }
        if !self.todos.create_list(input.text) {
            return;
        }
        self.scrolls.todos.offset = 0;
        self.scrolls.todos.follow_selection = true;
        self.todos.adding = Some(String::new());
        self.todos.adding_cursor = 0;
    }

    /// Esc on the list-name line: vim's insert-mode exit — what was
    /// typed commits (a new list is created and stays active; a rename
    /// lands). Unlike [`Self::commit_todo_add_list`] it does not open
    /// the add line: Esc reads as "done".
    pub fn commit_todo_add_list_and_close(&mut self) {
        let Some(input) = self.todos.adding_list.take() else {
            return;
        };
        if input.rename {
            let empty = input.text.trim().is_empty();
            let changed = !empty && self.todos.rename_list(input.text);
            if changed {
                self.scrolls.todos.offset = 0;
                self.scrolls.todos.follow_selection = true;
            } else if !empty {
                self.set_chyron_error("todo: list changed elsewhere — rename discarded");
            }
            return;
        }
        if !self.todos.create_list(input.text) {
            return;
        }
        self.scrolls.todos.offset = 0;
        self.scrolls.todos.follow_selection = true;
    }

    /// Enter in the panel — Google's Return: the selected task opens for
    /// editing; with nothing under the selection (empty list, a stale
    /// index after an external edit, or a completed item the collapsed
    /// view hides — audit B-20) it starts a new one instead.
    pub fn todo_enter(&mut self) {
        if self
            .todos
            .selected_visible_index(self.global.todo_hide_completed)
            .is_some()
        {
            self.begin_todo_edit();
        } else {
            self.begin_todo_add();
        }
    }

    /// Start editing the selected item's text in place, prefilled with
    /// its current text and the cursor at the end. A no-op for a
    /// completed item: the done block is a graveyard (the rule the
    /// reorder lives by), so the editor never opens on struck-through
    /// text — uncheck the item first to re-work it. This guard also
    /// covers the mouse's click-to-edit path, which routes through here.
    pub fn begin_todo_edit(&mut self) {
        let index = self.todos.selected;
        let Some(item) = self.todos.items().get(index) else {
            return;
        };
        if item.done {
            return;
        }
        let input = item.text.clone();
        let original_text = input.clone();
        let cursor = input.chars().count();
        self.todos.adding = None;
        self.todos.adding_list = None;
        self.todos.editing = Some(TodoEdit {
            index,
            input,
            cursor,
            original_text,
        });
    }

    /// Save the edited text and return to normal panel keys. An empty
    /// edit is ignored (the original text is kept), and so is an edit
    /// whose item no longer holds the text it started from — another
    /// instance moved or rewrote the list; the commit refuses rather
    /// than overwrite the wrong item (audit 2026-11-19 B3).
    pub fn commit_todo_edit(&mut self) {
        let Some(edit) = self.todos.editing.take() else {
            return;
        };
        if edit.input.trim().is_empty() {
            return;
        }
        if !self
            .todos
            .set_text(edit.index, edit.input, &edit.original_text)
        {
            self.set_chyron_error("todo: item changed elsewhere — edit discarded");
        }
        self.todos.clamp_selection(self.global.todo_hide_completed);
    }

    /// Enter while editing — the editor's newline: save the text and
    /// open a fresh insert line for the next task, Google Tasks style.
    /// The edit itself keeps the empty-means-unchanged rule.
    pub fn commit_todo_edit_and_next(&mut self) {
        self.commit_todo_edit();
        self.begin_todo_add();
    }

    /// The open text input as (`buffer`, `cursor`): an in-place edit
    /// first, then the add line. Every `todo_input_*` mutation routes
    /// through here so both inputs share one set of editing rules — the
    /// add line used to be append-only, which left a mid-line typo
    /// unfixable without rewriting the tail.
    fn open_input_buffer(&mut self) -> Option<(&mut String, &mut usize)> {
        if let Some(edit) = self.todos.editing.as_mut() {
            Some((&mut edit.input, &mut edit.cursor))
        } else if let Some(input) = self.todos.adding.as_mut() {
            Some((input, &mut self.todos.adding_cursor))
        } else if let Some(input) = self.todos.adding_list.as_mut() {
            Some((&mut input.text, &mut self.todos.adding_cursor))
        } else {
            None
        }
    }

    pub fn todo_input_push_char(&mut self, c: char) {
        if let Some((input, cursor)) = self.open_input_buffer() {
            insert_char_at(input, cursor, c);
        }
    }

    /// Backspace: delete the char before the cursor.
    pub fn todo_input_pop_char(&mut self) {
        if let Some((input, cursor)) = self.open_input_buffer() {
            pop_char_before(input, cursor);
        }
    }

    /// Backspace on the add line. With text in the buffer this pops the
    /// last typed char. Once nothing but whitespace remains — an erased
    /// draft, or a line of spaces — the line reads as empty, so the same
    /// key does what Google Tasks does on the empty new-task line: the
    /// caret moves to the end of the previous task and insert mode
    /// continues there. The add line closes and the nearest open item
    /// opens for editing (the done block is a graveyard, so completed
    /// items are skipped); with no open item at all the line stays put.
    /// Only wired on the add line — an open edit's Backspace is the
    /// plain pop (its buffer can be emptied without leaving the item,
    /// and that must not jump tasks).
    pub fn todo_input_backspace(&mut self) {
        let Some(input) = self.todos.adding.as_deref() else {
            return;
        };
        if !input.trim().is_empty() {
            self.todo_input_pop_char();
            return;
        }
        let Some(target) = self.todos.items().iter().rposition(|item| !item.done) else {
            return;
        };
        self.todos.selected = target;
        self.scrolls.todos.follow_selection = true;
        self.begin_todo_edit();
    }

    /// Delete: remove the char at the cursor.
    pub fn todo_input_delete_char(&mut self) {
        if let Some((input, cursor)) = self.open_input_buffer() {
            pop_char_at(input, cursor);
        }
    }

    pub fn todo_input_clear(&mut self) {
        if let Some((input, cursor)) = self.open_input_buffer() {
            input.clear();
            *cursor = 0;
        }
    }

    /// Delete the word before the cursor (Ctrl-w).
    pub fn todo_input_pop_word(&mut self) {
        if let Some((input, cursor)) = self.open_input_buffer() {
            pop_word_before(input, cursor);
        }
    }

    /// Move the open input's cursor by `delta` chars, clamped to the
    /// buffer. Left/Right on the add line and in an open edit.
    pub fn todo_input_cursor_move(&mut self, delta: isize) {
        if let Some((input, cursor)) = self.open_input_buffer() {
            let len = input.chars().count();
            *cursor = ((*cursor as isize)
                .saturating_add(delta)
                .clamp(0, len as isize)) as usize;
        }
    }

    /// Ctrl-Left: back to the start of the previous word, skipping the
    /// whitespace and then the word's chars before it. The same
    /// whitespace/word split Ctrl-w deletes by.
    pub fn todo_input_cursor_word_left(&mut self) {
        if let Some((input, cursor)) = self.open_input_buffer() {
            let chars: Vec<char> = input.chars().collect();
            let mut at = (*cursor).min(chars.len());
            while at > 0 && chars[at - 1].is_whitespace() {
                at -= 1;
            }
            while at > 0 && !chars[at - 1].is_whitespace() {
                at -= 1;
            }
            *cursor = at;
        }
    }

    /// Ctrl-Right: forward past the end of the next word, skipping the
    /// whitespace and then the word's chars after the cursor.
    pub fn todo_input_cursor_word_right(&mut self) {
        if let Some((input, cursor)) = self.open_input_buffer() {
            let chars: Vec<char> = input.chars().collect();
            let len = chars.len();
            let mut at = (*cursor).min(len);
            while at < len && chars[at].is_whitespace() {
                at += 1;
            }
            while at < len && !chars[at].is_whitespace() {
                at += 1;
            }
            *cursor = at;
        }
    }

    pub fn todo_input_cursor_home(&mut self) {
        if let Some((_, cursor)) = self.open_input_buffer() {
            *cursor = 0;
        }
    }

    pub fn todo_input_cursor_end(&mut self) {
        if let Some((input, cursor)) = self.open_input_buffer() {
            *cursor = input.chars().count();
        }
    }

    /// Flip the shared hide-completed setting and keep the selection on a
    /// visible item.
    pub fn toggle_todo_hide_completed(&mut self) {
        self.global.toggle_todo_hide_completed();
        self.todos.clamp_selection(self.global.todo_hide_completed);
    }
}

/// The editor command typed into the new window: `$EDITOR` (trusted —
/// it comes from the user's own environment, arguments and all)
/// followed by the path, shell-single-quoted so spaces survive the
/// pane's shell.
pub(crate) fn editor_command(path: &std::path::Path, editor: &str) -> String {
    let quoted = path.display().to_string().replace('\'', "'\\''");
    format!("{editor} '{quoted}'")
}

/// The `e` tail for list mode, on the popup-op worker: open a new
/// foreground tmux window in the list file's directory and type the
/// editor command into it (literal send-keys, then Enter — the same
/// two-call pattern the resume launch uses). Returns the chyron text
/// on success. The sidebar keeps running either way; when the editor
/// saves, the refresh tick reloads the file.
pub(crate) fn open_editor_window(
    session: &str,
    path: &std::path::Path,
    editor: &str,
) -> Result<String, String> {
    let cwd = path
        .parent()
        .ok_or_else(|| "todo: list file has no directory".to_string())?;
    let (pane_id, _window_id) =
        crate::tmux::new_window(session, &cwd.display().to_string(), "todos")
            .map_err(|e| format!("tmux: {e}"))?;
    crate::tmux::send_command(&pane_id, &editor_command(path, editor))
        .map_err(|e| format!("tmux: {e}"))?;
    Ok(format!("editing {} in {editor}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::PopupState;
    use crate::state::chyron::ChyronKind;

    fn item(text: &str, done: bool) -> TodoItem {
        TodoItem {
            text: text.into(),
            done,
        }
    }

    fn state_with(items: Vec<TodoItem>) -> AppState {
        let mut state = AppState::new("%99".into());
        state.todos.set_items(items);
        state.todos.visible = true;
        state.focus_state.focus = Focus::Todos;
        state
    }

    /// Flatten the file's lists to its items, for tests that assert on
    /// what the on-disk file holds.
    fn file_items(path: &std::path::Path) -> Vec<TodoItem> {
        crate::todo::load_in(path)
            .unwrap()
            .into_iter()
            .flat_map(|list| list.items)
            .collect()
    }

    #[test]
    fn panel_starts_hidden() {
        let state = AppState::new("%99".into());
        assert!(!state.todos.visible);
        assert!(!state.global.todo_visible);
        assert!(state.todos.items().is_empty());
        assert!(state.todos.dir.is_none());
    }

    #[test]
    fn opening_the_panel_shares_visibility_by_default() {
        let mut state = AppState::new("%99".into());
        state.toggle_todo_panel();
        assert!(state.todos.visible);
        assert!(
            state.global.todo_visible,
            "the default global scope publishes the open state"
        );

        state.toggle_todo_panel();
        assert!(!state.todos.visible);
        assert!(!state.global.todo_visible);
    }

    #[test]
    fn local_scope_keeps_visibility_per_instance() {
        let mut state = AppState::new("%99".into());
        state.global.todo_scope = TodoScope::Local;

        state.toggle_todo_panel();
        assert!(state.todos.visible);
        assert!(
            !state.global.todo_visible,
            "a local panel must not touch the shared flag"
        );
    }

    #[test]
    fn sync_adopts_a_shared_open_and_releases_focus_on_close() {
        let mut state = AppState::new("%99".into());

        state.global.todo_visible = true;
        state.sync_todo_visibility();
        assert!(state.todos.visible);
        assert_eq!(
            state.focus_state.focus,
            Focus::Panes,
            "another sidebar opening the panel must not steal focus"
        );

        state.focus_state.focus = Focus::Todos;
        state.todos.adding = Some("draft".into());
        state.global.todo_visible = false;
        state.sync_todo_visibility();
        assert!(!state.todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Panes);
        assert!(state.todos.adding.is_none());
    }

    #[test]
    fn local_scope_ignores_the_shared_visibility_flag() {
        let mut state = AppState::new("%99".into());
        state.global.todo_scope = TodoScope::Local;
        state.global.todo_visible = true;

        state.sync_todo_visibility();
        assert!(!state.todos.visible);
    }

    #[test]
    fn t_shows_and_hides_the_panel_with_focus() {
        let mut state = AppState::new("%99".into());
        state.toggle_todo_panel();
        assert!(state.todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Todos);

        state.toggle_todo_panel();
        assert!(!state.todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Panes);
    }

    #[test]
    fn t_focuses_a_visible_panel_instead_of_closing_it() {
        let mut state = state_with(vec![item("a", false)]);
        state.todos.visible = false;
        state.focus_state.focus = Focus::Panes;

        // Hidden → open + focus.
        state.toggle_todo_panel();
        assert!(state.todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Todos);

        // Visible but unfocused → focus, do not close.
        state.focus_state.focus = Focus::Panes;
        state.toggle_todo_panel();
        assert!(state.todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Todos);

        // Focused → close + return focus to the list.
        state.toggle_todo_panel();
        assert!(!state.todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Panes);
    }

    #[test]
    fn visible_indices_lists_open_items_before_completed() {
        let state = state_with(vec![item("a", false), item("b", true), item("c", false)]);
        assert_eq!(
            state.todos.visible_indices(false),
            vec![0, 2, 1],
            "expanded: open block first, then the completed block, each in items order"
        );
        assert_eq!(
            state.todos.visible_indices(true),
            vec![0, 2],
            "collapsed: only the open block"
        );
    }

    #[test]
    fn h_collapses_and_expands_the_completed_section() {
        let mut state = state_with(vec![item("a", false), item("b", true)]);
        state.global.todo_hide_completed = false;
        assert_eq!(
            state
                .todos
                .visible_indices(state.global.todo_hide_completed),
            vec![0, 1]
        );

        state.toggle_todo_hide_completed();

        assert!(state.global.todo_hide_completed, "the shared flag flips");
        assert_eq!(
            state
                .todos
                .visible_indices(state.global.todo_hide_completed),
            vec![0],
            "collapsed: only the open block is visible"
        );

        state.toggle_todo_hide_completed();
        assert!(!state.global.todo_hide_completed);
        assert_eq!(
            state
                .todos
                .visible_indices(state.global.todo_hide_completed),
            vec![0, 1]
        );
    }

    #[test]
    fn navigation_reaches_completed_items_when_expanded() {
        let mut state = state_with(vec![item("a", false), item("b", true)]);
        state.global.todo_hide_completed = false;
        state.todos.selected = 0;

        assert!(state.move_todo_selection(1));
        assert_eq!(
            state.todos.selected, 1,
            "j/k walks into the completed block"
        );
        assert!(!state.move_todo_selection(1), "clamped at the end");
    }

    #[test]
    fn unchecking_a_completed_item_keeps_selection_on_it() {
        let mut state = state_with(vec![item("a", false), item("b", true), item("c", true)]);
        state.global.todo_hide_completed = false; // section expanded
        state.todos.selected = 1;

        state.toggle_todo_selected();

        assert!(!state.todos.items()[1].done);
        assert_eq!(
            state.todos.selected, 1,
            "the item stays selected, now inside the open block"
        );
        assert_eq!(
            state.todos.visible_indices(false),
            vec![0, 1, 2],
            "display order is derived: open block first, in items order"
        );
    }

    #[test]
    fn toggling_a_visible_item_persists_and_moves_selection() {
        let mut state = state_with(vec![item("a", false), item("b", false)]);
        state.global.todo_hide_completed = true;

        state.toggle_todo_selected();
        assert!(state.todos.items()[0].done);
        assert_eq!(
            state.todos.selected, 1,
            "selection moves to the next open item"
        );
    }

    #[test]
    fn hide_completed_clamps_selection_to_a_visible_item() {
        let mut state = state_with(vec![item("a", false), item("b", true)]);
        state.todos.selected = 1;
        state.global.todo_hide_completed = false;

        state.toggle_todo_hide_completed();

        assert!(state.global.todo_hide_completed);
        assert_eq!(state.todos.selected, 0);
    }

    #[test]
    fn commit_refuses_when_the_item_changed_under_the_edit() {
        // Audit 2026-11-19 B3: an external reload shifted the list while
        // an edit was open; committing must not overwrite whatever moved
        // into the edit's index.
        let mut state = state_with(vec![item("one", false), item("two", false)]);
        state.todos.editing = Some(TodoEdit {
            index: 1,
            input: "two rewritten".into(),
            cursor: 13,
            original_text: "two".into(),
        });
        state.todos.lists[0].items[1].text = "three".into();

        state.commit_todo_edit();

        assert_eq!(state.todos.items()[1].text, "three");
        assert!(state.todos.editing.is_none());
        assert!(state.chyron.current.is_some(), "the refusal is surfaced");
    }

    #[test]
    fn commit_writes_when_the_item_still_holds_its_original_text() {
        let mut state = state_with(vec![item("one", false), item("two", false)]);
        state.todos.editing = Some(TodoEdit {
            index: 1,
            input: "two rewritten".into(),
            cursor: 13,
            original_text: "two".into(),
        });

        state.commit_todo_edit();

        assert_eq!(state.todos.items()[1].text, "two rewritten");
        assert!(state.chyron.current.is_none());
    }

    #[test]
    fn reanchor_follows_the_edited_item_after_an_external_shift() {
        let mut state = state_with(vec![item("a", false), item("b", false), item("c", false)]);
        state.todos.editing = Some(TodoEdit {
            index: 2,
            input: "c draft".into(),
            cursor: 7,
            original_text: "c".into(),
        });
        // Another instance deleted "b"; "c" moved up one row.
        state.todos.lists[0].items.remove(1);

        state.todos.reanchor_edit();

        assert_eq!(state.todos.editing.as_ref().unwrap().index, 1);
        assert_eq!(state.todos.editing.as_ref().unwrap().input, "c draft");
    }

    #[test]
    fn reanchor_keeps_an_edit_whose_anchor_is_unchanged() {
        // Duplicates existed before the reload and the edit's row still
        // holds its original text: the index is authoritative, no scan.
        let mut state = state_with(vec![item("dup", false), item("dup", false)]);
        state.todos.editing = Some(TodoEdit {
            index: 1,
            input: "dup draft".into(),
            cursor: 9,
            original_text: "dup".into(),
        });

        state.todos.reanchor_edit();

        assert_eq!(state.todos.editing.as_ref().unwrap().index, 1);
    }

    #[test]
    fn reanchor_drops_an_orphaned_or_ambiguous_edit() {
        // Zero matches: the edited item is no longer in the list.
        let mut state = state_with(vec![item("a", false), item("b", false)]);
        state.todos.editing = Some(TodoEdit {
            index: 1,
            input: "b draft".into(),
            cursor: 8,
            original_text: "gone".into(),
        });
        state.todos.reanchor_edit();
        assert!(state.todos.editing.is_none());

        // Several matches: committing could land on either row.
        let mut state = state_with(vec![
            item("x", false),
            item("dup", false),
            item("dup", false),
        ]);
        state.todos.editing = Some(TodoEdit {
            index: 0,
            input: "dup draft".into(),
            cursor: 9,
            original_text: "dup".into(),
        });
        state.todos.reanchor_edit();
        assert!(state.todos.editing.is_none());
    }

    #[test]
    fn add_appends_and_selects_the_new_item() {
        let mut state = state_with(vec![item("a", false)]);
        state.begin_todo_add();
        for c in "new task".chars() {
            state.todo_input_push_char(c);
        }
        state.commit_todo_add();

        assert_eq!(state.todos.items().len(), 2);
        assert_eq!(state.todos.items()[1].text, "new task");
        assert_eq!(state.todos.selected, 1);
        assert_eq!(
            state.todos.adding.as_deref(),
            Some(""),
            "the input stays open for the next item"
        );
    }

    #[test]
    fn enter_starts_a_fresh_line_for_rapid_entry() {
        let mut state = state_with(vec![]);
        state.begin_todo_add();

        for c in "first".chars() {
            state.todo_input_push_char(c);
        }
        state.commit_todo_add();
        for c in "second".chars() {
            state.todo_input_push_char(c);
        }
        state.commit_todo_add();

        assert_eq!(state.todos.items().len(), 2);
        assert_eq!(state.todos.items()[0].text, "first");
        assert_eq!(state.todos.items()[1].text, "second");
        assert_eq!(state.todos.selected, 1);
        assert_eq!(state.todos.adding.as_deref(), Some(""));

        // Esc ends the streak without adding the empty line.
        state.todo_escape();
        assert!(state.todos.adding.is_none());
        assert_eq!(state.todos.items().len(), 2);
    }

    #[test]
    fn blank_add_finishes_insert_mode() {
        let mut state = state_with(vec![]);
        state.begin_todo_add();
        state.todo_input_push_char(' ');
        state.commit_todo_add();
        assert!(state.todos.items().is_empty());
        assert_eq!(
            state.todos.adding, None,
            "Enter on an empty line ends the streak, like Google's empty Return"
        );
    }

    #[test]
    fn enter_edits_the_selected_task_or_starts_a_new_one() {
        // With a selection, Enter opens the editor on that item.
        let mut state = state_with(vec![item("a", false)]);
        state.todo_enter();
        assert_eq!(state.todos.editing.as_ref().unwrap().index, 0);

        // With no items, Enter starts a new task instead.
        let mut empty = state_with(vec![]);
        empty.todo_enter();
        assert!(empty.todos.editing.is_none());
        assert_eq!(empty.todos.adding.as_deref(), Some(""));
    }

    #[test]
    fn enter_while_editing_saves_and_opens_the_next_task() {
        let mut state = state_with(vec![item("old", false)]);
        state.todos.selected = 0;
        state.begin_todo_edit();
        state.todo_input_clear();
        for c in "renamed".chars() {
            state.todo_input_push_char(c);
        }

        state.commit_todo_edit_and_next();

        assert_eq!(state.todos.items()[0].text, "renamed", "the edit saved");
        assert!(state.todos.editing.is_none());
        assert_eq!(
            state.todos.adding.as_deref(),
            Some(""),
            "insert mode opens for the next task"
        );
        assert_eq!(state.focus_state.focus, Focus::Todos);

        // The next Enter adds the task and keeps the streak going.
        for c in "next".chars() {
            state.todo_input_push_char(c);
        }
        state.commit_todo_add();
        assert_eq!(state.todos.items().len(), 2);
        assert_eq!(state.todos.items()[1].text, "next");
        assert_eq!(state.todos.adding.as_deref(), Some(""));

        // Enter on the empty buffer finishes the streak.
        state.commit_todo_add();
        assert_eq!(state.todos.adding, None);
    }

    #[test]
    fn edit_prefills_and_saves_the_new_text() {
        let mut state = state_with(vec![item("old", false)]);
        state.todos.selected = 0;

        state.begin_todo_edit();
        assert_eq!(state.todos.editing.as_ref().unwrap().input, "old");
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 3);

        state.todo_input_clear();
        for c in "new text".chars() {
            state.todo_input_push_char(c);
        }
        state.commit_todo_edit();

        assert_eq!(state.todos.items()[0].text, "new text");
        assert!(state.todos.editing.is_none());
    }

    #[test]
    fn edit_inserts_at_the_cursor_and_tracks_it() {
        let mut state = state_with(vec![item("ab", false)]);
        state.todos.selected = 0;

        state.begin_todo_edit();
        state.todo_input_cursor_move(-1);
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 1);

        state.todo_input_push_char('X');
        assert_eq!(state.todos.editing.as_ref().unwrap().input, "aXb");
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 2);

        state.todo_input_pop_char();
        assert_eq!(state.todos.editing.as_ref().unwrap().input, "ab");
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 1);
    }

    #[test]
    fn delete_removes_the_char_under_the_cursor() {
        let mut state = state_with(vec![item("abc", false)]);
        state.todos.selected = 0;

        state.begin_todo_edit();
        state.todo_input_cursor_home();
        state.todo_input_delete_char();

        assert_eq!(state.todos.editing.as_ref().unwrap().input, "bc");
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 0);
    }

    #[test]
    fn edit_cursor_stays_clamped_to_the_buffer() {
        let mut state = state_with(vec![item("ab", false)]);
        state.todos.selected = 0;

        state.begin_todo_edit();
        state.todo_input_cursor_move(-10);
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 0);
        state.todo_input_cursor_move(10);
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 2);
        state.todo_input_cursor_home();
        state.todo_input_cursor_end();
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 2);
    }

    #[test]
    fn ctrl_left_walks_to_the_start_of_the_previous_word() {
        let mut state = state_with(vec![item("one two  three", false)]);
        state.todos.selected = 0;

        state.begin_todo_edit();
        // From the end: "three" starts at 9, the previous word at 4.
        state.todo_input_cursor_word_left();
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 9);
        state.todo_input_cursor_word_left();
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 4);
        state.todo_input_cursor_word_left();
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 0);
        // Stays clamped at the buffer start.
        state.todo_input_cursor_word_left();
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 0);
    }

    #[test]
    fn ctrl_right_walks_past_the_end_of_the_next_word() {
        let mut state = state_with(vec![item("one two  three", false)]);
        state.todos.selected = 0;

        state.begin_todo_edit();
        state.todo_input_cursor_home();
        state.todo_input_cursor_word_right();
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 3);
        state.todo_input_cursor_word_right();
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 7);
        state.todo_input_cursor_word_right();
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 14);
        // Stays clamped at the buffer end.
        state.todo_input_cursor_word_right();
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 14);
    }

    #[test]
    fn ctrl_w_deletes_the_word_before_the_cursor_mid_text() {
        let mut state = state_with(vec![item("write docs now", false)]);
        state.todos.selected = 0;

        state.begin_todo_edit();
        // Cursor lands after "now"; step back to the end of "docs".
        state.todo_input_cursor_move(-4);
        state.todo_input_pop_word();

        assert_eq!(state.todos.editing.as_ref().unwrap().input, "write  now");
        assert_eq!(state.todos.editing.as_ref().unwrap().cursor, 6);
    }

    #[test]
    fn ctrl_w_tolerates_a_cursor_beyond_the_buffer() {
        // Audit 2026-11-19 B5: the drain range end used the unclamped
        // cursor — a cursor past the buffer length (the stale-buffer
        // class: an external reload landing under an open edit) panicked
        // instead of restoring the invariant.
        let mut state = state_with(vec![item("one two", false)]);
        state.todos.selected = 0;
        state.begin_todo_edit();
        if let Some(edit) = state.todos.editing.as_mut() {
            edit.cursor = 20; // beyond "one two"
        }
        state.todo_input_pop_word();
        let edit = state.todos.editing.as_ref().unwrap();
        assert_eq!(edit.input, "one ");
        assert!(edit.cursor <= edit.input.chars().count());
    }

    #[test]
    fn backspace_on_the_empty_new_task_line_returns_to_the_previous_task() {
        let mut state = state_with(vec![item("alpha", false), item("beta", false)]);
        state.todos.selected = 0;

        state.begin_todo_add();
        state.todo_input_push_char('g');
        state.todo_input_push_char('a');
        state.todo_input_backspace();
        assert_eq!(
            state.todos.adding.as_deref(),
            Some("g"),
            "a non-empty buffer pops the ordinary way"
        );

        state.commit_todo_add(); // Enter: commits "g", leaves a fresh line
        assert_eq!(state.todos.adding.as_deref(), Some(""));

        state.todo_input_backspace();

        assert!(state.todos.adding.is_none(), "the add line closed");
        let edit = state.todos.editing.as_ref().unwrap();
        assert_eq!(edit.index, 2, "the previous task reopened");
        assert_eq!(edit.input, "g");
        assert_eq!(edit.cursor, 1, "the caret sits at the end of the text");
    }

    #[test]
    fn backspacing_through_the_whole_draft_lands_on_the_previous_task() {
        // The draft is erased the way it was typed — from the end, over
        // its spaces — and the backspace that empties it returns the
        // caret to the previous task, insert mode intact.
        let mut state = state_with(vec![item("old task", false)]);

        state.begin_todo_add();
        for ch in "new stuff".chars() {
            state.todo_input_push_char(ch);
        }
        // Nine pops empty the draft; the next backspace returns the caret.
        for _ in 0..10 {
            state.todo_input_backspace();
        }

        assert!(state.todos.adding.is_none(), "the draft line closed");
        let edit = state.todos.editing.as_ref().unwrap();
        assert_eq!(edit.index, 0, "the previous task reopened");
        assert_eq!(edit.input, "old task");
        assert_eq!(edit.cursor, 8, "the caret sits at the end of the text");
    }

    #[test]
    fn backspace_on_a_whitespace_only_add_line_jumps_to_the_previous_task() {
        // A line of spaces reads as empty: the jump fires instead of
        // popping the last space and stalling on an invisible buffer.
        let mut state = state_with(vec![item("old task", false)]);

        state.begin_todo_add();
        state.todo_input_push_char(' ');
        state.todo_input_push_char(' ');
        state.todo_input_backspace();

        assert!(state.todos.adding.is_none());
        let edit = state.todos.editing.as_ref().unwrap();
        assert_eq!(edit.index, 0);
        assert_eq!(edit.input, "old task");
    }

    #[test]
    fn backspace_with_real_content_still_pops_the_ordinary_way() {
        let mut state = state_with(vec![item("old task", false)]);

        state.begin_todo_add();
        state.todo_input_push_char('h');
        state.todo_input_push_char('i');
        state.todo_input_push_char(' ');
        state.todo_input_backspace();

        assert_eq!(
            state.todos.adding.as_deref(),
            Some("hi"),
            "content remains, so the key is an ordinary pop"
        );
        assert!(state.todos.editing.is_none());
    }

    #[test]
    fn backspace_on_an_empty_add_line_skips_completed_items() {
        let mut state = state_with(vec![item("alpha", false), item("old", true)]);

        state.begin_todo_add();
        state.todo_input_backspace();

        let edit = state.todos.editing.as_ref().unwrap();
        assert_eq!(edit.index, 0, "the nearest open item reopened");
        assert_eq!(edit.input, "alpha");
    }

    #[test]
    fn backspace_on_an_empty_add_line_with_no_open_tasks_is_a_no_op() {
        let mut state = state_with(vec![item("old", true)]);

        state.begin_todo_add();
        state.todo_input_backspace();

        assert!(state.todos.adding.is_some(), "nothing to fall back to");
        assert!(state.todos.editing.is_none());
    }

    #[test]
    fn add_line_arrows_move_the_cursor_and_typing_inserts() {
        let mut state = state_with(vec![]);

        state.begin_todo_add();
        for c in "hello".chars() {
            state.todo_input_push_char(c);
        }
        state.todo_input_cursor_move(-2);
        assert_eq!(state.todos.adding_cursor, 3);

        state.todo_input_push_char('X');
        assert_eq!(state.todos.adding.as_deref(), Some("helXlo"));
        assert_eq!(
            state.todos.adding_cursor, 4,
            "the cursor rides past the insert"
        );

        // Clamped at both ends of the buffer.
        state.todo_input_cursor_move(-10);
        assert_eq!(state.todos.adding_cursor, 0);
        state.todo_input_cursor_move(10);
        assert_eq!(state.todos.adding_cursor, 6);
    }

    #[test]
    fn add_line_backspace_and_delete_cut_around_the_cursor() {
        let mut state = state_with(vec![]);

        state.begin_todo_add();
        for c in "hello".chars() {
            state.todo_input_push_char(c);
        }
        state.todo_input_cursor_move(-2); // between "hel" and "lo"
        state.todo_input_pop_char();
        assert_eq!(state.todos.adding.as_deref(), Some("helo"));
        assert_eq!(state.todos.adding_cursor, 2);

        state.todo_input_delete_char();
        assert_eq!(state.todos.adding.as_deref(), Some("heo"));
        assert_eq!(
            state.todos.adding_cursor, 2,
            "Delete keeps the caret in place"
        );
    }

    #[test]
    fn add_line_home_end_and_word_walks_match_the_editor() {
        let mut state = state_with(vec![]);

        state.begin_todo_add();
        for c in "one two three".chars() {
            state.todo_input_push_char(c);
        }
        state.todo_input_cursor_home();
        assert_eq!(state.todos.adding_cursor, 0);
        state.todo_input_cursor_word_right();
        assert_eq!(state.todos.adding_cursor, 3, "past the end of \"one\"");
        state.todo_input_cursor_end();
        assert_eq!(state.todos.adding_cursor, 13);
        state.todo_input_cursor_word_left();
        assert_eq!(state.todos.adding_cursor, 8, "the start of \"three\"");
    }

    #[test]
    fn add_line_ctrl_w_deletes_the_word_before_the_cursor_mid_text() {
        let mut state = state_with(vec![]);

        state.begin_todo_add();
        for c in "write docs now".chars() {
            state.todo_input_push_char(c);
        }
        state.todo_input_cursor_move(-4); // after "docs"
        state.todo_input_pop_word();

        assert_eq!(state.todos.adding.as_deref(), Some("write  now"));
        assert_eq!(state.todos.adding_cursor, 6);
    }

    #[test]
    fn empty_edit_keeps_the_original_text() {
        let mut state = state_with(vec![item("keep me", false)]);
        state.todos.selected = 0;

        state.begin_todo_edit();
        state.todo_input_clear();
        state.commit_todo_edit();

        assert_eq!(state.todos.items()[0].text, "keep me");
        assert!(state.todos.editing.is_none());
    }

    #[test]
    fn editing_a_done_item_is_a_no_op() {
        let mut state = state_with(vec![item("a", false), item("b", true)]);
        state.global.todo_hide_completed = false;
        state.todos.selected = 1; // the done item

        state.begin_todo_edit();

        assert!(
            state.todos.editing.is_none(),
            "the editor never opens on struck-through text"
        );
        assert_eq!(state.todos.items()[1].text, "b");
        assert!(state.todos.items()[1].done);
    }

    #[test]
    fn escape_keeps_the_edit_like_vim_insert_mode() {
        let mut state = state_with(vec![item("original", false)]);
        state.todos.selected = 0;

        state.begin_todo_edit();
        state.todo_input_push_char('!');
        state.todo_escape();

        assert!(state.todos.editing.is_none());
        assert_eq!(
            state.todos.items()[0].text,
            "original!",
            "Esc saves the edit instead of discarding it"
        );
        assert_eq!(state.focus_state.focus, Focus::Todos);
    }

    #[test]
    fn escape_on_the_add_line_commits_and_closes_insert_mode() {
        let mut state = state_with(vec![item("existing", false)]);

        state.begin_todo_add();
        state.todo_input_push_char('n');
        state.todo_input_push_char('e');
        state.todo_input_push_char('w');
        state.todo_escape();

        assert!(state.todos.adding.is_none());
        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["existing", "new"],
            "the buffered text stays"
        );
    }

    #[test]
    fn escape_on_an_empty_add_line_just_closes() {
        let mut state = state_with(vec![item("existing", false)]);

        state.begin_todo_add();
        state.todo_escape();

        assert!(state.todos.adding.is_none());
        assert_eq!(state.todos.items().len(), 1, "nothing was created");
    }

    // ─── new-list line (`l`) ─────────────────────────────────────────

    #[test]
    fn l_opens_the_new_list_line_closing_the_other_inputs() {
        let mut state = state_with(vec![item("a", false)]);
        state.begin_todo_add();
        state.todo_input_push_char('d');

        state.begin_todo_add_list();

        assert!(state.todos.adding.is_none(), "the add draft closes");
        assert!(state.todos.editing.is_none());
        assert_eq!(
            state.todos.adding_list.as_ref().map(|i| i.text.as_str()),
            Some("")
        );
        assert!(!state.todos.adding_list.as_ref().unwrap().rename);

        for c in "Work".chars() {
            state.todo_input_push_char(c);
        }
        assert_eq!(
            state.todos.adding_list.as_ref().map(|i| i.text.as_str()),
            Some("Work")
        );
    }

    #[test]
    fn begin_todo_edit_closes_the_new_list_line() {
        let mut state = state_with(vec![item("a", false)]);
        state.begin_todo_add_list();

        state.begin_todo_edit();

        assert!(state.todos.adding_list.is_none());
        assert!(state.todos.editing.is_some());
    }

    #[test]
    fn enter_on_the_new_list_line_creates_the_list_and_opens_the_add_line() {
        let mut state = state_with(vec![item("a", false)]);
        state.begin_todo_add_list();
        for c in "Work".chars() {
            state.todo_input_push_char(c);
        }

        state.commit_todo_add_list();

        assert!(state.todos.adding_list.is_none());
        assert_eq!(state.todos.active_name(), "Work");
        assert_eq!(state.todos.items().len(), 0, "the new list starts empty");
        assert_eq!(state.todos.selected, 0);
        assert_eq!(
            state.todos.adding.as_deref(),
            Some(""),
            "a fresh add line waits for the new list's first task"
        );

        // The previous list kept its item and Tab cycles back onto it.
        assert!(state.cycle_todo_list(1));
        assert_eq!(state.todos.active_name(), "default");
        assert_eq!(state.todos.items()[0].text, "a");
    }

    #[test]
    fn escape_on_the_new_list_line_commits_the_name_without_the_add_line() {
        let mut state = state_with(vec![item("a", false)]);
        state.begin_todo_add_list();
        state.todo_input_push_char('W');

        state.todo_escape();

        assert!(state.todos.adding_list.is_none());
        assert!(
            state.todos.adding.is_none(),
            "Esc does not open the add line"
        );
        assert_eq!(state.todos.active_name(), "W");
    }

    #[test]
    fn empty_new_list_name_just_closes_the_line() {
        let mut state = state_with(vec![item("a", false)]);
        let before = state.todos.active_name().to_string();

        state.begin_todo_add_list();
        state.todo_input_push_char(' ');
        state.commit_todo_add_list();

        assert!(state.todos.adding_list.is_none());
        assert!(state.todos.adding.is_none());
        assert_eq!(state.todos.active_name(), before, "nothing was created");
        assert!(!state.todos.multiple_lists());
    }

    #[test]
    fn creating_a_list_persists_and_survives_a_rewrite() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));

        state.begin_todo_add_list();
        for c in "Work".chars() {
            state.todo_input_push_char(c);
        }
        state.commit_todo_add_list();

        let lists = crate::todo::load_in(tmp.path()).unwrap();
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].name, "Work");
        assert!(lists[0].named);
        assert!(lists[0].items.is_empty(), "the section is empty");

        // The empty named section survives the next rewrite.
        state.todos.add("first task".into());
        let lists = crate::todo::load_in(tmp.path()).unwrap();
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].name, "Work");
        assert_eq!(lists[0].items.len(), 1);
    }

    #[test]
    fn a_duplicate_name_lands_on_the_created_list() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("todos.txt"), "# Work\n[ ] w\n").unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));

        state.begin_todo_add_list();
        for c in "Work".chars() {
            state.todo_input_push_char(c);
        }
        state.commit_todo_add_list();

        assert_eq!(state.todos.active, 1, "the created section is the last");
        state.todos.add("new one".into());
        let lists = crate::todo::load_in(tmp.path()).unwrap();
        assert_eq!(lists.len(), 2);
        assert!(
            lists[1].items.iter().any(|i| i.text == "new one"),
            "the add landed in the created section"
        );
    }

    #[test]
    fn creating_a_list_drops_the_undo_history() {
        let mut state = state_with(vec![item("a", false)]);
        state.delete_todo_selected(); // stash one undo entry

        state.begin_todo_add_list();
        state.todo_input_push_char('W');
        state.commit_todo_add_list();

        assert!(
            !state.undo_todo_last(),
            "the stashed index belonged to the previous list"
        );
    }

    #[test]
    fn move_item_swaps_with_the_open_neighbor_in_file_order() {
        let mut state = state_with(vec![
            item("a", false),
            item("b", true),
            item("c", false),
            item("d", false),
        ]);
        state.todos.selected = 2; // c

        assert!(state.move_todo_selected(-1));

        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["c", "b", "a", "d"],
            "c swaps with a across the done b; done items stay put"
        );
        assert!(state.todos.items()[1].done);
        assert_eq!(state.todos.selected, 0, "selection follows the moved item");
    }

    #[test]
    fn move_item_is_a_no_op_at_the_open_block_boundaries() {
        let mut state = state_with(vec![item("a", false), item("b", true), item("c", false)]);
        state.global.todo_hide_completed = false;

        state.todos.selected = 0;
        assert!(!state.move_todo_selected(-1), "top of the open block");

        state.todos.selected = 2;
        assert!(!state.move_todo_selected(1), "bottom of the open block");
        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "c"],
            "nothing moved"
        );
        assert_eq!(state.todos.selected, 2);
    }

    #[test]
    fn moving_a_completed_item_is_a_no_op() {
        let mut state = state_with(vec![item("a", false), item("b", true)]);
        state.global.todo_hide_completed = false;
        state.todos.selected = 1;

        assert!(!state.move_todo_selected(1));
        assert!(!state.move_todo_selected(-1));
        assert_eq!(state.todos.selected, 1);
        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
    }

    #[test]
    fn move_item_rejects_bad_indexes_and_empty_lists() {
        let mut todos = TodoState::default();
        assert!(todos.move_item(0, 1).is_none(), "empty list");
        todos.set_items(vec![item("a", false), item("b", true)]);
        assert!(todos.move_item(5, 1).is_none(), "bad index");
        assert!(
            todos.move_item(1, 1).is_none(),
            "completed items never reorder"
        );
    }

    #[test]
    fn move_item_persists_through_update_in() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.add("a".into());
        state.todos.add("b".into());
        state.todos.add("c".into());
        state.todos.toggle(1, false); // b done, now interleaved between a and c
        state.todos.selected = 0;

        assert!(state.move_todo_selected(1));

        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["c", "b", "a"],
            "a moves below c, around the done b"
        );
        assert_eq!(state.todos.selected, 2);
        assert_eq!(
            file_items(tmp.path()),
            state.todos.items(),
            "the on-disk file agrees with memory"
        );
    }

    // ─── cross-list move (`m`) ───────────────────────────────────────

    fn two_list_state() -> AppState {
        let mut state = state_with(vec![item("a", false), item("b", false)]);
        state.todos.lists.push(TodoList {
            name: "Work".into(),
            named: true,
            items: Vec::new(),
        });
        state
    }

    #[test]
    fn move_to_list_appends_to_the_target_and_persists() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.add("a".into());
        state.begin_todo_add_list();
        for c in "Work".chars() {
            state.todo_input_push_char(c);
        }
        state.commit_todo_add_list();
        // active is now Work; Tab back to default to move out of it.
        assert!(state.cycle_todo_list(1));
        assert_eq!(state.todos.active_name(), "default");
        state.todos.selected = 0;

        assert!(state.todos.move_item_to_list(0, "a", 1, false));

        assert_eq!(
            state.todos.items().len(),
            0,
            "the source list gave up its item"
        );
        let lists = crate::todo::load_in(tmp.path()).unwrap();
        assert_eq!(
            lists.len(),
            1,
            "the emptied implicit default group vanishes (no header to keep it)"
        );
        assert_eq!(lists[0].name, "Work");
        assert_eq!(lists[0].items[0].text, "a", "appended at the target's end");
    }

    #[test]
    fn move_to_list_refuses_when_the_item_changed_under_the_picker() {
        let mut state = two_list_state();
        state.open_todo_move_popup();
        // Another instance rewrote the item while the picker was open.
        state.todos.lists[0].items[0].text = "rewritten".to_string();

        state.confirm_todo_move_popup();

        assert!(matches!(state.popup, PopupState::None));
        assert!(
            state.todos.lists[1].items.is_empty(),
            "nothing moved to the target"
        );
        assert!(
            state.todos.items()[0].text == "rewritten",
            "nothing removed"
        );
        assert!(state.chyron.current.is_some(), "the refusal is surfaced");
    }

    #[test]
    fn undo_after_a_move_restores_the_item_into_the_source_list() {
        let mut state = two_list_state();
        state.todos.selected = 0;

        assert!(state.todos.move_item_to_list(0, "a", 1, false));
        assert_eq!(state.todos.items(), vec![item("b", false)]);

        assert!(state.undo_todo_last());
        assert_eq!(
            state.todos.items()[0].text,
            "a",
            "restored at its original index"
        );
        assert_eq!(
            state.todos.lists[1].items.len(),
            0,
            "the copy came back out of the target"
        );
    }

    #[test]
    fn undo_reverses_a_move_that_emptied_the_default_list() {
        // Moving the default list's last item erases its implicit group
        // from the file, which clamps the active list onto the target —
        // the undo must still put the item back into the default group
        // (recreated) and take the copy out of the target, not land it
        // in whichever list happens to be active.
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.add("a".into());
        state.begin_todo_add_list();
        for c in "Work".chars() {
            state.todo_input_push_char(c);
        }
        state.commit_todo_add_list();
        assert!(state.cycle_todo_list(1));
        assert_eq!(state.todos.active_name(), "default");
        state.todos.selected = 0;

        assert!(state.todos.move_item_to_list(0, "a", 1, false));
        // The file drops the emptied implicit group (no header keeps
        // it); memory keeps the empty group until the next load.

        assert!(state.undo_todo_last());

        let lists = crate::todo::load_in(tmp.path()).unwrap();
        assert_eq!(lists.len(), 2, "the default group came back");
        assert_eq!(lists[0].display_name(), "default");
        assert_eq!(lists[0].items, vec![item("a", false)]);
        assert_eq!(lists[1].items.len(), 0, "the copy came back out of Work");
    }

    #[test]
    fn m_opens_the_move_picker_and_enter_moves_the_item() {
        let mut state = two_list_state();
        state.todos.selected = 0;

        state.open_todo_move_popup();
        assert!(state.is_todo_move_popup_open());
        assert_eq!(
            state.todo_move_targets(),
            vec![1],
            "the active list is excluded"
        );

        state.confirm_todo_move_popup();

        assert!(matches!(state.popup, PopupState::None));
        assert_eq!(state.todos.active_name(), "default", "the view stays put");
        assert_eq!(state.todos.items(), vec![item("b", false)]);
        assert_eq!(state.todos.lists[1].items[0].text, "a");
        let message = state
            .chyron
            .current
            .as_ref()
            .expect("the move is announced");
        assert_eq!(message.label, "moved to Work · u to undo");
        assert_eq!(message.kind, ChyronKind::Info);
        assert!(
            message.pane_id.is_empty(),
            "no pane sits behind a todo message"
        );
    }

    #[test]
    fn m_with_a_single_list_flashes_instead_of_opening() {
        let mut state = state_with(vec![item("a", false)]);

        state.open_todo_move_popup();

        assert!(matches!(state.popup, PopupState::None));
        let message = state.chyron.current.as_ref().expect("the refusal shows");
        assert_eq!(message.label, "no other list to move to");
        assert_eq!(message.kind, ChyronKind::Failed);
    }

    #[test]
    fn move_selection_clamps_after_the_item_leaves() {
        let mut state = two_list_state();
        state.todos.selected = 1; // b
        state.global.todo_hide_completed = false;

        assert!(state.todos.move_item_to_list(1, "b", 1, false));

        assert!(
            state.todos.selected < state.todos.items().len(),
            "the selection stays on a visible item"
        );
    }

    // ─── delete list (`d` inside list mode) ──────────────────────────

    #[test]
    fn delete_list_removes_the_section_and_persists() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.add("a".into());
        state.begin_todo_add_list();
        for c in "Work".chars() {
            state.todo_input_push_char(c);
        }
        state.commit_todo_add_list();
        // active is now Work; give it an item so the test proves the
        // items go with the section.
        state.todos.add("w".into());

        assert!(state.todos.delete_list(false));

        assert_eq!(state.todos.active_name(), "default", "the index clamps");
        assert_eq!(state.todos.items(), vec![item("a", false)]);
        let lists = crate::todo::load_in(tmp.path()).unwrap();
        assert_eq!(lists.len(), 1, "the section left the file");
        assert_eq!(lists[0].items, vec![item("a", false)]);
    }

    #[test]
    fn delete_list_refuses_when_the_slot_changed_elsewhere() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("todos.txt"), "# Work\n[ ] w\n").unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        // Another instance renamed the section out from under us.
        state.todos.lists[0].name = "Elsewhere".to_string();
        state.todos.lists[0].named = true;

        assert!(!state.todos.delete_list(false));

        let lists = crate::todo::load_in(tmp.path()).unwrap();
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].name, "Work", "the file is untouched");
    }

    #[test]
    fn delete_list_replaces_item_undo_with_list_undo() {
        let mut state = state_with(vec![item("a", false), item("b", false)]);
        state.delete_todo_selected(); // stash item-level undo for "a"

        assert!(state.todos.delete_list(false));
        assert!(state.todos.lists.is_empty());

        // First undo brings the deleted list back (with "b", not the
        // old item-level "a" entry that was cleared on list delete).
        assert!(state.undo_todo_last());
        assert_eq!(state.todos.lists.len(), 1);
        assert_eq!(state.todos.items(), vec![item("b", false)]);
        assert!(
            !state.undo_todo_last(),
            "older item-level undo entries were dropped when the list was deleted"
        );
    }

    #[test]
    fn delete_list_undo_restores_persisted_list_at_its_slot() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("todos.txt"),
            "# Work\n[ ] w1\n[✓] w2\n# Home\n[ ] h1\n",
        )
        .unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        // Delete Work (index 0); Home slides into slot 0.
        assert!(state.todos.delete_list(false));
        assert_eq!(state.todos.active_name(), "Home");

        assert!(state.undo_todo_last());
        assert_eq!(state.todos.active, 0);
        assert_eq!(state.todos.active_name(), "Work");
        assert_eq!(
            state.todos.items(),
            vec![item("w1", false), item("w2", true)]
        );
        let lists = crate::todo::load_in(tmp.path()).unwrap();
        assert_eq!(lists.len(), 2);
        assert_eq!(lists[0].name, "Work");
        assert_eq!(lists[1].name, "Home");
    }

    #[test]
    fn delete_list_of_the_last_list_leaves_an_empty_panel() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("todos.txt"), "# Work\n[ ] w\n").unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));

        assert!(state.todos.delete_list(false));

        assert!(state.todos.lists.is_empty());
        let lists = crate::todo::load_in(tmp.path()).unwrap();
        assert!(lists.is_empty(), "the file emptied too");

        // The next add lands in a fresh implicit default group.
        state.todos.add("x".into());
        assert_eq!(state.todos.active_name(), "default");
        let lists = crate::todo::load_in(tmp.path()).unwrap();
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].items, vec![item("x", false)]);
    }

    #[test]
    fn delete_todo_list_on_an_empty_panel_surfaces_the_refusal() {
        let mut state = AppState::new("%99".into());

        state.delete_todo_list();

        let message = state.chyron.current.as_ref().expect("the refusal shows");
        assert_eq!(message.label, "todo: no list to delete");
    }

    #[test]
    fn delete_todo_list_announces_the_removed_list() {
        let mut state = two_list_state();

        state.delete_todo_list();

        assert_eq!(state.todos.lists.len(), 1);
        let message = state
            .chyron
            .current
            .as_ref()
            .expect("the deletion is announced");
        assert_eq!(message.label, "deleted list default — u to undo");
        assert!(
            message.pane_id.is_empty(),
            "no pane sits behind a todo message"
        );
    }

    #[test]
    fn editor_command_quotes_the_path_for_the_shell() {
        let cmd = editor_command(
            std::path::Path::new("/home/greg/My Lists/todos.txt"),
            "code -w",
        );
        assert_eq!(cmd, "code -w '/home/greg/My Lists/todos.txt'");

        // The path's own single quotes close, escape, and reopen.
        let cmd = editor_command(std::path::Path::new("/tmp/o'brien/todos.txt"), "vim");
        assert_eq!(cmd, "vim '/tmp/o'\\''brien/todos.txt'");
    }

    #[test]
    fn clear_completed_removes_done_items_and_keeps_open_ones() {
        let mut state = state_with(vec![
            item("a", false),
            item("b", true),
            item("c", false),
            item("d", true),
        ]);
        state.todos.selected = 2;
        state.global.todo_hide_completed = true;

        state.clear_completed_todos();

        assert_eq!(state.todos.items().len(), 2);
        assert_eq!(state.todos.items()[0].text, "a");
        assert_eq!(state.todos.items()[1].text, "c");
        assert_eq!(state.todos.selected, 1);
    }

    #[test]
    fn delete_removes_the_selected_item_and_clamps() {
        let mut state = state_with(vec![item("a", false), item("b", false)]);
        state.todos.selected = 1;
        state.delete_todo_selected();
        assert_eq!(state.todos.items().len(), 1);
        assert_eq!(state.todos.selected, 0);
    }

    #[test]
    fn deleting_a_completed_item_advances_to_the_next_completed() {
        // 2026-11-28 lost-todos report: repeated `x` on the completed
        // block used to fall off its end — the old nearest-at-or-after
        // clamp landed the selection on the last open item once the
        // block ran out, and the next `x` deleted real work.
        let mut state = state_with(vec![
            item("a", false),
            item("b", true),
            item("c", true),
            item("d", true),
        ]);
        state.todos.selected = 1; // b, first completed

        state.delete_todo_selected();
        assert_eq!(state.todos.selected, 1, "c took b's block rank");

        state.delete_todo_selected();
        assert_eq!(state.todos.selected, 1, "d took c's block rank");

        state.delete_todo_selected();
        assert_eq!(
            state.todos.selected, 0,
            "the block is empty; the clamp picks the last open item"
        );
        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a"],
            "the open item was never touched"
        );
    }

    #[test]
    fn deleting_the_last_completed_item_selects_the_previous_completed() {
        let mut state = state_with(vec![item("a", false), item("b", true), item("c", true)]);
        state.todos.selected = 2; // c, the last completed

        state.delete_todo_selected();

        assert_eq!(state.todos.selected, 1, "selection stays in the block");
        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
    }

    #[test]
    fn deleting_a_completed_item_in_an_interleaved_list_stays_in_the_block() {
        // The nearest-at-or-after clamp used to walk straight into the
        // open block whenever the next item in file order was open; the
        // completed-block rank keeps the selection on completed rows.
        let mut state = state_with(vec![
            item("a", false),
            item("b", true),
            item("c", false),
            item("d", true),
        ]);
        state.todos.selected = 1; // b

        state.delete_todo_selected();

        assert_eq!(state.todos.selected, 2, "d — not the open c — is selected");
        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "c", "d"]
        );
    }

    // ─── y (yank to clipboard) ──────────────────────────────────────

    #[test]
    fn yank_on_an_empty_list_is_a_no_op() {
        // No selection → no copy attempt, no feedback. The early return
        // also keeps the test off the real clipboard/tmux path.
        let mut state = state_with(vec![]);
        assert!(!state.yank_todo_selected());
        assert!(
            state.todos.yank_flash.is_none(),
            "nothing copied, nothing lit"
        );
    }

    #[test]
    fn a_successful_yank_stamps_the_row_highlight() {
        let mut state = state_with(vec![]);
        assert!(state.record_todo_yank(2, "resume claude", true));
        assert_eq!(
            state
                .todos
                .yank_flash
                .as_ref()
                .map(|(i, t, _)| (*i, t.as_str())),
            Some((2, "resume claude"))
        );
        // The row highlight replaced the banner: the yank sets no chyron
        // message either.
        assert!(state.chyron.current.is_none());
    }

    #[test]
    fn a_failed_yank_sets_no_highlight() {
        // Every clipboard sink failing must stay silent — a lit row for
        // a copy that never landed would be a lie.
        let mut state = state_with(vec![]);
        assert!(!state.record_todo_yank(0, "text", false));
        assert!(state.todos.yank_flash.is_none());
    }

    #[test]
    fn the_yank_highlight_keys_on_index_and_text_and_lapses() {
        // The highlight is a 1 s window keyed by index AND text: an
        // external edit that shifts indices inside the window must not
        // light the wrong row, and a lapsed stamp lights nothing.
        let mut state = state_with(vec![]);
        let lapsed = std::time::Instant::now()
            .checked_sub(TodoState::YANK_FEEDBACK_DURATION)
            .expect("monotonic clock predates the test");
        state.todos.yank_flash = Some((0, "old text".into(), lapsed));
        assert!(!state.todos.yank_flash_active(0, "old text"), "lapsed");
        assert!(!state.todos.yank_flash_showing(), "lapsed");

        state.todos.yank_flash = Some((1, "old text".into(), std::time::Instant::now()));
        assert!(
            !state.todos.yank_flash_active(0, "old text"),
            "index mismatch"
        );
        assert!(
            !state.todos.yank_flash_active(1, "new text"),
            "text mismatch"
        );
        assert!(state.todos.yank_flash_active(1, "old text"));
        assert!(state.todos.yank_flash_showing());
    }

    // ─── r (resume a recognized command) ─────────────────────────────

    #[test]
    fn resume_on_an_empty_list_is_a_no_op() {
        let mut state = state_with(vec![]);
        state.resume_todo_selected();
        assert!(state.chyron.current.is_none(), "no selection, no feedback");
    }

    #[test]
    fn resume_on_an_unrecognized_item_flashes_and_stays_untouched() {
        let mut state = state_with(vec![item("Buy milk", false), item("claude --plan", false)]);
        state.todos.selected = 0;
        state.resume_todo_selected();
        let message = state.chyron.current.as_ref().expect("the refusal shows");
        assert_eq!(message.label, "not a resume command");
        state.chyron.current = None;
        assert_eq!(
            state.todos.items()[0].text,
            "Buy milk",
            "the item is never modified"
        );

        // A wrong id is a non-recognition too — no half-matches.
        state.todos.selected = 1;
        state.resume_todo_selected();
        let message = state.chyron.current.as_ref().expect("the refusal shows");
        assert_eq!(message.label, "not a resume command");
    }

    #[test]
    fn resume_never_edits_the_recognized_item() {
        // The test build has no tmux IPC, so the flow stops at session
        // resolution before dispatching; the contract under test is
        // that the item itself is never touched.
        let mut state = state_with(vec![item(
            "claude --resume f4ac0121-58e7-4d9c-a5c6-e0db65c6c49e",
            false,
        )]);
        state.resume_todo_selected();
        assert!(state.chyron.current.is_some());
        assert_eq!(
            state.todos.items()[0].text,
            "claude --resume f4ac0121-58e7-4d9c-a5c6-e0db65c6c49e"
        );
        assert!(!state.todos.items()[0].done);
    }

    #[test]
    fn a_resume_result_lands_in_the_chyron() {
        let mut state = state_with(vec![item("x", false)]);
        state.apply_popup_op_result(super::PopupOpResult::Resume(Ok(
            "resumed claude f4ac0121".into()
        )));
        let message = state.chyron.current.as_ref().expect("the result shows");
        assert_eq!(message.label, "resumed claude f4ac0121");

        state.apply_popup_op_result(super::PopupOpResult::Resume(Err(
            "no cwd for f4ac0121 — append \"@ /path\" or park the pane".into(),
        )));
        let message = state.chyron.current.as_ref().expect("the failure shows");
        assert!(message.label.contains("no cwd"));
        assert_eq!(message.kind, ChyronKind::Failed);
    }

    #[test]
    fn a_resume_result_never_closes_a_popup() {
        // The spawn modal must survive a resume result landing mid-op.
        let mut state = state_with(vec![]);
        state.popup = crate::state::PopupState::SpawnInput {
            input: "task".into(),
            target_repo: "repo-a".into(),
            target_repo_root: "/tmp/repo-a".into(),
            target_session: "sess-a".into(),
            kind_idx: 1,
            agent_idx: 0,
            field: crate::state::SpawnField::Name,
            with_prompt: false,
            anchor_y: None,
            error: None,
            working: Some("creating worktree…"),
            area: None,
        };
        state.apply_popup_op_result(crate::state::PopupOpResult::Resume(Ok(
            "resumed claude f4ac0121".into(),
        )));
        assert!(state.is_spawn_input_open());
        let message = state.chyron.current.as_ref().expect("the result shows");
        assert_eq!(message.label, "resumed claude f4ac0121");
    }

    #[test]
    fn a_second_resume_press_while_in_flight_is_a_no_op() {
        // Audit 2026-11-25 M-state-2: every press dispatched a fresh
        // background op — a window burst a second later — so repeated
        // presses launched duplicate agent windows. The latch holds
        // until the result clears it: a press while it is armed must
        // neither queue a second op nor flash. (The dispatch arm itself
        // can't run under `cargo test` — session resolution needs real
        // tmux — so the armed side is simulated at the same boundary
        // the event loop sees.)
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut state = state_with(vec![item("claude --resume f4ac0121", false)]);
        state.popup_op_tx = Some(tx);
        state.todos.resume_in_flight = true;

        state.resume_todo_selected();

        assert!(
            state.todos.resume_in_flight,
            "the guard must not clear the latch early"
        );
        assert!(state.chyron.current.is_none(), "the press stays silent");
        assert!(
            _rx.try_recv().is_err(),
            "no second operation may be dispatched"
        );
    }

    #[test]
    fn the_resume_result_clears_the_latch_whatever_the_outcome() {
        let mut state = state_with(vec![item("x", false)]);

        state.todos.resume_in_flight = true;
        state.apply_popup_op_result(super::PopupOpResult::Resume(Ok(
            "resumed claude f4ac0121".into()
        )));
        assert!(!state.todos.resume_in_flight, "success releases the latch");
        let message = state.chyron.current.as_ref().expect("success is announced");
        assert_eq!(message.kind, ChyronKind::Info);
        assert_eq!(message.label, "resumed claude f4ac0121");

        state.todos.resume_in_flight = true;
        state.apply_popup_op_result(super::PopupOpResult::Resume(Err(
            "no cwd for f4ac0121".into()
        )));
        assert!(!state.todos.resume_in_flight, "failure releases the latch");
        let message = state.chyron.current.as_ref().expect("failure is announced");
        assert_eq!(message.kind, ChyronKind::Failed);
        assert_eq!(message.label, "no cwd for f4ac0121");
    }

    #[test]
    fn the_resume_latch_stays_unarmed_when_nothing_dispatches() {
        // No channel (test build): start_background_op reports the
        // no-op, so the latch must stay clear — otherwise `r` would be
        // permanently dead. In the test env the flow stops at session
        // resolution first; what matters is that no path arms the
        // latch without a dispatch behind it.
        let mut state = state_with(vec![item(
            "claude --resume f4ac0121-58e7-4d9c-a5c6-e0db65c6c49e",
            false,
        )]);
        state.resume_todo_selected();
        assert!(!state.todos.resume_in_flight);
        assert!(
            state.chyron.current.is_some(),
            "the failure that blocked the launch is announced"
        );
    }

    // ─── p (spawn seeded with the task) ─────────────────────────────

    fn prompt_test_pane(id: &str) -> crate::tmux::PaneInfo {
        crate::tmux::PaneInfo {
            pane_id: id.into(),
            pane_active: false,
            status: crate::tmux::PaneStatus::Running,
            attention: crate::tmux::PaneAttention::None,
            agent: crate::tmux::AgentType::Claude,
            path: "/tmp/alpha".into(),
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
            tmux_session: "sess".into(),
            window_index: 0,
            window_name: String::new(),
            sidebar_spawned: false,
            bg_shell_cmd: None,
            bg_shell_pid: None,
            pane_title: String::new(),
            flagged: false,
        }
    }

    /// Todo panel focus with the cursor resting on one agent row in the
    /// "alpha" repo — the state `p` resolves its spawn target from.
    fn state_with_repo_selection(items: Vec<TodoItem>) -> AppState {
        let mut state = state_with(items);
        state.repo_groups = vec![crate::group::RepoGroup {
            name: "alpha".into(),
            has_focus: true,
            panes: vec![(
                prompt_test_pane("%1"),
                crate::group::PaneGitInfo {
                    repo_root: Some("/tmp/alpha".into()),
                    ..Default::default()
                },
            )],
        }];
        state.layout.pane_row_targets = vec![crate::state::layout::RowTarget {
            pane_id: "%1".into(),
            is_window: false,
            collapsed_group: None,
        }];
        state.global.selected_pane_row = 0;
        state
    }

    #[test]
    fn prompt_on_an_empty_list_is_a_no_op() {
        let mut state = state_with(vec![]);
        state.spawn_todo_selected();
        assert!(matches!(state.popup, PopupState::None));
        assert!(state.chyron.current.is_none(), "no selection, no feedback");
    }

    #[test]
    fn prompt_opens_the_spawn_modal_seeded_with_the_task_text() {
        let mut state = state_with_repo_selection(vec![item("Fix the login bug", false)]);
        state.todos.selected = 0;
        state.spawn_todo_selected();
        match &state.popup {
            PopupState::SpawnInput {
                input,
                target_repo,
                target_repo_root,
                with_prompt,
                ..
            } => {
                assert_eq!(input, "Fix the login bug");
                assert_eq!(target_repo, "alpha");
                assert_eq!(target_repo_root, "/tmp/alpha");
                assert!(
                    *with_prompt,
                    "confirming must type the text into the agent's input"
                );
            }
            other => panic!("expected SpawnInput, got {other:?}"),
        }
        assert_eq!(
            state.focus_state.focus,
            Focus::Todos,
            "the cursor stays on the todo list; the modal owns keys until closed"
        );
    }

    #[test]
    fn prompt_on_a_hidden_completed_item_is_inert() {
        let mut state = state_with_repo_selection(vec![item("already done", true)]);
        state.todos.selected = 0;
        state.global.todo_hide_completed = true;
        state.spawn_todo_selected();
        assert!(matches!(state.popup, PopupState::None));
    }

    // ─── undo (delete / clear-completed) ────────────────────────────

    #[test]
    fn undo_restores_a_deleted_item_at_its_original_index() {
        let mut state = state_with(vec![item("a", false), item("b", false), item("c", false)]);
        state.todos.selected = 1;

        state.delete_todo_selected();
        assert_eq!(state.todos.items().len(), 2);
        assert!(
            !state.todos.undo_stack.is_empty(),
            "the delete stashes the item"
        );

        state.undo_todo_last();

        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "c"],
            "b is back in its original slot"
        );
        assert!(state.todos.undo_stack.is_empty(), "the stash is consumed");
        assert_eq!(state.todos.selected, 1, "selection lands back on b");
    }

    #[test]
    fn undo_restores_cleared_completed_items_at_their_original_indices() {
        let mut state = state_with(vec![
            item("a", true),
            item("b", false),
            item("c", true),
            item("d", false),
        ]);

        state.clear_completed_todos();
        assert_eq!(state.todos.items().len(), 2);

        state.undo_todo_last();

        assert_eq!(
            state.todos.items().len(),
            4,
            "the file order comes back whole"
        );
        assert!(state.todos.items()[0].done && state.todos.items()[0].text == "a");
        assert!(!state.todos.items()[1].done && state.todos.items()[1].text == "b");
        assert!(state.todos.items()[2].done && state.todos.items()[2].text == "c");
        assert!(!state.todos.items()[3].done && state.todos.items()[3].text == "d");
        assert!(state.todos.undo_stack.is_empty());
    }

    #[test]
    fn undo_restores_deletes_in_lifo_order() {
        // The history keeps every deletion for the lifetime of the
        // process; `u` walks it newest-first (2026-11-28 lost-todos
        // report: the single-slot stash used to make one late `u`
        // permanent).
        let mut state = state_with(vec![item("a", false), item("b", false), item("c", false)]);
        state.todos.selected = 1;
        state.delete_todo_selected(); // b gone
        state.todos.selected = 0;
        state.delete_todo_selected(); // a gone

        assert!(state.undo_todo_last());
        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "c"],
            "the newest deletion comes back first"
        );

        assert!(state.undo_todo_last());
        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "c"],
            "then the older one, each at its slot at removal time"
        );
    }

    #[test]
    fn undo_with_no_pending_stash_is_a_no_op() {
        let mut state = state_with(vec![item("a", false)]);
        assert!(!state.undo_todo_last());
        assert_eq!(state.todos.items().len(), 1);
        assert!(state.todos.undo_stack.is_empty());
    }

    #[test]
    fn the_undo_history_survives_unrelated_mutations() {
        // Toggles and adds between deletions do not invalidate the older
        // entries: LIFO restores compose with them (insert-only, so no
        // item can be lost by a restore).
        let mut state = state_with(vec![item("a", false), item("b", false)]);
        state.todos.selected = 0;
        state.delete_todo_selected(); // stash a
        state.toggle_todo_selected(); // toggle b (no index shift)
        state.begin_todo_add();
        state.todo_input_push_char('x');
        state.commit_todo_add(); // appends x

        assert!(state.undo_todo_last());
        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "x"],
            "a comes back in front of the untouched tail"
        );
    }

    #[test]
    fn delete_sets_no_feedback_message() {
        let mut state = state_with(vec![item("old", false), item("keep", false)]);
        state.todos.selected = 0;

        state.delete_todo_selected();

        assert_eq!(state.todos.items().len(), 1);
        assert!(
            state.chyron.current.is_none(),
            "the list changing is the feedback; no message"
        );
        assert!(
            !state.todos.undo_stack.is_empty(),
            "the undo history still arms"
        );
    }
    #[test]
    fn clear_completed_announces_the_undo_hint_in_the_chyron() {
        let mut state = state_with(vec![item("a", true), item("b", true), item("c", false)]);

        state.clear_completed_todos();

        let message = state.chyron.current.as_ref().expect("the hint shows");
        assert_eq!(message.label, "cleared 2 completed · u to undo");
        assert_eq!(message.kind, ChyronKind::Info);
    }

    #[test]
    fn a_changeless_delete_or_clear_stashes_and_announces_nothing() {
        let mut state = state_with(Vec::new());
        state.delete_todo_selected();
        assert!(state.todos.undo_stack.is_empty());
        assert!(
            state.chyron.current.is_none(),
            "an empty-list delete is a no-op"
        );

        state.todos.set_items(vec![item("open", false)]);
        state.clear_completed_todos();
        assert!(state.todos.undo_stack.is_empty());
        assert!(
            state.chyron.current.is_none(),
            "a no-completed clear is a no-op"
        );
    }

    #[test]
    fn undo_persists_the_restore_through_update_in() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.add("a".into());
        state.todos.add("b".into());
        state.todos.add("c".into());
        state.todos.selected = 1;
        state.delete_todo_selected();
        assert_eq!(file_items(tmp.path()).len(), 2);

        state.undo_todo_last();

        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
        assert_eq!(
            file_items(tmp.path()),
            state.todos.items(),
            "the on-disk file agrees with memory after the restore"
        );
    }

    #[test]
    fn undo_of_cleared_completed_persists_through_update_in() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.add("a".into());
        state.todos.toggle(0, false);
        state.todos.add("b".into());
        state.todos.toggle(1, false);

        state.clear_completed_todos();
        assert!(state.todos.items().is_empty());

        state.undo_todo_last();

        assert_eq!(state.todos.items().len(), 2);
        assert!(state.todos.items()[0].done && state.todos.items()[0].text == "a");
        assert!(state.todos.items()[1].done && state.todos.items()[1].text == "b");
        assert_eq!(file_items(tmp.path()), state.todos.items(),);
    }

    #[test]
    fn undo_after_a_failed_persistence_delete_does_not_duplicate_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.add("a".into());
        state.todos.add("b".into());
        state.todos.add("c".into());
        state.todos.selected = 1;

        // Break writes only: swapping the lock file for a directory makes
        // update_in fail at the lock (O_RDWR on a directory) while the
        // list file — and its stamp — stay readable.
        std::fs::remove_file(tmp.path().join("todos.lock")).unwrap();
        std::fs::create_dir(tmp.path().join("todos.lock")).unwrap();

        state.delete_todo_selected();
        assert_eq!(state.todos.items().len(), 2, "the delete applied in memory");
        assert!(state.todos.error.is_some(), "the save failure is surfaced");

        state.undo_todo_last();

        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "c"],
            "memory is restored"
        );
        assert_eq!(
            file_items(tmp.path()),
            vec![item("a", false), item("b", false), item("c", false)],
            "the file never lost b, so the restore must not write a second copy"
        );
        assert!(
            state.todos.error.is_none(),
            "memory is back in sync with the file, so the error retires"
        );
    }

    #[test]
    fn undo_drops_the_stash_when_the_file_changed_since_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.add("a".into());
        state.todos.add("b".into());
        state.todos.selected = 0;
        state.delete_todo_selected();

        // Another instance edits the list while the undo history is
        // pending; the per-tick refresh picks it up and clears the
        // history.
        crate::todo::update_in(tmp.path(), |lists| {
            if let Some(list) = lists.first_mut() {
                list.items.push(TodoItem {
                    text: "c".into(),
                    done: false,
                });
            }
        })
        .unwrap();
        state
            .todos
            .refresh_if_changed(state.global.todo_hide_completed);

        assert!(!state.undo_todo_last(), "the stale stash is refused");

        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["b", "c"],
            "the external state stands; the deleted item stays gone"
        );
        assert!(state.todos.undo_stack.is_empty());
    }

    #[test]
    fn undo_refuses_an_external_write_without_waiting_for_the_refresh_tick() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.add("a".into());
        state.todos.add("b".into());
        state.todos.selected = 0;
        state.delete_todo_selected();

        // Another instance writes while the per-tick stamp cache is still
        // stale: no refresh_if_changed runs, so the cached stamp still
        // matches the stash — the fresh stat at undo time must catch it.
        crate::todo::update_in(tmp.path(), |lists| {
            if let Some(list) = lists.first_mut() {
                list.items.push(TodoItem {
                    text: "c".into(),
                    done: false,
                });
            }
        })
        .unwrap();

        // The refusal still requests a redraw — the flash error must
        // render immediately, not on the next tick (audit B-58).
        assert!(state.undo_todo_last(), "the restore is refused but redraws");

        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["b"],
            "nothing is resurrected over the newer external state"
        );
        assert_eq!(
            file_items(tmp.path()).len(),
            2,
            "the external write stands untouched"
        );
        assert!(state.todos.undo_stack.is_empty());
    }

    #[test]
    fn navigation_skips_hidden_completed_items() {
        let mut state = state_with(vec![item("a", false), item("b", true), item("c", false)]);
        state.global.todo_hide_completed = true;
        state.todos.selected = 0;

        assert!(state.move_todo_selection(1));
        assert_eq!(state.todos.selected, 2);
        assert!(!state.move_todo_selection(1), "clamped at the end");
    }

    #[test]
    fn hidden_completed_items_are_not_mutated_by_selected_item_keys() {
        // Audit B-20: with hide_completed collapsing the completed
        // block, a selection left pointing at a completed item let
        // x/d delete, Space toggle, y yank, and r launch hidden items
        // on a panel that renders empty.
        let mut state = state_with(vec![item("open task", false), item("done task", true)]);
        state.global.todo_hide_completed = true;
        state.todos.selected = 1; // the completed item — hidden

        assert_eq!(
            state.todos.selected_visible_index(true),
            None,
            "the selection points at a hidden item"
        );

        state.delete_todo_selected();
        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["open task", "done task"],
            "delete must not touch the hidden item"
        );

        state.toggle_todo_selected();
        assert!(
            state.todos.items()[1].done,
            "toggle must not resurrect the hidden item"
        );

        assert!(
            !state.yank_todo_selected(),
            "a hidden item has nothing to copy"
        );
        state.resume_todo_selected();
        assert!(
            !state.todos.resume_in_flight,
            "a hidden item never launches"
        );
        assert!(
            state.todos.error.is_none(),
            "the gated keys stay silent — no failed-launch flash"
        );

        // Enter falls through to the add line instead of opening the
        // hidden item in the editor.
        state.todo_enter();
        assert!(state.todos.editing.is_none(), "no editor on a hidden item");
        assert!(state.todos.adding.is_some(), "Enter opens the add line");
    }

    #[test]
    fn shown_completed_items_still_mutate_when_the_block_is_expanded() {
        // The gate is about visibility, not doneness: with the
        // completed block expanded the same keys act normally.
        let mut state = state_with(vec![item("done task", true)]);
        state.global.todo_hide_completed = false;
        state.todos.selected = 0;
        assert_eq!(state.todos.selected_visible_index(false), Some(0));

        state.toggle_todo_selected();
        assert!(
            !state.todos.items()[0].done,
            "the shown item toggles back open"
        );
        assert_eq!(state.todos.selected_visible_index(false), Some(0));
    }

    #[test]
    fn escape_cancels_add_before_leaving_focus() {
        let mut state = state_with(vec![]);
        state.begin_todo_add();
        state.todo_escape();
        assert!(state.todos.adding.is_none());
        assert_eq!(state.focus_state.focus, Focus::Todos);

        state.todo_escape();
        assert_eq!(state.focus_state.focus, Focus::Panes);
        assert!(state.todos.visible, "panel stays visible after Esc");
    }

    #[test]
    fn ctrl_w_deletes_the_word_before_the_cursor() {
        let mut state = state_with(vec![]);
        state.begin_todo_add();
        for c in "write docs now".chars() {
            state.todo_input_push_char(c);
        }
        state.todo_input_pop_word();
        assert_eq!(state.todos.adding.as_deref(), Some("write docs "));
        state.todo_input_pop_word();
        assert_eq!(state.todos.adding.as_deref(), Some("write "));
    }

    // ─── Lists ─────────────────────────────────────────────────────────

    fn list(name: &str, named: bool, items: Vec<TodoItem>) -> TodoList {
        TodoList {
            name: name.into(),
            named,
            items,
        }
    }

    #[test]
    fn the_unnamed_group_reports_default_and_a_header_reports_its_name() {
        let mut state = state_with(vec![item("naked", false)]);
        state.todos.lists.push(list("Work", true, vec![]));
        assert_eq!(state.todos.active_name(), "default");
        assert_eq!(state.todos.items().len(), 1);

        state.todos.active = 1;
        assert_eq!(state.todos.active_name(), "Work");
        assert!(state.todos.items().is_empty());
    }

    #[test]
    fn counts_are_scoped_to_the_active_list() {
        let mut state = state_with(vec![item("a", false), item("b", true)]);
        state.todos.lists.push(list(
            "Work",
            true,
            vec![item("w", false), item("x", false), item("y", true)],
        ));
        assert_eq!(state.todos.open_count(), 1);
        assert_eq!(state.todos.total_count(), 2);

        state.todos.active = 1;
        assert_eq!(state.todos.open_count(), 2);
        assert_eq!(state.todos.total_count(), 3);
    }

    #[test]
    fn add_lands_in_the_active_list() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("todos.txt"), "[ ] a\n# Work\n[ ] w\n").unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.active = 1;
        state.todos.selected = 0;

        state.todos.add("w2".into());

        assert_eq!(
            std::fs::read_to_string(tmp.path().join("todos.txt")).unwrap(),
            "[ ] a\n# Work\n[ ] w\n[ ] w2\n",
            "the item lands under the active list's header"
        );
        assert_eq!(state.todos.items().len(), 2);
        assert_eq!(state.todos.selected, 1, "the new item is selected");
    }

    #[test]
    fn add_to_a_fresh_file_starts_the_default_list_without_a_header() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));

        state.todos.add("first".into());

        assert_eq!(
            std::fs::read_to_string(tmp.path().join("todos.txt")).unwrap(),
            "[ ] first\n",
            "a headerless file stays headerless"
        );
        assert_eq!(state.todos.active_name(), "default");
    }

    #[test]
    fn mutations_stay_scoped_to_the_active_list() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("todos.txt"),
            "[ ] a\n[ ] b\n# Work\n[ ] w\n",
        )
        .unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.active = 1;

        // Toggle the Work item; the default list's file lines are untouched.
        state.todos.toggle(0, false);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("todos.txt")).unwrap(),
            "[ ] a\n[ ] b\n# Work\n[✓] w\n"
        );

        // Delete it; the header survives with an empty list.
        state.todos.delete(0, false);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("todos.txt")).unwrap(),
            "[ ] a\n[ ] b\n# Work\n"
        );
    }

    #[test]
    fn cycling_wraps_and_clamps_the_selection() {
        let mut state = state_with(vec![item("a", false), item("b", false)]);
        state
            .todos
            .lists
            .push(list("Work", true, vec![item("w", false)]));
        state.todos.selected = 1;

        assert!(state.todos.cycle_list(1, false));
        assert_eq!(state.todos.active, 1);
        assert_eq!(state.todos.active_name(), "Work");
        assert_eq!(state.todos.selected, 0, "clamped onto the new list");

        assert!(state.todos.cycle_list(1, false));
        assert_eq!(state.todos.active, 0, "wraps around to the first list");

        assert!(state.todos.cycle_list(-1, false));
        assert_eq!(state.todos.active, 1, "Shift+Tab cycles backwards");
    }

    #[test]
    fn cycling_is_inert_with_a_single_list() {
        let mut state = state_with(vec![item("a", false)]);
        assert!(!state.todos.cycle_list(1, false));
        assert!(!state.todos.cycle_list(-1, false));
        assert_eq!(state.todos.active, 0);
    }

    #[test]
    fn cycling_clears_the_undo_history() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.add("a".into());
        state.todos.add("b".into());
        state.todos.selected = 1;
        state.delete_todo_selected();
        assert_eq!(state.todos.undo_stack.len(), 1);

        // A second list to cycle to; the stashed index belongs to the
        // old list, so the switch must drop the history.
        crate::todo::update_in(tmp.path(), |lists| {
            lists.push(list("Work", true, vec![item("w", false)]));
        })
        .unwrap();
        state.todos.reload();

        assert!(state.todos.cycle_list(1, false));
        assert!(state.todos.undo_stack.is_empty());
    }

    #[test]
    fn an_external_reload_keeps_the_active_list_by_name() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("todos.txt"), "[ ] a\n# Work\n[ ] w\n").unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.active = 1;

        // Another instance rewrites the file; Work is still there.
        crate::todo::update_in(tmp.path(), |lists| {
            if let Some(list) = lists.first_mut() {
                list.items.push(item("a2", false));
            }
        })
        .unwrap();
        state.todos.refresh_if_changed(false);

        assert_eq!(state.todos.active, 1);
        assert_eq!(state.todos.active_name(), "Work");

        // The list disappears: clamp to the first.
        std::fs::write(tmp.path().join("todos.txt"), "[ ] a\n[ ] a2\n").unwrap();
        state.todos.refresh_if_changed(false);
        assert_eq!(state.todos.active, 0);
        assert_eq!(state.todos.active_name(), "default");
    }

    #[test]
    fn undo_restores_into_the_active_list() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("todos.txt"), "[ ] a\n# Work\n[ ] w\n").unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.active = 1;
        state.todos.selected = 0;

        state.delete_todo_selected();
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("todos.txt")).unwrap(),
            "[ ] a\n# Work\n"
        );

        assert!(state.undo_todo_last());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("todos.txt")).unwrap(),
            "[ ] a\n# Work\n[ ] w\n",
            "the restore lands back under its own header"
        );
    }

    #[test]
    fn the_add_line_commits_into_the_active_list() {
        let mut state = state_with(vec![item("a", false)]);
        state.todos.lists.push(list("Work", true, vec![]));
        state.todos.active = 1;

        state.begin_todo_add();
        for c in "work thing".chars() {
            state.todo_input_push_char(c);
        }
        state.commit_todo_add();

        assert_eq!(state.todos.items()[0].text, "work thing");
        assert_eq!(
            state.todos.lists[0].items.len(),
            1,
            "the default list is untouched"
        );
    }
}
