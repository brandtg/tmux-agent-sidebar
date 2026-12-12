# Inter-agent messaging: exploration

- Date: 2026-12-11
- Status: exploratory — no code, no decisions. Input for deciding whether to spike.
- Ground truth: d222678 (main, v1.8.1)

## Goal

Answer: what would it take for two coding agents running in tmux panes —
across harnesses (Claude Code, Codex, OpenCode, Hermes, Antigravity) — to
send each other messages, with a human able to start the conversation, watch
it, and take over either side at any moment? Should this live in this
project, be a separate tool, or be skipped?

## TL;DR

Every harness already ships some form of peer messaging, but each one only
talks to itself, and none of them expose it to the others. The one ingress
every harness shares is its PTY — tmux. This project already owns the hard
parts of tmux-mediated messaging: per-pane agent identity, lifecycle status
for every harness at once, and guarded keystroke injection with readiness
polling (the overview's drive mode). What is missing is a transport with
policy, not new plumbing.

The proposed shape: a per-pane mailbox (runtime-dir file, same hardening as
the activity log) plus delivery by bracketed-paste injection through the
existing drive-mode primitives, gated by the status ladder the sidebar
already computes. No daemon, no sockets, no per-harness config — consistent
with the todo CLI precedent. The genuinely new capability this project
brings vs. every DIY send-keys script: delivery decisions keyed off the
status pipeline (hold while the recipient is on a permission prompt; deliver
when idle; observe the Idle→Running transition as a read receipt).

The user-facing story — "connect two agents, let one drive the other for a
while, disconnect, take over" — maps cleanly because the tmux model has no
connection semantics: pairing is metadata on two panes, takeover is focus,
and disconnect is nothing to tear down.

Verdict: worth a spike. The riskiest unknowns (mid-turn stdin behavior per
harness, injection vs. permission prompts) are all testable in one scoped
tmux server in an afternoon.

## Landscape: what exists for agents talking to agents

### Intra-harness channels (all siloed)

| Harness | Native peer channel | Reach | Notes |
| --- | --- | --- | --- |
| Claude Code | Cross-session messaging: per-session Unix socket + `SendMessage`/`ListAgents` tools | Claude↔Claude, same machine+user | Socket path exported to hooks as `CLAUDE_CODE_MESSAGING_SOCKET` with a per-session token; inbound delivery gated by settings (`crossSessionInbound`); agent teams layer adds named teammates and a shared task list |
| Codex | app-server JSON-RPC daemon (`turn/start`, `turn/steer`) | client→agent | Steering a running turn exists at the protocol level; not exposed to other panes |
| OpenCode | Server API: `POST /api/session/{id}/prompt` | API client→session | Requires the `opencode serve` daemon; returns before the agent finishes |
| Antigravity | `agy agentapi send-message` | into the conversation | Sessions register via hook |
| Hermes | `on_human_input_request` / `on_human_input_resolved` semantics | human-input shaped | Approval/clarify-shaped; the shared gateway daemon complicates routing (see src/cli/hook/resolve.rs) |

The sidebar already bridges these silos for *observation* — hooks from all
five land in one pipeline (src/adapter/, `HOOK_REGISTRATIONS` tables pinned
by drift tests). Messaging is the same problem one layer up: normalize the
ingress.

### The protocol layer, and why it does not reach panes

- IBM's Agent Communication Protocol (ACP, BeeAI) — the one at
  agentcommunicationprotocol.dev — was folded into A2A under the Linux
  Foundation in Aug 2025 and is no longer developed as a standalone.
- A2A v1.0 (Linux Foundation, 150+ orgs as of Apr 2026) is the live
  agent-to-agent standard: JSON-RPC/HTTP services, agent cards, discovery.
  It presumes each agent is (or fronts) a network service.
- MCP is agent↔tools; A2A is agent↔agent across boundaries; the Agent
  Client Protocol (Zed) is editor↔agent. None of them address "two TUI
  processes in panes on one tmux server".

A2A-shaped answers (give every pane a little HTTP service) are the wrong
weight class here: nothing in any harness exposes an A2A endpoint, so we
would end up writing five adapters anyway — and the adapter would still
have to get text into the TUI's PTY, because that is where the harness's
attention lives. MCP mailbox servers (agent-mailbox-mcp, agent-intercom,
Agent Hub) do exist as a cross-harness answer: a shared mailbox agents poll
via an MCP tool. They work, but they are pull-based (an agent that never
polls never hears anything), they need MCP config per harness per project,
and they are blind to whether the recipient is mid-turn or sitting on a
permission prompt.

### tmux as the universal ingress

`send-keys` / `paste-buffer` into the pane is the only delivery mechanism
every harness accepts with zero configuration. This is a known pattern
(widely blogged as "tmux orchestration": send-keys in, capture-pane out),
and standalone tools exist (swarmux, cmux, herdr). What none of them have —
and what this project uniquely has — is the recipient-side state needed to
deliver *well*: who the pane is, whether the agent is running/idle/waiting,
and why it is waiting.

## What the sidebar already has (the receipts)

- Guarded injection primitives, with the correctness already paid for:
  `paste_to_pane` (per-pid buffer, bracketed paste, `-d` consume — the only
  correct multi-line path; src/tmux/commands.rs:235), `send_key`,
  `send_text` (:257, :264). Drive mode adds a full key-name table and an
  Enter-debounce (src/cli/overview.rs:222-296, :185-209).
- The safety gate that must generalize: `drive_refusal` refuses to send
  when the pane's foreground is a shell — "input must never reach a shell"
  (src/cli/overview.rs:287-302, fresh `pane_current_command` probe).
- Readiness polling: `RealEnv::send_prompt` polls capture-pane for the
  composer glyph / stable frame before pasting (src/worktree/env.rs
  :160-216). A delivery-time version of this is the courier's "is the
  recipient ready" check.
- Identity and routing: `@pane_agent`, `@pane_session_id`, fail-closed pane
  resolution with five route strategies (src/cli/hook/resolve.rs:63-93),
  hermes shim detection (src/tmux/query.rs:751-759), and park/resume
  grammars for panes that died (src/park.rs).
- Status as a first-class signal: `PaneStatus` priority ladder
  running > permission > background > waiting > idle with permission-class
  wait reasons (src/cli/hook/handlers/status_priority.rs), `PaneAttention`
  badges (src/tmux/types.rs:15-35), and the Antigravity approval-scan
  worker proving the sidebar can classify waiting states by reading the
  screen when hooks are silent (src/app/workers.rs:312-560).
- IPC doctrine with no daemon: tmux pane/global options as state, SIGUSR1
  as wakeup (pidfd-guarded, src/tmux/signal.rs), flock'd O_NOFOLLOW/0600
  runtime files keyed by pane id (src/paths.rs), and agent-invoked CLI
  subcommands as the egress precedent (`todo add/list/done`, src/cli/todo.rs).
- UI surfaces ready to host an inbox: chyron event channel
  (src/state/chyron.rs), popup infrastructure with a type-enforced
  one-popup invariant (src/state/popup.rs:111-221), badge precedent
  (`PermissionMode::badge`), feed rows per pane.
- The canonical tool vocabulary already contains `SendMessage`
  (src/adapter/antigravity.rs:97-117) — agy users already type this.

## The shape: mailbox + injection

### The message

A mailbox is one append-only runtime file per pane, mirroring the activity
log's conventions (name `tmux-agent-msg-<pane>.log`, O_NOFOLLOW, 0600,
flock, bounded trim):

    epoch|from_pane|from_agent|kind|thread|state|len
    body line(s)

`state` is `queued | delivered | seen | replied`, advanced by the sidebar.
Per-pane delivery state lives in tmux options (`@pane_msg_unread`,
`@pane_pair_with`) so the renderer gets it for free from the snapshot —
the same pattern as every other badge.

### Delivery: the readiness ladder

Delivery is injection through `paste_to_pane` + Enter, but *when* is the
whole game. The ladder, in priority order:

1. Foreground is a shell → refuse. Generalization of `drive_refusal`;
   non-negotiable.
2. Recipient `Waiting` on a permission-class reason → hold. Injecting text
   into a permission/elicitation prompt would answer the human's dialog.
   The wait-reason classifier already distinguishes these
   (status_priority.rs:17-36); a naive send-keys script cannot.
3. Recipient `Running` → harness-dependent. Most harnesses queue stdin
   typed mid-turn, but this must be verified per harness (open question).
   If queuing is unreliable, hold and deliver at the next Idle.
4. Recipient `Idle` → poll readiness (composer glyph / stable frame), then
   paste + Enter.
5. Pane dead or agent gone → hold + notice.

Held messages surface in the inbox with their hold reason; nothing is ever
silently dropped.

The injected text carries a provenance header so the recipient knows who
spoke and how to reply:

    [message from claude (auth-refactor, pane %3) — reply with:
     tmux-agent-sidebar msg send --to %3 "<text>"]
    <body>

### Closing the loop by observing

Read receipts without agent cooperation: after delivery, the sidebar
already watches the recipient's status transition. Idle→Running shortly
after delivery stamps `seen`; a later `msg send` back stamps `replied`.
Every DIY orchestration script lacks this because it lacks the status
pipeline. This is the project's core contribution.

### Replies: the CLI as egress

The recipient replies by running a shell command — the `todo` CLI pattern
(no TMUX_PANE required, no daemon): `tmux-agent-sidebar msg send --to <pane>
--thread <id> "<text>"`. An optional MCP wrapper can sit on top later for
harnesses where tool-call ergonomics matter, but the CLI is the floor that
works everywhere, because every harness can run shell commands.

### Driving vs. pairing

- Pairing is metadata, not a connection: `@pane_pair_with` on both panes
  plus a thread id. Rendered as a row badge and chyron flash.
- Driving is what pairing enables: the human hands agent A a prompt that
  references B, and thereafter A's outgoing messages to B are delivered by
  the sidebar whenever B's ladder permits. A can steer B mid-turn only if
  the harness queue test passed and policy allows it; otherwise steering
  degrades to "B gets the message at its next idle".
- Takeover is focus: the human selects B's row and starts typing. Drive
  mode already forwards human keystrokes; attention clears on focus
  (src/tmux/types.rs:10-14). Pairing can pause on focus (the human is
  present) and resume on detach — a policy knob, not a mechanism.
- Disconnect does not exist: there is no socket to close. Clearing the
  pair option ends it. This is the quiet advantage of the tmux layer —
  the user's "connect, drive, disconnect" sequence is three no-ops
  surrounded by two option writes.

### What this is not

Not A2A: no services, no discovery, no cross-organization reach. Local,
single-user, one tmux server. The moment the goal becomes cross-machine or
cross-org, this design is the wrong tool and A2A is the right one; they do
not compete. Cross-machine via SSH into a remote tmux server is out of
scope, though the design does not preclude it (a remote mailbox is just
another pane id behind an ssh prefix).

## Policy and safety (the meat)

Injection into an agent is prompt injection by definition — the recipient
will treat the body as instructions. The gates, in order of importance:

1. Consent. Delivery requires the recipient pane to opt in
   (`@pane_accept_msgs`, or a global default with per-pane override). A
   pane that never opted in never receives an injection.
2. The shell gate (ladder rule 1). Reused, not reinvented.
3. The permission-prompt gate (ladder rule 2). Never answer dialogs by
   injection.
4. Size caps. Bracketed paste of a huge message is hostile; cap the body
   (e.g. 4 KB) and spill to a runtime file the recipient is told to read,
   mirroring the subprocess 4 MB caps in src/subprocess.rs.
5. Echo suppression. The recipient's own hooks will fire as it processes
   the message; the sidebar must never auto-relay activity back to the
   sender as a message (only the explicit reply path delivers). The
   existing guessed-route suppression machinery (hook.rs:74-109) is the
   precedent for "this event exists but must not flow".
6. Rate limiting. A pair exchanging more than N messages per minute gets
   held with a "chattiness" notice — an agent loop feeding on itself is
   the failure mode to watch, and the activity-log clock already provides
   the timing source.
7. Visibility. Every delivered message is visible in the sidebar inbox and
   flashed on the chyron. No covert channel: the human sees the transcript
   of what agents say to each other, always.

Sender identity is self-asserted by whoever invokes the CLI (a pane id is
not cryptographic). Acceptable for a single-user, same-account threat
model; state it plainly in the eventual help text rather than pretending.

## UI surface

- Inbox popup: new `PopupState` variant (one-popup invariant already
  enforced), rendered via ui/panes/popups.rs, input routed at the top of
  app/input.rs. Threaded view per pane; unread count as a row badge.
- Chyron: "⟵ msg from B" flash via `ChyronKind::Info` on delivery, Done
  semantics for replies.
- Pairing UX: select A, pair key, select B (or `msg pair <a> <b>` from the
  CLI). The hotkey budget is nearly spent (docs/hotkey-mnemonics.md) —
  this is the main UI constraint and may push the inbox behind an existing
  chord or the popup menu rather than a fresh letter.
- Overview integration: the drive-mode grid is the natural place to *watch*
  a pair work — both panes mirrored side by side while messages flow.

## Alternatives considered

- Pure MCP mailbox server (agent-mailbox-mcp pattern): cross-harness today,
  but pull-based, per-project config, and blind to recipient state. Could
  still be layered on top as an ergonomic egress later.
- Harness-native only (Claude socket for Claude, API for OpenCode...):
  best fidelity per pair, five integrations to maintain, and Claude-only
  messaging is already shipped upstream — no new value.
- A2A service per pane: protocol-correct, weight-class wrong; no harness
  exposes an endpoint, so the PTY problem remains unsolved underneath.
- Separate standalone tool rather than a sidebar feature: tempting for
  scope, but it would have to rebuild identity + status + injection from
  scratch — i.e., rebuild this project. The sidebar is the delivery
  router's natural home; the CLI subcommands keep it usable without the
  TUI open.

## Open questions (spike answers these)

1. Mid-turn stdin: does each harness reliably queue pasted input while
   Running, and does queued input survive to the next turn? (Claude queues
   typed messages; Codex/OpenCode/hermes/agy unknown.)
2. Paste-while-waiting: confirm the permission-prompt hold actually blocks
   everything (the Antigravity approval-scan shows the sidebar can detect
   prompt states on screen when hooks are silent).
3. Readiness detection reuse: does the `RealEnv::send_prompt` glyph/stable-
   frame detection generalize to all five harnesses' composers, or does it
   need per-agent patterns?
4. Hermes: does an injected message behave as human input (it should —
   that is its input model), and does the gateway daemon's pane routing
   interfere?
5. Does the injected provenance header confuse resume/replay (the message
   becomes part of the transcript the next session inherits)?
6. Visibility of `CLAUDE_CODE_MESSAGING_SOCKET` for opportunistic native
   delivery to Claude panes (faster, transcript-clean) — worth a fast path
   behind the same envelope, or does the inbox unify everything anyway?

## A possible phasing (spike-sized, not a plan)

- Spike 1 — receipts: scoped tmux server, two panes (any two harnesses),
  deliver one message idle→idle via paste_to_pane, then probe mid-turn
  queue behavior and paste-vs-permission-prompt for all five. Output: a
  filled-in table replacing open questions 1-3. Go/no-go.
- Step 2 — courier: `msg send` CLI + mailbox files + the delivery ladder
  with the shell and permission gates. Deliverable: two agents can
  exchange one round trip under human supervision.
- Step 3 — pairing + inbox UI: pair state, badges, chyron, inbox popup,
  hold-reason surfacing.
- Step 4 — drive policy: mid-turn steering (if spike says it is real),
  native fast paths, rate limiting, MCP egress wrapper.

## References

- ACP→A2A merge: https://github.com/orgs/i-am-bee/discussions/5
- A2A v1.0 adoption: https://www.linuxfoundation.org/press/a2a-protocol-surpasses-150-organizations-lands-in-major-cloud-platforms-and-sees-enterprise-production-use-in-first-year
- Claude Code cross-session messaging: https://code.claude.com/docs/en/cross-session-messaging
- Claude Code agent teams: https://code.claude.com/docs/en/agent-teams
- OpenCode server API: https://opencode.ai/docs/build/api
- tmux-as-orchestration writeup: https://www.mager.co/blog/2026-08-23-orchestrating-agents-with-tmux/
- MCP mailbox examples: https://github.com/lleontor705/agent-mailbox-mcp , https://glama.ai/mcp/servers/iambashar/agent-intercom
