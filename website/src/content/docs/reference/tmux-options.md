---
title: tmux options
description: Every @sidebar_* / @agent-sidebar-* option the plugin reads.
---

Most options must be set **before** loading the plugin in your `tmux.conf`. Color values can be xterm 256-color numbers (`0`-`255`) or six-digit hex colors (`#RRGGBB` or `RRGGBB`); icons can be any Unicode glyph.

## Sidebar behavior

| Option                           | Default | Description                                                                             |
| -------------------------------- | ------- | --------------------------------------------------------------------------------------- |
| `@sidebar_key`                   | `e`     | Prefix-triggered keybinding to toggle the sidebar in the current window                 |
| `@sidebar_key_all`               | `E`     | Prefix-triggered keybinding to toggle the sidebar in all windows                        |
| `@sidebar_overview_key`          | unset   | Optional keybinding that opens the fullscreen agent overview popup from anywhere — no sidebar focus needed. Unset claims no key; the sidebar's own `o` always opens it. The popup pins to the pressing client |
| `@sidebar_switch_key`            | unset   | Optional keybinding that opens the quick switcher — a fuzzy finder over live agent panes (each entry leads with its identity — status icon, agent, repo/worktree, gray tmux session name right-aligned — with the prompt or session title on the line below), filtered as you type; flagged agents rank first, then agents that need attention, the status icon flashes the same done/waiting attention colors as the sidebar rows, and a left click on an entry jumps to it; `Enter` closes the popup and lands on the chosen pane. Unset claims no key |
| `@sidebar_switch_width`          | `50%`   | Switcher popup width — a tmux popup size string (percentage or column count). Set before or after loading; read each time the popup opens |
| `@sidebar_switch_height`         | `50%`   | Switcher popup height — a tmux popup size string (percentage or row count). Read each time the popup opens |
| `@sidebar_width`                 | `15%`   | Width in columns or as a percentage                                                     |
| `@sidebar_width_max`             | unset   | Upper bound on the resolved width, in columns — caps a percentage width on very wide screens, including window resizes while the sidebar is open. Unset or `0` means no cap |
| `@sidebar_position`              | `left`  | Sidebar placement (`left` or `right`)                                                   |
| `@sidebar_group_by`              | `repo`  | How the agents panel groups panes: `repo` buckets them by git repo root, `session` by tmux session name. With `w` (other windows) enabled, `session` turns the panel into an agent-forward session manager — sessions without agents list their plain windows too. Set the default here, or toggle it at runtime with `s` (shared across open sidebars) |
| `@sidebar_session_windows`       | `off`   | Session-mode window level: when the panel is grouped by `session`, each window's rows render under a muted `index:name` header — the `Session > Window > agent|process` hierarchy (agents first, then the window's other panes). The header takes the accent color while a pane in that window holds the terminal. Set it in tmux.conf; there is no runtime toggle |
| `@sidebar_worktree_windows`      | `off`   | Repo-mode window level: the worktree counterpart of `@sidebar_session_windows` — when the panel is grouped by `repo`, each window's rows render under a muted `index:name` header (the `Repo > Window > agent|process` hierarchy). The header takes the accent color while a pane in that window holds the terminal. Set it in tmux.conf; there is no runtime toggle |
| `@sidebar_worktree_titles`       | `off`   | Title agent rows by the linked worktree they work in: a session without a user-given name (`/rename`) shows the worktree's name instead of the agent's auto-derived one (Claude's `<dir>-<hex>`), and the branch line then shows just the branch. Sessions outside a worktree keep the agent label. Read on every sync; there is no runtime toggle |
| `@sidebar_preview_lines`         | `2`     | Maximum lines (1–10) for the agent message preview — the prompt / response body wrapped under the status row. Set `3` for the older taller preview |
| `@sidebar_default_compact_view`  | `off`   | Whether a newly opened sidebar starts in compact mode — one line per agent. Toggle live with `c` inside the sidebar; the toggle syncs across open sidebars and is restored on reopen — once any sidebar has toggled, the shared value wins over this default |
| `@sidebar_default_show_windows` | `off` | Whether a newly opened sidebar starts with non-agent panes listed (the `w` toggle). Toggle live with `w`; the toggle syncs across open sidebars and is restored on reopen |
| `@sidebar_default_todo_hide_completed` | `on` | Whether a newly opened sidebar starts with the completed TODO section collapsed in the manual TODO panel (opened with `t`). The bundled `agent-sidebar.conf` seeds this on, so completed items start hidden (unhidden they render struck through at the bottom). Toggle live with `H` while the panel has focus; the setting syncs across open sidebars |
| `@sidebar_default_todo_visible` | `off` | Whether a newly opened sidebar starts with the manual TODO panel open. Toggle live with `t`; once any sidebar has toggled, the shared value wins |
| `@sidebar_default_todo_wrap` | `on` | Whether TODO item text wraps across lines in the manual TODO panel and the project TODO section. Toggle live with `w` while a TODO panel has focus; off renders each item on one line, truncated with `…`. The toggle syncs across open sidebars and is restored on reopen |
| `@sidebar_todo_scope`            | `global` | Whether the TODO panel's open/closed state is shared across every sidebar (`global`) or kept per sidebar (`local`). The item list itself is always shared through `~/.local/state/tmux-agent-sidebar/todos.txt` |
| `@sidebar_project_todos_visible` | `1`       | Whether the project TODO section is shown: a flat checklist stacked above the manual TODO panel, read from the focused project's own checklist file (`todos.txt`, `todo.txt`, `todo.md`, `todos.md`, `task(s).txt/md` — case-insensitive — at the repo root). Toggling an item writes the check back into the file (`[ ]` ⇄ `[x]`, indentation and everything else preserved). Shared across open sidebars; toggle live with `T`. The section only appears when the focused project actually has a checklist file |
| `@sidebar_default_project_todos_visible` | `on` | Whether a newly opened sidebar starts with the project TODO section on. Toggle live with `T`; once any sidebar has toggled, the shared value wins |
| `@sidebar_auto_create`           | `on`    | Auto-create the sidebar on new windows and sessions (set `off` to disable). Consulted at window/session-create time, and only while no `@sidebar_mode` is recorded — a toggle-all sweep overrides it until the next toggle-all |
| `@sidebar_mode`                  | unset   | Sidebar mode written by `prefix+E` (globally) (`open` / `closed`). New windows and sessions follow it, so toggle-all means "always on/off everywhere" rather than a one-shot sweep. Per-window toggles ignore it. Unset falls back to `@sidebar_auto_create` |
| `@sidebar_auto_create_delay`     | `0`     | Seconds to defer auto-create after a window or session opens, so a declaratively-built window (e.g. tmuxinator's `select-layout`) finishes before the sidebar pane is injected; accepts fractional seconds. `0` keeps the create synchronous |
| `@sidebar_layout_keys`           | `on`    | Rebind `prefix + M-1`…`M-5` to sidebar-aware versions of tmux's builtin layouts: the sidebar pane keeps its configured edge and width (`@sidebar_width`, `@sidebar_position`) while the real panes get exactly the builtin's geometry. Only keys still bound to tmux's stock defaults are replaced. Applying one records the window's `@sidebar_layout_base` for explicit `layouts --restore-base` and the legacy fallback; closing the sidebar drops the sidebar leaf from the live layout and rescales the surviving panes proportionally, preserving the arrangement currently on screen. Requires tmux 3.8+ (JSON layout trees); older tmux keeps the stock bindings, and windows with floating panes keep stock layout behavior. Set `off` before loading to skip the rebinds, or `tmux set -wu @sidebar_layout_base` to take a single window back out |
| `@sidebar_layout_replay`         | `on`    | Keep each window's pane arrangement stable across resizes: the maintain-width hook snapshots the layout continuously and, when the window changes size — a session switch into a stale-sized window under `window-size latest`, a client resize, an attach — replays it proportionally with the sidebar pinned to its configured width, instead of tmux's equal-share redistribution (which re-carves every pane on every switch). Constant-size layout changes (new panes, manual resizes, stock builtins) are adopted as the new baseline and never fought. Requires tmux 3.8+. Set `off` to keep tmux's native resize behavior |
| `@sidebar_popup_max_width`       | `100`   | Windows narrower than this many columns open the sidebar as a tmux popup instead of a split pane — for phones and small SSH viewports. The pressing client's own width counts too: a narrow client toggling a window that is still sized for a wide client gets the popup. Entering the popup view stops any split-pane sidebars still running in the session, and a toggle press on a narrow window swaps a desktop split pane for the popup directly. Auto-create skips narrow windows; the toggle-all sweep ignores the threshold so "open everywhere" stays uniform. Set `0` to always use a split pane |
| `@sidebar_auto_hide`             | `on`    | Auto-hide a window's split-pane sidebar when the window shrinks below `@sidebar_popup_max_width` (a phone or other small client attached, or resized the window): the sidebar pane closes and the surviving panes take the reclaimed columns, so the real panes keep the whole viewport. The hide also fires whenever a client narrower than the threshold drives the window — attaching, switching to it, or resizing — so attaching from a phone always lands on a sidebar-less window even without a recorded crossing. Symmetric and per-window: the hide marks the window, and the same hook reopens the split when a wide viewport drives the window again — the window regrows past the threshold, or a client at/above the threshold selects it — so sidebar visibility follows the device currently driving the window. Manual closes (toggle/summon keys) and the toggle-all sweep clear the mark and are never undone. Only an actual crossing of the threshold counts for the window-width rules, so sidebars the toggle-all sweep deliberately created on narrow windows are left alone unless a narrow client drives them. Set `off` to keep split panes at every width |
| `@sidebar_notifications`         | `on`    | Master switch for desktop notifications                                                 |
| `@sidebar_notifications_events`  | unset   | Restrict events — see [Notifications](/tmux-agent-sidebar/features/notifications/)       |
| `@sidebar_agents`                | unset   | Comma-separated allow-list of agents (`claude`, `codex`, `opencode`, `hermes`, `antigravity`) the ⓘ notices evaluates for missing hooks — e.g. `set -g @sidebar_agents "claude,opencode"` silences the Codex warning for non-Codex users. Unset checks every agent; pane rows and status parsing are unaffected |

## Worktree spawn defaults

| Option                            | Default     | Description                                               |
| --------------------------------- | ----------- | --------------------------------------------------------- |
| `@agent-sidebar-default-agent`    | `claude`    | Agent launched by `n`&nbsp;(also accepts `codex`, `opencode`, `antigravity`) |
| `@sidebar_spawn_layout`     | `full`      | Window layout for spawned / resumed agent windows: `full` gives the agent the whole window (make your own splits); `split` restores the side-by-side layout — agent in a left one-third pane beside a blank shell |
| `@agent-sidebar-branch-prefix`    | `agent/`    | Branch prefix for new worktrees                           |
| `@agent-sidebar-worktree-dir`     | `.worktrees` | Repo-relative directory for sidebar-spawned worktrees; absolute paths and `..` are rejected |

## Status colors

| Option                            | Default         | What it paints                                                    |
| --------------------------------- | --------------- | ----------------------------------------------------------------- |
| `@sidebar_color_running`          | `114`&nbsp;(green)   | Running and background pane status text                             |
| `@sidebar_color_waiting`          | `221`&nbsp;(yellow)  | Waiting pane status text, the `ⓘ` menu-button label, and the notification attention flag |
| `@sidebar_color_idle`             | `110`&nbsp;(soft blue) | Idle pane status                                                |
| `@sidebar_color_error`            | `167`&nbsp;(soft red) | Error pane status text                    |
| `@sidebar_color_filter_inactive`  | `245`&nbsp;(mid gray) | Resting chyron text and dimmed metadata                          |

The done / waiting / failed chyron flash — the banner that fires when a turn finishes or needs attention — uses fixed built-in color ramps and does not follow these options; they paint row text only.

## Structural colors

| Option                     | Default              | What it paints                                                                                          |
| -------------------------- | -------------------- | ------------------------------------------------------------------------------------------------------- |
| `@sidebar_color_border`    | `240`&nbsp;(dark gray)    | Unfocused panel borders                                                              |
| `@sidebar_color_accent`    | `153`&nbsp;(pale sky blue) | Active pane marker, focused repo header, repo popup border — the brand color |
| `@sidebar_color_session`   | `39`&nbsp;(blue)          | Session name                                                                                            |
| `@sidebar_color_selection` | `239`&nbsp;(dark gray)    | Selected row background                                                                                 |
| `@sidebar_color_background` | unset          | Opt-in sidebar background. Unset keeps the terminal's own background — transparent terminals stay transparent. Set a 256-color index or `#RRGGBB` hex to paint the whole sidebar, popups and help overlay included |

## Agent colors

| Option                          | Default            | What it paints       |
| ------------------------------- | ------------------ | -------------------- |
| `@sidebar_color_agent_claude`   | `173`&nbsp;(claude orange) | Claude brand color   |
| `@sidebar_color_agent_codex`    | `141`&nbsp;(purple)     | Codex brand color    |
| `@sidebar_color_agent_opencode` | `74`&nbsp;(muted sky blue) | OpenCode brand color |
| `@sidebar_color_agent_hermes`   | `214`&nbsp;(orange)     | Hermes brand color   |
| `@sidebar_color_agent_antigravity` | `72`&nbsp;(muted jade) | Antigravity brand color |

## Text colors

| Option                         | Default          | What it paints                                                                                   |
| ------------------------------ | ---------------- | ------------------------------------------------------------------------------------------------ |
| `@sidebar_color_text_active`   | `255`&nbsp;(white)    | Primary text — active rows, counts, filtered repo label                                          |
| `@sidebar_color_text_muted`    | `252`&nbsp;(light gray) | Secondary text — tree branches, empty-state messages, dirty counts |
| `@sidebar_color_text_inactive` | `244`&nbsp;(mid gray) | Body text of unfocused pane rows — prompt / response, idle hint                                  |
| `@sidebar_color_window_header` | `249`&nbsp;(light gray) | Session-mode window headers (`index:name` under each session title). While one of the window's panes is focused, the header takes a lightened tint of the accent — brighter than the resting gray and a clear step off the session title's highlight |
| `@sidebar_color_port`          | `246`&nbsp;(light gray) | Port numbers                                                                                   |
| `@sidebar_color_wait_reason`   | `221`&nbsp;(yellow)   | Wait reason text                                                                                 |

## Task and sub-agent colors

| Option                          | Default           | What it paints        |
| ------------------------------- | ----------------- | --------------------- |
| `@sidebar_color_process`        | `207`&nbsp;(hot pink) | Process triangles — busy rows and the pulse peak on working tasks |
| `@sidebar_color_task_progress`  | `223`&nbsp;(pale yellow) | Task progress summary |
| `@sidebar_color_subagent`       | `73`&nbsp;(soft teal)  | Sub-agent tree        |

## Git colors

| Option                          | Default            | What it paints      |
| ------------------------------- | ------------------ | ------------------- |
| `@sidebar_color_branch`         | `109`&nbsp;(teal)       | Git branch name     |
| `@sidebar_color_diff_added`     | `114`&nbsp;(green)      | Ahead arrows        |
| `@sidebar_color_diff_deleted`   | `174`&nbsp;(terracotta) | Behind arrows       |

## Row markers and reserved colors

| Option                                | Default              | What it paints      |
| ------------------------------------- | -------------------- | ------------------- |
| `@sidebar_color_flag`                 | `208`&nbsp;(orange)  | Left-gutter marker on flagged rows (the `f` toggle) — wins over the active-pane accent |
| `@sidebar_color_commit_hash`          | `221`&nbsp;(yellow)  | Reserved — parsed but not rendered yet |
| `@sidebar_color_file_change`          | `221`&nbsp;(yellow)  | Reserved — parsed but not rendered yet |
| `@sidebar_color_pr_link`              | `117`&nbsp;(light blue) | Reserved — parsed but not rendered yet |
| `@sidebar_color_activity_timestamp`   | `109`&nbsp;(teal)    | Reserved — parsed but not rendered yet |

## Section titles

| Option                                | Default      | What it paints      |
| ------------------------------------- | ------------ | ------------------- |
| `@sidebar_color_section_title`        | `109`&nbsp;(teal) | Section titles      |

## Status icons

Any Unicode glyph works. Make sure the glyphs render in your terminal font.

Some fonts draw the default geometric shapes (`●` `◎` `◐`) wider than one
cell, so they bleed into the neighboring column (Berkeley Mono + Nerd Fonts
in Alacritty is a common case). Set `@sidebar_icon_set` to swap the whole
palette at once:

| Value   | Icons                                                                                          |
| ------- | ---------------------------------------------------------------------------------------------- |
| `nerd`  | Nerd Fonts glyphs (`nf-fa-circle` running, `nf-fa-bullseye` background, `nf-fa-adjust` waiting, `nf-fa-circle-o` idle, `nf-fa-times` error, `nf-fa-circle-thin` unknown, `nf-fa-check` done) — fitted to the cell by the patched font, so they don't overflow |
| `ascii` | Plain ASCII (`=` `*` `+` `~` `-` `x` `.`) — renders identically in every font                   |

Per-icon options below always win over the preset.

| Option                  | Default | Meaning                      |
| ----------------------- | ------- | ---------------------------- |
| `@sidebar_icon_running`    | `●`     | Running status icon          |
| `@sidebar_icon_background` | `◎`     | Background shell status icon |
| `@sidebar_icon_waiting`    | `◐`     | Waiting status icon          |
| `@sidebar_icon_idle`    | `○`     | Idle status icon             |
| `@sidebar_icon_error`   | `✕`     | Error status icon            |
| `@sidebar_icon_unknown` | `·`     | Unknown status icon          |
| `@sidebar_icon_done`     | `✓`     | Chyron "done" event glyph    |

## Internal options

Written and maintained by the plugin itself; no need to touch them.

| Option                          | Scope   | Purpose                                                                                                                                    |
| ------------------------------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| `@sidebar_last_window_width`    | window  | Last `window_width` observed by the `maintain-width` hook, so the auto-hide/restore decisions only fire on an actual crossing of the popup threshold |
| `@sidebar_auto_hidden`          | window  | Set after the `maintain-width` auto-hide closes a window's sidebar, cleared by every other close path; the same hook's restore direction reopens the split only while it is set |
| `@sidebar_saved_layout`         | window  | Layout snapshot taken before the sidebar split; legacy close-path fallback for windows whose live layout cannot be rebuilt (tmux < 3.8, zoomed/floating windows) — on tmux 3.8+ the close path preserves the current arrangement instead |
| `@sidebar_pid`                  | pane    | PID of the running sidebar process — the focus hook signals only panes whose PID is alive |
| `@sidebar_cursor`               | global  | Shared cursor row, written (debounced) as the selection moves and adopted at startup so every sidebar reopens on the same row |
| `@sidebar_repo_filter`          | global  | Shared repo filter — the active filter persists across sidebars and reopen |
| `@sidebar_compact`              | global  | Shared compact-mode value written by the `c` toggle |
| `@sidebar_show_windows`         | global  | Shared other-windows value written by the `w` toggle |
| `@sidebar_collapsed_groups`     | global  | JSON array of collapsed group keys written by `z` / `Z` |
| `@sidebar_todo_visible`         | global  | Shared TODO-panel visibility written by the `t` toggle (`@sidebar_todo_scope global` only) |
| `@sidebar_todo_hide_completed`  | global  | Shared hide-completed value written by the `H` toggle |
| `@sidebar_todo_wrap`            | global  | Shared TODO text-wrap value written by the `w` toggle while a TODO panel has focus |
| `@sidebar_switch_mru`           | global  | Quick-switcher jump history, most recent first (32 entries) — drives the alt-tab recency ordering |
| `@sidebar_layout_base`          | window  | Name of the last sidebar-aware builtin applied to the window (`prefix` + `M-1`…`M-5`); consumed by explicit `layouts --restore-base` and the legacy close-path fallback (ordinary closes preserve the current arrangement) |
| `@sidebar_layout_snapshot`      | window  | Raw `#{window_layout}` of the window as last observed by the maintain-width hook; the arrangement replay rescales it when the window changes size and refreshes it on every constant-size layout change. Cleared by every sidebar close path |
| `@agent_sidebar_dir`            | global  | Install directory of the plugin binary, recorded at load time so keybindings and hooks can call it by absolute path |

## Example config

```bash
# Behavior
set -g @sidebar_key T
set -g @sidebar_width 32
set -g @sidebar_position right
set -g @sidebar_notifications_events "stop,notification"
set -g @agent-sidebar-default-agent codex

# Colors
set -g @sidebar_color_accent 117
set -g @sidebar_color_agent_claude "#d97757"
set -g @sidebar_color_agent_opencode 39
# Opt-in sidebar background — leave unset to keep the terminal's own
# (transparent terminals stay transparent)
# set -g @sidebar_color_background "#1e1e2e"

# Icons
set -g @sidebar_icon_set nerd
set -g @sidebar_icon_running '▶'
set -g @sidebar_icon_error   '⚠'

run-shell ~/.tmux/plugins/tmux-agent-sidebar/tmux-agent-sidebar.tmux
```
