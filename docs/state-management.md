# State Management Architecture

Note: the fullscreen overview grid and the quick switcher
(src/cli/overview.rs, src/cli/switch.rs) are standalone popup processes
outside `AppState` — they keep their own local state and are out of scope
for this document.

## State Scope & Update Frequency

Every piece of state belongs to one of three scopes: **Global** (shared across all sidebar instances via tmux variables), **Per-pane** (keyed by tmux pane ID), or **Local** (single sidebar process only). The table below shows where each field lives, how often it updates, and what triggers the update.

### Global State (synced via tmux global variables)

Stored in `GlobalState`. Written to tmux on change, with the cursor save
debounced briefly so selection changes do not block redraw/input handling;
reloaded on SIGUSR1. `compact` follows the live `@sidebar_compact` value so
every sidebar renders the same density; `@sidebar_default_compact_view`
(default `off`) only seeds the mode while no live value exists yet, i.e.
before the first `c` toggle on a fresh tmux server.

A shared-option change propagates to every open sidebar two ways: the
changing sidebar broadcasts SIGUSR1 to all other live sidebar processes
(pid-identity-checked, popups included via their anchor pane), and any
SIGUSR1-driven refresh reloads the global options regardless of whether
the receiving sidebar's window is currently active. The reload cannot be
gated on window activation: `#{window_active}` is a per-session flag, so
a sidebar whose window leads an unfocused session never registers a
hidden→visible transition, and multi-client setups keep several windows
"active" at once. Because signals are edge-triggered and can be lost, the
snapshot worker also re-fetches the global options on a 5s floor, so every
instance converges without depending on catching a particular signal.
Cursor updates are deliberately not broadcast — they
fire on every navigation keystroke — and the runtime fold deliberately does
not adopt the shared cursor either: an index is only meaningful in the list
it was written against. On the SIGUSR1 focus-change reload both the cursor
row and the scroll offset are deliberately left alone: the user's last
selection and viewport are what they expect to come back to, and parking
the offset at the top used to make the viewport jump back down to the
preserved cursor on refocus when the context pane was unknown. The one
exception is the sidebar itself gaining focus: the transition tick instead
selects the row of the pane that held focus in this window just before the
jump (`select_focused_context_row`), so the list opens on the agent matching
the current tmux context — with the auto-scroll bringing that row into view.
Popups get the same treatment at startup, pinned to the pane they were
opened from, and so does a pane-mode sidebar: it opens unfocused, so the
shared cursor row it adopted is only a placeholder indexing another
window's list — the startup pass lands it on the window's context pane
instead (when that pane is unknown or filtered out, the adopted row rides
along, which is the intended landing behavior). A focus event is not a
user choice, so the selection is not
persisted to `@sidebar_cursor`. Window headers (the `index:name` rows under
a group title) are client-navigation, not selection: they map to `None` in
`line_to_row`, `jump_to_window` deliberately does not touch the cursor, and
their click persists nothing on purpose — it switches the tmux client and
stamps `focus_written_at`; the destination window's own sidebar owns its
cursor and reconciles it on the resulting focus event, in its own process.

| Field | Tmux Variable | Update Trigger | Description |
|-------|--------------|----------------|-------------|
| `selected_pane_row` | `@sidebar_cursor` | User input (j/k key); tmux write flushed after a short debounce | Cursor position in agent list; the cursor and the scroll offset are both preserved across unfocused reloads, and the cursor moves to the row of the pre-focus context pane when the sidebar itself gains focus |
| `repo_filter` | `@sidebar_repo_filter` | User input (repo popup) | Repository filter (All or specific repo) |
| `compact` | `@sidebar_compact` | User input (`c` key) | Compact one-line-per-pane rendering; the live value is shared by all open sidebars, and `@sidebar_default_compact_view` seeds it only before the first toggle |
| `group_by` | `@sidebar_group_by` | User input (`s` key) | Group panes by repo root or tmux session; the runtime toggle writes the shared value and broadcasts, matching `c` / `w` |
| `collapsed_groups` | `@sidebar_collapsed_groups` | User input (`z` / `Z` toggle, or a header click) | Group names folded to a header-only row, stored as a JSON array so names round-trip; persists across restarts and syncs to every open sidebar. `Z` folds everything from a fully expanded list and unfolds all once anything is folded. Cleared — locally and in the shared option, by every instance that observes it — when the grouping mode changes, since names are mode-specific |
| `show_windows` | `@sidebar_show_windows` | User input (`w` key) | Whether non-agent panes list under their window headers; the toggle writes the shared value and is restored on reopen. Landing default `@sidebar_default_show_windows` (default `off`) seeds it only while no live value exists |
| `todo_visible` | `@sidebar_todo_visible` | User input (`t` key, Global scope) | Whether the TODO panel is open; shared across sidebars in Global scope. Landing default `@sidebar_default_todo_visible` (default `off`) seeds it only while no live value exists |
| `todo_hide_completed` | `@sidebar_todo_hide_completed` | User input (`H` key) | Whether completed TODO items are collapsed; shared across sidebars. Landing default `@sidebar_default_todo_hide_completed` — the bundled conf seeds it `on`, so a fresh install starts with the section collapsed |
| `todo_wrap` | `@sidebar_todo_wrap` | User input (`w` key while a TODO panel has focus) | Whether TODO item text wraps across lines in the manual panel and the project section (off: one `…`-truncated line per item); shared across sidebars. Landing default `@sidebar_default_todo_wrap` — the bundled conf seeds it `on`, so wrapping is the fresh-install default |
| `todo_scope` | `@sidebar_todo_scope` | tmux.conf (seed) | Whether the panel's open/closed state is shared (`global`) or per sidebar (`local`); the item list is always shared. Config-time only |
| `project_todos_visible` | `@sidebar_project_todos_visible` | User input (`T` key) | Whether the project TODO section (the focused project's checklist file stacked above the manual panel) is shown; shared across sidebars. Landing default `@sidebar_default_project_todos_visible` — the bundled conf seeds it `on` (opt-out; the section only materializes when the focused project has a checklist file) |
| `session_windows` | `@sidebar_session_windows` | tmux.conf (read on every sync) | Session-mode window level: when grouped by session, each window's rows render under an `index:name` header (the `Session > Window > agent|process` hierarchy) that takes a lightened tint of the accent while one of the window's panes is focused. Config-time only — there is no runtime toggle. Default off |
| `worktree_windows` | `@sidebar_worktree_windows` | tmux.conf (read on every sync) | Repo-mode window level: when grouped by repo, each window's rows render under an `index:name` header (the `Repo > Window > agent|process` hierarchy) that takes a lightened tint of the accent while one of the window's panes is focused. Config-time only — there is no runtime toggle. Default off |
| `worktree_titles` | `@sidebar_worktree_titles` | tmux.conf (read on every sync) | Worktree row titles: an agent row whose session has no user-given name is titled by the linked worktree it works in (`@pane_worktree_name`) instead of the agent's auto-derived name, and the branch line drops the repeated worktree name. Config-time only — there is no runtime toggle. Default off |
| `preview_lines` | `@sidebar_preview_lines` | tmux.conf (read on every sync) | Line cap for the agent message preview (the prompt / response body wrapped under the status row); clamped to 1–10, default 2. Config-time only — there is no runtime toggle |
| sidebar mode | `@sidebar_mode` | `toggle-all` sweep | Server-global `open`/`closed` intent; consulted by the new-window and new-session hooks (falling back to `@sidebar_auto_create` while unset) so toggle-all covers windows and sessions created afterwards |

`selected_pane_row`, `repo_filter`, and `collapsed_groups` each have a corresponding `last_saved_*` marker to prevent sync conflicts — tmux only overwrites the local value when it differs from what this instance last wrote. `compact` is exempt: the live tmux value is adopted unconditionally so sidebars can never diverge on density.

### Per-pane State (keyed by pane ID)

Written by `cli/hook.rs` on agent events, read back every **1 second** by the
snapshot worker's single `tmux list-panes -a` query (`fetch_pane_listing`)
and folded into state on the render thread (`apply_session_refresh` →
`apply_snapshot`). The synchronous `refresh()` runs only at startup; the `s`
regroup requests a worker snapshot via `snapshot_now` and folds it on the
next tick.

Each pane's runtime data is split into two buckets:

| Source | Update Trigger | Description |
|--------|----------------|-------------|
| tmux pane options | Event-driven + cleanup on agent exit | Agent type, status, cwd, permission mode, prompt, subagents, worktree, etc. |
| `PaneRuntimeState` in `AppState` | Refresh cycle + cleanup on agent exit | `ports`, `command`, `task_progress`, `task_dismissed_total`, `inactive_since`, window-task/finished bookkeeping, `attention_since`, dead-scan / port-miss streaks |

Pane options written to tmux:

| Tmux Option | Update Trigger | Description |
|-------------|----------------|-------------|
| `@pane_agent` | Every identity-bearing event | Agent type ("claude" / "codex" / "opencode" / "hermes" / "antigravity") |
| `@pane_status` | Every event | Status ("running" / "background" / "waiting" / "idle" / "error") |
| `@pane_cwd` | SessionStart, UserPromptSubmit, Notification, Stop, StopFailure, PermissionDenied, CwdChanged | Hook-reported working directory (skipped when subagents are active). Preferred over tmux's `pane_current_path` when resolving `PaneInfo.path`. |
| `@pane_launch_cwd` | First hook event reporting a cwd (seed); fresh `startup` SessionStart (overwrite) | Launch-time working directory used as the repo-grouping anchor. Once seeded it survives mid-session `cd`s — an agent that moves into another checkout stays grouped under the repo it was launched in. Worktree payloads resolve to `original_repo_dir` so worktree spawns group under the main repo. Cleared on SessionEnd / teardown; a stale anchor from a hard-killed agent is replaced by the next `startup` SessionStart. |
| `@pane_permission_mode` | SessionStart, hook event | Permission mode |
| `@pane_prompt` | UserPromptSubmit, Stop | Latest prompt or response text |
| `@pane_prompt_source` | UserPromptSubmit, Stop | "user" or "response" |
| `@pane_started_at` | UserPromptSubmit (real prompts; also seeded by the first tool event when missing) | Unix epoch when the current run started; synthetic empty-prompt submits do not reset an existing value |
| `@pane_attention` | SessionStart, StopFailure, UserPromptSubmit, ActivityLog (clear; SessionStart's clear is skipped while subagents are live — a child's boot must not clear the parent's flag); Notification, PermissionDenied, TeammateIdle (`notification`); Stop (`done`, skipped when subagents are still live — the last SubagentStop's drain raises it when the deferred resolution lands) | Attention flag. `notification` = a hook wants the user's eye (waiting / permission / question / teammate idle); `done` = the turn finished and the output is unseen. The sidebar clears the flag when the user focuses the pane — reading the sidebar list does not count, and the clear is skipped entirely while the sidebar's session has no attached client (a detached sidebar must not consume a flag the user has not seen). A jump that lands the client on the pane (sidebar click, quick switcher, overview) also clears it in `select_pane`, so the flag is consumed even when the sidebar is closed. A new prompt / activity clears it on the hook side. |
| `@pane_wait_reason` | Notification (set); PermissionDenied, StopFailure, TeammateIdle (set); UserPromptSubmit, ToolStart, ActivityLog (clear) | Reason for waiting/error. Notification writes the agent's reason (`permission` / `permission_prompt` / `question` / ...); PermissionDenied writes `permission_denied`; TeammateIdle writes `teammate_idle:<name>`; StopFailure writes the error text. Cleared by a new prompt, a new tool attempt (Claude `PreToolUse`), or a tool result, except for OpenCode's `permission` / `question`, which stay sticky until the agent's explicit reply event (a synthetic empty `UserPromptSubmit`). |
| `@pane_bg_cmd` | ActivityLog (bg Bash), Refresh sweep (discover + clear), SessionEnd (clear) | Latest sanitized command of a Bash tool started with `run_in_background`. Its presence is the single source of truth for "live bg shell" — Stop routes to `background` while it is set, and the row body renders the command. Persists across UserPromptSubmit so shells spanning turns stay visible; overwritten by the next bg Bash. The refresh loop runs a `ps`-based liveness sweep each tick and clears the marker (plus downgrades `background → idle`) when the tracked process is gone. The same sweep also *discovers* untracked shells: a Claude shell-tool process (`zsh -c …/.claude/shell-snapshots/… && eval '<cmd>'`) alive under a Claude pane with no tracked command is adopted — healing spawn events the hook stream missed (routing gaps, crashed hooks, upgrades mid-spawn). Discovery skips running panes (a foreground tool call's shell has the same shape mid-execution), never overwrites a tracked command, and promotes status only `idle → background` (a `waiting` pane's prompt outranks any shell). Only the most recent bg Bash is tracked; older ones are not retained. |
| `@pane_bg_pid` | ActivityLog (bg Bash whose result carries a `pid`), Refresh sweep (clear), SessionEnd (clear) | PID of the process behind `@pane_bg_cmd`. Hermes' `terminal(background=true)` result reports it; Claude's `run_in_background` does not, so those spawns keep the string-match sweep. When present, the sweep's liveness check is a plain presence test for that PID in the full-`ps` snapshot — immune to quote stripping, `$(…)` substitution, arg reordering, and login-shell wrappers, none of which the raw-command-vs-ps-args match can survive. |
| `@pane_subagents` | SubagentStart/Stop | Comma-separated active subagent list. Liveness guard: non-empty ⇒ parent-owned identity writes are filtered, and a child's own `SessionStart` landing on the pane (env-scrubbed host routed via the subagent route, or an in-process child without an `agent_id`) is a no-op on the pane's run state — it must not idle out a deferred pane, reset the run clock, or re-stamp the notification run id. A guessed-route child `SessionEnd` is dropped for the same reason (the parent session did not end). Drained per SubagentStop. A parent Stop landing while children are still live keeps the list (async Task children outlive the parent's turn) and defers the pane's resolution to the last drain; the next `UserPromptSubmit` reclaims the pane by clearing whatever is left. |
| `@pane_stop_pending` | Stop (with live subagents), SubagentStop drain (clear), UserPromptSubmit (clear), teardown sweeps (clear) | Marker for a Stop that deferred to still-running subagents: the pane stays `running` and the final idle downgrade belongs to the last SubagentStop's drain, which keys off this marker to tell that state apart from a parent genuinely mid-turn. The marker is the drain's authority for the resolution: a status clobbered between the deferral and the drain (a child lifecycle event that slipped past the pane's guards) still resolves — `running` or `idle` both land idle + done, while `waiting` / `error` keep their own row ownership. |
| `@pane_subagent_routes` | SubagentStart (append), SessionEnd teardown (clear) | Comma-separated `Type:id` routing copy of every subagent session id the pane has spawned. Consulted by the pane-less hook fallback (`cli/hook/resolve`) after the liveness guard closes: async subagent hosts and bg-pty-host continuations keep firing env-scrubbed events after the parent's Stop and the child's SubagentStop. Cleared only on real session teardown. |
| `@pane_subagent_sessions` | SubagentStart (append), SubagentStop (drain), wherever `@pane_subagents` clears (clear) | Comma-separated `child_session_id:id` mapping recorded at subagent start. Hermes' `subagent_stop` payload carries the child's session id but never `child_subagent_id`, so a stop without an agent id resolves its drain key through this list instead of dropping (otherwise every Hermes child stop stranded its liveness entry and the row rendered a finished delegation as a phantom live subagent). Lives and dies with the liveness guard, unlike the routing copy: appended under the same per-pane flock, drained entry-by-entry as children stop. |
| `@pane_worktree_name` | SessionStart | Worktree name (if applicable); when the payload carries none, the basename of the linked worktree the pane's live directory is in |
| `@pane_worktree_branch` | SessionStart | Worktree branch (if applicable); when the payload carries none, the branch of the linked worktree the pane's live directory is in |
| `@pane_session_id` | SessionStart, UserPromptSubmit, Notification, Stop, StopFailure, PermissionDenied, CwdChanged | Agent-reported session id (skipped when subagents are active) |
| `@pane_session_title` | opencode `session.created` / `session.updated` (via the plugin shim) | Agent session title. Parsed straight into `PaneInfo.session_name` and rendered as the row title; takes precedence over the polled name map (Claude `/rename` labels plus Hermes session titles). Cleared when the pane switches sessions or its metadata is torn down. |
| `@pane_role` | Sidebar split creation | `sidebar` marker written on the sidebar pane itself; the listing excludes that pane from agent rows |
| `@sidebar_pid` | Sidebar startup, cleared on exit | This sidebar process's pid, written on the sidebar pane itself; `notify-focus` reads it to signal every live sidebar in the affected window for an instant refresh |
| `@pane_notification_run_id` | SessionStart, UserPromptSubmit | Epoch-ms run scope used to dedup desktop notifications |
| `@pane_os_notify_permission_required` / `@pane_os_notify_task_completed` / `@pane_os_notify_task_failed` | Desktop-notification stamp writes | Dedup stamps — the same event kind on a pane fires at most once every 120 s |
| `@pane_pending_session_end` / `@pane_pending_worktree_remove` | (legacy — no event sets them any more) | Swept on SessionStart and teardown |
| `@pane_last_cmd` / `@pane_last_exit` | `shell-exit.sh` shell integration (not the hooks) | Last shell command and its exit code for non-agent rows |
| `@sidebar_flagged` | Sidebar `f` toggle | `1` / `0` inbox-pin on the pane; dies with the pane |
| `@pane_name` | (no writer) | Read-side placeholder only — the hook-written title option is `@pane_session_title` |
| `@agent-sidebar-spawned` / `-from` / `-worktree` / `-branch` | Spawn flow (window options, not pane options) | Spawn provenance markers on the spawned agent's window: the truthy flag, the owning repo, and the worktree path / branch for worktree spawns (folder spawns write only the first two). Read back — via one shared `display-message` template — by the remove confirmation popup and the remove flow, which refuse cleanup unless the full set is present |

In-memory per-pane runtime state. Every field lives inside
`PaneRuntimeState` so the whole record is dropped together when its
pane disappears (`prune_pane_states_to_current_panes`).

| Field | Update Frequency | Description |
|-------|-----------------|-------------|
| `pane_states.map[...].ports` | Every 10s (port scan) | Listening localhost ports detected from the pane process tree |
| `pane_states.map[...].command` | Every 10s (port scan) | Best-effort commandline for the pane process tree, with tmux command fallback in the UI |
| `pane_states.map[...].task_progress` | Every 1s (refresh cycle) | Parsed from activity log — task list per pane |
| `pane_states.map[...].task_dismissed_total` | On task completion | Tracks dismissed completed-task counts |
| `pane_states.map[...].inactive_since` | On status change | Debounce timestamp (3s grace before hiding tasks) |
| `pane_states.map[...]` | On every refresh | Per-pane runtime: task progress, ports, dead-scan streak, activity-log mtime |
| `pane_states.map[...].task_progress_log_mtime` | Every 1s (refresh cycle) | mtime of the task-progress log last parsed; skips re-parsing when unchanged |

Per-pane file-based state:

| File | Update Trigger | Read Frequency | Description |
|------|---------------|----------------|-------------|
| `$XDG_RUNTIME_DIR/tmux-agent-activity_{pane_id}.log` (fallback `/tmp`) | Each ActivityLog event | Every 1s | Tool usage log (`epoch-seconds\|tool\|label`; legacy `HH:MM\|tool\|label` lines still parse, with their date treated as unknown and sorted oldest), capped at 200 lines (rewritten in place once it passes 210) |
| Project checklist file (first of `todos.txt`, `todo.txt`, `todos.md`, `todo.md`, `tasks.txt`, `task.txt`, `tasks.md`, `task.md`, case-insensitive, at the focused project's repo root) | The project's own tools (agents, editors) write it; the sidebar writes only the characters between a toggled line's `[ ]`/`[x]` brackets, atomically (temp + rename, file mode preserved) after re-verifying the line is unchanged | `stat` every 1s (reload when mtime+size moved); re-discovered when the focused project changes | The flat checklist rendered in the section stacked above the manual TODO panel (see `ProjectTodoState`) |

### Local State (single sidebar process only)

| Field | Update Frequency | Description |
|-------|-----------------|-------------|
| `repo_groups` | Every 1s | Panes grouped by git repo root (built from the worker-fed snapshot via `apply_session_snapshot`, not stored separately as a session list). The path fed into repo resolution is the launch anchor `@pane_launch_cwd` when set, falling back to the live cwd — so mid-session `cd`s into other checkouts don't regroup the pane |
| `focus_state.focused_pane_id` | Every 1s, plus immediately on user-initiated in-window pane jumps | Currently focused agent pane; a jump whose target lives in another tmux window leaves this sidebar's own-window context intact so tabbing back never marks the destination window |
| `focus_state.proxy_focused_pane_id` | Every 1s, cleared immediately on user-initiated pane jumps | Agent pane standing in for the cursor while it sits on a non-agent pane whose row is hidden: the first agent sharing the cursor's window. Applied by the render layer only while the `w` toggle keeps window rows hidden |
| `focus_state.sidebar_focused` | Every 1s | Whether sidebar pane itself has focus |
| `focus_state.focus` | On user input | UI focus: `Panes` / `Todos` / `ProjectTodos`; input also triggers an immediate redraw so focus changes appear without waiting for the next poll tick. `Todos` survives a sidebar blur/refocus — coming back restores the keyboard context the user left, the same philosophy as the preserved cursor; the release path is the panel closing (locally or via a shared-visibility adoption), which hands focus back to `Panes`. `ProjectTodos` is the project checklist section stacked above the manual panel; the j/k walk moves `Panes → ProjectTodos → Todos` as one continuous list (the manual panel is pinned to the very bottom so its position never jumps when focus changes projects) |
| `focus_state.prev_focused_pane_id` | Every 1s | Previous focused pane ID (for detecting focus changes) |
| `todos` | Every 1s (stamp poll); every mutation | `TodoState`: all named lists parsed from the shared file (`# name` headers start a list; items before the first header are the implicit `default` list), the per-instance `active` list index (preserved by name across external reloads, clamped when the list disappears), selection, add/edit/list-name buffers (`a` adds an item; `l` enters list mode, whose `c` / `r` name and rename lists on the `#` line and whose `e` opens the file in `$EDITOR`), the cross-list move picker (list mode's `m`), list deletion (list mode's `d` — not undoable), undo history (cleared on a list switch, list deletion, and by external writes; move entries carry their source/target list names), and the wrap memos. Every mutation rewrites the whole file through the flock + atomic-rename path; `Tab` / `Shift+Tab` cycle lists per instance. Action feedback (move/clear hints, refusals) surfaces as free-text chyron messages in the header row, never as the bottom flash banner — the banner paints over the panel's own rows. Two in-flight latches (`resume_in_flight`, `editor_in_flight`) gate the `r` resume launch and the list-mode `e` editor hand-off so a second keypress cannot double-fire while the popup op is pending |
| `now` | Every 1s | Current Unix epoch |
| `scrolls.panes` | On user input / render | Agent list scroll position |
| `project_todos` | Every 1s (stamp poll; checklist-less projects re-discover at most every 15s); focus moves and toggles re-load | `ProjectTodoState`: the focused project's checklist items (with file line numbers), discovered path, stamp, selection, error, and wrap memo. Written back into the project's file on toggle (guarded: the line must be unchanged since the parse). Follows `resolve_project_dir`: focused pane's repo group, then its window row, then the proxy focus, then the cursor's group |
| `search` | On user input | Per-sidebar `/` query and whether the input line is open. Not broadcast: the query is transient. The cursor the user had before `/` is captured on a fresh open and restored by pane id on Esc; a jump or a plain navigation move supersedes the capture |
| `collapsed_cursor_group` | On fold/unfold via `rebuild_row_targets` | Group that swallowed the cursor when every row is hidden behind folds; lets `z` keep resolving the right fold with nothing visible. Across an empty list it survives only while the emptiness is fold-made — a repo-filter- or search-emptied list clears it, so a park hidden by a filter cannot silently die on the next refill. Transient, like the cursor |
| `theme` | Once at startup | Color theme from tmux `@sidebar_color_*` variables |
| `popup` | On user input / render | `PopupState` enum: `None` / `Repo` / `SpawnInput` / `Help` / `RemoveConfirm` / `TodoMoveList` (the list-mode move-to-list picker) / `ClientDetachConfirm` (the header `⚠` warning's confirm dialog, pinning the mobile ttys the question is about). Enforces "at most one popup open" via the type system. `Repo` carries a `scroll` the renderer owns: it clamps the value and keeps the selection inside the window each frame, so the popup scrolls todo-style (`N more ↓` indicator) instead of clipping the tail |
| `popup_op_seq` / `popup_op_active` | On popup-op dispatch / apply | Monotonic dispatch counter and the id whose result may still mutate the popup. `start_popup_op` stamps each worker result with the next id; `apply_popup_op_result` drops stale results (popup closed or replaced) and flashes a stale success instead of dropping it silently. Closing or reopening the modal invalidates the id |
| `flash` | On user feedback, cleared by expiry | Transient banner (`Flash`: severity + text + expiry) for spawn / remove / resume feedback. Severity travels with the message (`set_flash` = info, `set_flash_error` = error); the renderer colors by severity, never by substring-sniffing the text. The todo yank (`y`) deliberately does not use the banner — it would cover the sidebar's last row — and lights the yanked row's text in the accent instead (`todos.yank_flash`, a 1 s index+text-keyed stamp) |
| `layout` | Every frame (render) | `FrameLayout` sub-struct bundling the ephemeral fields the UI rewrites every frame for click hit-testing: `pane_row_targets`, `group_starts` (visible group headers and their first row, used by `[` / `]`), `line_to_row`, `toolbar_row`, `banner_width`, `menu_button_col` (the merged `ⓘ` menu button in the header row), `connection_targets` (the Connections section's detach actions: per-client `[detach]` rows plus the detach-all-mobile row), `client_detach_targets` (the detach confirm dialog's `[y]`/`[n]` rows), `repo_spawn_targets`, `spawn_remove_targets`, `group_header_targets` (fold toggles), `window_header_targets` (`index:name` rows jump the tmux client to that window), `todo_row_targets`, `todo_input_rect`, `todo_area`, `flash_rect` |
| `notices` | Once at startup / on copy | `NoticesState` sub-struct: `missing_hook_groups`, `claude_plugin_status`, `claude_settings_has_residual_hooks`, `claude_plugin_notice`, `enabled_agents`, `copy_targets`, `copied_at`. The menu button's column lives in `layout.menu_button_col` |
| `timers` | Refresh cycle | `RefreshTimers` sub-struct gating periodic work: `last_port_refresh`, `port_scan_initialized`, `last_bg_shell_sweep`, `last_approval_scan`, `approval_scan_initialized` |
| `spinner_frame` | Every 200ms (animation) | Spinner animation frame counter |
| `icons` | Once at startup | `StatusIcons` theme (overridable via tmux options) |
| `tmux_pane` | Once at startup | This sidebar's own tmux pane ID |
| `version_notice` | Once at startup (bg fetch) | GitHub release update notice, `None` when up-to-date |
| `clients` | Every 1s (snapshot tick) | Attached tmux clients from one `list-clients` per tick (`ClientInfo`: tty, width/height, session, termname, control-mode flag), fetched by the snapshot worker next to `list-panes`; a failed fetch holds the last-known-good listing. Drives the header's `⚠` mobile-client warning (a client narrower than `global.popup_max_width` — the shared `@sidebar_popup_max_width` threshold — counts as mobile): clicking it opens a `ClientDetachConfirm` dialog that pins the mobile ttys, and the detach only runs on confirm. Also drives the menu's Connections section. `shows_client_warning` stays false in popup mode: the popup's own client is the narrow one |
| `sessions.names` | Every 10s (background thread) | `session_id → session name` map; scanned by `session_poll_loop` in `app/workers.rs` so the TUI thread never blocks on filesystem/subprocess I/O. Covers Claude `/rename` labels (`~/.claude/sessions/*.json`), Hermes session titles (`~/.hermes/state.db`), Antigravity conversation titles (`~/.gemini/antigravity-cli/conversation_summaries.db`), and OpenCode session titles (`~/.local/share/opencode/opencode.db`) — the dbs via read-only `sqlite3` probes; Codex has no session-title store. Re-applied to every pane on every tick because the snapshot rebuild wipes labels |
| `other_windows` | Every 1s (snapshot) | Non-agent windows sharing a repo with the listed agents, keyed by the same repo key as `repo_groups` (the `w`-mode window rows' data source) |
| `git_info_cache` | 10s TTL per path (60s for paths that resolved to no git info, 30s backoff after a resolve that hit the git subprocess deadline; git-info resolver worker); primed synchronously by the first snapshot | Resolved git metadata per pane working directory (`PaneGitInfo`: repo root, branch, dirty, ahead/behind), consumed by `group_panes_by_repo` — after the synchronous prime the render thread never spawns git for grouping. A non-repo path costs two rev-parse probes and no `status`/`rev-list`; the stretched TTL keeps a slow mount (CIFS weights dir) from being re-probed every 10s forever. Probes are deduped across sidebar instances through a shared runtime-dir store (`src/git_info_store.rs`): the worker consults the other instances' fresh entries before probing and writes every probed entry back, so a path costs ~1 probe per cycle machine-wide instead of one per instance |
| `pending_port_scan` / `pending_approval_scan` | Queued by the 1s tick, drained by the event loop | Scan targets handed to the port-scan worker and to the Antigravity approval-prompt capture worker (the approval queue carries each pane's snapshot-time waiting flag so the worker heals only panes that were waiting) |
| `chyron` | Event-driven, per tick | `ChyronState`: the most recent agent transition (turn finished / waiting / failed) plus free-text info messages, rendered with a flash → hold → fade lifecycle in the header row. Transient like `search` |
| `popup_mode` | Once at startup | Running inside a tmux popup on a narrow (mobile) viewport (`SIDEBAR_POPUP=1`, set by the `toggle` subcommand); forces window-active/focused semantics so the compact viewport stays readable |
| `window_has_no_other_panes` | Every 1s (snapshot) | Whether the sidebar's window holds no pane but its own; the event loop self-closes the instance on it (a stranded sidebar would render full-window) because the pane-exited hook's `#{window_id}` expansion is unreliable |
| `own_pane_cwd` | Every 1s (refresh loop) | Path the TUI process chdirs to after each applied snapshot, so tmux's `automatic-rename` never renames the window after the sidebar pane's own directory. The chdir is skipped while the applied directory already equals the target — a slow mount is never path-resolved every tick |
| `quit_requested` | On `q` | Set by key handlers; the event loop exits after draining input — `display-popup -E` tears the popup down, and the pane-mode sidebar pane closes with the process |
| `snapshot_now` | On grouping-affecting input (`s`, filter changes) | Requests the next snapshot immediately instead of waiting for the periodic tick; the event loop fires and clears it so the apply lands off the input thread |

---

## Update Cycle Summary

```
┌─────────────────────────────────────────────────────────────┐
│  Every frame (~200ms)                                       │
│  layout.* (rebuilt by ui::draw), spinner animation          │
├─────────────────────────────────────────────────────────────┤
│  Every 1s (snapshot tick, worker-fed)                       │
│  SnapshotRequest → snapshot_poll_loop → fetch_pane_listing, │
│  fetch_client_listing → apply_client_listing (clients);     │
│  apply_session_refresh / apply_snapshot: repo_groups,       │
│  focus_state.focused_pane_id, proxy_focused_pane_id,        │
│  layout.pane_row_targets, task_progress, chyron             │
│  transitions (baseline map diff), TODO file reload (one     │
│  stat per tick),                                            │
│  project checklist poll (stat, or a read_dir while the      │
│  focused project has no checklist),                         │
│  queue_port_scan_if_due, queue_approval_scan_if_due,        │
│  sweep_dead_bg_shells_if_due                                │
├─────────────────────────────────────────────────────────────┤
│  Every 2s (approval scan worker)                            │
│  Antigravity approval-prompt capture scan → waiting state   │
├─────────────────────────────────────────────────────────────┤
│  Every 5s (bg-shell sweep)                                  │
│  ps liveness for tracked background shells; dead shells     │
│  clear @pane_bg_cmd / @pane_bg_pid and downgrade to idle    │
├─────────────────────────────────────────────────────────────┤
│  Every 10s (port scan, background)                          │
│  pane_states.map[..].ports, agent liveness cleanup          │
├─────────────────────────────────────────────────────────────┤
│  Every 10s (session_names background thread)                │
│  sessions.names map populated by session_poll_loop          │
├─────────────────────────────────────────────────────────────┤
│  Once at startup                                            │
│  theme, notices.claude_plugin_*,                            │
│  notices.claude_settings_has_residual_hooks,                │
│  notices.claude_plugin_notice, notices.missing_hook_groups  │
├─────────────────────────────────────────────────────────────┤
│  Every 10s TTL per path (git-info resolver worker; 60s for  │
│  no-git-info paths, 30s backoff after a timeout)            │
│  PaneGitInfo (repo root, branch, dirty, ahead/behind)       │
├─────────────────────────────────────────────────────────────┤
│  On SIGUSR1 (tmux focus change)                             │
│  GlobalState reloaded from tmux variables                   │
├─────────────────────────────────────────────────────────────┤
│  Event-driven (agent hooks)                                 │
│  @pane_* tmux options, activity log files                   │
├─────────────────────────────────────────────────────────────┤
│  On user input                                              │
│  focus_state.focus, scrolls.panes,                          │
│  GlobalState fields, popup (PopupState enum),               │
│  immediate selection / active-pane redraw                   │
├─────────────────────────────────────────────────────────────┤
│  Every frame (render)                                       │
│  layout.line_to_row, layout.menu_button_col,                │
│  popup area (Repo/SpawnInput/Help/RemoveConfirm/            │
│  TodoMoveList variants),                                    │
│  notices.copy_targets, layout.connection_targets            │
└─────────────────────────────────────────────────────────────┘
```

---

## Data Flow

```
Agent hooks (hook.sh)
  → CLI `hook` subcommand (cli/hook.rs)
    → resolve_adapter() (event.rs) → adapter.parse() → AgentEvent
    → resolve_hook_pane() (cli/hook/resolve.rs) ← the hermes TUI session
      map first (hermes fires hooks from its shared gateway daemon, so
      $TMUX_PANE is whatever pane launched the gateway; each TUI exports
      its active session id next to TMUX_PANE in /proc instead), then
      $TMUX_PANE, or a session-id fallback, then a process-ancestry walk
      when the session id matches no pane (Claude bg-pty-host
      continuation forks / async subagent hosts; the walk requires the
      ancestor's TMUX socket to match the hook's own)
    → handle_event() writes @pane_* tmux options + /tmp activity log files
                        ↓
TUI main loop (app::run in app.rs; submodules app/{setup,workers,input,render})
  → startup plugin-state reads (cli/plugin_state.rs)
    → installed_plugins.json / ~/.claude/settings.json
    → initializes Claude notices state once
                        ↓
  → every 1s: SnapshotRequest → snapshot_poll_loop (app/workers.rs)
    → fetch_pane_listing() (tmux/query.rs) ← reads @pane_* via `tmux list-panes -a`
    → apply_session_refresh() / apply_snapshot() (state/refresh.rs)
      (the synchronous refresh() runs only at startup; the `s` regroup
       requests a worker snapshot via `snapshot_now` and folds it on the
       next tick)
    → group_panes_by_repo() (group.rs)
    → rebuild_row_targets()          ← applies GlobalState filters
    → refresh_task_progress()        ← updates PaneRuntimeState.task_progress
    → queue_port_scan_if_due()       ← hands a scan to the port worker every 10s;
      apply_process_snapshot() applies the result — updates PaneRuntimeState
      ports/command, and advance_dead_scan_streaks() detects dead panes and
      clears stale tmux metadata (teardown requires two consecutive dead
      scans; `dead_scan_streak` tracks the miss count)
                        ↓
  → git_info_rx.try_recv()           ← receives path→PaneGitInfo from resolver worker
  → notices popup render/copy state  ← derived from AppState plugin fields
                        ↓
  → ui::draw() renders frame         ← reads all AppState fields
```

---

## Key Types

```rust
enum Focus { Panes, Todos, ProjectTodos }
enum RepoFilter { All, Repo(String) }

/// Top-row event channel (see docs/superpowers/specs/
/// 2026-11-15-agent-chyron-design.md). Event-driven, per tick.
struct ChyronState { current: Option<ChyronEvent> }
struct ChyronEvent { pane_id: String, kind: ChyronKind, label: String, shown_at: Instant }
enum ChyronKind { Done, Waiting, Failed, Info }
enum PaneStatus { Running, Background, Waiting, Idle, Error, Unknown }
enum AgentType { Claude, Codex, OpenCode, Hermes, Antigravity, Unknown }
enum PermissionMode { Default, Plan, AcceptEdits, Auto, DontAsk, BypassPermissions, Defer }

/// At-most-one popup state. The enum encodes both which popup is open
/// and its per-popup data so the invariant is checked by the type system.
enum PopupState {
    None,
    Repo { selected: usize, scroll: usize, area: Option<Rect>, repo_start: u16 },
    /// Modal text input shown when the user spawns a new agent (`n` / `+`).
    SpawnInput {
        input: String,
        target_repo: String,
        target_repo_root: String,
        target_session: String,
        kind_idx: usize,
        agent_idx: usize,
        field: SpawnField,
        /// Seeded by the todo panel's `p` (spawn-with-task): the item's
        /// text is delivered to the agent after launch instead of typed.
        with_prompt: bool,
        anchor_y: Option<u16>,
        error: Option<String>,
        working: Option<&'static str>,
        area: Option<Rect>,
    },
    /// Scrollable keyboard reference (`?`, or the repo menu's Help
    /// entry); the renderer writes back content / viewport each frame
    /// for scroll clamping. Any click closes it.
    Help { area: Option<Rect>, scroll: u16, content: u16, viewport: u16, cache: Option<HelpLineCache> },
    /// Confirmation prompt shown when the user removes a spawn-created pane.
    RemoveConfirm {
        pane_id: String,
        label: String,
        has_worktree: bool,
        warning: Vec<String>,
        error: Option<String>,
        working: Option<&'static str>,
        area: Option<Rect>,
    },
    /// List mode's move-to-list picker (`m`): moves the selected todo
    /// item to another named list. `expected_text` guards against the
    /// item changing between open and confirm.
    TodoMoveList {
        item_index: usize,
        expected_text: String,
        selected: usize,
        scroll: usize,
        area: Option<Rect>,
    },
}

struct ScrollState {
    offset: usize,
    total_lines: usize,
    visible_height: usize,
    /// Render-time auto-scroll only re-anchors the viewport while this
    /// is set: keyboard / focus / click selection moves set it, a
    /// mouse-wheel scroll clears it (B-17 — the wheel used to fight the
    /// next frame's auto-scroll).
    follow_selection: bool,
}


struct PaneRuntimeState {
    window_task_command: Option<String>,
    window_task_since: Option<u64>,
    window_finished: Option<WindowFinished>,
    attention_since: Option<u64>,
    ports: Vec<u16>,
    command: Option<String>,
    task_progress: Option<TaskProgress>,
    task_dismissed_total: Option<usize>,
    inactive_since: Option<u64>,
    task_progress_log_mtime: Option<SystemTime>,
    dead_scan_streak: u32,
    port_miss_streak: u32,
}

/// Wraps `PaneRuntimeState` per pane. Methods delegate to the
/// underlying `HashMap`.
struct PaneRuntimeMap {
    map: HashMap<String, PaneRuntimeState>,
}

/// Focus-related fields grouped so UI code can pass them as a single
/// sub-struct rather than juggling four flat fields.
struct FocusState {
    sidebar_focused: bool,
    window_active: bool,
    focus: Focus,
    focused_pane_id: Option<String>,
    focus_written_at: Option<Instant>,
    proxy_focused_pane_id: Option<String>,
    prev_focused_pane_id: Option<String>,
    /// Pane ids in the sidebar's own window from the last snapshot;
    /// guards the optimistic jump write so a cross-window jump cannot
    /// repoint this sidebar's focused/active window.
    own_window_pane_ids: HashSet<String>,
}

struct ScrollStates {
    panes: ScrollState,
    todos: ScrollState,
    project_todos: ScrollState,
}

/// Session-name map scanned by a background thread so the TUI thread
/// never blocks on the agents' own session stores (Claude's JSON files,
/// Hermes / Antigravity / OpenCode sqlite3 probes).
struct SessionNamesState {
    names: HashMap<String, String>,
    derived: HashSet<String>,
}

/// Frame-scoped render output cached for click hit-testing. Rewritten
/// every frame by the UI layer; consumed by mouse/keyboard handlers
/// before the next render.
struct FrameLayout {
    pane_row_targets: Vec<RowTarget>,
    group_starts: Vec<GroupStart>,
    line_to_row: Vec<Option<usize>>,
    menu_button_col: Option<u16>,
    toolbar_row: u16,
    banner_width: Option<u16>,
    repo_spawn_targets: Vec<RepoSpawnTarget>,
    spawn_remove_targets: Vec<SpawnRemoveTarget>,
    group_header_targets: Vec<GroupHeaderTarget>,
    window_header_targets: Vec<WindowHeaderTarget>,
    todo_row_targets: Vec<TodoRowTarget>,
    todo_input_rect: Option<Rect>,
    todo_area: Rect,
    project_todo_row_targets: Vec<TodoRowTarget>,
    project_todo_area: Rect,
    flash_rect: Option<Rect>,
}

/// Periodic-refresh bookkeeping. session_names refresh is intentionally
/// NOT here — it lives in a dedicated background thread so the TUI
/// thread never performs blocking filesystem I/O.
struct RefreshTimers {
    last_port_refresh: Instant,
    port_scan_initialized: bool,
    last_bg_shell_sweep: Option<Instant>,
    last_approval_scan: Instant,
    approval_scan_initialized: bool,
}

/// All fields for the notices section of the repo popup. The menu
/// button's column lives in `FrameLayout.menu_button_col`.
struct NoticesState {
    missing_hook_groups: Vec<NoticesMissingHookGroup>,
    claude_plugin_status: ClaudePluginStatus,
    claude_settings_has_residual_hooks: bool,
    claude_plugin_notice: Option<ClaudePluginNotice>,
    enabled_agents: Vec<String>,
    copy_targets: Vec<NoticesCopyTarget>,
    copied_at: Option<(String, Instant)>,
}
```

---

## State Invariants

1. `selected_pane_row` is clamped in `rebuild_row_targets()`: reset to 0 when `layout.pane_row_targets` is empty, otherwise clamped to the last valid index
2. Task progress has a 3-second debounce — prevents flicker when agent briefly pauses
3. Global state syncs via tmux variables — enables coordination across sidebar instances
4. Scroll positions are independent — the pane list and the TODO panel each own a `ScrollState`
5. `layout.line_to_row` is rebuilt every frame — ensures accurate click routing
6. Pane runtime state is pruned when the pane disappears — prevents stale per-pane ports and task progress from surviving after the agent is gone
7. At most one popup is open at a time — enforced structurally by the `PopupState` enum, not by parallel boolean flags
8. Hook-based cleanup wins when available; pid-based cleanup is a slower fallback that removes panes when the agent process is gone but the hook did not fire
9. `proxy_focused_pane_id` is resolved per snapshot and cleared by deliberate jumps; the render layer applies it only while the `w` toggle hides window rows, so a stale cache can never double-light an agent next to its window row
10. A popup-op result only lands while its dispatch id is still the active one — a modal closed with Esc or replaced by a newer op invalidates the id, so a late result can never close or clobber an unrelated popup; a stale success flashes instead of vanishing
11. Wheel events never move the hidden background list while a popup is open; with the help overlay up, the wheel scrolls the overlay instead
