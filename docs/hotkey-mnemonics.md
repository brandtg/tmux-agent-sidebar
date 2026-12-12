# Hotkey mnemonics — current inventory and a design direction

The todo-lists feature added `l`, `m`, and `R` to the TODO panel, and the
seams showed: `r` means resume while `R` means rename, `m` does not say
which of two kinds of "move" it performs, and the letter budget under one
focus is nearly spent. This doc catalogs every binding in force today,
names the conventions that already work, walks through the todo-lists keys
as a case study in how a key set degrades, and lays out candidate schemes
for a cleanup pass. Out of scope: the standalone overview-grid and
quick-switcher popups (`src/cli/overview.rs`, `src/cli/switch.rs`) — they
run in their own processes with their own key handling; see
docs/state-management.md, which declares them explicitly.

Nothing in the catalog itself changes a binding — it was the input for a
follow-up decision. That decision landed: **scheme C shipped on branch
`hotkey-mnemonics` (2026-12-11); see the Resolution section below.** The
tables above the appendix catalog the pre-cleanup state; the appendix is the
shipped set.

## Conventions already in force

Four informal rules hold the current key set together. Any new scheme
should either keep them or consciously retire them.

### 1. Focus is the namespace

The same letter does different things per panel, on purpose. The focused
panel's chrome (accent header, selection wash) always shows who owns the
keyboard, so reuse is legible — as long as each meaning stays local to its
panel:

| Key | Agents (Panes) | Manual todos | Project todos |
| --- | --- | --- | --- |
| `a` | Jump to next attention row | New item (insert mode) | — |
| `r` | Repo menu popup | Launch resume command | — |
| `w` | Show / hide non-agent windows | Wrap / truncate task text | Wrap / truncate task text |
| `x` | Remove spawn pane | Delete the selected item | Check / uncheck in the file |
| `l` / `→` | Jump into the selected pane | New list | — |
| `n` | Spawn agent modal | — (deliberately unused) | — |

### 2. Parallel semantics where panels overlap

Where two panels share a concept, they share the key:

- `j` / `k` / arrows — navigate, everywhere; walks between panels at the
  edges (agents ↔ todos ↔ project todos).
- `y` — yank the selected row's text, both todo panels.
- `u` / `Ctrl-z` — undo the last delete / clear, from any focus while no
  text input is open (a transient claim, see below).
- `H` — hide completed, both todo panels (shared flag).
- `?` — help; `/` — search; `Esc` — back out; `q` — quit.

### 3. Capital = the bulk sibling of lowercase

The existing capitals all follow one pattern — the capital is the same
action, bigger:

| Lowercase | Capital | Relationship |
| --- | --- | --- |
| `d` (delete the selected item) | `D` (clear completed) | one → all |
| `z` (fold one group) | `Z` (fold / unfold all) | one → all |
| `t` (manual todo panel) | `T` (project todo section) | one panel → its sibling |
| `g` (jump to top) | `G` (jump to bottom) | one end → the other end |

This is an implicit rule, but users learn implicit rules. `R` broke it:
rename is not the bulk sibling of resume — capital-resume would mean
nothing. See the case study.

### 4. Vim homonyms and readline vocabulary

The agent list speaks vim (`j`/`k`/`l`, `g`/`G` — no `h`; leftward motion is
the arrow only), and the todo text inputs (add line, editor, list-name line)
speak readline: `Home`/`End` or `Ctrl-a`/`Ctrl-e`, `Ctrl-←`/`Ctrl-→`
word walks, `Ctrl-u` clear, `Ctrl-w` delete word, `Backspace`/`Delete`,
with crossterm's raw-mode `Ctrl-j` = `Ctrl-j`-not-Enter subtlety documented
at the reorder binding. The search line and the spawn NAME field carry
reduced vocabularies (search: arrows, `Ctrl-u`, `Ctrl-w`; NAME: `←`/`→`
cycle values, `Backspace` edits). The full readline set is consistent where
it exists and should survive any reshuffle.

## Case study: the todo-lists keys

Each decision below was locally sane — the letter was free under the
panel's focus, the mnemonic read well in isolation. Sequenced, they
degraded the set. This is the pattern to avoid.

### Tab / Shift+Tab — cycle lists (clean)

Cycling is its own gesture, not a letter; inert with a single list so Tab
stays predictable. No complaints. This is what "the right key for the job"
looks like when a letter would have been worse.

### `l` — create a list

Locally: `l` was free under Todos focus and reads as "list".
Globally: `l` is vim-right (jump into pane) under Panes; the mnemonic is a
noun doing a verb ("list" does not mean "create a list"); and `n` — the
natural "new" — was rejected during review because under a todo panel `n`
reads as "new item", colliding with `a`'s job. Two lessons: the free-letter
pool under a mature focus is nearly empty, and noun-verb mismatches are
real friction, not pedantry.

### `m` — move to another list

Locally clean; `m` is unmapped under Panes. But the TODO panel now has two
kinds of move — `Ctrl-j` / `Ctrl-k` reorder an item within its list, `m`
moves it between lists — and the letter does not say which. The mnemonic
collides with an existing concept one modifier away.

### `R` — rename a list

The sharp one. `r` was taken (resume), so rename went to the shifted
letter. That reads fine in isolation and wrong in context: convention 3
says capital means "bulk sibling", and rename is not the bulk sibling of
resume. The key set now carries two competing capital conventions —

1. capital = bulk sibling (`d`/`D`, `z`/`Z`, `t`/`T`, `g`/`G`)
2. capital = the lowercase letter was taken (`R`)

— and every future "the lowercase is taken" decision widens the second one.
Note also that `D` and `H` are pre-existing Todos capitals that any
case-based namespace rule would have to evict: they are intra-list
operations wearing capitals under convention 3, not 2.

### The compounding cost

One feature, three new keys, and: a noun-verb mismatch (`l`), a concept
collision (`m`), and a broken convention (`R`). The problem is not any
single choice — it is that ad-hoc allocation under a nearly-full namespace
produces locally-optimal, globally-incoherent keys. The fix is a rule the
next feature can inherit, not a better one-off pick.

## Collision inventory

Same key, different meaning per surface. Each row is legal today (focus
disambiguates), and each row is a place a new user's muscle memory can
misfire:

| Key | Agents | Manual todos | Project todos | Elsewhere |
| --- | --- | --- | --- | --- |
| `a` | next attention | new item | — | — |
| `r` | repo menu | resume launch | — | — |
| `R` | — | rename list | — | — |
| `w` | show windows | wrap toggle | wrap toggle | Ctrl-w = delete word in inputs |
| `x` | remove pane | delete item | check item | — |
| `m` | — | move to list | — | — |
| `l` | jump into pane | new list | — | — |
| `n` | spawn modal | — | — | Ctrl-n = nav down / popup down |
| `p` | — | spawn with task | — | Ctrl-p = nav up / popup up |
| `t` | toggle todo panel | toggle panel (close) | toggle panel (close) | — |
| `T` | project todos | project todos | project todos | — |
| `z` | fold group | — | — | Ctrl-z = undo alias |
| `s` | repo/session grouping | — | — | — |
| `d` | — | delete item | — | — |
| `D` | — | clear completed | — | — |
| `H` | — | hide completed | hide completed | — |
| `Tab` | — | cycle lists | — | spawn modal: next field |
| `u` | undo (any focus, no input open) | same | same | inputs type `u` |
| `o` | overview grid popup | — | — | — |
| `i` | inbox popup (agent messages) | — | — | — |

## Candidate schemes

### A. Status quo plus targeted fixes

Keep every binding; document the conventions (this doc); fix only on
collision. Cheapest, respects shipped muscle memory, and the confusion
compounds with each new feature rather than resolving.

### B. Case namespace — "caps = inter-list, lowercase = intra-list"

The floated rule. Inter-list operations get capitals: `M` move, `L` create,
`R` rename (already there). Intra-list stays lowercase. Honest structure,
room to grow.

Costs: every inter-list op pays Shift forever; `D` and `H` are intra-list
capitals that must move (evicting two shipped bindings); cycling is Tab and
cannot carry case, so the rule is incomplete at its most-used member; and
it replaces one capital convention with another rather than removing
capitals. Legible, but it taxes the exact operations that are rare — the
ones where a shifted letter hurts least but is least practiced.

### C. One leader into list mode

A single key — capital `L`, or an unclaimed symbol — enters a transient
"list operations" mode that owns the keyboard like the popups do. Inside
it, everything is lowercase and honest: `c` create, `r` rename, `m` move,
`j`/`k` or `Tab`/`Shift+Tab` cycle, `d` delete list, `Esc` leaves.

One capital ever; `r`-for-rename reads right because inside the mode there
is no resume to collide with; the mode mirrors an interaction pattern the
app already ships (popups own the keyboard, Esc backs out); and intra-list
keys are untouched. Cost: two keystrokes per list operation, a new mode to
render and communicate (the panel header can carry it, like the add line's
`#` marker), and rare ops gain friction. This mirrors vim's `g`/`z` prefix
namespaces — the same answer vim reached for the same reason.

### D. Lowercase reallocation

No capitals at all: move `resume` off `r`, give rename the lowercase. `r`
= rename is the most natural mapping in the whole set; resume is rare,
resume-shaped rows are already marked with the dim `↻` glyph, and Enter or
a click on a marked row is a discoverable alternative. `m` stays, `l`
stays, `D`/`H` stay (convention 3 intact).

Costs: breaks shipped `r`-for-resume muscle memory and its documentation;
resume loses its one-letter home; and the letter budget problem survives —
the next feature faces the same squeeze. This is the smallest change that
removes the specific `r`/`R` weirdness without adding structure.

### Leaning

C is the only candidate that removes capitals-as-collision-escape-hatch
rather than rearranging them, keeps every existing lowercase in place, and
gives the next list feature a named home ("inside list mode"). B is the
strongest purely-structural option and the right fallback if inter-list
operations multiply beyond what a mode wants to hold. D is the right move
if the goal is only to kill the `r`/`R` oddity. A is the default when
nothing else is decided.

Whichever lands, two constants should survive: convention 2 (parallel
semantics across panels) and the vim/readline vocabularies (convention 4).

## Resolution — scheme C landed

The cleanup shipped on branch `hotkey-mnemonics` (2026-12-11): scheme C, one
leader into list mode, with the leader on `l` — free under Todos focus since
the direct new-list binding was retired. The agent list's vim-right `l` stays
under Panes focus: focus is the namespace (convention 1), so the same letter
means jump-into-pane there and list-mode-leader here without collision.

What shipped:

- `l` under Todos focus enters a transient list mode. The panel header
  carries it as the `#` list marker — the list-name line's marker, promoted
  to the header: zero width cost, and `#` is already this app's list glyph
  (the file's section headers, the name line).
- Inside the mode everything is lowercase and honest: `c` create list (the
  old direct binding), `r` rename (the old `R`), `m` move item (the letter
  survives — inside the mode there is no second "move" to confuse it with),
  `d` delete list (new — the first in-app list removal; it drops the undo
  history like a list switch and is not undoable), `e` open the file itself
  in `$EDITOR` (the raw-file escape hatch: a new window of the sidebar's tmux
  session, typed into with the resume flow's create-then-type pattern; the
  refresh tick reloads the file when the editor saves it), `j`/`k`/arrows and
  `Tab`/`Shift+Tab` cycle, `Esc` leaves. Unbound keys are swallowed — the
  mode owns the keyboard like a popup, and `u` stays inert under it.
- The direct `R` and `m` bindings are retired, and `l` moves from "new list"
  to leader. `c` and `r` hand off to the `#` name line (mode ends); `m` hands
  off to the picker only when it opens (a single-list refusal leaves the mode
  open); `d` deletes and stays; `e` hands off to the editor window and ends;
  any click drops the mode.
- `Tab` / `Shift+Tab` cycling stays a direct binding as well as working
  inside the mode: the case study's verdict on it was "clean", and it is the
  most-used list operation.
- The two constants survive: convention 2 (parallel semantics across panels)
  and convention 4 (the vim/readline vocabularies). `D` and `H` keep their
  intra-list capitals — the mode never needed to evict them.
- The help overlay gained one row (`l` — List mode · c create · r rename · m
  move · d delete · e edit file in $EDITOR); README, the website keybindings
  reference, and docs/state-management.md follow.

The collision inventory and convention tables above catalog the pre-cleanup
state; the appendix below is the shipped set.

## Addendum: the inbox popup (2026-12-12, inter-agent messaging)

`i` under Panes focus opens the selected pane's message inbox. The plan for
this feature flagged the letter budget and asked for a chord or a menu path
instead of a fresh letter; the catalog says `i` is genuinely free under
Panes focus, and the binding follows the `o` precedent exactly — a noun
naming a popup it opens, no verb claimed, no collision in any column of the
inventory. A chord would have cost two keystrokes for a surface meant to be
glanced at often, and a menu row would bury it one popup deep. Documented
here so the next feature does not re-litigate the letter.

## Appendix: full current catalog

Bindings as shipped on this branch after the scheme-C cleanup (see the
Resolution). The todo text inputs (add line, editor, list-name line) share
the readline vocabulary noted above and are not repeated per row; the
search line and the spawn NAME field use the reduced vocabularies noted
there and are listed where they differ.

### Global (any focus, unless a panel or popup claims the key)

| Key | Action |
| --- | --- |
| `q` | Quit |
| `?` | Help overlay |
| `/` | Search line |
| `t` | Manual todo panel: open / focus / close (three-state) |
| `T` | Project todo section: open / close |
| `c` | Compact view toggle |
| `u` / `Ctrl-z` | Undo last todo delete / clear (inert while an input, search, or list mode is open) |
| `Esc` | Dismiss popup / cancel search |

### Agents list (Panes focus)

| Key | Action |
| --- | --- |
| `j` / `↓` / `Ctrl-n` | Next row |
| `k` / `↑` / `Ctrl-p` | Previous row |
| `g` / `G` | Jump to top / bottom |
| `PageUp` / `PageDown` | Page the list |
| `Enter` / `l` / `→` | Jump into the selected pane |
| `a` | Jump to next attention row |
| `[` / `]` | Previous / next group |
| `z` | Fold / unfold the cursor's group |
| `Z` | Fold / unfold all groups |
| `s` | Repo / session grouping toggle |
| `n` | Spawn agent modal (folder or worktree) |
| `x` | Remove spawn pane (confirm dialog) |
| `f` | Flag / unflag agent |
| `r` | Repo menu popup (filter + notices) |
| `i` | Inbox popup (the selected pane's agent messages) |
| `w` | Show / hide non-agent windows |
| `o` | Agent overview grid popup (detached) |

### Manual todos (Todos focus)

| Key | Action |
| --- | --- |
| `j` / `↓` | Next item (`k` at the top walks up into project todos / agents) |
| `k` / `↑` | Previous item |
| `PageUp` / `PageDown` | Page the items |
| `Enter` | Edit the selected item; with nothing selected, start a new one |
| `Enter` (editing) | Save, then open a fresh add line |
| `e` / `F2` | Edit the selected item |
| `a` | New item (insert mode) |
| `Space` | Complete / uncomplete |
| `Ctrl-↓` / `Ctrl-j` | Reorder the item down (within the open block) |
| `Ctrl-↑` / `Ctrl-k` | Reorder the item up |
| `x` / `d` | Delete the selected item |
| `D` | Clear completed |
| `y` | Copy the item's text |
| `r` | Launch a resume-shaped item in a new window |
| `p` | Spawn an agent seeded with the item's text |
| `l` | Enter list mode (below) |
| `Tab` / `Shift+Tab` | Cycle to the next / previous list |
| `H` | Show / hide completed (shared) |
| `w` | Wrap / truncate item text (shared) |
| `u` / `Ctrl-z` | Undo delete / clear (global arm) |
| `Esc` | Save / commit, or hand focus back to the agent list |

### List mode (entered with `l` under Todos focus)

A transient mode that owns the keyboard like a popup; the panel header
carries a `#` marker while it is open. Unbound keys are swallowed, any
click drops the mode, and `u` stays inert under it.

| Key | Action |
| --- | --- |
| `c` | New list (name line, `#` marker) — hands off; the mode ends |
| `r` | Rename the current list (same line, prefilled) — hands off; the mode ends |
| `m` | Move the item to another list (picker) — hands off when the picker opens; a single-list refusal leaves the mode |
| `d` | Delete the active list — header and items; not undoable; the mode stays |
| `e` | Open the file itself in `$EDITOR` (new tmux window) — hands off; the mode ends |
| `j` / `↓` / `Tab` | Next list |
| `k` / `↑` / `Shift+Tab` | Previous list |
| `Esc` | Leave the mode |

### Project todos (ProjectTodos focus)

| Key | Action |
| --- | --- |
| `j` / `k` / arrows | Navigate (walks into manual todos at the bottom, agents at the top) |
| `PageUp` / `PageDown` | Page the items |
| `Space` / `x` / `Enter` | Check / uncheck in the file |
| `y` | Copy the selected task |
| `H` | Show / hide completed (shared) |
| `w` | Wrap / truncate task text (shared) |
| `t` / `T` / `Esc` | Back to the agent list |

### Popups and modals

| Surface | Keys |
| --- | --- |
| Repo menu | `j`/`k`/arrows or `Ctrl-n`/`Ctrl-p` navigate (the footer's Help entry included); `Enter` confirm; `Esc` close |
| Inbox | `j`/`k`/arrows or `Ctrl-n`/`Ctrl-p` navigate; `Enter` jump to the message's sender; `d` mark seen; `i`/`Esc` close; a row click jumps |
| Move-to-list picker | Same navigation; `Enter` moves; `Esc` cancels |
| Spawn modal | Tab / Shift+Tab or ↑/↓ cycle fields; ←/→ cycle values; typing edits NAME; `Enter` confirm; `Esc` dismiss |
| Remove confirm | `Enter`/`y` window + worktree; `c` window only; `n`/`Esc` cancel |
| Help overlay | `j`/`k`, `PageUp`/`PageDown` scroll; `?` / `Esc` close; any click closes |
| Search line | Printable keys edit; ↑/↓ navigate results; `Enter` close (query stays); `Esc` clear + close; `Ctrl-u` clear in place; `Ctrl-w` delete word |

### Mouse

Row clicks select and activate; todo checkbox clicks toggle, text clicks
select, a second click on the selection opens the editor; popup rows click
to confirm; the repo menu's Help row opens the help overlay; the chyron
row selects the event's pane; the toolbar's menu button opens the repo
popup; the overview-grid button in the header opens the grid; a repo
group's `+` opens the spawn modal; the `×` marker opens the remove
confirm; group-header clicks fold / unfold; a window-header click jumps
to that pane (persisting nothing); a click anywhere on the help overlay
closes it; clicks on the flash banner are inert. The wheel scrolls
offsets only — it never moves the selection
(a deliberate B-17 fix: wheel = look around, selection stays put). No drag
interactions.
