---
title: Agent support overview
description: What the sidebar shows for Claude Code, Codex, OpenCode, Hermes, and Antigravity, side by side.
---

Claude Code, Codex, OpenCode, Hermes, and Antigravity work with the sidebar, but they expose different sets of hooks — so the sidebar's surface area is narrower for Codex, OpenCode, Hermes, and Antigravity than it is for Claude Code.

## Feature support by agent

| Feature                                  | Claude Code | Codex        | OpenCode     | Hermes       | Antigravity  | Notes                                                                                                                           |
| ---------------------------------------- | ----------- | ------------ | ------------ | ------------ | ------------ | ------------------------------------------------------------------------------------------------------------------------------- |
| Base status tracking                     | ✓           | ✓            | ✓            | ✓            | ✓            | Covers `running`, `idle`, and `error`; `waiting` and `background` depend on agent-specific hooks                                |
| Prompt text display                      | ✓           | ✓            | ✓            | ✓            | ✓            | Saved from `UserPromptSubmit` (Hermes: `pre_llm_call`; Antigravity: recovered from the transcript on `PreInvocation`)             |
| Response text display                     | ✓           | ✓            | ✓            | ✓            | ✓            | Populated from the `Stop` payload (Hermes: `post_llm_call`; Antigravity: final transcript step)                                   |
| Background shell state                   | ✓           | —            | —            | ✓            | —            | Claude Bash tools can report `run_in_background`; Hermes tracks detached `terminal(background=true)` spawns by PID. The others do not currently document a background flag |
| Waiting status + wait reason             | ✓           | —            | ✓            | ✓            | ✓            | OpenCode maps permission prompts to waiting notifications; Hermes maps `on_human_input_request` (`approval`/`sudo` → permission, `clarify` → question); Antigravity detects approval prompts (`permission`) and question pickers (`question`) via a pane capture scan; Claude also has `Notification`, `PermissionDenied`, and `TeammateIdle` |
| API failure reason display               | ✓           | —            | ✓            | —            | ✓            | `StopFailure` is wired for Claude, OpenCode, and Antigravity (its `Stop` reason `error`)                                         |
| Permission badge                         | ✓ (`plan` / `!`) | ✓ (`!` only) | — | — | — | Codex badges are inferred from process arguments; OpenCode, Hermes, and Antigravity do not expose permission modes              |
| Git branch display                       | ✓           | ✓            | ✓            | ✓            | ✓            | Uses the pane `cwd` (Antigravity: `workspacePaths[0]`); Claude updates dynamically via `CwdChanged`                              |
| Elapsed time                             | ✓           | ✓            | ✓            | ✓            | ✓            | Since the last prompt (Antigravity: last `PreInvocation`)                                                                        |
| Task progress                            | ✓           | —            | —            | —            | —            | Requires `PostToolUse`; Codex fires `PostToolUse` only for `Bash`, and OpenCode, Hermes, and Antigravity do not surface task progress |
| Task lifecycle notifications             | ✓           | ✓ (`Stop` only) | ✓         | ✓ (`Stop` only) | ✓ (`Stop` only) | `Stop` desktop notifications fire for all five. `Notification`, `TaskCompleted`, `StopFailure`, and `PermissionDenied` vary.   |
| Sub-agent display                        | ✓           | —            | ✓            | ✓            | ✓            | Claude and Hermes use native `SubagentStart` / `SubagentStop`; OpenCode's bridge derives them from child-session turns; Antigravity derives them from child-conversation `SessionStart` / `Stop` |
| Activity log                             | ✓           | ✓ (Bash only) | ✓           | ✓            | ✓            | Codex's `PostToolUse` fires only for `Bash`; OpenCode records the tool events the plugin bridge receives; Hermes and Antigravity record every tool call |
| Worktree lifecycle tracking              | —           | —            | —            | —            | —            | Removed — the `WorktreeCreate` / `WorktreeRemove` hooks no longer exist; worktree labels still arrive via hook payloads (see [Worktrees](/tmux-agent-sidebar/features/worktree/)) |
