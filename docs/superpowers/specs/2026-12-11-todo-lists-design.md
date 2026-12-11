# Named todo lists in todos.txt

## Goal

Multiple named lists inside the single `todos.txt`, Google-Tasks style. The
panel title shows the active list: `todos · {name} · {open}/{total}`. Tab /
Shift+Tab cycles lists while the panel is focused. The file stays one
hand-editable plain-text file.

## File format

- A markdown-style ATX header line — one or more `#`, whitespace, a
  non-empty name (`# Work`, `## Groceries`) — starts a new list. Every
  checkbox line after it belongs to that list, until the next header.
- Items before the first header form the implicit list, displayed as
  `default`. Renaming it = putting a header at the top of the file
  (`# Work` first → the panel shows `Work`, never forcing `default`).
- `#` alone, `# ` (empty name), and `#tag` (no whitespace after the
  hashes) remain ignored comment lines, matching markdown and the old
  parser's comment behavior.
- No headers at all → the old single-list file, unchanged format.
- Same-named sections are distinct lists (file structure is preserved
  1:1 on rewrite; no silent merging/reordering).

## Storage (src/todo.rs)

- New `pub struct TodoList { name: String, named: bool, items:
  Vec<TodoItem> }`. `display_name()` returns the header text, or
  `default` (`DEFAULT_LIST_NAME`) for the implicit unnamed group.
- `parse(contents) -> Vec<TodoList>`; the unnamed group appears only
  when it has items. `serialize(&[TodoList])` emits `# name` before
  each named group (empty named lists survive — `l` creates a list as
  an empty named section, so it stays cycleable before its first item
  lands), bare items for
  the unnamed group, canonical `[ ]` / `[✓]` markers otherwise.
  Parse→serialize round-trips headers.
- `load_in` / `update_in` now traffic in `Vec<TodoList>`; flock + atomic
  rename unchanged (the lock already covers the whole file).

## State (src/state/todo.rs)

- `TodoState` gains `lists: Vec<TodoList>` and `active: usize`;
  `items` becomes an accessor over the active list (single source of
  truth — no synced copy to drift). `active_name()` feeds the title.
- Every mutation (`toggle`, `add`, `set_text`, `delete`,
  `clear_completed`, `move_item`, `undo`) operates on the active list
  inside the `update_in` closure, guarded for a concurrent edit that
  removed/reordered lists (same index-drift acceptance as item indices
  today).
- Selection stays a per-instance index into the active list's items;
  `visible_indices` / counts / clamping become list-scoped by reading
  `items()`.
- `cycle_list(delta)`: no-op with fewer than two lists; wraps modulo;
  clears the undo stack (its stashed indices are relative to the old
  list's items); clamps the selection. The AppState wrapper resets the
  panel scroll offset and re-arms follow-selection.
- External reload (`refresh_if_changed`) keeps the active list by name
  when the file still contains it, else clamps. Add/edit input modes
  make Tab inert naturally (they intercept keys before the panel
  match).

## UI

- Title: `─ □ todos · {name} · {open}/{total}`, counts scoped to the
  active list. The `·` separator matches the existing header style.
- Help popup: `Tab / Shift+Tab — Next / previous list` in the todos
  section.

## List creation (added after the first cut)

- `l` under Todos focus opens an inline name line rendered with a `#`
  marker (the same header the file gains). Enter commits:
  `TodoState::create_list` appends a named empty section after the
  file's last list, makes it active, resets the selection, and drops
  the undo history (same rule as a list switch). Enter then opens a
  fresh add line — a new list is made to fill it. Esc commits the
  name without opening the add line; an empty name just closes the
  line.
- The line shares the add line's editing vocabulary (arrows, Home/End,
  Ctrl-a/e, word walks, Ctrl-u/Ctrl-w) and its chrome (wash, block
  cursor, tail-window overflow). `adding_list` is mutually exclusive
  with `adding` and `editing`; every site that gated on "an input is
  open" (undo arm, click focus changes) now consults
  `TodoState::input_open()`.

## List rename (`R`, added after the move picker)

- `R` opens the same `#` line prefilled with the active list's name,
  cursor at the end; Enter (or Esc) commits through
  `TodoState::rename_list`. A rename keeps the section's position,
  items, and count — the write replaces `lists` directly (`adopt`
  would re-anchor by the old name and clamp). The buffer is
  `TodoListInput { text, rename }`; `rename` selects what Enter
  commits.
- Renaming the implicit default group gives it its `#` header, which
  also makes it survive emptying. Renaming to the current name is a
  no-op write. A concurrent edit that moved a different list into the
  active slot (the old name no longer there) refuses with a chyron
  error, like the edit commit.

## Feedback channel (todo actions use the chyron)

- Todo-scoped feedback (move confirm/refusal, clear-completed hint,
  undo-stale, edit refusal, resume results) surfaces as free-text
  chyron messages in the header row — `ChyronKind::Info` (accent
  ramp) or the failed hue for errors. The bottom flash banner paints
  the sidebar's last row, which under TODO focus is the panel's own
  data; the chyron's row is chrome.
- `ChyronEvent` with an empty `pane_id` is the message marker:
  `is_consumed` never consumes it (no pane state behind it),
  `banner` renders the label alone (no glyph, no verb), and the
  chyron-row click finds no pane. `observe_chyron_transitions` always
  lets a pane event displace a message — agent transitions stay the
  chyron's primary purpose. The bottom banner remains for
  spawn/remove feedback, which fires from the agents-panel context.

## Cross-list move (`m`, added after list creation)

- `m` on a selected item opens a picker anchored just above the item
  (`PopupState::TodoMoveList`, one row per other list; repo-popup
  scrolling/click contract; the active list is excluded — the popup's
  bottom edge sits directly above the item's row, read from the live
  row targets so scroll shifts keep it attached, falling back to the
  panel's top edge when the row is not rendered). A single list
  flashes `no other list to move to` instead of opening.
- Enter moves the item to the end of the picked list through
  `TodoState::move_item_to_list`: the closure refuses when the item no
  longer holds the text the picker pinned (`expected_text`, same guard
  as the edit commit). The view stays on the source list; the
  destination is flashed.
- Undo reverses the whole move: `TodoUndo` carries `source` (the
  source list's display name — the move can empty the implicit
  default group, which vanishes from the file and shifts indices) and
  `moved_to` (the target's display name); the restore re-creates the
  vanished default group at the head when needed, inserts the item at
  its original index, and takes the appended copy back out of the
  target (last name/text match).

## CLI (src/cli/todo.rs)

- `todo add` appends to the last list in the file (end of file — the
  old "append" behavior); creates the implicit default list when the
  file is empty.
- `todo list` prints `# name` header lines between globally-numbered
  items, so the structure is visible.
- `todo done|open|rm <n>` keep 1-based numbering across the whole file
  (item n = the n-th checkbox line), matching `todo list` output.

## Docs

README todos section, website keybindings reference, and
docs/state-management.md gain the lists/Tab coverage.

## Out of scope (first cut)

- Rename and delete keys for lists (create lives on `l`; rename stays
  "put a header at the top of the file").
- Per-list remembered selection or scroll position.
- Sharing the active list across sidebar instances (per-instance, like
  `selected` today).
- A CLI flag to target a specific list.

## Differences from implementation

The file format, state shape (`TodoState`), chyron feedback, title
rendering, and CLI behavior all shipped as designed. The key-binding
surface changed during the build (2026-12-11, scheme C from
docs/hotkey-mnemonics.md) and the "out of scope" items partly shipped:

- `l` under Todos focus no longer opens the inline `#` name line
  directly — it enters a transient **list mode** that owns the keyboard
  like a popup. The name line opens with `c` inside the mode.
- Direct `R` (rename) and panel-level `m` (move) were retired; rename is
  `r` and move is `m` inside list mode. `TodoListInput { text, rename }`
  exists as designed.
- The out-of-scope list partly landed anyway: in-mode `r` rename, `d`
  delete (not undoable), and an `e` escape hatch that opens the file
  itself in `$EDITOR` (new tmux window; the refresh tick reloads on
  save) all shipped. Still out of scope: per-list remembered
  selection/scroll, sharing the active list across instances, and a
  CLI list-targeting flag.
- The mode also cycles lists with `j`/`k`/arrows/`Tab`/`Shift+Tab` and
  swallows unbound keys; any click drops it.
