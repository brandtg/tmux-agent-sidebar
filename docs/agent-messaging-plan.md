# Inter-agent messaging: implementation plan

- Date: 2026-12-12
- Status: planned — not started. Detailed plan for Step 2 + Step 3 of the phasing in docs/agent-messaging-exploration.md; spike receipts in docs/agent-messaging-spike.md.
- Ground truth: 7b9b143 (docs/agent-messaging). Line refs against main d222678 unless noted.

## Goal

Two coding agents in tmux panes, across harnesses, exchange messages with a human supervising: `msg send` delivers text into a recipient pane through the proven bracketed-paste path, gated by the status pipeline; a per-pane mailbox holds messages that cannot be delivered yet; the sidebar surfaces unread counts, hold reasons, and an inbox. The human initiates, watches on the chyron/inbox, and takes over by focusing a pane at any moment.

Non-goals: cross-machine delivery, A2A/HTTP endpoints, per-harness native fast paths (deferred), auto-relaying of activity between panes, any daemon or socket.

## Design decisions

1. No daemon, no sockets. The transport is exactly the house doctrine: CLI subcommands invoked by whoever wants to talk (todo CLI precedent, src/cli/todo.rs:1-27), tmux pane options for per-pane state, runtime-dir files for message bodies, SIGUSR1 for sidebar wakeups. The spike showed agents reach for a named CLI the moment a provenance header mentions it — the CLI is both the API and the safety valve.
2. Mailbox per pane, activity-log conventions. One append-only file per recipient pane in the runtime dir, named like the activity log (pane id with % → _), opened via open_append_private (O_NOFOLLOW, 0600; src/paths.rs:83-90), guarded by with_pane_lock (src/paths.rs:133), trimmed on read like read_activity_log (src/activity.rs:68-97). Lifecycle follows the pane: clear_agent_pane_state (src/tmux/query.rs:770) deletes the file when the agent drops to shell, exactly as it deletes the activity log (:806-807).
3. Line format, single line per message, pipe-separated like the activity log:

   `epoch|msg_id|from_pane|from_agent|kind|thread|state|hold|body_len|body`

   Body newlines are escaped as literal `\n` (the todo CLI folds newlines for the same reason, src/cli/todo.rs:56-66); body_len is the decoded byte length so a truncated write is detectable on read. state is `queued | staged | delivered | seen | replied | refused`; hold is the hold reason (empty once delivered).
4. Delivery is paste + Enter, and the Enter is its own decision. paste_to_pane (bracketed paste, per-pid buffer; src/tmux/commands.rs:235) then send_key Enter (src/tmux/commands.rs:257) as separate steps with a fresh capture-frame check between them — the spike proved the Enter alone can approve a permission dialog (spike §P3), so the frame is re-verified after the paste and immediately before the Enter. If a dialog appeared mid-sequence, the message is marked `staged` (text sits unsubmitted in the composer, visible to the human) and never Enter'd by the courier.
5. The delivery ladder is a pure decision plus an executor. `LadderInput {status, wait_reason, foreground_cmd, frame}` → `Deliver | Staged | Hold(reason)` is a pure function (unit-testable); the executor polls readiness and applies the decision. Gates in order: pane exists → foreground shell (is_shell_command, src/tmux/query.rs:842 — the generalized drive_refusal) → waiting with permission-class reason (is_permission_wait_reason, src/cli/hook/handlers/status_priority.rs:17) → dialog frame (generalized prompt_refusal patterns) → readiness (glyph fast path / stable frame) → paste → frame re-check → Enter.
6. Consent for agent-initiated sends; humans unrestricted. Sender context comes from $TMUX_PANE: if set and that pane carries a non-empty @pane_agent, the send is agent-initiated and requires recipient consent (@pane_accept_msgs=1 on the recipient, or a global @sidebar_msg_accept=1 default). Consent refusal is a hard error (exit 1, stderr), not a queued hold — refusing consent means do not write to my pane; hold semantics are reserved for deliverability. Human-invoked sends (no agent sender) skip the consent gate: the human is the authority.
7. Provenance header is pinned and ships in every delivered message (spike-proven format):

   `[message from <agent> (<title>, pane <id>) - reply via: tmux-agent-sidebar msg send --to <id> --thread <msg_id> "<text>"]`

   The header is how recipients learn the reply path. Size cap: bodies over 4 KB are refused at the CLI (exit 2) — bracketed-pasting a novel into a TUI is hostile; long content belongs in a file the body points to.
8. Held, never dropped; nothing delivered silently. Undeliverable messages stay in the mailbox as queued with a hold reason; @pane_msg_queued=1 makes the pane visible to the sidebar's courier worker. Every delivery bumps @pane_msg_unread and @pane_msg_last; the sidebar flashes the chyron. `refused` (consent) is written only to the sender's own view via exit code/stderr — it never touches the recipient.
9. msg ships with delivery in the same change (spike receipt: three of four harnesses attempted the subcommand within one turn of seeing the header). A delivered header naming a missing subcommand is worse than no header.
10. No hook or conf changes at all. The design adds zero HOOK_REGISTRATIONS entries, zero agent-sidebar.conf lines, zero entry-script surface — the drift tests (tests/conf_wiring.rs, tests/plugin_hooks_tests.rs) are untouched. Everything rides the existing snapshot + options machinery.
11. Pairs are pane-id metadata, not connections. @pane_pair_with / @pane_pair_thread on both panes (msg pair/unpair). No teardown problem exists because no connection exists. Resume/re-park creates a new pane id and breaks pairs — acceptable, documented, listed as an open item.
12. Readiness knowledge is extracted once. prompt_ready / prompt_refused / READY_GLYPHS / PROMPT_REFUSALS / PROMPT_POLL / PROMPT_MAX_WAIT move from src/worktree/env.rs:61-105 into a shared leaf (src/composer.rs) used by both spawn-prompt delivery and the courier; the spike's findings extend them (hermes `❯` glyph, agy `>` glyph, agy trust-dialog refusal string "Do you trust the contents of this project?").

## State model

New pane options (constants in src/tmux/options.rs alongside the PANE_* block :15-146):

- @pane_msg_unread — count of delivered-but-unseen messages (number)
- @pane_msg_queued — "1" while the mailbox holds queued messages for this pane
- @pane_msg_last — msg_id of the most recently delivered message (chyron diff key)
- @pane_pair_with — pane id of the paired agent (empty/unset = unpaired)
- @pane_pair_thread — thread id of the active pairing
- @pane_accept_msgs — "1" = agent-initiated delivery consented

Registration duties, per the doctrine written at AGENT_PANE_META_KEYS (src/tmux/options.rs:166-167): add each to AGENT_PANE_META_KEYS (:168-195), and to clear_agent_pane_state's KEYS (src/tmux/query.rs:771-794) — messages to a pane whose agent died are dead; also best-effort clear the partner's @pane_pair_with when a paired pane is reaped (dead-pane sweep in state/refresh.rs is the canonical teardown, and it iterates AGENT_PANE_META_KEYS). None of these keys belong to the shell-integration/user-pin carve-out (:150-156).

Snapshot surface: @pane_msg_unread, @pane_msg_queued, @pane_msg_last, @pane_pair_with join the list-panes -a format string (src/tmux/query.rs:100-121 build), the FieldIndex constants (:42-70), MIN_FIELDS (32 → 36, :34), parse_pane_line (:566), and PaneInfo. Rendering and the courier worker read them from the snapshot — no extra tmux spawns per tick.

Mailbox file: $XDG_RUNTIME_DIR/tmux-agent-msg-<pane>.log (same encoding as activity::log_file_path, src/activity.rs:19-22). No new lockfile scope needed beyond with_pane_lock("msg", pane) — the existing helper takes the scope as an argument (src/paths.rs:122-125).

## CLI surface (src/cli/msg.rs)

House patterns throughout: USAGE const (src/cli/todo.rs:19-24), testable core on an injected directory (cmd_todo_in, src/cli/todo.rs:38), exit codes 0/1/2 (src/cli/todo.rs:9-13), debug tracing via crate::debug::log.

- msg send --to <pane> [--thread <id>] [--kind note|task|reply] <text...>
  Text is the remaining args joined (todo add pattern); - / --stdin reads the body from stdin instead (agents quoting hell). Resolves --to: a literal pane id (%N) directly, otherwise matched against a single list-panes -a snapshot by @pane_agent value, @pane_session_title substring, or window name — ambiguity is an error (exit 2, list the candidates), no match is an error (exit 1).
- msg list [--pane <id>] [--state <state>] [--since <epoch>]
  Prints matching mailbox lines, newest first (read_activity_log's rsplit order). Defaults to the invoking pane when TMUX_PANE is set, else all panes. This is how a recipient reads its replies — the header's reply instruction pairs with `msg list`.
- msg pair <a> <b> / msg unpair <a>
  Writes/clears @pane_pair_with + @pane_pair_thread on both sides in one apply_pane_options call each, then notify_sidebars_of_pane (src/cli/notify_focus.rs:7). Thread id = msg id of the pairing's first message (generated if none yet).
- msg id
  Prints a fresh msg_id (epoch-millis + 4 random hex chars). Agents use it for --thread before the first send.

Dispatch: one match arm "msg" => msg::cmd_msg(rest) in src/cli/mod.rs:30-63 plus the usage string (:52-59); add msg to the drift test in tests/conf_wiring.rs if it pins the usage string (it include_str!s src/cli/mod.rs — extend whatever it asserts).

## Delivery ladder (executor in src/msg.rs)

    fn deliver(to: &str, msg: &MsgLine) -> Outcome
      1. pane exists?            no  → error (send-time) / Hold(PaneGone) (worker)
      2. foreground = display_message(#{pane_current_command})
         is_shell_command?       yes → Hold(Shell)
      3. {status, wait_reason} = get_pane_options(pane, [PANE_STATUS, PANE_WAIT_REASON])
         waiting && is_permission_wait_reason?  yes → Hold(Waiting)
      4. frame = capture-pane -p
         dialog pattern present? yes → Hold(Dialog)
      5. ready? glyph fast path (composer.rs) else stable frame
         poll PROMPT_POLL up to DELIVER_MAX_WAIT (8s, PROMPT_MAX_WAIT parity)
         timeout → Hold(NotReady)
      6. paste_to_pane(to, header + body)
      7. re-capture: dialog pattern appeared?
         yes → rewrite state=staged, hold=Dialog; DO NOT Enter; notify
      8. send_key(to, "Enter"); rewrite state=delivered
      9. apply_pane_options: @pane_msg_unread += 1, @pane_msg_last = id,
         @pane_msg_queued unset if queue empty; notify_sidebars_of_pane(to)

Hold outcomes append nothing new (the line is already queued from step 4 of send) and update @pane_msg_queued=1. The pure decision (steps 2-5 given inputs) lives in `fn decide(input: LadderInput) -> Decision` for unit tests; the executor owns polling and side effects.

Sender-side flow in cmd_msg_send: resolve target → consent gate (decision 6) → body cap → append queued line under with_pane_lock("msg", to) → run the ladder once → rewrite state → exit 0 (queued) / 0 (delivered) / 1 (consent refused, no pane) / 2 (usage).

## Phases

### Phase 1 — courier (CLI only, sidebar unaware)

Shippable alone: two agents exchange a round trip from a shell while the human supervises by watching panes.

1. Extract composer readiness: new src/composer.rs holding PROMPT_POLL, PROMPT_MAX_WAIT, READY_GLYPHS, PROMPT_REFUSALS, ready_glyph, prompt_refused, prompt_ready (moved verbatim from src/worktree/env.rs:61-105); env.rs imports from it; extend READY_GLYPHS with ("hermes", "❯") and ("agy", ">"), PROMPT_REFUSALS with agy's trust-dialog string. Keep the existing env.rs unit tests passing (they move with the fns); add glyph cases per spike.
2. New src/msg.rs: MsgLine struct + parse/serialize (escape/unescape, body_len validation), mailbox path helper, append_mailbox / read_mailbox (trim like read_activity_log, newest-first), state-transition rewrites (rewrite_state(id, state, hold) — read under lock, rewrite file in place, the activity-log writer's in-place pattern), msg_id generation, provenance header builder, LadderInput/Decision/decide (pure), deliver() executor. Unit tests: format round-trips, truncation detection, escape folding, decide() truth table (shell / permission / dialog / ready / pane-gone / staged-transition), header format pinned to the spike string.
3. New src/cli/msg.rs with cmd_msg + cmd_msg_in (inject: runtime dir + a tmux executor trait so tests can script outcomes without a server — the SpawnEnv pattern, src/worktree/env.rs:6-59): send/list/pair/unpair/id per the CLI surface above.
4. Wire dispatch in src/cli/mod.rs (match arm + usage string).
5. Integration tests, tests/msg_courier_tests.rs, ScopedServer pattern (tests/hook_pipeline_tests.rs:17-87; --test-threads=1): idle→idle delivery into a sleep-200 pane (set @pane_agent + @pane_status by hand; paste lands in pane via capture-pane assertion), hold on shell foreground (pane running zsh), hold on waiting+permission reason, consent refusal (agent-pane sender via TMUX_PANE env + @pane_agent, recipient without @pane_accept_msgs), human send skips consent, msg list round-trip, pair/unpair option writes, staged-on-dialog (fake executor feeding a frame with the trust string after paste).

### Phase 2 — sidebar integration

1. Snapshot: add the four fields to the format string, FieldIndex, MIN_FIELDS, parse_pane_line, PaneInfo (src/tmux/query.rs as itemized above).
2. Courier worker in src/app/workers.rs: on-demand single-in-flight worker (git/port worker pattern) triggered when the snapshot shows any pane with @pane_msg_queued=1 and PaneStatus::Idle — run the ladder for its queued messages (oldest first), stop at the first hold. The TUI renders while this runs; delivery uses the same src/msg.rs executor (composable because Phase 1 kept it out of the CLI layer).
3. State: unread badge on agent rows (row body / badge slot next to PermissionMode::badge, src/ui/panes/row.rs); pair indicator (small ⇄ glyph) when @pane_pair_with is set; clear @pane_msg_unread when the user focuses the pane — the attention-clear path (attention clears on focus today, src/tmux/types.rs:10-14 doctrine; hook the same site).
4. Chyron: observe @pane_msg_last change per tick in the transition differ (src/state/chyron.rs observe_chyron_transitions) → ChyronKind::Info flash "msg from <agent> (<title>)" (Info exists, src/state/chyron.rs:75).
5. Inbox popup: PopupState::Mailbox variant (src/state/popup.rs:115, one-popup invariant holds by construction), render arm in src/ui/panes/popups.rs, input routing at the top of src/app/input.rs (help/repo/todo-move arms are the pattern), click targets (src/ui/panes/click_targets.rs). Minimal keys: j/k move, Enter jump to sender pane (select_pane), d mark-read, esc close. Read receipts: worker stamps seen when a delivered message's recipient transitions Idle→Running (snapshot diff, same machinery as chyron); replied when a message arrives from that pane with --thread matching.
6. Keybinding: the letter budget is nearly spent (docs/hotkey-mnemonics.md) — pick at implementation time from that doc's conventions; candidates are a chord or the popup-menu path, not a fresh letter. Update docs/hotkey-mnemonics.md with whatever lands.
7. UI tests: insta inline snapshots for the inbox popup and the badge row (house rule: every rendered frame is a snapshot); PaneInfo parse tests for the new fields; drift test for the format-string/MIN_FIELDS pairing.

### Phase 3 — polish (explicitly deferred)

Rate limiting (per-pair sliding window with a chattiness hold), native fast paths (Claude's messaging socket as an opportunistic envelope behind the same mailbox state), MCP egress wrapper, codex probe (untested harness; its app-server turn/steer may deserve a native adapter), cross-machine via SSH.

## Risks and open items

- Codex absent from the spike: the ladder is untested against it. Its stdin is a TUI like the others; risk is low but nonzero. Probe before Phase 1 ships if codex becomes available; otherwise note it in the courier's docs.
- The dialog-pattern list (PROMPT_REFUSALS generalized) is substring-based and per-harness. The spike covered agy's permission dialog and both trust dialogs. Claude's in-conversation permission prompts under manual mode render as selectable lists — the waiting-gate catches them via hooks (claude PermissionRequest → Notification), so the frame list is a backstop, not the primary gate. Keep the list short and honest; miss = staged, never approved.
- Sidebar-off queueing: held messages drain only when a sidebar runs. Documented behavior, not a bug; the send-time attempt covers the common case.
- Resume/re-park breaks pairs (pane id is the anchor; park.rs relaunches in a new pane). Keying pairs by agent session id is the eventual fix; defer until the flow exists in practice.
- Message text lives in the recipient's transcript and will replay on resume (exploration open question 5, still open). The header makes provenance explicit in the replay, which is likely sufficient; revisit if it proves noisy.
- @pane_msg_unread arithmetic across concurrent senders is guarded by with_pane_lock("msg", pane) — the same lock scope as mailbox writes; keep option writes inside the locked section to avoid lost increments.

## Testing summary

- Unit (no tmux, IPC gate holds): msg format, decide() truth table, header string, consent predicate, id generation.
- Integration (scoped server, single-threaded, ScopedServer + scopeguard kill): the full ladder against real tmux panes, consent end-to-end, pairing, mailbox persistence across sends, staged-on-dialog recovery.
- UI: insta snapshots for badge rows and the inbox popup; parse tests for PaneInfo fields.
- Drift: cli/mod.rs usage/dispatch (extend tests/conf_wiring.rs); AGENT_PANE_META_KEYS vs clear_agent_pane_state parity is the documented manual duty (options.rs:166-167) — add a parity unit test asserting every msg key in AGENT_PANE_META_KEYS appears in the clear path, so the duty is enforced instead of remembered.
