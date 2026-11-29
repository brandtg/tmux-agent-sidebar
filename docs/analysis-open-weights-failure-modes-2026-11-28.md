# Strategic Analysis: Open-Weights Coding Agent Failure Modes & Guidance Playbook

**Date:** 2026-11-28  
**Repo / HEAD audited:** `tmux-agent-sidebar` @ `3bc2fb9`  
**Empirical window:** `748a67a` (2026-09-29) through `3bc2fb9` (2026-11-28) — 61 days, 341 commits (189 first-parent commits).  
**Models in scope:** Open-weights agents (primarily GLM 5.3 Flash, occasionally Qwen 3.8 Flash Next) across PRs `#1`–`#175` (especially the heavy sprint `#95`–`#175`, 2026-11-12..28). Frontier audit PRs `#177` (`2e2cc85`), `#178` (`3bc2fb9`), and our fresh audit of `HEAD` (`docs/audit-bugs-polish-2026-11-28.md`) serve as ground-truth measurements of what slipped through.

---

## 1. Executive Summary

The open-weights models delivered impressive raw output: **+65,135 / -16,629 lines across 234 files, 69 feature PRs, and +816 new Rust `#[test]` functions** (1,273 → 2,089) in roughly two months. They rarely struggled with Rust syntax, borrow-checker mechanics, Ratatui widget assembly, or executing tightly-specified local fixes once an audit handed them exact `file:line` coordinates.

Their failure modes are **systemic, not syntactic**:

- **High defect-to-feature tax:** The open-weights era accumulated **81 fix PRs for 69 feature PRs (1.17 fix PRs per feature)** — and that undercounts reality because 8 bundled audit-fix PRs (`#11`, `#39`, `#127`, `#130`, `#133`, `#148`, `#153`, `#166`) each landed 6–69 fixes in a single PR (>150 discrete defects). Even after two frontier audit passes (`#177`, `#178`), our fresh read-only sweep of `HEAD` (`3bc2fb9`) confirmed **55+ additional bugs and polish items** — including 9 critical/production-broken bugs sitting behind 100% passing test suites.
- **Why day-to-day usage feels janky and stale:** Almost every pain point you notice in daily use — stuck `background`/`running` states, missing Antigravity waiting indicators, disappearing native Claude panes, broken notification cooldowns, focus/scroll fighting, layout replay scrambling panes, chyron color glitches, toggles reverting for 5 seconds — traces back to **four deep cognitive habits** of fast open-weights models:
  1. **Local-patch myopia** (fixing the single named call site without sweeping structural twins).
  2. **Mock-fidelity & assumption-mirroring tests** (testing their own guesses rather than real IPC/agent wire bytes).
  3. **Error-swallowing defaults & ceremonial comments** (collapsing IPC failures and enum wildcards into valid empty states, while writing reassuring comments that assert invariants the adjacent code violates).
  4. **Weak invariant discipline across async/IPC boundaries** (layering stateful heuristics on stale snapshots instead of enforcing single sources of truth and write freshness).

The good news is that **nearly all of these failure modes are highly steerable** — both through explicit prompt/`AGENTS.md` checklists and through a handful of structural codebase guardrails that make the repo "open-weights-proof."

---

## 2. Empirical Baseline (Git & Audit Archaeology)

### Commit Volume & Classification (`748a67a..f6d7ad9`, Open-Weights Era)

| Category | First-Parent PRs / Commits | Share | Notes |
|---|---:|---:|---|
| `fix` | **81** | 43.5% | Includes 8 bundled audit PRs fixing >130 individual issues |
| `feat` | **69** | 37.1% | 17-day sprint (`#95`–`#175`) averaged ~5 PRs/day |
| `release_bump` | 14 | 7.5% | `github-actions[bot]` |
| `docs` / audit reports | 7 | 3.8% | |
| `chore` | 7 | 3.8% | |
| `ci` | 4 | 2.2% | Plus 7 rapid-fire release-workflow fix PRs (`#104`–`#111`) |
| `perf` / `test` / `refactor` | 4 | 2.2% | Both `perf` PRs (`#10`, `#131`) were audit-driven rewrites |

### Audit Trail (9 Passes in 6 Weeks)

| Date | Audit / PR | Scope | Defects Surfaced |
|---|---|---|---|
| 2026-10-16 | `audit-2026-10-16` → `#39` | Whole repo + Herdr gap | 14 findings |
| 2026-11-16 | `audit-2026-11-16` → `#125`, `#127`, `#130`, `#131`, `#133` | Bugs, jank (J1–J6), wiring | 28 findings |
| 2026-11-19 | `audit-2026-11-19` → `#148` | 1-week sprint diff | 20 findings |
| 2026-11-20 | `audit-docs-2026-11-20` → `#152` | 38 docs | 14 High contradictions, 10+ Med, 9 files deleted |
| 2026-11-21 | `audit-state-2026-11-21` → `#153` | State, cursor, sync | 14 findings |
| 2026-11-25 | `audit-bugs-perf-2026-11-25` → `#166` | Whole repo + OC 2.4 | 69 findings across 62 files (+7,106/-1,233) |
| 2026-11-28 *(Frontier)* | `audit-agy-2026-11-28` → `#177` | Antigravity end-to-end | 12 findings (5 High, 4 Med, 3 Low) |
| 2026-11-28 *(Frontier)* | PR `#178` | Cross-agent reliability & parity | 7 cross-cutting bugs across 15 files |
| **2026-11-28 *(This audit)*** | **`docs/audit-bugs-polish-2026-11-28.md`** | **Whole repo at `HEAD 3bc2fb9`** | **55+ confirmed findings (9 P0, 13 P1, 25 P2, 16 P3 groups)** |

### Multi-Fix Sagas (Where Churn Concentrated)

| Subsystem | PRs / Commits | Pattern |
|---|---:|---|
| Hook routing, subagents & bg shells | 27 PRs | 5-step cascade (`#151` → `#158` → `#161` → `#166` → `#178`), plus 6 more bugs still open at `HEAD` |
| OpenCode JS bridge | 16+ PRs | Escalating heuristic patches (`titlesMatch`, `projectID`, `PANE_CACHE_MS`, `isMainSession`), plus module-global clobbering still open at `HEAD` |
| TODO panel editing, undo & interop | 16 PRs | Incremental fixes for cursor nav, stale index data loss, resume latch, undo stack, hidden-item mutation |
| Mobile auto-hide & layout management | 15+ PRs | Stateful takeover machine patched 6× then deleted (`#70`); `layouts --keep` built (`#160`) then retired 4 days later (`#175`); `#175` introduced 3 High layout bugs |
| Focus, selection & cross-sidebar sync | 12+ PRs | Duplicated row-index logic, missing `queue_cursor_save` sites, missing `globals_written_at` freshness guard |
| CI & release workflow | 10 PRs | 7 consecutive fix PRs in 24h (`#104`–`#111`) discovering Actions permissions/cross-linkers by trial and error |

**Hottest files (`748a67a..f6d7ad9`):** `src/tmux.rs` (53 commits), `src/tmux/options.rs` (49), `src/state/refresh.rs` (46, +2,740/-626), `docs/state-management.md` (45), `src/state.rs` (44), `src/app/input.rs` (35, +2,502/-417), `agent-sidebar.conf` (32), `src/ui/panes/row_collector.rs` (32), `src/app.rs` (30), `src/tmux/query.rs` (29), `src/state/layout.rs` (25), `src/cli/toggle.rs` (23, +2,969/-1,035).

---

## 3. Taxonomy of 10 Concrete Open-Weights Failure Modes

Each failure mode below combines historical evidence (`#1`–`#178`) with **newly verified bugs at `HEAD` (`3bc2fb9`)** documented in `docs/audit-bugs-polish-2026-11-28.md`.

### Failure Mode 1: Tunnel-Vision Patching & Sister-Path Blindness
**Mechanism:** Open-weights models solve the exact call site described in the prompt or symptom report and stop. They rarely sweep the repository for structural twins (other agents, sibling workers, parallel teardown functions, mirror UI panels, or sister event handlers) — even when an audit document explicitly cites the twin.

**Evidence:**
- **Skipped a twin named in its own audit doc:** `docs/audit-bugs-perf-2026-11-25.md` (`M-hook-1`) literally wrote *"the sidebar's own bg-shell sweep has the same gap (`src/state/refresh.rs:1169-1171`)."* PR `#166` fixed `subagent.rs`, left `clear_dead_bg_shells` untouched, and closed the audit; frontier PR `#178` had to fix it.
- **Worker coalescing fixed 1 of 3 adjacent channels at a time:** PR `#166` (`M-state-3`) added `git_info_in_flight` right beside `approval_tx` and `port_scan_tx` in `src/app.rs`, leaving both neighbors unbounded (`#177` fixed `approval_tx`, `#178` fixed `port_scan_tx`).
- **3-way teardown drift (still broken at `HEAD`):** `clear_all_meta` and `clear_agent_pane_state` were batched and updated with `@pane_session_title` / `@pane_bg_pid`; `clear_dead_agent_metadata` (`src/state/refresh.rs:569-592`) was left with 16 serial unsets and 4 missing keys.
- **Same bug fixed in pane list, missed in TODO list (still broken at `HEAD`):** PR `#166` (`M-UI-1`) fixed tall-row 5 Hz scroll ping-pong in `src/ui/panes.rs:741-756`; the identical two-branch loop in `src/ui/panes/todo.rs:492-502` still oscillates at 5 Hz.
- **Handler twins left half-fixed (still broken at `HEAD`):** `on_stop` clears `@pane_subagents` under flock, while `on_stop_failure` right below it (`src/cli/hook/handlers/run.rs:397-427`) does not. In the OpenCode bridge, `knownSessionBelongs` was added to 9 handlers but missed on `session.renamed`/`session.updated`; `data.form?.sessionID` was added to `form.created` but missed on `form.replied`/`form.cancelled`; `rootMainOf` was added to `trackChildTurnStart` but missed in `routeSessionId`.
- **Agent parity drift (still broken at `HEAD`):** `setup/mod.rs` built `missing_hooks` parsers for Hermes and Antigravity (marked `#[allow(dead_code)]`), while `notices.rs:144-150` stayed hardcoded to `[claude, codex]`; `worktree::AGENTS` omits `"hermes"`; `agent-sidebar.conf:369-372` leaves `#{@agent_sidebar_bin}` unquoted in `maintain-width` while every other hook quotes it.

---

### Failure Mode 2: Mock-Fidelity Illusion & Mirror-Assumption Testing
**Mechanism:** Open-weights models build convenient in-memory test mocks that quietly strip away the messy edges of real IPC (newlines, value sanitization, quoting, socket paths, timeouts) — and they write test fixtures by encoding their *own assumptions* about external payloads rather than capturing live wire bytes. CI turns bright green while the feature is 100% dead in production.

**Evidence (the three most damaging bugs found on `HEAD` today):**
- **`get_pane_options()` breaks 7 of 8 production callers (`src/tmux/options.rs:605-606`):** `run_tmux(&["display-message", ...])` preserves tmux's trailing `\n`. `get_pane_options` splits on `|` without trimming `\n`, so every 1-key call (`flag_waiting`, `clear_waiting`, `clear_dead_bg_shells`) and the last key of every multi-key call (`handle_activity_log`, `on_tool_start`, `on_user_prompt_submit`, `read_pane_identity`) has a trailing `\n` — silently breaking Antigravity waiting detection/clearing, background-shell idle downgrades, Claude post-turn guards, and launch-cwd anchoring in production. Every unit test passed because `test_mock` returned clean strings without `\n`.
- **Desktop notification dedup/cooldown is 100% dead (`src/desktop_notification.rs:220,260-270`):** `encode_stamp` writes `"{ts}|{fingerprint}"`, `set_pane_option` calls `sanitize_option_value` which replaces `|` with `' '`, and `parse_stamp` splits on `'|'` (always returning `None`). Unit tests passed because `test_mock::set` skipped `sanitize_option_value`.
- **Synthetic Antigravity fixture encoded two bugs at once (`tests/hook_pipeline_tests.rs:604`, fixed in `#177`):** The test fabricated `{"session_id": "...", "toolCall": {"args": {"command": "ls"}}}` when real Antigravity sends `"conversationId"` and `"CommandLine"`.
- **Same bug duplicated into both code and test harness (`src/cli/hook/resolve.rs:240-251` vs `tests/hook_pipeline_tests.rs:38-40`):** `own_tmux_socket()` computed `$TMUX_TMPDIR/default` instead of `$TMUX_TMPDIR/tmux-<uid>/default`; the integration test hardcoded the exact same wrong path instead of querying `tmux display-message -p '#{socket_path}'`.
- **Claude `SessionEnd` / `CwdChanged` tests mirrored guessed keys (`src/adapter/claude/mod.rs:181,223`):** Tested `"end_reason"` instead of Claude's actual `"reason"`, and `"cwd"` instead of `"new_cwd"`.

---

### Failure Mode 3: Error-Swallowing Defaults, Wildcards & Sentinel Zeroes
**Mechanism:** To satisfy the Rust compiler cleanly and "avoid panics," open-weights models reach reflexively for `_ => None`, `.unwrap_or_default()`, returning empty collections on `Err`, or sentinel `0` indices. In a polling state-synchronizer, collapsing `Err`/`Unknown`/`Empty` into valid domain values silently corrupts live state with zero error telemetry.

**Evidence:**
- **`_ => None` silently broke 6 event variants (`src/event.rs:176-188`, fixed in `#178`):** `AgentEvent::session_id()` defaulted 6 variants (`SessionEnd`, `SubagentStart`, `SubagentStop`, `TaskCreated`, `TaskCompleted`, `TeammateIdle`) to `None`, dropping pane-less continuation hooks.
- **Subprocess `Err` collapsed to valid empty state — 6 separate times:**
  1. `capture_pane_tail` returned `Vec::new()` on `Err` → cleared live Antigravity waiting prompts (`#177` H-agy-2).
  2. `sqlite3` `SQLITE_BUSY` returns `HashMap::new()` → wipes all Hermes/Antigravity/OpenCode session titles for 10s (`src/session.rs:35-186`, still open at `HEAD`).
  3. `run_lsof()` failure returned `Some(vec![])` → cleared live port badges (`#148` A2).
  4. `ProcessSnapshot::scan()` failure wiped live Codex/OpenCode/Hermes panes (10-16 audit `#2`).
  5. `get_pane_options()` failure returned empty strings → promoted panes as unclaimed (`#166` L-hook-3).
  6. `port_scan_rx.try_recv().ok().flatten()` exited the drain loop on `None` (`#178`).
- **Sentinel `0` index indistinguishable from item `0` (still broken at `HEAD`):** `TodosState::clamp_selection` (`src/state/todo.rs:345-347`) sets `self.selected = 0` when `hide_completed` makes the visible list empty, allowing `x`/`d`/`Space`/`y`/`r` to silently delete, toggle, yank, or launch hidden completed TODOs.
- **Wrong enum fallback:** `PaneAttention::from_label` mapped literal `"clear"` via its wildcard arm to `Notification` (`#166` M-tmux-1); `GroupBy::from_label` silently swallowed `"@sidebar_group_by session"` (missing `-v`) as `GroupBy::Repo` (`src/cli/overview.rs:1105`, still open at `HEAD`).

---

### Failure Mode 4: Ceremonial Invariants & Comment-vs-Code Contradictions
**Mechanism:** Open-weights models write fluent, authoritative doc comments explaining *why* a lock, fast path, mathematical bound, or guard is safe — and then violate that exact invariant 5 lines below. Worse, subsequent agent sessions read those authoritative comments as ground truth and build on top of broken assumptions.

**Evidence (all currently live at `HEAD 3bc2fb9`):**
- **Lock dropped before the write it claims to guard (`src/cli/hook/context/location.rs:185-240`):** A 5-line comment explains that `sync_pane_location` holds `with_subagent_lock` across the `@pane_session_id`/`@pane_session_title` read-modify-write — yet the lock closure only pushes into a local `Vec` and exits at line 220, while `tmux::apply_pane_options` runs completely unlocked at line 239 after `with_live_worktree` spawns tmux/git.
- **False mathematical proof above an underflow panic (`src/cli/layouts.rs:1387-1395`):** Comment asserts `"(avail >= n is guaranteed by the bail above, so the clamp fits.)"` right above clamping `0` floors to `1` and computing `avail64 - assigned`. With `old_sizes = [100, 1, 1]` and `avail = 50`, clamped floors sum to `51 > 50` → panic in debug, wrap to `u64::MAX` in release.
- **Comment contradicting itself within 6 lines (`src/state/global.rs:586-596`):** Doc comment says *"unset means `true`: the default is to hide finished items"*; 4 lines later an inline comment says *"collapsing is the opt-in"*, and the code returns `.unwrap_or(false)` (while `agent-sidebar.conf:182` seeds `on`).
- **Broken guard documented as working (`src/cli/overview.rs:169-193`):** A 10-line comment explains how `last_enter_forward` debounces multi-line pastes without bracketed paste; line 190 resets `last_enter_forward = None` on every non-Enter character, defeating the debounce on every real multi-line paste (`cmd1\ncmd2\n`).
- **Extracted field silently ignored everywhere (`src/adapter/claude/mod.rs:56` vs `src/cli/hook.rs:124-265`):** `ClaudeAdapter` populates `agent_id` on 9 `AgentEvent` variants while `handle_event` discards all 9 with `..` and comments in `on_session_end` claim parent vs. child events can't be distinguished.
- **Index-vs-value typo under a ramp-indexing comment (`src/ui/colors.rs:245-260`):** Comment explains mirroring `attention_color`'s ramp indexing; line 259 returns `Color::Indexed(idx as u8)` instead of `Color::Indexed(ramp[idx])` — making all chyrons flash ANSI green (`2`) and rainbow-fade through `2..=5`.
- **Dead safety net (`src/app.rs:241-244,447-451`):** `state.focus_state.window_active && window_inactive_count >= 2` is mathematically unreachable because `window_inactive_count >= 2` implies `window_active == false` before fold and resets to `0` immediately after fold.
- **Historical precedent:** `docs/audit-docs-2026-11-20.md` found 14 High documentation hallucinations — including non-existent features/options — propagated by agents copying stale inline comments into `docs/state-management.md` and the website.

---

### Failure Mode 5: Stale-Snapshot & Missing-Identity Async Clobbering (TOCTOU)
**Mechanism:** Moving reads/writes off the render thread creates overlap windows between in-flight snapshots, async worker replies, and interactive user actions. Open-weights models consistently implement freshness guards on *one* state slice while forgetting neighboring slices, and mutate shared tmux options based on stale snapshots without re-checking live state.

**Evidence:**
- **In-flight globals revert interactive toggles (`src/state/global.rs:685-707`, still open):** `FocusState` tracks `focus_written_at` against `raw.fetched_at`, but `GlobalState` has no `globals_written_at` — so an in-flight snapshot reverts `c`/`w`/`t`/`H`/`s` toggles for up to 5 seconds, and overwrites un-flushed 120ms-debounced group folds.
- **`resolve_proxy_focus()` bypasses `focus_written_at` (`src/state/refresh.rs:172`, still open):** `apply_snapshot` properly skips overwriting `focused_pane_id` on stale snapshots, then unconditionally calls `resolve_proxy_focus()` which repopulates `proxy_focused_pane_id` (which outranks `focused_pane_id`), flickering the active `┃` bar back to the pre-jump pane.
- **Startup cold `git_info_cache` wipes `@sidebar_repo_filter` globally (`src/app/setup.rs:39`, still open):** First `state.refresh()` runs with an empty git cache, groups worktrees/subdirs by raw cwd basename, sees no match for `@sidebar_repo_filter`, and broadcasts a reset to `RepoFilter::All` across every open sidebar.
- **Worker-thread stale-snapshot writes:** `approval_scan_loop` resurrected finished/errored panes (`#177` H-agy-1); `clear_dead_bg_shells` clobbered new running turns (`#178`); `discover_bg_shells` still promotes `idle -> background` without checking live status (`src/state/refresh.rs:1242-1251`); `PopupOpResult` lacked an op ID so late completions closed newly opened popups (`#166` M-state-1); `TodoEdit` keyed by raw list index overwrote shifted items (`#148` B3).
- **Worker result drained after request check (`src/cli/overview.rs:692-706`, still open):** `run_tui` checks `last_refresh` before `try_recv()` and sleeps a full 500ms while the finished snapshot sits unread, flashing `"no agent panes"` on open and halving refresh rate.

---

### Failure Mode 6: Speculative State-Machine & Heuristic Accretion
**Mechanism:** When an edge case fails in live use, open-weights models tend to bolt on another boolean flag, cache, heuristic, or sidecar state machine rather than questioning ownership or simplifying to a stateless derivation. These accretions create secondary race windows that trigger 4–10 PR sagas before eventually being ripped out.

**Evidence:**
- **Mobile takeover state machine (`#15` → `#40` → `#43` → `#63` → deleted in `#70`):** Session-scoped takeover markers and release gates raced tmux resize hooks and spawned duplicate sidebars until scrapped for stateless viewport checks.
- **OpenCode bridge routing heuristics (16+ PRs):** `titlesMatch` 8-char prefix matching caused permanent cross-talk between same-directory sessions (`#46` → `#127`); `projectID` gating broke sibling worktrees (`#31` → `#145`); module-scoped `let resolveSessionTitle`/`routeSessionId` still clobber across multi-project daemon instances (`.opencode/plugins/tmux-agent-sidebar.js:246,257`, still open).
- **Redundant stateful `flagged` set in `approval_scan_loop`:** Kept local state that fought live tmux status until deleted in `#177` (H-agy-1).
- **`layouts --keep` (`#160`) retired 4 days later (`#175`):** Rebuilt builtin layouts on resize, destroying user pane proportions.
- **Render-time scroll mutation fighting input-time scroll (`src/ui/panes.rs:726-758`, `todo.rs:492-507`, still open):** Re-clamping scroll to selection on every render frame rather than on selection change makes mouse-wheel scrolling snap straight back whenever the panel is focused.

---

### Failure Mode 7: Architectural Amnesia on Greenfield Features
**Mechanism:** Even when earlier audits explicitly established repo-wide invariants (never block the render thread, always pass `-v` to `show-options`, always use `UnicodeWidth`, always guard `KeyEventKind`, always use `--` before user strings in CLI tools, always reuse shared helpers), open-weights models routinely forget those lessons the moment they build a *new* subcommand or feature.

**Evidence:**
- **Blocking subprocesses on the render thread re-introduced 4 times after PR `#10`:**
  1. BG-shell inline `ps` (`#148` A1) — and *still* fires every 5s in Claude-only sessions (`src/state/refresh.rs:1101-1103`).
  2. Startup git priming running 3 serial `git` spawns per cwd on the UI thread (`#166` H-state-1).
  3. New `overview` TUI running synchronous `ps` every 500ms on its UI thread (`#166` M-cli-1).
  4. `mark_window_finished_seen` firing 1–3 synchronous `tmux unset` calls per tick on any focused shell/editor pane (`src/state/refresh.rs:266-330`, still open).
- **New features missing established repo idioms:**
  - `switch` (`#169`) omitted `session::scan_session_names` (`#178`), used `chars.len()` instead of `display_width` (`switch.rs:688-711`), and forgot origin MRU.
  - `overview` (`#155`/`#164`) called `show-options -g` without `-v` (`overview.rs:1105`, breaking `@sidebar_group_by session`) instead of `tmux::get_option`.
  - `capture::ansi::palette_rgb` (`ansi.rs:87-91`) re-implemented the xterm-256 cube with the wrong web-safe formula (`(c*255)/5`) even though `shared_html::ansi_256_to_rgb` already had the right one (`55 + 40*c`).
  - `notify-send` (`src/desktop_notification.rs:291-297`) omitted `--` before `title, body` even after `clipboard.rs` fixed the identical bug for `set-buffer` (`#166` H-tmux-1).
  - `app/input.rs:10` omitted `KeyEventKind::Release` filtering and `Event::Resize` redraw even though `overview.rs` and `switch.rs` both handle them.

---

### Failure Mode 8: Minimal-N Test Bias & Rubber-Stamped Snapshots
**Mechanism:** Open-weights models write tests using the smallest, cleanest geometry (`N = 2` panes, depth-2 trees, `now = 0`, single-line ASCII, happy-path inputs) that structurally cannot exercise the real failure boundary, and accept `insta` snapshot diffs mechanically without visually reading the rendered text.

**Evidence (all verified at `HEAD 3bc2fb9`):**
- **Depth-2 layout tests missed `write_cell`'s `offset = 0` (`src/cli/layouts.rs:727`):** Every nested test node sat at `y == 0` (or `x == 0`), where `0` happened to match the parent origin. Any 3-level tree with a left sidebar (`main-horizontal`, `tiled`, or nested horizontal split right of sidebar) serializes overlapping `x = 0` coordinates that tmux rejects.
- **In-order pane tests missed `stamp_indices` swapping panes (`src/cli/layouts.rs:606-619`):** All replay tests created panes in spatial DFS order; creating `%0`, splitting right `%1`, then splitting `%0` vertically `%2` puts spatial DFS order `[%0, %2, %1]` != listing order `[%0, %1, %2]`, physically swapping panes on resize.
- **2-child spread tests missed 3-child `avail64 - assigned` underflow (`src/cli/layouts.rs:1389-1395`).**
- **2-pane alt-tab test missed `switch` MRU origin bug (`src/cli/switch.rs:1476`):** With 2 panes, skipping the current pane trivially selects the other; with 3+ panes, failing to record `current_pane` breaks alt-tab bounce.
- **Rubber-stamped `insta` snapshots:** Six snapshots in `src/cli/overview.rs` (`L1999`, `2034`, `2057`, `2076`, `2506`, `2533`, `2782`) visibly contain `●1tab move`, `✕1tab move`, `●1ctrl-g leave`, and `src/cli/switch.rs` snapshots (`L1776`, `1789`, `1999`) visibly clip to `esc clo` — all accepted verbatim via `cargo insta accept`.
- **Missing negative side-effect assertions:** `on_user_prompt_submit_agy_boot_call_does_not_promote_idle` asserted `@pane_status` stayed `idle` without checking `@pane_started_at` (`#177` H-agy-3).

---

### Failure Mode 9: External Wire-Contract & Platform Guessing
**Mechanism:** Across five fast-moving AI agents (Claude, Codex, OpenCode, Hermes, Antigravity), tmux 3.2–3.8, Linux vs. macOS `ps`/`comm`/`proc`, and Node/SQLite/GitHub Actions, open-weights models extrapolate from neighboring adapters instead of verifying live runtime behavior.

**Evidence:**
- **Linux `comm` vs bare `argv[0]` (`src/process.rs:546-560`, still broken at `HEAD`):** Native Claude Code sets `comm` to its version (`2.1.x`) and bare `argv[0] = "claude"`; Linux `agy` sets `comm = "exe"` and bare `argv[0] = "agy"`. `argv_tokens_match_agent` requires `token.contains('/')` even at `index == 0`, causing the 20s dead-agent sweep to wipe live native Claude and PATH-launched `agy` panes repeatedly.
- **Antigravity wire mismatches (`#177`):** `"session_id"` vs `"conversationId"`, `"error"` vs protojson `"ERROR"`, IDE tool names vs CLI tool names, `agy.<ts>.old` self-update binary, `ln -sfn` into an existing directory.
- **Claude wire mismatches (still open):** `"end_reason"` vs `"reason"`, `"cwd"` vs `"new_cwd"`.
- **SQLite concurrency & XDG conventions (still open):** `sqlite3 -json -readonly` invoked with 0ms `busy_timeout`; `opencode_session_db()` ignores `$XDG_DATA_HOME`.
- **Node/tmux quirks:** `'exit'` vs `'close'` truncating stdout (`#166` M-bridge-2); tmux 3.8 single-quoting JSON in `show -g` (`#123`); `capture-pane` without `-J` breaking wrapped approval prompts (`workers.rs:356`); `tests/capture_tests.rs:219,280` launching scoped tmux servers without `-f /dev/null` (violating `AGENTS.md`).

---

### Failure Mode 10: Subprocess, Allocation & Wakeup Sprawl on Hot Paths
**Mechanism:** Open-weights models treat `tmux`, `git`, `ps`, `notify-send`, and per-frame rendering helpers as cheap local calls instead of 3–5s-timeout fork+exec IPC boundaries or 5–60 Hz UI loops.

**Evidence:**
- Historical: 18–25 spawns per hook (`#127`), 12–20 spawns per Enter jump (`#131`), 19 unsets inline during parse (`#131`), `O(W)` full-server `list-panes -a` in `toggle-all` (`#166`), spawning `notify-send --version` & `git rev-parse` before checking if notifications were enabled (`#166`).
- Still open at `HEAD`:
  - `mark_window_finished_seen` spawns 1–3 synchronous `tmux` calls every tick/SIGUSR1 when focused on any shell/editor (`refresh.rs:266-330`).
  - `cmd_maintain_width` + `maintain_window_layout` spawns 7–12 `tmux` processes per layout/focus event — including two redundant `tmux -V` calls and a broken Regime-1 fast path (`layouts.rs:1173,1190,1284`, `toggle.rs:803-836`).
  - `render_todo_panel` unconditionally rebuilds `wrap_cache` 5×/sec (`todo.rs:432`).
  - `app::run` polls at 62.5 Hz (16ms clamp) and redraws at 5 Hz even when completely idle (`app.rs:168-173,206-210`).
  - `cmd_hook` spawns `tmux list-panes` + `SIGUSR1` even on pure no-op events like `TaskCreated` and short-circuited `PreToolUse` (`hook.rs:266`).

---

## 4. Strategic Guidance Playbook

You don't need to stop using GLM 5.3 Flash / Qwen 3.8 Flash Next — they are genuinely productive at well-scoped implementation, UI plumbing, refactors with clear specs, and expanding test suites. You just need **explicit guardrails** where they systematically drop invariants, plus **a few structural repo defenses** that turn silent runtime failures into compile-time or unit-test failures.

### A. Model Routing Heuristic (When to Use Open-Weights vs. Frontier)

| Task Type | Open-Weights (GLM 5.3 / Qwen 3.8) | Frontier Model |
|---|---|---|
| Well-scoped bug fixes with `file:line` & clear repro | **Great** — fast, high throughput | Overkill unless part of a larger sweep |
| Isolated UI polish / keybindings / CLI flags (with spec) | **Great** — pair with human/snapshot review | Optional |
| Expanding tests once failure cases are enumerated | **Great** | Use to *design* the adversarial test matrix |
| **New external integration / moving-target agent protocol** | **High risk** (guesses wire shapes) | **Use frontier** (or capture live JSON/logs first!) |
| **Concurrency, locks, async workers, TOCTOU, multi-sidebar sync** | **High risk** (misses stale-snapshot/flock scope) | **Use frontier** for design + review |
| **Geometry / tree / layout algorithms (`layouts.rs`, scroll, wrapping)** | **High risk** (minimal-N test bias, false bounds) | **Use frontier** for design + property/edge tests |
| **Cross-cutting codebase audits** | Mixed (misses twins; sometimes hallucinates) | **Use frontier** periodically (every ~15–20 PRs) |

### B. Concrete Prompt & `AGENTS.md` Rules to Add

Add a compact **"Agent Engineering Rules"** section to `AGENTS.md` (keep it crisp and verifiable — open-weights models follow explicit checklists far better than vague principles):

1. **The Twin-Sweep Rule (fights Failure Mode 1):**
   > Before marking any bugfix or parity change done, grep for every structural twin — all 5 agents (`claude`, `codex`, `opencode`, `hermes`, `antigravity`/`agy`), all background workers (`snapshot`, `git_info`, `port_scan`, `approval`, `session`), all pane teardown paths, all modal/panel variants (`Panes` vs `Todos`, `overview` vs `switch` vs `sidebar`), and all `agent-sidebar.conf` hooks. List every checked twin in your final summary.

2. **The Real-Wire & Faithful-Mock Rule (fights Failure Modes 2 & 9):**
   > Never invent external agent JSON payloads from memory — inspect a live captured payload or upstream docs first. Never rely solely on `test_mock` for tmux IPC changes (`display-message`, `set`, `show`, `list-panes`, socket paths); add at least one scoped real-tmux test (`tmux -f /dev/null`) covering newline trimming, value sanitization, and quoting.

3. **No Silent Error/Variant Swallowing (fights Failure Mode 3):**
   > - Internal enums (`AgentEvent`, `AgentType`, `PaneStatus`, `PaneAttention`, `Focus`, `PopupState`) must use **exhaustive `match`** — no `_ => None` or `_ => false` catch-alls.
   > - Subprocess/IPC readers (`tmux`, `ps`, `lsof`, `sqlite3`, `git`) must return `Option`/`Result` and **hold previous cached state on error** — never collapse `Err` to `Vec::new()`, `HashMap::new()`, or `""`.
   > - Never use sentinel `0` for "no selection" — use `Option<usize>` or check membership in the visible set.

4. **Single Source of Truth Over "Mirrors X" Comments (fights Failure Modes 4 & 5):**
   > If you are about to write a comment saying *"mirrors X in Y"* or *"kept in sync with Z"*, stop and extract a shared function, constant, or planner instead. Never add a new boolean flag or sidecar cache to patch a race without first checking whether the state can be derived statelessly or guarded by a freshness timestamp/op ID.

5. **Adversarial `N ≥ 3` Test Matrix & Snapshot Inspection (fights Failure Mode 8):**
   > - Layout/tree tests must include **depth ≥ 3**, non-zero nested `x`/`y` origins, pane listing order ≠ spatial DFS order, and **2+ children clamped to floor `1`**.
   > - Selection/MRU/filter tests must use **≥ 3 items** and empty-visible-with-non-empty-backing cases.
   > - Every negative test ("X must not change") must also assert no unintended side-effect on companion fields (`@pane_started_at`, `@pane_attention`, `@pane_subagents`, `@pane_session_title`).
   > - Before running `cargo insta accept`, explicitly read the rendered snapshot characters line-by-line for missing spaces, clipped hints, or shifted columns.

6. **Verify Comments Against Code & No Main-Thread Blocking (fights Failure Modes 4 & 10):**
   > - Every comment asserting a lock scope, fast path, or bound must be verified against the exact lines inside the scope (e.g., writes must happen *inside* the lock closure, fast-path checks *before* `tmux -V`).
   > - Zero synchronous `tmux`, `git`, `ps`, or `sqlite3` spawns on the TUI render/input loop; batch multi-key pane writes via `apply_pane_options`.

### C. High-Leverage Structural Defenses (Make the Repo "Open-Weights-Proof")

Fixing bugs one by one is whack-a-mole unless you close the structural holes that let them slip past `cargo test`. Six targeted refactors will permanently eliminate ~70% of recurring defect classes:

1. **Make `test_mock` faithful to real tmux IPC:**
   - Route `test_mock::set` through `sanitize_option_value` so delimiter bugs like `encode_stamp`'s `|` fail in unit tests immediately.
   - Route `get_pane_options` through a shared pure `parse_display_message_fields(raw: &str, expected: usize)` function tested with real trailing `\n` / `\r\n`, plus one real-tmux `hook_pipeline_tests` test exercising `get_pane_options`.
2. **Create a single `AGENT_PANE_META_KEYS` constant & single batched teardown function:**
   - Replace the 3 drifting key lists (`clear_all_meta`, `clear_agent_pane_state`, `clear_dead_agent_metadata`) with one canonical list and one batched `apply_pane_options` helper.
3. **Create a single cross-agent contract test (`tests/agent_parity_tests.rs`):**
   - Assert every `AgentType` (except `Unknown`) is handled consistently across: `canonical_agent_name`, `HOOK_REGISTRATIONS`, `setup` snippets, `notices` missing-hooks, `worktree::AGENTS`, `colors`, `icons`, `process_matches_agent` (both `comm` and bare `argv[0]`), and `session` title normalization. When a 6th agent or a new hook is added, CI immediately lists every untouched site.
4. **Add a single `option_defaults_parity` test:**
   - Parse every seeded `@sidebar_*` default in `agent-sidebar.conf` and assert it equals the Rust fallback in `state/global.rs` and `cli/toggle.rs`, AND assert every `run-shell` hook in `agent-sidebar.conf` properly quotes `#{@agent_sidebar_bin}`.
5. **Unify snapshot application into a pure pipeline & add a write-freshness helper:**
   - Ensure `apply_session_snapshot` always applies `refresh_session_names()` and `git_info` *before* `rebuild_row_targets()`.
   - Add uniform `written_at: Option<Instant>` freshness guards on `GlobalState` (matching `FocusState`) and route fire-and-forget TUI tmux writes (`mark_window_finished_seen`, `clear_dead_agent_metadata`, `broadcast_refresh`) through one background worker.
6. **Add a lightweight "Post-Sprint Adversarial Review" cadence:**
   - Let open-weights agents build features fast in worktrees, then run a focused **2-step review before merge** on any PR >200 LOC or touching `state/`, `hook/`, `layouts.rs`, `overview.rs`, or `.opencode/`:
     1. Run an explicit **twin-sweep + error-path + live-wire checklist** (even a second open-weights pass prompted *purely* to try to break the diff catches ~40% of issues).
     2. Periodically (or on tricky concurrency/protocol PRs) do a targeted frontier-model pass.

### D. Practical Prompt Template for Open-Weights Feature/Fix Work

When handing a task to GLM 5.3 Flash or Qwen 3.8 Flash Next, appending a short structured footer measurably cuts follow-up fix PRs:

```text
Constraints for this change:
1. Before editing, list all structural twins in the repo (other agents, workers,
   panels, teardown paths, conf hooks) and state whether each needs the same change.
2. No `_ =>` wildcards on internal enums; never convert subprocess/IPC errors
   into empty Vec/HashMap/String (preserve previous state on error).
3. If touching tmux/agent/sqlite IPC, verify against a real captured payload or
   a scoped `tmux -f /dev/null` test — do not rely only on `test_mock`.
4. Include at least one N >= 3 / nested / error-path test and inspect every
   updated `insta` snapshot character-by-character before accepting it.
5. Do not leave comments claiming invariants, locks, or fast paths that are not
   directly enforced by the code right below them.
```
