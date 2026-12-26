---
title: Antigravity
description: What the sidebar shows for Antigravity (agy) panes, and how the CLI's hooks map to sidebar events.
---

Antigravity works with the sidebar through its native lifecycle hooks
(`~/.gemini/config/hooks.json`). Its hook payloads carry no prompt or
response text, so the sidebar recovers both from the conversation transcript
the payloads point at (`transcriptPath`) and the conversation title from
Antigravity's summaries store.

## What you get

### Status and prompts

- Live status: `PreInvocation` marks the pane running (it fires before every
  model call in the turn), and the final `Stop` marks it idle. A `Stop` with
  `fullyIdle: false` means subagents or background tasks are still running
  (agy resumes the conversation when they finish), so the pane stays running
  until the `fullyIdle: true` Stop arrives
- Subagent conversations share the parent's pane and fire their own hooks
  under a child conversation id (`rootConversationId` names the parent).
  Their start/stop hooks drive the subagent tree (see below); their other
  events are ignored so they cannot idle the parent or overwrite its prompt,
  session binding, or run clock
- Prompt text from the newest `USER_INPUT` step of the conversation
  transcript, recovered on `PreInvocation` (the hook payload itself carries
  no prompt)
- Response preview from the final `PLANNER_RESPONSE` transcript
  step, recovered on `Stop`
- Elapsed time for the current turn

### Session titles

- Auto-generated conversation titles ("Create And List File") read from
  `~/.gemini/antigravity-cli/conversation_summaries.db` by the same
  background poll that covers Claude `/rename` labels and Hermes titles —
  a `conversation_id → title` match against the pane's session id. A
  user-set `/title` label wins over the auto-generated one.

### Attention cues

- Waiting status while agy shows a blocking prompt, with the wait reason
  telling you which kind:
  - `permission` for tool-approval prompts ("Run this command?", "Allow
    access to this URL?", "Allow calling this tool?") — agy has no hook for
    the waiting state (its `PreToolUse` fires before the decision and
    carries no policy info), so the sidebar detects the prompt from the
    pane's own rendering with a background capture scan (~2s cadence) and
    clears it the moment the prompt is answered
  - `question` for `ask_question` pickers ("Question 1/1: …")
- The finished-turn flag on `Stop` (breathing green until you focus the pane)
- A `Stop` with termination reason `error` (or a populated `error` field)
  marks the pane failed and surfaces the error in the pane row
- Desktop notifications on turn completion and on failed turns

### Activity log

- Tool calls recorded from `PostToolUse`, which fires for every tool.
  Antigravity names are normalized onto the shared vocabulary (`run_command`
  → Bash, `view_file` → Read, `write_to_file` → Write,
  `replace_file_content` → Edit, `grep_search` → Grep, `invoke_subagent` →
  Agent, …); unknown tools pass through.

### Sub-agent tree

- A child conversation's `SessionStart` / `Stop` hooks add and remove rows in
  the parent pane's subagent tree (`└ Role #id`). The child's own `Stop`
  (when `fullyIdle` is true) drains its row without touching the parent's
  status or identity
- The display label comes from the parent brain's
  `.system_generated/subagents/<child id>.json` descriptor
  (`subagentDescriptor.role`, e.g. "Shell Runner"), falling back to
  `Subagent` when the descriptor is absent

### Git

- Branch display from the workspace path (`workspacePaths[0]`)

## What is not available

| Feature                     | Why |
| --------------------------- | --- |
| Subagent question alerts    | Only the main agent's blocking prompts are detected; questions asked inside subagent views render differently |
| Permission badge            | Hook payloads carry no permission-mode field |
| Background shell state      | `run_command`'s `RunPersistent` flag is not mapped |
| Task progress counter       | No todo-style tool feeding the progress display |
| Worktree lifecycle tracking | The `WorktreeCreate` / `WorktreeRemove` hooks no longer exist in the plugin (see [Worktrees](/tmux-agent-sidebar/features/worktree/)) |

## Setup

Wired automatically: `make install` and every plugin reload generate an agy
plugin bundle and link it into `~/.gemini/config/plugins/` — new `agy`
sessions load the hooks from it. See [Antigravity setup](/tmux-agent-sidebar/getting-started/antigravity/)
for the manual `~/.gemini/config/hooks.json` path and the restart note
(running sessions keep the hooks they started with).
Titles need the `sqlite3` CLI on `PATH` (present by default on macOS and
most Linux distributions); without it, panes keep the plain `antigravity`
label and everything else keeps working.
