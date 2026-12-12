<h1 align="center">tmux-agent-sidebar</h1>

<p align="center">One tmux sidebar that tracks every Claude Code, Codex, OpenCode, Hermes, and Antigravity pane across every session and window — status, background shells, prompts, Git state, and worktrees, without switching windows.</p>

<p align="center"><img src="website/src/assets/captures/hero.png" alt="tmux-agent-sidebar" /></p>

## Features

- Tracks Claude Code, Codex, OpenCode, Hermes, and Antigravity panes across all tmux sessions and windows
- Live prompts, response previews, background shells, wait reasons, task progress, and subagent trees
- A status chyron narrates each agent's latest move, group headers fold with a click, and `o` opens a fullscreen overview grid of every pane — `p` drives one live from the grid (the agent's own slash menus and all), `f` jumps in
- The quick switcher (`switch`) is an alt-tab for agents: a fuzzy finder over live panes with recency ordering — `<key> <enter> <key> <enter>` bounces between the two agents you're working in. While the sidebar's show-windows mode is on, its process windows join the list — same triangles, same jump
- Spawn an agent from the sidebar — in the repo folder or a fresh worktree; tear down window, worktree, and branch in one keystroke
- Plain shell panes are tracked too — long-running commands pulse as tasks, and an optional shell-integration snippet captures real exit codes
- Desktop notifications when an agent finishes, needs permission, or errors out
- A manual TODO list (`t`), shared across every open sidebar and saved between restarts — edit in place, `y` yanks an item, `r` relaunches a resume-shaped one in a new window, and `p` kicks it off as a new agent task with the text typed into the agent's input, unsubmitted. The one file holds several named lists (`# Work` headers, Google-Tasks style): `l` opens list mode — `c` names a new one, `r` renames the current one, `m` moves a task to another list, `d` deletes one, `e` opens the raw file in `$EDITOR` — and Tab / Shift+Tab cycles them, while items before any header are the implicit `default` list
- Your project's own checklist stacks right above the manual list (`T`): a `todos.txt` / `TODO.md` at the focused project's root renders as a flat list, and checking an item writes the `[x]` straight back into the file

<p align="center"><img src="website/src/assets/captures/switcher.png" width="720" alt="The quick switcher — alt-tab between agent panes" /></p>

## Quick start

Requires tmux 3.0+ and [TPM](https://github.com/tmux-plugins/tpm) (or the [manual install](website/src/content/docs/getting-started/installation.md)).

### 1. Install the plugin

```tmux
set -g @plugin 'brandtg/tmux-agent-sidebar'
```

Reload tmux (`tmux source ~/.tmux.conf`), then press `prefix + I`. The install wizard downloads a pre-built binary or builds from source.

### 2. Wire up agent hooks

- **Claude Code** — installs as a plugin:

  ```sh
  /plugin marketplace add ~/.tmux/plugins/tmux-agent-sidebar
  /plugin install tmux-agent-sidebar@brandtg
  ```

- **Codex** — one-paste setup inside its own pane ([guide](website/src/content/docs/getting-started/codex.md))
- **OpenCode** — symlink the bundled [plugin bridge](website/src/content/docs/getting-started/opencode.md) into `~/.config/opencode/plugins/`
- **Hermes** — merge a generated `hooks:` block into `~/.hermes/config.yaml` ([guide](website/src/content/docs/getting-started/hermes.md))
- **Antigravity** — wired automatically on plugin load ([guide](website/src/content/docs/getting-started/antigravity.md))

Optional: to detect shell-task failures, source the exit-code snippet in `~/.zshrc` / `~/.bashrc`:

```sh
[ -f "$HOME/.tmux/plugins/tmux-agent-sidebar/shell-exit.sh" ] && \
  . "$HOME/.tmux/plugins/tmux-agent-sidebar/shell-exit.sh"
```

### 3. Toggle the sidebar

`prefix + e` toggles it in the current window, `prefix + E` everywhere.

Optional: bind the quick switcher and the overview grid globally —

```tmux
set -g @sidebar_switch_key s    # prefix + s opens the switcher
set -g @sidebar_overview_key O  # prefix + O opens the overview grid
```

## Documentation

The full docs live in [website/src/content/docs](website/src/content/docs) — every feature and option, including the [agent pane breakdown](website/src/content/docs/features/agent-pane.mdx), [worktree lifecycle](website/src/content/docs/features/worktree.mdx), [keybindings](website/src/content/docs/reference/keybindings.md), and the [tmux options reference](website/src/content/docs/reference/tmux-options.md). All configuration is tmux options set in `~/.tmux.conf`.

## Handing work to agents

The TODO panel is a plain shared file, and the binary ships a matching subcommand — slash commands, hooks, and scripts can append to it, and every open sidebar picks the item up within about a second:

```sh
tmux-agent-sidebar todo add "review the auth refactor"   # append one item
tmux-agent-sidebar todo list                             # 1. [ ] review the auth refactor
tmux-agent-sidebar todo done 1
```

The file can hold several named lists — a `# Work` header line starts one, and items before any header are the implicit `default` list. In the panel, `l` opens list mode: `c` creates a list (type the name, Enter — it is appended after the file's last and becomes active), `r` renames the active one, `m` moves a task to another list, `d` deletes one, `e` opens the file itself in `$EDITOR`, and Tab / Shift+Tab cycles them. `todo list` prints the `#` headers between its globally-numbered items, and `todo add` appends to the last list in the file.

A Claude Code slash command at `~/.claude/commands/todo.md`:

```markdown
---
description: Add a task to the sidebar TODO panel
argument-hint: <task>
---
Run `tmux-agent-sidebar todo add "$ARGUMENTS"` to append it to the shared TODO panel.
```

`todo open <n>` reopens an item and `todo rm <n>` deletes one; the list lives at `~/.local/state/tmux-agent-sidebar/todos.txt` and stays hand-editable.

Resume-shaped items are first-class: a todo whose text is a resume command — `claude --resume <id>`, `codex resume <id>`, or `opencode -s <id>` — gets a `↻` marker in the panel, and `r` relaunches it in a new tmux window at the resolved working directory (a trailing `@ <path>` suffix on the item, then parked-session records, then the agent's own session store). So an agent can hand you a follow-up session as a plain file line:

```sh
tmux-agent-sidebar todo add "claude --resume f4ac0121-58e7-4d9c-a5c6-e0db65c6c49e @ ~/Projects/wisy-cloud"
```

Kicking a task off right away is `p`: it opens the spawn modal with the item's text pre-filled as the task name, and confirming creates the agent (folder or worktree, new window) and types that text into the agent's input box — bracketed paste, no Enter, so you review it and press Enter yourself. The modal's REPO field (Shift+Tab, then ←/→) retargets the spawn to any repo the sidebar can see, and delivery waits for the agent's TUI to actually draw its input line before typing — no fixed delay. The todo itself is never touched.

## Agent messaging

Two agents in tmux panes can talk to each other, with you supervising. A message is pasted into the recipient's input box (never blind-Enter'd: if a permission dialog is up, the text waits or sits unsubmitted where you can see it), the recipient's row shows an unread badge, and every delivered message carries a one-line header telling the other agent exactly how to reply:

```sh
tmux-agent-sidebar msg send --to %3 "please rebase onto main"   # %3 is a pane id
tmux-agent-sidebar msg send --to auth-refactor "ping"           # or an agent/session/window name
tmux-agent-sidebar msg list                                     # your pane's messages, newest first
tmux-agent-sidebar msg pair %3 %5                               # mark two agents as a pair
```

Messages that cannot be delivered yet (a shell is in the foreground, the agent is waiting on you, a dialog is up) stay queued and are delivered by the sidebar once the pane is free — nothing is dropped. When the recipient starts running a turn, its unread messages count as seen (the badge clears on its next courier pass), and replying with `--thread <msg id>` stamps the original `replied` in your inbox (`i`). A message sent from an agent pane (rather than by you) only lands if the recipient opted in: set `@pane_accept_msgs 1` on a pane, or `@sidebar_msg_accept 1` globally.

## Development

```sh
cargo build --release    # build the binary tmux loads
make ci                  # everything CI runs: fmt-check, clippy, tests, shellcheck, tmux integration tests
cargo test -- --ignored --test-threads=1  # just the tmux integration tests (need a local tmux)
node --test .opencode/plugins/tmux-agent-sidebar.test.mjs  # OpenCode bridge suite
```

[CONTRIBUTING.md](CONTRIBUTING.md) covers the workflow end to end — testing
conventions, the tmux safety rules for scoped test servers, and how to try
local builds.

To pick up local builds, copy the release binary into the installed plugin (the entry script prefers bin/ over target/release/), then toggle the sidebar off → on. Do not symlink the checkout over the installed plugin: whichever stale bin/ binary a previous wizard run downloaded would keep shadowing your build.

```sh
cargo build --release
cp target/release/tmux-agent-sidebar ~/.tmux/plugins/tmux-agent-sidebar/bin/
```

## History

Forked from [hiroppy/tmux-agent-sidebar](https://github.com/hiroppy/tmux-agent-sidebar) in September 2026. This fork adds Hermes and Antigravity support, a shared TODO panel, shell-pane tracking with exit codes, and a stream of layout and navigation refinements — [what's different](website/src/content/docs/getting-started/fork.md) has the details. It's where day-to-day maintenance happens now. Thanks to hiroppy and every upstream contributor; the [LICENSE](./LICENSE) carries both copyright lines.

## License

[MIT](./LICENSE)
