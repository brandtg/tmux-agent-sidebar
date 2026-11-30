# Plan: `p` — kick a todo off as a new agent task (spawn + unsubmitted prompt)

Worktree: .opencode/worktrees/todo-to-prompt (branch todo-to-prompt, off main @ e193e83).

## Goal

Press `p` on a todo in the todo panel and the spawn modal (`n`) opens with the
todo's text pre-filled as the task name. Confirming does everything the normal
spawn does (worktree + branch, new tmux window in the target session, agent
launch, client switch) and then types the task text into the new agent's input
box — bracketed paste, no Enter. The user reviews it in the window and presses
Enter themselves. The mind stays on the todo list: highlight task → `p` →
Enter → you are in a fresh agent with the task loaded.

## Design decisions

- Key: plain `p` ("prompt"), verified unbound in the todo panel and the main
  list (only `Ctrl-p` nav variants exist). While the add line or an edit is
  open, `p` types into the buffer — desired.
- Reuse, not reinvention: this is the existing spawn flow with two additions —
  a pre-filled modal and a prompt-delivery tail. Same modal (kind + agent
  pickers, editing, working/error surface), same `worktree::spawn`, same
  worker thread and rollback, same repo/session resolution from the selected
  row (whatever the cursor last highlighted — no "be on the agent first"
  dance; the todo is the focus).
- One string, dual use: the task name IS the prompt. Editing it in the modal
  changes both the branch slug and the typed prompt. The modal remembers it
  was seeded (`with_prompt`) so `n` keeps its existing contract of launching
  with an empty input.
- Delivery primitive: `tmux::paste_to_pane` (bracketed paste, per-pid buffer,
  no Enter) — never `send-keys -l` for prompt text. tmux degrades to plain
  paste when the pane has not enabled bracketed paste yet.
- Startup race: the agent's TUI needs a moment to boot before the text
  arrives. Delivery runs on the spawn op's worker thread AFTER the client
  switch (the user is already watching the window boot). Originally a fixed
  2.5 s settle; now a bounded readiness poll (see Improvements below) in
  `RealEnv::send_prompt` so tests and the fake never sleep. Failure to
  deliver never fails the spawn — best-effort, logged via debug; worst case
  the user types the prompt.
- Todos are never modified (same principle as `r`: the todo is a pointer).
  Hidden completed items are not actionable (same `selected_visible_index`
  gate as every selected-item mutation).

## Implementation steps

1. src/worktree/flow.rs — `SpawnRequest.initial_prompt: Option<String>`
   (None from the CLI `spawn` and the `n` modal). New `deliver_prompt` tail
   in both spawn_folder and spawn_worktree: after `switch_to_spawned_window`,
   `env.send_prompt(&agent_pane, prompt)`.
2. src/worktree/env.rs — `SpawnEnv::send_prompt(target, text)`; `RealEnv`
   sleeps `PROMPT_SETTLE` then `tmux::paste_to_pane`. `FakeEnv` records the
   call, no sleep.
3. src/state/popup.rs — `SpawnInput` gains `with_prompt: bool`;
   `open_spawn_input_for_repo` gains `prefill` + `with_prompt` params;
   `open_spawn_input_from_selection_with(prefill, with_prompt)` holds the
   shared resolution (the old `open_spawn_input_from_selection` delegates
   with `("", false)`). `confirm_spawn_input` passes
   `initial_prompt: with_prompt.then(|| task_name.clone())`.
4. src/state/todo.rs — `spawn_todo_selected()`: selection gate, clone text,
   `open_spawn_input_from_selection_with(text, true)`.
5. src/app/input.rs — `KeyCode::Char('p')` arm in `handle_todo_key` phase C
   (after the `r` arm).
6. src/ui/help.rs — todos section row: `("p", "Spawn an agent with this task")`.
7. README.md — todo bullet + todos section paragraph.
8. Tests:
   - flow.rs: worktree + folder spawn with `initial_prompt` logs
     `send_prompt` after `send_command`/switch; without it, never logged.
   - state/todo.rs: `p` on empty list no-op; `p` opens the modal pre-filled
     with `with_prompt: true` and the selected row's repo; hidden-completed
     item is inert.
   - Help snapshot update (insta).
9. Gates: cargo fmt, cargo clippy, cargo test, cargo build --release; copy
   the binary into the plugin clone and smoke test (below).

## Edge cases

- Slow agent boot (past the settle): text may not land — user types it; the
  spawn itself is unaffected. Tuning knob: `PROMPT_SETTLE`.
- Todo text starting with `/` or `!`: in a TUI without bracketed paste
  enabled this can open the agent's slash/bang menu instead of pure text.
  Visible before any Enter, so the user just keeps or clears it.
- Long todo text → long branch slug (pre-existing `slugify` behavior, shared
  with `n`; user can edit before Enter). Truncating slugs is a possible
  follow-up, not in scope.

## Out of scope (follow-ups)

- Slug length cap.
- `P` variant that spawns without the modal (one-press instant spawn).
- Submitting on the user's behalf — explicitly not wanted.

## Manual smoke plan

1. `p` on a todo → modal pre-filled → Enter → new window, worktree, agent
   boots, todo text appears in the input box, nothing submitted; Enter there
   submits.
2. Claude Code still booting when the paste lands → text still in the input
   (or absent if too early — note timing, tune PROMPT_SETTLE).
3. `n` unchanged: no text typed into the new agent.
4. Rapid double-`p`: second press re-opens/replaces the modal harmlessly
   (spawn working guard blocks double-confirm).

## Repo discovery (2026-11-30)

How the REPO list is built: the sidebar's git worker runs `git rev-parse
--show-toplevel` on every pane's working directory (agent panes keyed by
launch cwd, shell panes by live cwd, 10 s TTL), and the field cycles the
distinct roots. Consequences:

- A repo with no open pane anywhere never appears — the list is derived
  from live panes, not the filesystem.
- A fresh checkout opened in a plain shell pane was invisible to the field
  (shell panes live in `other_windows`, which the cycle never scanned).
  Fixed: the cycle now merges roots from both structures, so `cd` into a
  new repo in a shell is cyclable within ~1-2s (snapshot tick + one
  rev-parse). Verified live: known ↔ fresh cycling with the fresh repo
  only open in a shell.
- An agent pane opened directly in a new repo appears in the same ~1-2s.
- p needs a selected row to open the modal at all (it resolves the initial
  repo/session from the cursor row); with zero agent/window rows it flashes
  `spawn: no pane selected` instead. The REPO cycle itself only needs the
  modal open.

## Session-name bug fix (2026-11-30)

The REPO field initially read group names: under session group mode
(`group_panes_by_session`) those are tmux session names, which is what the
user saw. Fixes:

- The field now cycles distinct repo roots (git roots) across all panes in
  every group, so it behaves identically in both grouping modes; display is
  the root's basename via `path_basename`.
- Openers (selection, window row, mouse `+`) display the root basename too;
  the modal anchor still resolves through the group header.
- Session choice per repo: keep the modal's current target session when the
  repo also lives there (multi-repo sessions stay in one place), else a pane
  in the focused group, else the first pane carrying that root.
- Verified live in session group mode: header showed session "main", REPO
  showed "beta", cycled to "alpha", spawn landed in /tmp/opencode/alpha with
  the prompt unsubmitted.

## Improvements (2026-11-30, same worktree)

Two follow-ups from the first live pass:

- REPO field in the spawn modal (first field, Shift+Tab to reach, ←/→ to
  cycle): retargets repo root + tmux session together, skipping groups
  without a git root, inert with a single group, and the anchor follows the
  newly picked repo's header. Verified live: seeded from smoke-b, cycled to
  smoke-a, spawned there.
- Event-driven delivery: the blind 2.5s sleep is gone. `RealEnv::send_prompt`
  polls the pane every 150 ms (cap 8 s) and pastes when the agent's TUI has
  actually drawn its input line — a per-agent readiness glyph for claude
  (`❯`), frame stability across two consecutive captures for everyone else.
  Guards: paste never happens while a shell holds the foreground (agent
  exited → abort, previously the todo text could land on a shell command
  line); a first-run dialog (claude's trust prompt draws the same `❯`) is
  detected and aborts with a logged reason instead of blind-pasting into it.
  Measured live: prompt landed 0.6 s after Enter (was 2.5 s fixed).
- n / CLI spawns still type nothing (unit-tested, and verified live: the
  n-spawned claude shows its default placeholder).

## Smoke results (2026-11-29, scoped tmux server, config-clean, throwaway repo)

All verified live against the release build:

- `p` opens the spawn modal seeded: worktree mode shows NAME =
  `Fix the login bug`; the seeded text is only editable via the NAME field
  (`spawn_input_push_char` is NAME-gated), so folder mode launches as-is and
  worktree mode exposes the editing surface.
- Folder-kind confirm → new window at the repo root, claude launched, client
  switched, prompt typed into the input via bracketed paste, UNSUBMITTED.
- Worktree-kind confirm → `agent/fix-the-login-bug` branch + `.worktrees/`
  worktree + new window; prompt delivered the same way. No trust dialog
  interference (claude trusts worktrees under an already-trusted repo root).
- Enter in the agent submits; the agent started working. The todo itself is
  never modified (file untouched, single item, mtime unchanged).
- `Esc` closes the seeded modal like a plain one.
- `n` / CLI spawns unaffected: no `send_prompt` call without a seed (unit
  tests assert the call log).
- 2.5 s PROMPT_SETTLE was enough for claude to reach its input box in every
  trial.

Known limitation: an agent that shows a first-run dialog (trust/onboarding)
in the spawned directory consumes the typed bytes — the prompt is lost and
the user re-runs `p` (the todo still exists). Same first-run friction the
plain `n` flow has; not specific to this feature.
