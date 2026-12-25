---
title: Claude Code
description: Every sidebar feature that lights up with Claude Code hooks.
---

Claude Code is the reference agent for the sidebar — every feature is wired through a Claude hook.

## What you get

### Status and prompts

- Live status (`running` / `background` / `waiting` / `idle` / `error`) from `SessionStart` / `UserPromptSubmit` / `Stop`
- A `Stop` does not resolve the pane while Claude's `background_tasks` payload
  reports live work: subagents keep the pane `running` (the last
  `SubagentStop` drain resolves it), shells and monitors keep it
  `background` (the dead-shell sweep resolves it). This covers the race
  where the parent's `Stop` lands before the subagent's `SubagentStart`,
  and commands Claude auto-backgrounds (long sleeps, long builds) that
  never report through `run_in_background` bookkeeping
- Prompt text from `UserPromptSubmit`
- Response preview from `Stop`
- Elapsed time since the last prompt

### Attention cues

- Waiting status + wait reason from `Notification`, `PermissionDenied`, `TeammateIdle`
- API failure reason from `StopFailure`
- Permission badges: `plan` and `!` (the auto-accept family — `edit`, `auto`, `dontAsk`, `defer` — is unbadged steady state)

### Work-in-progress view

- Task progress counter (e.g. `3/7`) — requires `PostToolUse`
- Background shell state for Bash tools started with `run_in_background`
- Sub-agent tree — requires `SubagentStart` / `SubagentStop`
- Activity log — every tool call recorded via `PostToolUse`

### Git and worktrees

- Branch display, updated dynamically via `CwdChanged`
- Worktree label when the session runs in a linked worktree — sidebar-spawned
  or manual (resolved from the hook payload or the pane's live directory)

### Notifications

Every desktop notification event is available — `stop`, `notification`, `task_completed`, `stop_failure`, `permission_denied`. See [Notifications](/tmux-agent-sidebar/features/notifications/).

## Known limitation

**Waiting status** — after you approve a permission prompt, the status stays `waiting` until the next hook event fires. This is a limitation of the Claude Code hook system.

**Background shell state** — the sidebar marks a pane as `background` when Claude reports a Bash tool with `run_in_background`, or when a `Stop` payload lists a live shell task (auto-backgrounded commands). It returns to `running` on the next non-background tool activity or on the next user prompt; the background-shell sweep adopts untracked Claude processes and clears the marker when the process exits.

## Setup

Install the plugin — see [Claude Code setup](/tmux-agent-sidebar/getting-started/claude-code/).
