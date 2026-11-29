# Codebase Audit: Remaining Bugs, Jank & Polish Laundry List

**Date:** 2026-11-28  
**Audited commit:** `3bc2fb9` (`main`, post PR `#177` and PR `#178`)  
**Mode:** Read-only investigation; every finding below is confirmed present in code at `HEAD`.  
**Companion report:** `docs/analysis-open-weights-failure-modes-2026-11-28.md` (strategic failure-mode analysis & guidance playbook).

---

## Summary & Triage Overview

| Priority | Count | What's in it |
|---|---:|---|
| **P0 — Critical / Production-Broken** | **9** | Actively broken in production right now (7/8 batched tmux reads broken, native Claude/`agy` wiped every 20s, notification dedup 100% dead, chyron rainbow colors, 3 layout-replay bugs, overview broken grouping & 500ms lag) |
| **P1 — High-Impact State, Race & Jank** | **13** | Locks dropped before writes, OpenCode multi-project clobbering, subagent leaks, search/session-name desync, startup wiping `@sidebar_repo_filter`, 1–3×/sec tmux spam on focused shells, scroll fighting wheel, 5 Hz TODO oscillation, Repo popup panic, hidden TODO mutations, toggles reverting for 5s, main-thread blocking spawns |
| **P2 — Medium Correctness, Parity & Jank** | **26** | Claude/Codex/Hermes/OpenCode/Antigravity wire & parity gaps, `SQLITE_BUSY` title wipes, `own_tmux_socket` path bug, dead window-visibility reload, proxy-focus hijack, resize/key-release bugs, TODO/chyron/branch UI glitches, `layouts`/`overview`/`switch`/`worktree`/`capture`/`conf` bugs |
| **P3 — Low, Polish, Config/Doc Drift & Test Hygiene** | **16** | Visual polish, idle wakeups, minor CLI/input edges, option default contradictions, doc drift, `tests/capture_tests.rs` safety violation, temp-dir leaks, stray local files |

---

## Quick-Reference Index (P0 & P1)

| ID | Priority | Area | Location | One-Line Summary |
|---|---|---|---|---|
| **B-01** | P0 | Tmux IPC / State | `src/tmux/options.rs:605-606` | `get_pane_options()` omits trailing `\n` trim, silently breaking 7 of 8 production callers |
| **B-02** | P0 | Process / State | `src/process.rs:546-560` | `argv_tokens_match_agent` rejects bare `argv[0]`, wiping live native Claude & `agy` every 20s |
| **B-03** | P0 | Notifications | `src/desktop_notification.rs:220,260-270` | `encode_stamp` uses `\|`, which `set_pane_option` strips → 100% broken dedup/cooldown |
| **B-04** | P0 | UI Jank | `src/ui/colors.rs:258-259,275-277` | `chyron_color` returns `Color::Indexed(idx)` instead of `ramp[idx]` → ANSI green + rainbow fade |
| **B-05** | P0 | Layouts | `src/cli/layouts.rs:727-741` | `write_cell` resets `offset = 0` on nested nodes → invalid `x`/`y` on 3-level layouts |
| **B-06** | P0 | Layouts | `src/cli/layouts.rs:600-620` | `stamp_indices` ignores non-sidebar `leaf.id` → physically swaps panes on resize replay |
| **B-07** | P0 | Layouts | `src/cli/layouts.rs:1389-1395` | `spread_proportional` underflows `avail64 - assigned` when 2+ narrow panes clamp to 1 |
| **B-08** | P0 | Overview | `src/cli/overview.rs:1104-1108` | `show-options -g` missing `-v` → `@sidebar_group_by session` 100% broken in overview |
| **B-09** | P0 | Overview / Jank | `src/cli/overview.rs:692-706,788-798` | `run_tui` drains worker after refresh check & sleeps 500ms → flashes empty & halves FPS |
| **B-10** | P1 | Hooks / Race | `src/cli/hook/context/location.rs:190-240` | `sync_pane_location` drops `with_subagent_lock` before `apply_pane_options` writes |
| **B-11** | P1 | OpenCode / Race | `.opencode/plugins/tmux-agent-sidebar.js:246,257,824-841` | Module-global `resolveSessionTitle`/`routeSessionId` clobbered across projects in daemon |
| **B-12** | P1 | Hooks / State | `src/cli/hook/handlers/run.rs:397-427` | `on_stop_failure` doesn't clear `@pane_subagents`, stranding guard & blocking `SessionEnd` |
| **B-13** | P1 | Hooks / Drift | `src/adapter/claude/mod.rs:56`, `src/cli/hook.rs:124-265` | `agent_id` extracted on 9 events then discarded (`..`), letting subagents clobber parent pane |
| **B-14** | P1 | State / UI Jank | `src/state/refresh.rs:166,694-705` | `rebuild_row_targets` runs before `refresh_session_names` → search targets desync on every tick |
| **B-15** | P1 | State / UI Jank | `src/app/setup.rs:21,39`, `src/app.rs:385-390,465-474` | Cold `git_info_cache` globally resets `@sidebar_repo_filter` on startup + ~2s layout jump |
| **B-16** | P1 | Perf / Race | `src/state/refresh.rs:266-330,538` | `mark_window_finished_seen` spawns 1–3 sync `tmux` cmds/tick on focused shells + kills 5s flash |
| **B-17** | P1 | UI Jank | `src/state/layout.rs:578-602`, `src/ui/panes.rs:725-758`, `todo.rs:492-507` | Render-time auto-scroll fights mouse-wheel scrolling and snaps back whenever panel is focused |
| **B-18** | P1 | UI Jank | `src/ui/panes/todo.rs:492-502` | TODO viewport ping-pongs at 5 Hz when a single wrapped item exceeds viewport height |
| **B-19** | P1 | UI / Crash | `src/ui/panes.rs:593-601,643-645` | Unclamped `PopupState::Repo.selected` underflows `repos.len() - (scroll + list_rows)` |
| **B-20** | P1 | State / Data | `src/state/todo.rs:343-348,988-1052,1187-1193` | Hidden completed TODOs silently deleted/toggled/yanked/resumed when panel looks empty |
| **B-21** | P1 | State / Race | `src/state/global.rs:685-707,737-756` | In-flight `SnapshotRaw` globals revert `c`/`w`/`t`/`H`/`s` toggles & folds for up to 5s |
| **B-22** | P1 | Perf / State | `src/state/refresh.rs:569-592,1083-1108`, `input.rs:256`, `focus.rs:254`, `todo.rs:121` | Remaining sync main-thread spawns (`clear_dead_agent_metadata` + 4 leaked keys, Claude-only `ps`, `s`, `Enter`, `flock`/`fsync`) |

---

## P0 — Critical / Broken-in-Production Bugs

### B-01. `get_pane_options()` does not strip trailing `\n` from `tmux display-message -p`, silently breaking 7 of 8 production callers
- **Location:** `src/tmux/options.rs:584-609` (specifically lines `605-607`)
- **Affected callers:**
  1. `src/app/workers.rs:410-415` (`flag_waiting`)
  2. `src/app/workers.rs:441-446` (`clear_waiting`)
  3. `src/state/refresh.rs:1171-1174` (`clear_dead_bg_shells`)
  4. `src/cli/hook/activity.rs:155-164,227-232` (`handle_activity_log`)
  5. `src/cli/hook/handlers/run.rs:155-161,196-202` (`on_tool_start`)
  6. `src/cli/hook/handlers/run.rs:53-60,71,108-114` (`on_user_prompt_submit`)
  7. `src/cli/hook/context/location.rs:461-477,106` (`read_pane_identity` / `launch_anchor_value_with`)
- **Mechanism:** `run_tmux` returns raw stdout from `exec_tmux` **including trailing `\n`** (unlike `display_message()` and `get_pane_option_value()`, which call `.trim()`). `get_pane_options` splits `out` on `'|'` without trimming trailing `\r`/`\n`, so the last element (or only element on 1-key reads) always ends in `"\n"`. `test_mock` returns clean strings, hiding this from every unit test.
  - `flag_waiting`/`clear_waiting` (1-key): reads `"running\n"`/`"waiting\n"` → always returns `false`.
  - `clear_dead_bg_shells` (1-key): reads `"background\n"` → `== "background"` is always `false`, while lines `1158-1165` still unset `@pane_bg_cmd`/`@pane_bg_pid`, permanently stranding `@pane_status = background`.
  - `handle_activity_log`/`on_tool_start` (last key `PANE_SESSION_ID`): `bound` ends in `"\n"` → `sid != bound` is always `true`, disabling `claude_post_turn` and dangling-`PreToolUse` guards.
  - `on_user_prompt_submit` (last key `PANE_STARTED_AT`): unset reads as `"\n"` → `existing_started.is_empty()` is always `false`, disabling missing-clock recovery.
  - `read_pane_identity` (last key `PANE_LAUNCH_CWD`): unset reads as `"\n"` → `!existing_launch_cwd.is_empty()` is always `true`, preventing `@pane_launch_cwd` anchoring on non-`startup` sessions.
- **User-visible symptom:** Antigravity approval waiting/clearing never works in production; panes whose background shell finishes stay permanently stuck in `background`; finished Claude panes snap back to stuck green `running` on background summaries; recovered runs lack timers; resumed/Hermes/Antigravity panes lose launch-dir repo grouping.
- **Fix:** `out.trim_end_matches(['\r', '\n']).split('|')` in `get_pane_options`, plus real-tmux tests in `tests/hook_pipeline_tests.rs` covering 1-key, multi-key, and unset-last-key reads.

### B-02. `argv_tokens_match_agent()` rejects bare `argv[0]`, wiping live native Claude Code and `agy` panes every 20 seconds
- **Location:** `src/process.rs:489-560` (lines `546-560`), `src/tmux/query.rs:561-568`
- **Mechanism:** Native Claude Code installs (`~/.local/share/claude/versions/2.1.x`) run with kernel `comm` set to the version string (`2.1.x`) and bare `argv[0] = "claude"` when launched from `$PATH`. On Linux, `agy` similarly runs with `comm = "exe"` and bare `argv[0] = "agy"`. `process_matches_agent` fails the `comm` check and falls into `argv_tokens_match_agent`, where at `index == 0`, `basename_matches_agent` is `true` **but** `token.contains('/')` is `false` and `index > 0` is `false` → returns `false`. After 2 dead scans (~20s), `apply_process_snapshot` calls `clear_dead_agent_metadata`, wiping all `@pane_*` options and deleting the activity log; on the next tick, `pane_current_command = "2.1.x"` / `"exe"` is not recognized as an agent, so the pane vanishes until its next hook fires.
- **User-visible symptom:** Live native Claude Code and PATH-launched `agy` panes disappear from the sidebar and lose prompt/title/activity state every ~20s.
- **Fix:** In `argv_tokens_match_agent`, allow `index == 0` (`if index == 0 || token.contains('/') { return true; }`), since `tokens[0]` is always the executable (`argv[0]`), never a data argument. Also recognize unhooked native Claude / `agy` panes via `tree_has_agent` when `pane_current_command` is a version string or `exe`.

### B-03. Desktop notification deduplication and cooldown are 100% broken (`|` stripped by `set_pane_option`)
- **Location:** `src/desktop_notification.rs:220,260-270`, `src/tmux/options.rs:349-354,455-466`, `src/cli/hook/handlers/run.rs:347-363`
- **Mechanism:** `encode_stamp` formats `"{timestamp}|{fingerprint}"` and stores it via `tmux::set_pane_option`, which runs `sanitize_option_value` and replaces `'|'` with `' '`. `parse_stamp` splits on `'|'` (`raw.split_once('|')?`), which always returns `None`. (Even if `'|'` survived storage, `on_stop`'s batched `get_pane_options` splits on `'|'`.) Tests missed this because `test_mock::set` skips `sanitize_option_value`.
- **User-visible symptom:** The 120s notification cooldown and `TaskCompleted` → `Stop` dedup never engage; duplicate OS notifications fire on every permission/completion pair.
- **Fix:** Switch `encode_stamp`/`parse_stamp` to `' '` or `':'` (keeping fallback parsing for `'|'`), and route `test_mock::set` through `sanitize_option_value`.

### B-04. Chyron color ramps index raw `2..=5` ANSI colors instead of `ramp[idx]`, and flash uses wrong step
- **Location:** `src/ui/colors.rs:252-277` (with `src/lib.rs:47-49`, `src/ui/panes/chyron.rs:48-56`)
- **Mechanism:** `chyron_color` computes `let idx = (2 + frame).min(ramp.len() - 1);` and returns `Color::Indexed(idx as u8)` instead of `Color::Indexed(ramp[idx])`. `chyron_flash_fg` calls `self.chyron_color(kind, 0)`, returning `Color::Indexed(2)` instead of `Color::Indexed(ramp[0])`.
- **User-visible symptom:** Every chyron (`Done`, `Waiting`, `Failed`) flashes dark ANSI green (`2`), switches to the intended 256-color hue during linger (`chyron_linger_fg` indexes `ramp[1]`), then rainbow-cycles ANSI green → yellow → blue → magenta (`2..=5`) during fade.
- **Fix:** Return `Color::Indexed(ramp[idx])` in `chyron_color`, `Color::Indexed(ramp[0])` in `chyron_flash_fg`, and unit-test exact 256-color indices per `ChyronKind` and phase.

### B-05. `layouts::write_cell` resets child `x`/`y` offset to `0` on nested split nodes
- **Location:** `src/cli/layouts.rs:709-745` (lines `727-741`)
- **Mechanism:** `let mut offset = 0u32;` ignores the parent node's `(x, y)` origin. For any 3-level tree where a nested `Dir::Row` sits at `x > 0` (e.g., left sidebar + `main-horizontal` or `tiled` with 3+ base panes, or layout replay of any nested horizontal split right of a left sidebar) or a nested `Dir::Col` sits at `y > 0`, child cells serialize with `x = 0` (or `y = 0`), overlapping earlier siblings.
- **User-visible symptom:** `prefix + M-3` (`main-horizontal`), `prefix + M-5` (`tiled`) with a left sidebar and 3+ panes, and `maintain-width` resize replay on nested splits emit invalid JSON coordinates rejected by tmux's `layout_check` (mangling the sidebar or silently aborting replay).
- **Fix:** Initialize `let mut offset = match dir { Dir::Row => x, Dir::Col => y };` and add depth-3 unit + scoped-tmux tests.

### B-06. `layouts::stamp_indices` ignores non-sidebar leaf pane IDs, physically swapping panes on resize replay
- **Location:** `src/cli/layouts.rs:584-631` (lines `600-620`), called from `maintain_window_layout` (`line 1276`)
- **Mechanism:** `stamp_indices` looks up `position.get(id)` only for sidebar leaves; for non-sidebar leaves it ignores `leaf.id` and assigns sequential `next_regular` in DFS tree order. Whenever spatial DFS order differs from tmux's pane listing order (e.g. create `%0`, split right `%1`, split `%0` vertically `%2` → listing `[%0, %1, %2]`, DFS `[%0, %2, %1]`), `%2` gets stamped with `%1`'s index and vice versa.
- **User-visible symptom:** Resizing a window (or switching sessions under `window-size latest`) physically swaps non-sidebar panes' positions and dimensions, then saves the swapped layout as the new baseline.
- **Fix:** Look up `position.get(id.as_str())` for **every** leaf (builtin trees already populate leaf IDs in listing order).

### B-07. `layouts::spread_proportional` underflows `avail64 - assigned` when 2+ narrow panes clamp to `1`
- **Location:** `src/cli/layouts.rs:1363-1406` (lines `1389-1395`)
- **Mechanism:** Bumping every `0` floor to `1` can push `assigned > avail64` (e.g., `old_sizes = [100, 1, 1]`, `size = 52`, `avail = 50` → floors `[49, 0, 0]` → clamped `[49, 1, 1]` → `assigned = 51 > 50`). Line 1395 runs `avail64 - assigned`: panics in debug/tests, wraps to `u64::MAX` in release, adds `+1` to every child, and fails `validate_tree`.
- **User-visible symptom:** Crash in debug builds or silently abandoned resize replay in release whenever a window has 2+ narrow siblings alongside a wide pane.
- **Fix:** Reserve `1` cell per child up front (`let extra = avail - n_u32;`) and distribute `extra` proportionally (or decrement the largest children when `assigned > avail64`).

### B-08. `overview` omits `-v` in `show-options -g @sidebar_group_by`, breaking session grouping
- **Location:** `src/cli/overview.rs:1104-1108`
- **Mechanism:** Calls `tmux::run_tmux(&["show-options", "-g", "@sidebar_group_by"])` without `-v`. Tmux returns `"@sidebar_group_by session"`, which `GroupBy::from_label` fails to match and silently maps to `GroupBy::Repo`.
- **User-visible symptom:** Overview grid ignores `@sidebar_group_by session` 100% of the time and disagrees with sidebar ordering.
- **Fix:** Use `show-options -gv @sidebar_group_by` (or `tmux::get_option(tmux::SIDEBAR_GROUP_BY)`).

### B-09. `overview::run_tui` sleeps a full refresh interval while completed snapshots sit ready, flashing empty and halving FPS
- **Location:** `src/cli/overview.rs:630,692-706,788-798`
- **Mechanism:** At `t=0`, `run_tui` dispatches a snapshot request (`snapshot_in_flight = true`), sets `last_refresh = Instant::now()`, immediately calls `try_recv()` before the ~5ms worker returns, draws `"no agent panes"`, and sleeps `event::poll(500ms)`. At `t=500ms`, the refresh check at line 692 runs *before* `try_recv()` at line 705, sees `snapshot_in_flight == true`, skips requesting a new snapshot, resets `last_refresh`, renders the 495ms-old first frame, and sleeps another 500ms.
- **User-visible symptom:** Opening `overview` always flashes `"no agent panes"` for 500ms, effective refresh cadence is `2 × interval` (1000ms instead of 500ms), and every displayed frame is a full interval stale.
- **Fix:** Drain `snapshot_res_rx.try_recv()` *before* the `last_refresh` request check, and cap `event::poll` budget to ~16–30ms whenever `snapshot_in_flight` is `true`.

---

## P1 — High-Impact State, Race & UI Jank Bugs

### B-10. `sync_pane_location` drops `with_subagent_lock` before `with_live_worktree` and before `apply_pane_options` writes
- **Location:** `src/cli/hook/context/location.rs:190-240`
- **Mechanism:** The flock closure (`lines 191-220`) only reads `prev` and pushes `PaneOptionWrite` entries into a local `Vec`. The lock releases at line 220, `with_live_worktree` runs tmux/git, and `tmux::apply_pane_options` runs unlocked at line 239. A concurrent `on_session_title` (`session.rs:81`) acquiring the flock in lines 221–239 sees the pre-switch `@pane_session_id` and can drop the new title or have its write wiped by line 239's queued `Unset(PANE_SESSION_TITLE)`.
- **User-visible symptom:** Missing or stale `@pane_session_title` after agent session creation or switches.
- **Fix:** Compute `live_worktree` before acquiring `with_subagent_lock` and call `tmux::apply_pane_options` inside the lock closure.

### B-11. OpenCode bridge stores `resolveSessionTitle` and `routeSessionId` in module-scoped globals clobbered across projects
- **Location:** `.opencode/plugins/tmux-agent-sidebar.js:246,257,824-841`
- **Mechanism:** In OpenCode 2's shared daemon (`opencode serve --service`), each project/worktree calls `setup(ctx)` creating a separate plugin instance, but `setup(ctx)` overwrites module-level `let resolveSessionTitle` and `let routeSessionId`. Opening Project B hijacks Instance A's callbacks; closing Project B leaves Instance A calling a disposed `ctxB.session.get`.
- **User-visible symptom:** Cross-project/worktree title mismatches and broken same-dir disambiguation whenever multiple OpenCode projects share the daemon.
- **Fix:** Pass per-instance `{ resolveSessionTitle, routeSessionId }` into `hook()`/`resolvePaneId()` and remove the module-level `let` singletons.

### B-12. `on_stop_failure` does not clear `@pane_subagents`, stranding the subagent guard and blocking `SessionEnd`
- **Location:** `src/cli/hook/handlers/run.rs:397-427` (compare `on_stop` at `lines 313-320`)
- **Mechanism:** If a Claude turn fails (rate limit/API error) while a subagent is registered in `@pane_subagents`, `SubagentStop` never arrives and `on_stop_failure` never clears `@pane_subagents`. `mark_task_reset` bails on `!pane_writes_allowed`, phantom subagents stay displayed, all subsequent identity updates drop, and `on_session_end` (`session.rs:131`) bails out on `!pane_writes_allowed`, leaving dead pane state behind.
- **User-visible symptom:** After a mid-subagent error, phantom subagents stick, metadata freezes, and exiting Claude leaves a zombie row in the sidebar.
- **Fix:** Clear `@pane_subagents` under `with_subagent_lock` in `on_stop_failure` (mirroring `on_stop`) and call `mark_task_reset_with`.

### B-13. Claude `agent_id` is extracted on 9 `AgentEvent` variants and discarded in `handle_event`, letting subagents clobber parent state
- **Location:** `src/adapter/claude/mod.rs:56`, `src/cli/hook.rs:124-265`, `src/cli/hook/handlers/session.rs:15-59`, `src/cli/hook/handlers/run.rs:262-395`
- **Mechanism:** Claude Code populates `agent_id` only for subagent/teammate hooks. `handle_event` ignores `agent_id` with `..` across all 9 variants (and `SessionEnd` lacks `agent_id`). A subagent `SessionStart` sharing `$TMUX_PANE` runs `clear_run_state`, unsets `@pane_prompt`, and sets `@pane_status = "idle"`; a subagent `Stop`/`StopFailure` clears `@pane_subagents`, flips the running parent to `idle`/`error`, and fires a premature notification.
- **User-visible symptom:** Spawning or finishing Claude subagents resets the parent's timer/prompt, flips a running parent to `idle`, or fires premature completion notifications.
- **Fix:** Add `agent_id` to `AgentEvent::SessionEnd` and gate parent-scoped lifecycle transitions on `agent_id.is_none()`.

### B-14. Search matching polled session names desynchronizes `pane_row_targets` from rendered rows on every snapshot tick
- **Location:** `src/state/refresh.rs:144-166,694-705` (with `src/state/search.rs:218-230`, `src/ui/panes/row_collector.rs:88-94`)
- **Mechanism:** `apply_session_snapshot` rebuilds `repo_groups` (fresh `PaneInfo`s have `session_name = ""`) and immediately calls `rebuild_row_targets()` (`line 166`) — *before* `refresh_session_names()` runs at `line 704`. When `/` search matches a pane via `session_name` (Claude `/rename`, Hermes, Antigravity, `@sidebar_worktree_titles`), `pane_row_targets` omits those panes while `row_collector::collect` renders them.
- **User-visible symptom:** Within ≤1s of searching by session/worktree title, `Enter`, clicks, `j`/`k`, `f`, `n`, and `x` either stop working or act on the **wrong pane**.
- **Fix:** Call `self.refresh_session_names()` inside `apply_session_snapshot` immediately after building `self.repo_groups` and before `self.rebuild_row_targets()`.

### B-15. Cold `git_info_cache` on startup globally wipes active worktree/subdir `@sidebar_repo_filter` AND causes a ~2s layout jump
- **Location:** `src/app/setup.rs:21,39`, `src/state/layout.rs:170-178`, `src/state/refresh.rs:169`, `src/app/workers.rs:113`, `src/app.rs:76,385-390,465-474`
- **Mechanism:**
  1. `setup::init_state` loads `@sidebar_repo_filter` and calls `state.refresh()` while `git_info_cache` is empty. Worktrees/subdirs group under raw cwd basenames, fail to match `repo_filter`, and `flush_pending_repo_filter_reset()` writes `all` to tmux and broadcasts SIGUSR1 to every sidebar.
  2. `workers::spawn(_state)` never sends initial anchors to `git_info_tx`. The first snapshot waits 1s (`last_refresh = Instant::now()`), then triggers `git_info_tx`; when `git_info_rx` replies, `app.rs:465-474` inserts into `git_info_cache` without re-grouping `repo_groups`/`other_windows`, delaying branch/dirty/worktree display until `t ≈ 2s`.
- **User-visible symptom:** Opening any new window/sidebar resets an active worktree/subdir repo filter to `All` globally; newly opened sidebars spend ~2s without git branches/dirty counts/`+` buttons and then reflow jarringly.
- **Fix:** Defer stale-filter reset until initial `git_info` resolves; seed `git_info_tx` immediately in `app::run` from `init_state`; re-group (or set `snapshot_now = true`) when `git_info_rx` merges updates.

### B-16. `mark_window_finished_seen` spawns 1–3 synchronous `tmux` commands per tick/SIGUSR1 on focused shells AND breaks 5s flash across sidebars
- **Location:** `src/state/refresh.rs:266-330,538`
- **Mechanism:** `mark_window_finished_seen` never checks whether `runtime.window_finished.is_some()` or `window.attention != PaneAttention::None`. Any non-agent pane gets a `pane_states` entry on the first port scan; whenever a shell/editor pane is focused, `mark_active_window_panes_seen` calls `mark_window_finished_seen` twice (`lines 317,328`) and `mark_focused_pane_seen` calls it a third time (`line 538`) — spawning `tmux set -pu @pane_attention` synchronously on every 1s tick and every hook SIGUSR1 in every open sidebar. Multi-sidebar race: Sidebar B (`window_finished = None`) immediately unsets `@pane_attention` set by Sidebar A, cancelling A's 5s `ATTENTION_MIN_FLASH_SECS` grace in <1s.
- **User-visible symptom:** Constant main-thread tmux subprocess stutter whenever working in a shell/editor, and non-agent task-finished flashes vanishing in <1s with >1 sidebar open.
- **Fix:** Early-return when `runtime.window_finished.is_none()` AND the matching `OtherWindow`'s `attention == PaneAttention::None`; deduplicate calls across `mark_active_window_panes_seen` and `mark_focused_pane_seen`.

### B-17. Mouse-wheel scrolling fights render-time auto-scroll and snaps back whenever the sidebar or TODO panel is focused
- **Location:** `src/state/layout.rs:578-602`, `src/ui/panes.rs:725-758`, `src/ui/panes/todo.rs:220,492-507`
- **Mechanism:** `handle_mouse_scroll` updates `ScrollState::offset` without moving selection; on the very next frame, `compute_scroll_offset` (`ui/panes.rs:726-758`) and `render_todo_panel` (`todo.rs:493`) unconditionally snap `offset` back to keep the selected row inside the viewport. Worse, `todo.rs:220` checks `focus == Focus::Todos` without `sidebar_focused`, so wheel-scrolling over TODOs snaps back even when the sidebar is unfocused.
- **User-visible symptom:** Scrolling with the mouse wheel while focused hits an invisible wall as soon as the selected item reaches the edge of the viewport and snaps back on every wheel notch.
- **Fix:** Track a per-panel `follow_selection: bool` (set `true` on keyboard/focus selection moves, `false` on `handle_mouse_scroll`) so render-time scroll only re-anchors when `follow_selection` is true.

### B-18. TODO panel viewport ping-pongs at 5 Hz when a single wrapped item exceeds viewport height
- **Location:** `src/ui/panes/todo.rs:492-502`
- **Mechanism:** Exact unpatched twin of `ui/panes.rs:741-756` (`M-UI-1`): when `end - start + 1 > visible_height`, `if *start < offset` and `else if *end >= offset + visible_height` alternate top- and bottom-anchoring on every 200ms spinner redraw. Easy to hit in popup mode (`POPUP_BASE_PANEL_HEIGHT = 6` → 5 item lines).
- **User-visible symptom:** Rapid 5 Hz vertical shaking in the TODO panel whenever a long selected/edited TODO wraps taller than the panel viewport.
- **Fix:** Mirror `ui/panes.rs:741-751`: when `end - start + 1 > visible_height`, only snap `offset = *start` if completely off-screen (`*end < offset || *start >= offset + visible_height`).

### B-19. Unclamped `PopupState::Repo.selected` causes integer underflow panic (debug) / `usize::MAX more ↓` (release)
- **Location:** `src/ui/panes.rs:593-601,643-645` (with `src/state/popup.rs:251-262,314-324`)
- **Mechanism:** If `repo_groups` shrinks on a background snapshot while the Repo popup is open with `selected >= repos.len()`, `render_repo_popup` never clamps `selected`. Line 599 sets `scroll = selected + 1 - list_rows > max_scroll`, and line 645 executes unchecked `repos.len() - (scroll + list_rows)`.
- **User-visible symptom:** Panic/crash in debug builds; `18446744073709551615 more ↓` garbage and broken highlight/`Enter` in release builds whenever a repo disappears while the Repo menu is open.
- **Fix:** Clamp `selected` to `repos.len().saturating_sub(1)` before computing `scroll`, and use `saturating_sub` on line 645.

### B-20. Hidden completed TODO items can be silently deleted, toggled, yanked, or resumed when `hide_completed` makes the panel look empty
- **Location:** `src/state/todo.rs:343-348,988-1052,1187-1193`
- **Mechanism:** When `hide_completed == true` and all items are completed, `visible_indices(true)` is empty and `clamp_selection` sets `self.selected = 0`. `delete_todo_selected`, `toggle_todo_selected`, `yank_todo_selected`, `resume_todo_selected`, and `todo_enter` index `self.todos.items[self.selected]` without verifying membership in `visible_indices(hide_completed)`.
- **User-visible symptom:** On a visually empty TODO panel: `x`/`d` silently deletes hidden completed items, `Space` resurrects one, `y`/`r` yanks or launches a hidden item, and `Enter` is a dead no-op instead of opening the add line.
- **Fix:** Add `selected_visible_index(&self, hide_completed: bool) -> Option<usize>` and gate all five handlers on it.

### B-21. In-flight `SnapshotRaw` globals silently revert user toggles (`c`, `w`, `t`, `H`, `s`) and un-flushed folds for up to 5 seconds
- **Location:** `src/state/global.rs:426-540,685-707,737-756`, `src/app.rs:144-146,244-295`
- **Mechanism:** `GlobalState` lacks a `globals_written_at` freshness guard (unlike `FocusState::focus_written_at`). If a `SnapshotRequest { include_globals: true }` is already in flight when the user presses `c`, `w`, `t`, `H`, or `s`, the arriving snapshot overwrites local state back to the pre-toggle value; because `broadcast_change` skips `owner_pane` and `s` sets `include_globals: false`, the reverted state persists until the next 5s `GLOBALS_RESYNC_INTERVAL`. Likewise `apply_options` does not check `pending_collapsed_save_since.is_some()`, letting an arriving sync cancel a pending 120ms-debounced fold.
- **User-visible symptom:** Pressing `c`, `w`, `t`, `H`, or `s` occasionally flips for a split second and snaps back for up to 5 seconds (e.g. `t` opens the TODO panel and immediately closes it).
- **Fix:** Stamp `globals_written_at: Option<Instant>` on local shared writes and ignore `raw.global_options` when `raw.fetched_at < written_at` (and preserve `collapsed_groups` while `pending_collapsed_save_since.is_some()`).

### B-22. Remaining synchronous blocking subprocesses on the main TUI loop + `clear_dead_agent_metadata` key leaks
- **Location:**
  - `src/state/refresh.rs:569-592` (`clear_dead_agent_metadata`)
  - `src/state/refresh.rs:1083-1108` vs `src/tmux/query.rs:873-940` (`sweep_dead_bg_shells`)
  - `src/app/input.rs:256-269` (`s` regroup)
  - `src/state/focus.rs:254-298` (`activate_selected_pane` + `cmd_toggle --create-only`)
  - `src/todo.rs:121-174` (`flock` + `sync_all` on TODO edits)
- **Mechanism:**
  1. `clear_dead_agent_metadata` runs **16 serial `tmux::unset_pane_option` spawns** on the UI thread AND omits `PANE_SESSION_TITLE`, `PANE_BG_PID`, `PANE_PENDING_SESSION_END`, `PANE_PENDING_WORKTREE_REMOVE` (plus none of the 3 teardown paths unset `PANE_OS_NOTIFY_*` / `PANE_NOTIFICATION_RUN_ID`). A leaked `@pane_session_title` permanently masks future Claude/Codex/Hermes/Antigravity titles in that pane; a leaked `@pane_bg_pid` from Hermes breaks `discover_bg_shells` for a subsequent Claude session in the same pane.
  2. In Claude-only sessions (`@sidebar_spawn_layout full`), `process_snapshot_for_panes` returns `None`, so `sweep_dead_bg_shells` runs synchronous `ProcessSnapshot::scan()` (`ps`, 5s timeout) on the UI thread every 5s.
  3. Pressing `s` runs 2 sequential `set -g` + 2 `broadcast_refresh()` scans synchronously (4 spawns, double-signaling sidebars); `Enter` runs `select_pane` + `display_message` + `cmd_toggle --create-only` synchronously; TODO writes block on `flock(LOCK_EX)` + `fsync`.
- **User-visible symptom:** Periodic 10–40ms+ hitches every 5s in Claude-only sessions, freezes on dead-pane reaping / `Enter` / `s`, and stale session titles or dropped Claude bg shells on reused panes.
- **Fix:** Unify all 3 teardown paths on one canonical `AGENT_PANE_META_KEYS` constant with batched `apply_pane_options`; arm `process_snapshot` in the snapshot worker for Claude panes when bg sweep is due; batch `s`'s writes into one broadcast; move fire-and-forget tmux writes off the main loop.

---

## P2 — Medium Correctness, Cross-Agent Parity & Jank Bugs

### Agent Hooks, Bridges & Detection

#### B-23. `ClaudeAdapter` reads `"end_reason"` instead of `"reason"` on `SessionEnd` and ignores `"new_cwd"` on `CwdChanged`
- **Location:** `src/adapter/claude/mod.rs:181-184,223`
- **Mechanism:** Claude Code's `SessionEnd` sends `"reason"` (`"logout"`, `"bypass_permissions_disabled"`, etc.), making the forced-logout/bypass-revoked notification in `session.rs:153` dead code. `CwdChanged` sends `"new_cwd"`, while `base()` only reads `"cwd"`.
- **Fix:** Prefer `"reason"` with fallback to `"end_reason"`, and `"new_cwd"` with fallback to `"cwd"`.

#### B-24. OpenCode bridge gaps: unguarded `session.renamed`, `form.replied`/`form.cancelled` unbind & nesting, 1-hop `routeSessionId`
- **Location:** `.opencode/plugins/tmux-agent-sidebar.js:1280-1302,1496-1513,835-841`
- **Mechanism:**
  1. `session.renamed`/`session.updated` (`line 1282`) lacks `knownSessionBelongs`: while `mainSessions.size === 0` after daemon start, foreign-project renames forward with this instance's `cwd` and stamp onto an unbound pane.
  2. `form.replied`/`form.cancelled` (`lines 1499-1513`) reads only flat `data.sessionID` (omitting `data.form?.sessionID`) and sets `unbind: session_id === "global"` (omitting `""`), causing `sync_pane_location` to **unset `@pane_session_id` and `@pane_session_title`** when nested or empty.
  3. `routeSessionId` (`lines 835-841`) checks only 1 parent hop instead of walking `rootMainOf`, misrouting grandchild subagents and wiping `@pane_session_title`.
- **Fix:** Gate `session.renamed`/`session.updated` with `knownSessionBelongs`; unwrap `data.form?.sessionID ?? data.sessionID` and unbind on `""` or `"global"`; use `rootMainOf` in `routeSessionId`.

#### B-25. Missing-hooks diagnostics (`notices.rs`) skip Hermes & Antigravity, ignore Antigravity's plugin bundle, and reject `@sidebar_agents "agy"`
- **Location:** `src/state/notices.rs:143-160,253-276`, `src/cli/setup/mod.rs:326-352,606-617`, `src/ui/notices/prompts.rs:20-46`
- **Mechanism:** `refresh_notices()` hardcodes `[CLAUDE_AGENT, CODEX_AGENT]` even though Hermes/Antigravity parsers exist in `setup/mod.rs` (`#[allow(dead_code)]`). `config_path_for_agent("antigravity")` ignores the auto-installed `~/.gemini/config/plugins/tmux-agent-sidebar/hooks.json` bundle. `parse_enabled_agents` skips `canonical_agent_name`, so `@sidebar_agents "agy"` falls back to unrestricted (nagging about Claude/Codex).
- **Fix:** Normalize `@sidebar_agents` via `canonical_agent_name`; wire Hermes & Antigravity into `refresh_notices`/`prompts.rs`, checking Antigravity's plugin bundle symlink alongside `~/.gemini/config/hooks.json`.

#### B-26. Codex `permission_mode` from hooks is discarded on read, wrapper-launched Codex loses `--yolo` badge, and `PreToolUse` is unwired
- **Location:** `src/tmux/query.rs:624-630,979-1001`, `src/adapter/codex.rs:9-27`
- **Mechanism:** `parse_pane_fields_with_processes` only reads `@pane_permission_mode` for `AgentType::Claude`, discarding Codex's hook-reported mode. `apply_codex_permission_modes` checks `command_basename(&info.comm) != CODEX_AGENT` instead of `process_matches_agent`, missing `npx`/`node` wrappers. Codex `PreToolUse` is unwired.
- **Fix:** Read `@pane_permission_mode` for Codex (falling back to process scan when `Default`), use `process_matches_agent`, and register Codex `PreToolUse` → `ToolStart`.

#### B-27. Notification/Feed parity: Hermes async child drain never notifies; Antigravity approval scan never notifies/logs to Feed and breaks on wrapped lines
- **Location:** `src/cli/hook/handlers/run.rs:313-341`, `src/cli/hook/handlers/subagent.rs:84-103`, `src/app/workers.rs:350-363,409-434`
- **Mechanism:** Hermes skips desktop notification in `on_stop` when async children are alive, then `on_subagent_stop` drains `background -> idle` without firing `notify_lifecycle` or re-raising `attention=done`. Antigravity `flag_waiting` never logs a `Notify` Feed entry, never sends a `PermissionRequired` OS notification, and runs `capture-pane -p` without `-J` so wrapped approval lines fail `starts_with`.
- **Fix:** Fire deferred `TaskCompleted` notification + `attention=done` in `on_subagent_stop` on `background -> idle`; add Feed `Notify` + `PermissionRequired` OS notification in `flag_waiting` and pass `-J` to `capture-pane`.

#### B-28. `own_tmux_socket()` computes `$TMUX_TMPDIR/default` instead of `$TMUX_TMPDIR/tmux-<uid>/default` (and ignores `$TMPDIR`)
- **Location:** `src/cli/hook/resolve.rs:240-251`, `tests/hook_pipeline_tests.rs:38-40`
- **Mechanism:** Tmux creates sockets at `$TMUX_TMPDIR/tmux-<uid>/default` (or `$TMPDIR/tmux-<uid>/default`). Missing `/tmux-<uid>` breaks ancestor-socket verification for env-scrubbed Claude `bg-pty-host` continuation hooks on any host using `TMUX_TMPDIR`/`TMPDIR`.
- **Fix:** Include `/tmux-<uid>/default` checking `TMUX_TMPDIR` → `TMPDIR` → `/tmp`, and query `#{socket_path}` in `ScopedServer::socket()`.

#### B-29. Transient `sqlite3` `SQLITE_BUSY` wipes all Hermes/Antigravity/OpenCode session titles for 10s; Claude scan order is non-deterministic; `XDG_DATA_HOME` ignored
- **Location:** `src/session.rs:35-52,61-83,100-116,170-186,242-283`, `src/app.rs:454-458`
- **Mechanism:** `sqlite3 -json -readonly` runs with 0ms `busy_timeout`; any lock contention returns `HashMap::new()`, unconditionally replacing `state.sessions.names`. `scan_claude_session_names` iterates `read_dir` in arbitrary order so dead-PID session files can overwrite live `/rename` titles. `opencode_session_db()` ignores `$XDG_DATA_HOME`.
- **Fix:** Pass `-cmd ".timeout 1000"` and return `Option<...>` per store (retaining cached titles on error); sort Claude session files by mtime ascending; honor `$XDG_DATA_HOME`.

---

### TUI State, Event Loop & UI Jank

#### B-30. Window-regains-visibility missed-signal reload (`window_inactive_count >= 2`) is dead code
- **Location:** `src/app.rs:241-244,300-308,447-451`
- **Mechanism:** Line 243 checks `state.focus_state.window_active && window_inactive_count >= 2` before `apply_session_refresh` updates `window_active`, then line 448 immediately resets `window_inactive_count = 0` once `window_active` becomes `true`. The condition can never be true.
- **Fix:** Check `was_inactive && new_window_active` using the transition on `apply_session_refresh`.

#### B-31. `resolve_proxy_focus()` ignores `focus_written_at` AND scans globally across all attached sessions
- **Location:** `src/state/refresh.rs:170-172`, `src/state/focus.rs:124-155`, `src/ui/panes/row_collector.rs:43-48`
- **Mechanism:** Even when a snapshot is stale (`fetched_at < focus_written_at`), `resolve_proxy_focus()` runs and repopulates `proxy_focused_pane_id` (outranking `focused_pane_id`), flashing the active `┃` indicator back. Separately, `compute_proxy_focus()` scans every attached session's `other_windows`, letting Client 1's shell pane hijack Client 2's active `┃` bar.
- **Fix:** Gate `resolve_proxy_focus()` on `!focus_stale` and only compute proxy focus when `focused_pane_id` is not itself a live agent pane (scoped to the sidebar's own client/session).

#### B-32. `Event::Resize` does not trigger a redraw, and `KeyEventKind::Release` is not filtered out
- **Location:** `src/app/input.rs:8-31` (compare `overview.rs:800`, `switch.rs:1050`)
- **Mechanism:** `Event::Resize(_, _)` hits `_ => false` (torn frame for up to 200ms); `Event::Key(key)` dispatches `KeyEventKind::Release` (doubling keystrokes / undoing toggles under Kitty keyboard protocol / `extended-keys`).
- **Fix:** Return `true` on `Event::Resize(_, _)` and guard `Event::Key(key) if key.kind != KeyEventKind::Release`.

#### B-33. `render_todo_panel` unconditionally rebuilds `wrap_cache` on every frame (5×/sec)
- **Location:** `src/ui/panes/todo.rs:307-357,430-432`, `src/state/todo.rs:270-289`
- **Mechanism:** Line 432 calls `state.todos.fill_wrap_cache(text_width, &visible)` unconditionally every frame, cloning every visible item's text and re-running `wrap_flow` + `recognize_resume` at 5 Hz (and twice on cache misses).
- **Fix:** Only rebuild `wrap_cache` when a miss or width/membership change occurs.

#### B-34. Overflowing chyron snaps back to the start of the string during `Fade`
- **Location:** `src/ui/panes/chyron.rs:62-78`
- **Mechanism:** `ChyronPhase::Fade { .. }` falls into `_ => truncate_to_width(text, avail_w)` instead of holding the scrolled end position from `EndHold`.
- **Fix:** Render `scroll_window(text, text_w - avail_w, avail_w)` during `Fade` when `text_w > avail_w`.

#### B-35. Pressing `Home` or arrowing left in a long TODO add line erases visible text to `+ …█`
- **Location:** `src/ui/panes/todo.rs:89-134,445-470`
- **Mechanism:** When `cursor < start`, `fit_input_window` slices `chars[end..cursor]` (omitting `chars[cursor]`), unconditionally prepends `…` even at `end == 0`, and places the cursor at the end. At `cursor == 0`, it returns `("…", 1)`.
- **Fix:** Compute a proper sliding window `[win_start..win_end]` containing `cursor`, prepending/appending `…` only when actually clipped, and preserving `chars[cursor]`.

#### B-36. Collapsing a repo-filtered group with `z` wipes `collapsed_cursor_group`, making `z` dead
- **Location:** `src/state/layout.rs:225-293`
- **Mechanism:** With a repo filter active and >1 repo, non-matching repos set `filtered_away = true`. Collapsing the filtered-in repo makes `len == 0` with `folded_away && !filtered_away == false`, clearing `collapsed_cursor_group` so `z` cannot reopen it.
- **Fix:** Only set `filtered_away = true` when a repo that passed `repo_filter` was emptied by search, or keep `collapsed_cursor_group` whenever the named group still passes `repo_filter` and is collapsed.

#### B-37. Narrow `branch_ports_row` clips red `×` off-screen while leaving a live remove click target over the ports
- **Location:** `src/ui/panes/row/branch.rs:38-56,87-151`, `src/ui/panes/row_collector.rs:407-429`, `src/ui/panes/click_targets.rs:39-64`
- **Mechanism:** `branch_ports_row` does not budget `right_spans` (git status + full ports + `" ×"`) to `ctx.inner_width` and always emits `left_prefix = "  "`. Overflow clips `×` off the right edge while `SpawnRemoveTarget` remains active at `inner_width + 1` over the port numbers.
- **Fix:** Reserve `×` first, truncate ports via `port_text_lowest_first` against remaining width, and suppress `SpawnRemoveTarget` if `×` doesn't fit.

#### B-38. Cross-panel mouse clicks leave focus and TODO edit/add state inconsistent
- **Location:** `src/state/layout.rs:609-623,870-898,907-914`
- **Mechanism:** (1) Clicking a pane row does not set `focus = Focus::Panes` (unlike header clicks). (2) Clicking the chyron switches to `Focus::Panes` without closing `todos.editing`/`adding`, leaving the TODO editor visibly stuck and blocking `u`/`Ctrl-z`. (3) Clicking a selected TODO while `todos.adding.is_some()` calls `begin_todo_edit()`, silently discarding the unsaved add draft.
- **Fix:** Handle `todos.editing`/`adding` consistently on focus-changing clicks, set `focus = Focus::Panes` on pane-row clicks, and guard `adding.is_some()` alongside `editing.is_some()` in TODO row clicks.

---

### CLI Subcommands (`layouts`, `overview`, `switch`, `worktree`, `capture`, `conf`, `desktop_notification`)

#### B-39. `layouts::resolve_other` returns `base - other` as `other` without updating `main`, breaking `main-horizontal`/`main-vertical` with `other-pane-*`
- **Location:** `src/cli/layouts.rs:334-346,246-256,280-290`
- **Mechanism:** When `other-pane-width`/`other-pane-height` is non-zero, `resolve_other` returns `base - other` as `otherh` while `main_tree` keeps `mainh`, yielding `root.h = mainh + (base - other) + 1 != win.h`, failing `validate_tree` and falling back to stock layout (mangling the sidebar).
- **Fix:** Return `(base - other, other)` from a unified `resolve_main_and_other` helper.

#### B-40. `layouts::tiled_tree` performs unchecked subtraction on narrow/short windows
- **Location:** `src/cli/layouts.rs:372-373`
- **Mechanism:** `win.0 - (columns - 1)` and `win.1 - (rows - 1)` lack `checked_sub`, panicking in debug or wrapping in release with many panes in a small window.
- **Fix:** Use `checked_sub` and return `None` when panes cannot fit.

#### B-41. `maintain_window_layout` / `cmd_maintain_width` redundant spawns, broken Regime-1 fast path, and partial-mutation fallback failure
- **Location:** `src/cli/layouts.rs:1173,1183,1190,1268-1274,1281-1287`, `src/cli/toggle.rs:803-836,924-927`
- **Mechanism:**
  1. Calls `tmux -V` twice (`replay_allowed` before Regime-1 fast path, then `json_layouts_supported`).
  2. Stores serialized `json` (without tmux's `"I"`/`"a"` fields) into `@sidebar_layout_snapshot`, so the re-fired hook's `probe.snapshot == probe.layout` is always `false`.
  3. `pin_sidebar_leaf` mutates `tree` before returning `false` on sibling failure; caller ignores the `bool`, causing `validate_tree` to fail and drop the valid proportional replay.
  4. `cmd_maintain_width` runs 4 separate `display_message`s + unconditional `set_window_option` + `reclamp_sidebar_width` even after replay already pinned the sidebar (7–12 spawns per event).
- **Fix:** Batch reads; check `probe.snapshot == probe.layout` before `tmux -V` (once); store live `#{window_layout}` after `select-layout`; clone `tree` before `pin_sidebar_leaf`; skip `reclamp_sidebar_width` when replay succeeded and skip `record_last_window_width` when unchanged.

#### B-42. `overview::forward_for_drive` resets Enter debounce on every non-Enter char, failing on multi-line pastes
- **Location:** `src/cli/overview.rs:179-193`
- **Mechanism:** Every character between newlines executes `*last_enter_forward = None`, so `cmd1\ncmd2\ncmd3\n` submits every line individually (debounce only stops `\n\n`).
- **Fix:** Track `last_key_at` and only clear the burst state when inter-key gap exceeds the paste threshold (e.g. `> 20ms`).

#### B-43. `switch` MRU never records the origin pane, breaking alt-tab bounce with 3+ agents
- **Location:** `src/cli/switch.rs:461-464,1062-1070`
- **Mechanism:** `record_jump(&pane_id)` only pushes the target pane, never `self.current_pane`. With 3+ panes (`%1`, `%2`, `%3`), jumping from `%3` → `%2` puts `["%2", ...]` at head without `%3`, so the next `<key> <enter>` jumps to `%1` instead of bouncing back to `%3`.
- **Fix:** Push `self.current_pane` (if in `self.entries`) before pushing `pane_id` so MRU head is `[target, origin, ...]`.

#### B-44. Linux `notify-send` missing `--` drops notifications starting with `-`
- **Location:** `src/desktop_notification.rs:291-297`
- **Mechanism:** Omitting `"--"` before `title, body` causes `notify-send` to parse markdown bullets like `"- Fixed bug"` as invalid CLI flags and fail silently.
- **Fix:** Insert `"--"` before `title, body`.

#### B-45. `worktree::remove_with` deadlocks if the worktree directory was manually deleted
- **Location:** `src/worktree/flow.rs:343-355`, `src/git.rs:112-122`
- **Mechanism:** When `!env.worktree_path_exists`, `worktree_remove` is skipped, leaving `.git/worktrees/<name>` unpruned; `git branch -D` then fails (`used by worktree`) and blocks `kill_window` forever.
- **Fix:** Run `git worktree prune` before `branch_delete` when `!worktree_path_exists`.

#### B-46. `agent-sidebar.conf` leaves `#{@agent_sidebar_bin}` unquoted in all four `maintain-width` hooks
- **Location:** `agent-sidebar.conf:369-372`, `tests/conf_wiring.rs:57`
- **Mechanism:** `"run-shell -b \"#{@agent_sidebar_bin} maintain-width #{window_id} #{client_width}\""` breaks whenever the plugin/home path contains spaces (unlike every other hook in `agent-sidebar.conf`).
- **Fix:** Quote `#{@agent_sidebar_bin}` inside the shell string (matching lines `278-282`/`302`) and update `tests/conf_wiring.rs`.

#### B-47. `capture::ansi::palette_rgb` uses the wrong 6×6×6 color cube formula
- **Location:** `src/cli/capture/ansi.rs:87-91` (vs `src/cli/shared_html.rs:19-25`)
- **Mechanism:** Computes `(c * 255) / 5` (`0, 51, 102, 153, 204, 255`) instead of the xterm-256 cube (`0, 95, 135, 175, 215, 255`), skewing truecolor quantization and overview light-background luminance checks.
- **Fix:** Reuse `shared_html::ansi_256_to_rgb`.

#### B-48. Double-width (CJK/emoji) cells shift HTML captures right and clip their right half in `overview`
- **Location:** `src/cli/capture/ansi.rs:152-160`, `src/cli/capture/render_html.rs:101-152`, `src/cli/overview.rs:1790-1799`
- **Mechanism:** `parse_ansi` writes a `' '` placeholder at `x+1` without a continuation flag: `render_html` emits 2ch + 1ch = 3 cols per wide glyph, and `overview::paint_grid` calls `set_char(' ')` instead of `set_skip(true)`, overwriting the right half of every wide glyph.
- **Fix:** Add `continuation: bool` to `StyledCell`; skip continuation cells in `render_html` and call `target.set_skip(true)` in `overview::paint_grid`.

---

## P3 — Low Bugs, Polish, Config/Doc Drift & Test Hygiene

### Low Bugs & Performance Polish
- **B-49 (`spinner_frame % 8` vs `DONE_PULSE` len 6):** `src/app.rs:206-210`, `src/lib.rs:28,32` — `spinner_frame` wraps at 8 while `DONE_PULSE` has length 6, causing a visible double-blink stutter every 1.6s. Wrap at `lcm(8, 6) = 24` or use `wrapping_add(1)`.
- **B-50 (Idle 62.5 Hz wakeups & 5 Hz static redraws):** `src/app.rs:168-173,206-210` — `event::poll` clamps to 16ms even when no async worker or debounce is pending, and the 200ms timer sets `needs_redraw = true` even when nothing is animating (including unviewed windows). Gate 16ms clamp on in-flight work and spinner redraws on `has_active_animation()`.
- **B-51 (`BG_CMD_PLACEHOLDER` never cleared):** `src/cli/hook/activity.rs:131-136`, `src/state/refresh.rs:1142-1144`, `src/cli/hook/handlers/session.rs:15-59` — `"(background shell)"` is skipped by `clear_dead_bg_shells` and never cleared on `SessionStart(startup)`, keeping panes permanently in `background` on subsequent `Stop`s.
- **B-52 (No-op hook `SIGUSR1` spam):** `src/cli/hook.rs:92-100,266` — `cmd_hook` spawns `tmux list-panes` + `SIGUSR1` even on `TaskCreated` no-ops and short-circuited `on_tool_start` (`PreToolUse`). Return a `mutated: bool` from `handle_event`.
- **B-53 (`collect_other_panes` grouped-session dupes & `discover_bg_shells` race):** `src/tmux/query.rs:238-310`, `src/state/refresh.rs:1242-1251` — `collect_other_panes` lacks `seen_pids` dedup (duplicating non-agent rows in grouped sessions); `discover_bg_shells` promotes `idle -> background` without checking live `@pane_status`, doesn't batch writes, and doesn't clear stale `PANE_BG_PID`.
- **B-54 (`overview::WindowZoom` double-restore & dropped `--interval-ms`):** `src/cli/overview.rs:362-382,436-479,498-532,735-737` — explicit `zoom.restore()` runs again in `Drop::drop` (duplicate tmux round-trip); `--popup --interval-ms <N>` drops `--interval-ms` when spawning the popup child.
- **B-55 (`toggle` / `layouts` close-path & overflow gaps):** `src/cli/toggle.rs:533-566,1107`, `src/cli/layouts.rs:986-1018` — `schedule_restore_after_pane_exit` (used by `q`) omits clearing `@sidebar_layout_snapshot`/`@sidebar_auto_hidden` and skips `@sidebar_saved_layout` fallback if `--restore-base` fails; `sidebar_width_cells_with` uses unchecked `window_width * pct`; `restore_base_builtin` omits the floating-pane guard.
- **B-56 (`cli::todo::cmd_add` newline corruption):** `src/cli/todo.rs:56-64`, `src/todo.rs:63-71` — embedded `\n`/`\r` corrupts line-delimited `todos.txt` (silently dropping trailing lines or injecting items). Normalize newlines to spaces.
- **B-57 (`"hermes"` missing from `worktree::AGENTS`):** `src/worktree/config.rs:52` — Hermes cannot be spawned from the `n` modal.
- **B-58 (Minor input & state edges):**
  - `src/app/input.rs:79`: `SpawnInput` lacks `if !ctrl`, so `Ctrl-c`/`Ctrl-u`/`Ctrl-w` type literal characters into `NAME`.
  - `src/state/todo.rs:1136-1139`: `TodosUndo::Stale` sets flash error but returns `false`, delaying redraw up to 200ms.
  - `src/state/popup.rs:1062-1069`: `RemoveConfirm` on a folder-spawned pane (`!has_worktree`) displays `"removing worktree…"` instead of `"closing window…"`.
  - `src/state/layout.rs:372-475,609-623`: `g`/`G`/`[`/`]`/`a`/chyron click omit `supersede_pre_search_cursor()`, so `Esc` teleports back to the pre-search row.
  - `src/app/setup.rs:15-24,73-75` + `src/app.rs:325-327,454-458`: startup runs 5 redundant `tmux show -g` spawns; `window_has_no_other_panes` renders 1 full-window frame before exiting; `session_rx` sets `needs_redraw` without re-applying names to `repo_groups`.
  - `src/adapter/antigravity.rs:256-259`: `last_turn_response_content` resets on `SYSTEM` `USER_INPUT` steps (unlike `last_user_prompt_content`).
  - `src/port.rs:51-56,193-209`: `PaneScanTarget` omits `bg_shell_pid`, so Hermes detached bg dev servers never show port badges.
  - `src/cli/hook/activity.rs:282-284`: `ExitPlanMode` hardcodes `@pane_permission_mode = "default"`, clobbering `auto`/`acceptEdits`/`bypassPermissions` until the next lifecycle hook.

### UI & Visual Polish
- **B-59 (`overview` header jam & missing Up/Down):** `src/cli/overview.rs:946-951,1604-1644` — status counts jam directly into hints (`●1tab move`, `●1ctrl-g leave`), `REQUIRED` `"q quit"` overflows tight widths, and `Up`/`Down` arrows do nothing in grid mode.
- **B-60 (`switch` input display-width & narrow hints):** `src/cli/switch.rs:660,688-711` — `draw_input` uses `chars.len()` instead of `display_width` and parks the cursor on the last char at exact width; 40-col hints clip mid-word to `esc clo`.
- **B-61 (`capture` unstyled `┼` junctions):** `src/cli/capture/canvas.rs:131-150` — newly filled crossing junctions leave `fg: None` (rendering bright white instead of dim `239`).
- **B-62 (Narrow-sidebar truncation & minor glitches):**
  - `src/ui/notices/section.rs:171-227,237,287,296`: truncates against `inner_width - 1`/`- 3` instead of full indent (`- 5`/`- 7`), clipping against the right popup border.
  - `src/ui/panes/row/body.rs:12-46,83-106,160-175`: `task_progress_row`/`wait_reason_row`/`idle_hint_row` don't truncate to `ctx.inner_width`; `idle_hint_row` switches to bright `text_active` when active (inconsistent with `prompt_rows`).
  - `src/ui/panes/todo.rs:563-586`: when `visible_height == 0`, pushes an off-screen `TodoRowTarget` at `y = area.y + 1`.
  - `src/ui/panes/row/status.rs:45-56`: when `title_budget == 0` with a permission badge, renders `●  plan12m34s` with no space.
  - `src/ui/panes/chyron.rs:38-46` + `src/state/chyron.rs:253-263`: separate `shown_at.elapsed()` calls can leave 1 blank frame at expiry.
  - `src/ui/panes.rs:585-601,643-666`: `render_repo_popup` with `visible_repo_rows == 1` and `repos.len() > 1` sets `list_rows = 0` (blank popup while keys operate invisibly).

### Config, Docs & Test Hygiene
- **B-63 (Option default & doc drift):**
  - `@sidebar_default_todo_hide_completed`: `agent-sidebar.conf:20,182` seeds `on`, `src/state/global.rs:589` doc says unset means `true`, `global.rs:593-595` returns `.unwrap_or(false)`!
  - `@sidebar_width`: `agent-sidebar.conf:178` seeds `15%`, `src/cli/toggle.rs:1094` falls back to `"30"`.
  - `agent-sidebar.conf:136,172` claims `@agent_sidebar_dir` is set by `tmux-agent-sidebar.tmux` (it actually sets `@agent_sidebar_bin`); line `186` says `@sidebar_show_windows` instead of `@sidebar_default_show_windows`; header comments omit `@sidebar_default_show_windows`, `@sidebar_group_by`, `@sidebar_notifications*`, `@sidebar_agents`, `@sidebar_spawn_layout`, `@sidebar_icon_*`.
  - `AGENTS.md:29` omits `maintain-width`, `layouts`, `todo`, `overview`, `switch`, `notify-focus`; `src/tmux/options.rs:12,256` omits `hermes`/`antigravity`; `docs/overview-grid-spike.md:119-120` and `docs/tmux-3.8.md:11` have stale notes/line numbers.
- **B-64 (Test safety, leaks & clutter):**
  - **Safety rule violation:** `tests/capture_tests.rs:219,280` spawns scoped tmux servers **without `-f /dev/null`**, loading `~/.tmux.conf` and live TPM plugins.
  - Temp files/dirs leaked in `/tmp` without `tempfile::tempdir()`: `src/cli/plugin_state.rs:287-301,598-603`, `src/worktree/flow.rs:1229`, `src/git.rs:131`, `src/adapter/antigravity.rs:684+`, `src/session.rs:352+`.
  - Duplicate test: `src/cli/mod.rs:172` and `src/cli/mod.rs:184` are identical.
  - Stray local (gitignored) clutter: `src/cli/.switch.rs.pending-snap`, `tmp/`, old `.worktrees/`.

---

## Suggested Fix Batching Plan

When you're ready to execute fixes, these group cleanly into **7 focused, independently testable PRs**:

1. **PR 1 — Critical IPC, Process & Notification Fixes (P0):** `B-01` (`get_pane_options` newline trim + real-tmux tests), `B-02` (bare `argv[0]` in `process.rs`), `B-03` (`encode_stamp` delimiter + faithful `test_mock::set`), `B-44` (`notify-send --`), `B-46` (`agent-sidebar.conf` quoting).
2. **PR 2 — Layouts Replay & Builtins Correctness + Perf:** `B-05` (`write_cell` origin), `B-06` (`stamp_indices` leaf IDs), `B-07` (`spread_proportional` underflow), `B-39` (`resolve_other`), `B-40` (`tiled_tree` underflow), `B-41` (`maintain-width` batching & Regime-1), `B-55` (`toggle`/`layouts` close-path & floating-pane parity).
3. **PR 3 — Hook Locks, Subagents & Cross-Agent Parity:** `B-10` (`sync_pane_location` lock scope), `B-11` & `B-24` (OpenCode bridge instance scoping + `session.renamed`/`form.replied`/`routeSessionId`), `B-12` (`on_stop_failure` subagent clear), `B-13` (Claude `agent_id` gating), `B-23` (Claude `reason`/`new_cwd`), `B-25` (notices Hermes/Antigravity/`agy`), `B-26` (Codex parity), `B-27` (Hermes/Antigravity notifications & `-J`), `B-28` (`own_tmux_socket`), `B-29` (`sqlite3` busy timeout & Claude scan order), `B-51`, `B-52`, `B-57`.
4. **PR 4 — State Sync, Freshness & Event-Loop Perf:** `B-14` (`refresh_session_names` before `rebuild_row_targets`), `B-15` (cold `git_info_cache` filter wipe + startup priming), `B-16` (`mark_window_finished_seen` spam & grace race), `B-21` (`GlobalState` freshness guard), `B-22` (unified batched `AGENT_PANE_META_KEYS` teardown + Claude-only `ps` off main thread + `s`/`Enter`/TODO blocking), `B-30`, `B-31`, `B-32`, `B-50`, `B-53`.
5. **PR 5 — Sidebar UI Jank, Scrolling, Popups & TODO Panel:** `B-04` (chyron `ramp[idx]`), `B-17` (wheel scroll vs auto-scroll), `B-18` (TODO 5 Hz oscillation), `B-19` (Repo popup clamp/underflow), `B-20` (hidden completed TODO mutations), `B-33` (TODO `wrap_cache`), `B-34` (chyron fade), `B-35` (TODO add-line `Home`), `B-36` (`z` under repo filter), `B-37` (narrow `branch_ports_row`), `B-38` (cross-panel clicks), `B-49`, `B-56`, `B-58`, `B-62`.
6. **PR 6 — Overview, Switcher, Capture & Worktree Polish:** `B-08` (`show-options -gv`), `B-09` (`run_tui` drain order & poll cap), `B-42` (multi-line paste debounce), `B-43` (`switch` 3-pane MRU), `B-45` (`worktree prune` on manual delete), `B-47` (`palette_rgb`), `B-48` (CJK/emoji wide cells), `B-54`, `B-59`, `B-60`, `B-61`.
7. **PR 7 — Config/Doc Parity, Test Hygiene & Structural Guardrails:** `B-63`, `B-64`, plus adding the `AGENTS.md` open-weights checklist, `tests/agent_parity_tests.rs`, and `option_defaults_parity` tests from the companion strategy report.
