---
title: Keybindings
description: Every shortcut in the sidebar, the worktree spawn modal, and the close-pane modal.
---

## Sidebar

| Key            | Action                                                        |
| -------------- | ------------------------------------------------------------- |
| `prefix + e`   | Toggle sidebar                                                |
| `prefix + E`   | Toggle sidebar in all windows                                 |
| `prefix + M-1` … `prefix + M-5` | Sidebar-aware builtin layouts (even-horizontal, even-vertical, main-horizontal, main-vertical, tiled): the sidebar keeps its edge and width while the real panes get the builtin's geometry. Replaces tmux's stock `select-layout` bindings only where they are still at their defaults; requires tmux 3.8+. Applying one records the window's `@sidebar_layout_base` (for explicit `layouts --restore-base` and the legacy fallback); closing the sidebar preserves the arrangement currently on screen instead of forcing the base back over it. Set `@sidebar_layout_keys off` before loading to keep the stock bindings |
| `j` / `Down` / `Ctrl-n` | Move selection down                                   |
| `k` / `Up` / `Ctrl-p`   | Move selection up                                     |
| `/`            | Search agents by session title, tmux session, agent label, or branch |
| `a`            | Jump to the next row that needs attention                     |
| `g` / `G`      | Jump to the top / bottom of the list                          |
| `[` / `]`      | Jump to the previous / next group header                      |
| `z`            | Collapse / expand the selected group (clicking a group header folds it too) |
| `Z`            | Fold or expand every group in one key: from a fully expanded list it collapses all; with anything folded it expands all |
| `s`            | Toggle repo / tmux-session grouping                           |
| `PageUp` / `PageDown` | Page the agent list by a viewport                      |
| `r`            | Open repo filter popup                                        |
| `Enter` / `l` / `Right` | Jump to the selected pane                            |
| `o`            | Open the fullscreen agent overview grid popup                 |
| `c`            | Toggle compact view (one line per agent)                      |
| `w`            | Toggle listing non-agent panes (long-running tasks); while a TODO panel has focus, toggles task-text wrap instead |
| `t`            | Open the TODO panel; focus it when open, close it when focused |
| `T`            | Open / close the project TODO section (focused project's checklist file); when the focused project has no checklist file it explains instead of opening |
| `f`            | Flag / unflag the selected agent (orange inbox-pin marker)    |
| `n`            | Open the spawn modal for a new agent in this repo / worktree  |
| `x`            | Remove the selected spawn-created pane (confirm dialog; tears down window, worktree, branch) |
| `?`            | Show keyboard reference popup                                 |
| `Esc`          | Return focus or close the popup                               |
| `q`            | Quit the sidebar                                              |

## Search

Press `/` to filter the agent list without collapsing its groups. Matching is
case-insensitive and checks each row's agent session title, tmux session name,
agent label, and git branch. Typing a repo or tmux session name (the group's
own name) keeps the whole group visible; otherwise only rows whose own fields
match are shown. Status counts in a collapsed group's badge follow the active
query.

| Key          | Action                                          |
| ------------ | ----------------------------------------------- |
| `/`          | Open search (reopens with the current query)    |
| Text keys    | Edit the query                                  |
| `↑` / `↓`    | Move the selection through the results          |
| `Ctrl-n` / `Ctrl-p` | Move down / up through the results       |
| `Enter`      | Close the input, keeping the query applied      |
| `Ctrl-u`     | Clear the query                                 |
| `Ctrl-w`     | Delete the word before the cursor               |
| `Esc`        | Clear the query and close                       |

Jumping to a pane clears the query, so leaving the sidebar always returns the
list to its unfiltered state.

## Agent overview grid

Opened with `o` (or the header `☰`) inside the sidebar. From anywhere, set
`@sidebar_overview_key` in `tmux.conf` (before loading the plugin) to bind
it globally, e.g. `set -g @sidebar_overview_key O` gives `prefix + O`.
The underlying command is bindable by hand too:
`tmux-agent-sidebar overview --popup --popup-client "#{client_name}"`.

| Key            | Action                                                        |
| -------------- | ------------------------------------------------------------- |
| `Tab` / `→` / `j` | Select the next cell                                      |
| `BackTab` / `←` / `k` | Select the previous cell                              |
| Mouse click    | Select a cell; click the selected cell again to zoom it       |
| `Enter`        | Zoom the selected cell; while zoomed, step into the real pane |
| `p`            | Drive mode: every key press forwards to that pane's agent — type prompts, run slash commands, paste multi-line blocks (Enter debounced so a paste's line breaks submit as one block). `Ctrl-g` or a click leaves; `Esc` sends an interrupt to the agent |
| `f`            | Close the popup and focus that agent's real pane              |
| `s`            | Toggle cell order: sidebar order (default) / status-first     |
| `q` / `Ctrl-c` | Quit (Esc collapses zoom first)                               |

The selected cell is marked with a thick accent border (double-thick, so it
reads at any palette). Stepping past either end of the grid deselects rather
than wrapping around. The header's `«` collapses the grid to the header line
and `✕` closes the popup — both clickable.

## Quick switcher

A fuzzy finder over live agent panes, opened from anywhere: set
`@sidebar_switch_key` in `tmux.conf` (before loading the plugin), e.g.
`set -g @sidebar_switch_key s` gives `prefix + s`. The underlying command is
bindable by hand too:
`tmux-agent-sidebar switch --popup --popup-client "#{client_name}"` — or run
`tmux-agent-sidebar switch` full-screen from a shell. The list holds agent
panes only — it is an alt-tab between agents, so the sidebar's process
windows do not join it. Each entry is two blocks: the identity line — the
status icon, the agent, the repo/worktree, and the tmux session name
right-aligned in the muted gray the sidebar's window headers wear — and the
message content below it (the last prompt, with the session title standing
in when no prompt was captured), indented under the agent label and
word-wrapped across as many lines as it needs. The window
level is deliberately absent: once the jump lands you see the agent in
place, and a window index is a tmux-internal position, not an identity. A
long prompt reads in full instead of being cut to one line. Status icons flash the same
done/waiting attention colors as the sidebar rows — the frame redraws every
200ms so a finished turn reads as flashing, not static. The pane list itself
still refreshes once a second while open. Typing narrows the list: every
whitespace-separated word you type must appear contiguously (case-insensitively)
in a row's visible fields — agent, repo/worktree, the tmux session name, and
the displayed prompt (or title) — so a query only keeps rows it visibly
matches; the survivors rank by a word-boundary/streak scorer. A left click on
an entry jumps straight to its pane (the sidebar's one-click agent-row
convention), and the wheel steps the selection.

The list leads with the agents that need attention — a finished turn or a
waiting prompt — regardless of recency; when none do, it orders by jump
recency. With an empty query the selection starts on the first entry that is
not the pane you are on, so an attention-needing agent is the next jump when
one exists, and otherwise `<key> <enter> <key> <enter>` bounces between the
two agents you are working in, alt-tab style. Jump history persists across
opens in the `@sidebar_switch_mru` option (recent first, 32 entries); typed
queries rank by relevance instead (attention entries lead only among equal
matches), and clearing the query restores the attention-first default.

The popup size is configurable with `@sidebar_switch_width` /
`@sidebar_switch_height` (tmux popup size strings, default `50%` / `50%`).

| Key                 | Action                                             |
| ------------------- | -------------------------------------------------- |
| type                | Filter the list (case-insensitive substring over agent, repo/worktree, tmux session, and the displayed prompt or title) |
| `↑` / `↓` / `Tab` / `Shift+Tab` / `Ctrl-n` / `Ctrl-p` / `Ctrl-j` / `Ctrl-k` | Move the selection |
| `←` / `→` / `Home` / `End` | Move the cursor within the query           |
| `Enter`             | Close the popup and jump to the selected pane      |
| `Ctrl-u` / `Ctrl-w` | Clear the query / delete the word before cursor    |
| `Esc` / `Ctrl-c`    | Close without jumping                              |

## Repo filter popup

Opened with `r` or by clicking the menu button at the right edge of the
sidebar header (`ⓘ` when something needs attention, `—` otherwise).

| Key           | Action                                 |
| ------------- | -------------------------------------- |
| `j` / `Down` / `Ctrl-n` | Move selection down          |
| `k` / `Up` / `Ctrl-p`   | Move selection up            |
| `Enter`       | Confirm — filter the list to that repo |
| `Esc`         | Cancel                                 |

## Notices

There is no standalone notices popup: notices render as a section at the top
of the repo filter popup, above the repo list. The popup opens with `r` or by
clicking the `ⓘ` menu button in the sidebar header (shown when hooks or
plugin setup need attention). Notice lines are click-to-copy.

| Key   | Action          |
| ----- | --------------- |
| `Esc` | Close the popup |

## Connections

The repo filter popup also lists every client attached to this tmux server —
the "Connections" section, between the notices and the repo list. Each row
shows the client's tty, session, and terminal dimensions; phone-width
clients (narrower than `@sidebar_popup_max_width`, the same threshold the
popup layout uses) are tagged `mobile`.

While a mobile client is attached, the sidebar header shows a `⚠` warning
next to the menu button (desktop sidebars only — a popup sidebar is itself
the mobile client). Clicking the warning opens a confirmation dialog —
"Disconnect N mobile clients?" — and nothing detaches until you confirm, so
a stray tap can't drop a client. Inside the popup, `[detach mobile]` detaches
every mobile client at once, and each row's `[detach]` button detaches just
that client. Detached clients disappear from the listing on the next refresh.

| Click target        | Action                          |
| ------------------- | ------------------------------- |
| Header `⚠`          | Open the detach confirmation    |
| `[detach mobile]`   | Detach every mobile client      |
| Row `[detach]`      | Detach that one client          |

## Detach confirmation dialog

Opened by clicking the header's `⚠`. Names the mobile clients the warning
pinned and asks before acting; the detach only runs on confirm. A detached
client's tmux session keeps running.

| Key             | Action                  |
| --------------- | ----------------------- |
| `y` / `Enter`   | Detach every mobile client |
| `n` / `Esc`     | Cancel                  |

## Help popup

Opened with `?`; a keyboard reference for the shortcuts above.

| Key       | Action          |
| --------- | --------------- |
| `?` / `Esc` | Close the popup |
| `j` / `Down` / `k` / `Up` | Scroll one line |
| `PageDown` / `PageUp` | Page the content |

## TODO panel

Opened with `t`; hidden by default. Items are plain text, word-wrapped, and
shared by every sidebar through `~/.local/state/tmux-agent-sidebar/todos.txt`
(or `$XDG_STATE_HOME` when set). Completed items sink to the bottom of the
list, struck through; `H` collapses the section (shared across open sidebars).

The file holds multiple named lists, Google-Tasks style: a markdown-style
header line (`# Work`) starts a list, and every item under it belongs to that
list. Items before the first header form the implicit list, shown as
`default` — renaming it is putting a header at the top of the file. Tab /
Shift+Tab cycles through the lists while the panel has focus; the header
always names the list in view, with its own open/total counts.

The list operations live behind `l`, which opens a transient list mode (the
header carries a `#` marker while it is open; `Esc` leaves it). Inside it,
`c` creates a new list: type a name, Enter — the list is appended after the
file's last and becomes active, ready for its first task (`todo add` still
appends to the last list in the file). `r` renames the active list on the
same `#` line, prefilled (the implicit `default` group gains its `#` header,
which also makes it survive emptying). `m` moves the selected item to
another list via a small picker, landing it at the destination's end (`u`
reverses the move). `d` deletes the active list — header and items alike;
it is not undoable. `e` opens the file itself in `$EDITOR`, in a new window
of your tmux session; the sidebar picks the file up when the editor saves
it. `j` / `k` and Tab / Shift+Tab cycle lists inside the mode too.

Action feedback (moves, clears, refusals) surfaces in the header row as a
short-lived message — never over the panel's own rows.

The panel's open/closed state is shared across every sidebar by default: open
it in one tmux session and it opens in the others, so the same list stays in
view as you jump between sessions. Set `@sidebar_todo_scope local` to keep the
panel per sidebar instead; the item list stays shared either way.

A todo whose text is a resume command — `claude --resume <id>`,
`codex resume <id>`, or `opencode -s <id>` — is marked with a dim `↻`, and `r`
relaunches it in a new window in the sidebar's tmux session. The working
directory resolves from a trailing `@ <path>` suffix on the item
(e.g. `[ ] claude --resume f4ac0121-… @ ~/Projects/wisy-cloud`), then from
parked-session records, then from the agent's own session store; without a
cwd the launch refuses rather than guessing. The launched command is rebuilt
from the recognized id — the item's text is never executed.

The keyboard flow follows Google Tasks: Enter opens the selected task for
editing and a second Enter (or Enter in the new-task line) saves and lands on
a fresh task, so a run of items is entered without leaving the keyboard;
Space completes; Esc backs out without creating anything.

| Key             | Action                                                        |
| --------------- | ------------------------------------------------------------- |
| `t`             | Open the panel; focus it when open but unfocused, close it when focused |
| `j` / `Down`    | Move to the next visible item                                 |
| `k` / `Up`      | Move to the previous visible item                             |
| `Ctrl-↓` / `Ctrl-j` | Move the selected item down within the open items        |
| `Ctrl-↑` / `Ctrl-k` | Move the selected item up within the open items          |
| `PageUp` / `PageDown` | Page the item list                                      |
| `Enter` / `e` / `F2` | Edit the selected item's text; with no item selected, start a new one |
| `Enter` (while editing or adding) | Save and start the next item; on an empty line, finish entry |
| `l`             | Open list mode: `c` create, `r` rename, `m` move, `d` delete a list, `e` open the file in `$EDITOR`; `j` / `k` / Tab cycle lists; `Esc` back |
| `Space`         | Toggle the selected item's checkbox                           |
| `Tab` / `Shift+Tab` | Cycle to the next / previous list (inert with a single list) |
| `y`             | Copy the selected item's text to the clipboard                |
| `r`             | Resume a resume-shaped item (`claude --resume <id>`, `codex resume <id>`, `opencode -s <id>`) in a new window |
| `x` / `d`       | Delete the selected item                                      |
| `D`             | Delete all completed items                                    |
| `u` / `Ctrl-z`  | Undo the last delete / clear-completed (4 s window; works from any focus while no text input, search, or list mode is open) |
| `a`             | Add a new item (insert mode); Esc ends entry                  |
| `H`             | Collapse / expand the completed section (shared across open sidebars) |
| `w`             | Wrap task text across lines / one-line truncated rows (shared across open sidebars) |
| `Esc`           | Stop editing without saving, end entry, leave list mode, or return focus to the agent list |

Text entry uses the usual line-editor keys: `Home` / `End` (or `Ctrl-a` /
`Ctrl-e`) to jump to the start / end of the line, `Ctrl-←` / `Ctrl-→` to move
by word, `Delete` to drop the character after the cursor, `Ctrl-u` to clear
the line, and `Ctrl-w` to delete the word before the cursor. While the panel
has focus, `c` (compact), `?` (help), and `/` (search) stay live — list mode
claims them while it is open — `w` toggles task-text wrap (one-line truncated
rows when off; the other-windows toggle stays on the agent list's `w`), and
`q` quits.

Clicking an item's checkbox toggles it; clicking its text selects it, and
clicking the selected item again opens the editor; clicking the open
new-task line re-opens insert mode. The panel advertises nothing else —
`?` (the shortcut overlay) documents the full flow.

## Project TODO section

When the project the focused pane works in keeps a checklist file at its
repo root — `todos.txt`, `todo.txt`, `todo.md`, `todos.md`, `task.txt`,
`tasks.txt`, `task.md`, `tasks.md` (case-insensitive) — the sidebar renders its
checkbox lines as a flat list in a section stacked above the manual
TODO panel, behind a `─ □ todos.md · 2/5 ─` divider. The section is on by default
(`@sidebar_default_project_todos_visible`, toggle live with `T`); it only
appears when the focused project actually has a file. Formats covered:
bare `[ ] text` and Markdown task bullets `- [ ]` / `* [ ]` / `+ [ ]` and
`1. [ ]` numbered items, any indentation — nesting is flattened, headings
and prose lines are skipped.

Toggling an item edits the project's file in place: only the characters
between the checkbox brackets change (`[ ]` ⇄ `[x]`, a done `[✓]`/`[X]`
normalizes to `[ ]`), so bullets, indentation, CRLF endings, and every
other line survive untouched. Writes are atomic (temp file + rename, the
file's mode preserved). When something else edited the file between the
render and the click, the write refuses and the list reloads instead of
guessing. Edits agents make to the file show up in the panel within about
a second.

| Key                    | Action                                              |
| ---------------------- | --------------------------------------------------- |
| `T`                    | Toggle the section (shared across open sidebars)    |
| `j` / `Down`           | Move to the next visible item; off the bottom, into the manual TODO panel (when open) |
| `k` / `Up`             | Move up; off the top (the top of the stack), onto the last agent row |
| `PageUp` / `PageDown`  | Page the item list                                  |
| `Space` / `x` / `Enter`| Check / uncheck the selected item in the file       |
| `H`                    | Collapse / expand completed items (shared with the manual panel) |
| `w`                    | Wrap task text across lines / one-line truncated rows (shared with the manual panel) |
| `t` / `Esc`            | Return focus to the agent list (keeps the section)  |

Clicking a checkbox column toggles the file line; clicking the text
selects. The section has no add, edit, reorder, or delete — the file
itself is the editing surface.

## Worktree

| Key | Action                                 |
| --- | -------------------------------------- |
| `n` | Spawn an agent (folder or worktree)    |
| `x` | Remove the selected spawn-created pane |

## Spawn modal

Opened with `n` on a repo.

| Key                                | Action                                                                                           |
| ---------------------------------- | ------------------------------------------------------------------------------------------------ |
| Text keys                          | Type the name (worktree mode only: used as the branch slug and tmux window name)                 |
| `↑` / `↓` / `Tab` / `Shift+Tab`    | Move focus between `MODE` / `AGENT` / `NAME` fields                                              |
| `←` / `→`                          | Cycle the value when the mode or agent field has focus                                           |
| `Enter`                            | Create the window and launch the agent                                                           |
| `Esc`                              | Cancel                                                                                           |

`MODE` picks the spawn kind: `default` launches the agent directly in
the repo folder (no git side effects, no `NAME` field); `worktree`
creates a git worktree + branch first.

## Close pane modal

Opened with `x` on a spawn-created pane.

Worktree spawn:

| Key             | Action                                                                                                    |
| --------------- | --------------------------------------------------------------------------------------------------------- |
| `y` / `Enter`   | Close the tmux window, remove the git worktree (`--force`), and delete the branch (`git branch -D`)       |
| `c`             | Close the tmux window only, keep the worktree and branch on disk                                          |
| `n` / `Esc`     | Cancel                                                                                                    |

Folder spawn (no worktree or branch exists):

| Key             | Action                                   |
| --------------- | ---------------------------------------- |
| `y` / `Enter`   | Close the tmux window                    |
| `n` / `Esc`     | Cancel                                   |

## Mouse

The sidebar is mouse-driven throughout:

- Agent rows — click to select and jump to the pane.
- Group headers — click to fold / unfold. Window headers — click to jump to the window.
- `+` beside a repo opens the spawn modal; `×` on a spawn-created pane opens the close-pane modal.
- Header row — `☰` (left edge) opens the overview grid, the chyron banner selects the pane it reports on, and `ⓘ` / `—` (right edge) toggles the repo popup.
- Repo popup — click a repo to filter to it, click a notice line to copy it; clicking outside closes the popup.
- Help, spawn, and close-pane popups — clicking outside closes them.
- TODO panel — the checkbox toggles the item, its text selects it, clicking the selected item opens the editor, and clicking the input line re-opens entry mode.
- Mouse wheel scrolls the list (3 lines per notch, 1 in compact mode).
