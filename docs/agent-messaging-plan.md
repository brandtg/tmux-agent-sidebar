# Inter-agent messaging: implementation plan

- Date: 2026-12-12
- Status: in progress — Phase 1 complete (1.1-1.9), Phase 2 complete (2.1-2.9). Phase 3 deferred. Branch feat/agent-messaging-courier (all pushed, tree clean). Ground truth for the implementation: bba46fc.
- Planning ground truth: 7b9b143 (docs/agent-messaging). Line refs against main d222678 unless noted.

## Progress ledger (2026-12-12, end of session)

Every step below is committed green (fmt, clippy -D warnings, full suite ~2437 tests) on feat/agent-messaging-courier, in order:

- 1.1 done — src/composer.rs holds the readiness leaf (PROMPT_POLL, PROMPT_MAX_WAIT, READY_GLYPHS, PROMPT_REFUSALS, ready_glyph, prompt_refused, prompt_ready, all pub(crate)); env.rs imports them; the three covering tests moved with them. Drift: the module list lives in src/lib.rs, not src/main.rs.
- 1.2 done — READY_GLYPHS gains ("hermes", "❯"), ("agy", ">"); PROMPT_REFUSALS gains agy's trust dialog and "Requesting permission for:" (already proven verbatim by the agy capture-scan patterns in app/workers.rs PERMISSION_PROMPT_PATTERNS — the spike doc quotes the dialog tail instead of the header).
- 1.3 done — six @pane_* constants registered; CLEAR_AGENT_PANE_KEYS hoisted to pub(crate) module level with the six msg keys; parity test agent_pane_meta_keys_are_all_cleared_on_shell_drop pins AGENT_PANE_META_KEYS ⊆ CLEAR_AGENT_PANE_KEYS. Drift: the four notification keys are deliberately absent from the shell-drop sweep (documented in AGENT_PANE_META_KEYS' doc) — the test exempts exactly those four.
- 1.4 done — src/msg.rs: MsgState/MsgLine, pipe-record with escaped body + decoded-length truncation detection, mailbox under with_pane_lock("msg"), 200/210 read-trim, msg_id, provenance_header. Storage fns take an injected directory (_in variants, cmd_todo_in pattern) so tests never touch the real runtime dir.
- 1.5 done — pure decide(LadderInput) -> Decision with the gate order from the plan; hold-reason constants are contract strings. Drift: reaching is_permission_wait_reason from crate::msg also needed two module gates opened (cli/hook.rs mod handlers, handlers.rs mod status_priority — both pub(crate)); the plan's "one visibility change" undercounted.
- 1.6 done — deliver() executor behind a MsgTmux trait + RealMsgTmux; poll loop, paste, frame re-verify before Enter, staged-on-dialog, locked rewrite+option writes. Trait deviations, each forced by the plan's own semantics: pane_options returns (status, wait_reason, agent) — the readiness glyph path needs the recipient's agent; session_title feeds the provenance header; set_queued marks/clears @pane_msg_queued. Enter-failure stages (empty hold) rather than requeues — requeueing would make the courier re-paste over text already in the composer.
- 1.7 done — cli/msg.rs: send/list/pair/unpair/id; consent gate (@pane_accept_msgs or the new global @sidebar_msg_accept), 4096-byte cap, ambiguity = exit 2 with candidates; dispatch + usage in cli/mod.rs pinned by a new msg_is_dispatched_by_the_binary test in tests/conf_wiring.rs. Drift: the runtime-dir wrapper fns (deliver, read_mailbox, append_mailbox, mailbox_path, rewrite_msg) had no callers once the CLI went through the injected-dir seams — deleted; rewrite_msg_in was re-added in 2.6 when the inbox gave it a consumer.
- 1.8 done — tests/msg_courier_tests.rs: eight ScopedServer cases driving the real binary (idle-to-idle + list round trip, shell hold, waiting hold, consent refusal with no mailbox created, human-skips-consent, pair/unpair, body cap, ambiguous target). Subprocesses get XDG_RUNTIME_DIR pointed inside the fixture dir. Drift: the tests carry #[ignore = "requires local tmux…"] per house convention — run via make test-ignored or cargo test --test msg_courier_tests -- --ignored --test-threads=1. The suite exposed a real gap the plan's ladder text glossed: a held delivery never persisted its hold reason into the mailbox line — the executor's Held branch now rewrites queued+reason under the mailbox lock alongside the courier flag (holds read the same from any caller).
- 1.9 done — AGENTS.md (CLI list + Key Modules entries) and README ("Agent messaging" section).
- 2.1 done — four fields join the list-panes format after @sidebar_flagged (absolute 36-39); session MIN_FIELDS 32 → 36; PaneInfo gains msg_unread/msg_queued/msg_last/pair_with with the tail-optional parse; every synthetic PaneInfo literal and raw pane-line fixture updated; parse tests pin the 40-field line, the 36-field boundary, lenient defaults, garbage unread.
- 2.2 done — drain_due walks the mailbox oldest-first and stops at the first Held AND at the first Staged (a staged message leaves unsubmitted text in the composer; a follow-up paste would land on top of it — plan only said Held). workers.rs gains the courier worker on the approval-scan pattern (single-in-flight coalescing); queue_courier_drain_if_due in state/refresh.rs queues idle+msg_queued panes at the approval scan's 2s cadence, timer-gated; app.rs wires the channel. Pacing doc-commented on worker and drain_due.
- 2.3 done — status_row and compact_row render ✉<count> (accent) after the permission badge when msg_unread > 0, and a muted ⇄ when pair_with is set; compact uses the fit-or-drop rule. Pinned by compact-row unit tests and the snapshot_unread_badge_and_pair_glyph_ui insta frame.
- 2.4 done — mark_focused_pane_seen unsets @pane_msg_unread and zeroes the in-memory count, independent of the attention early-returns (a delivery leaves the pane Idle with attention None; the badge must still clear); the clobber race with a concurrent courier increment is doc-commented as benign. Two new tests.
- 2.5 done — chyron_baseline diffs msg_last alongside status/attention/title; a change to a non-empty id fires a free-text Info banner "msg from <sender> (<recipient title>)", sender from the mailbox line (one runtime-dir read per flash, falling back to the recipient's agent label when trimmed). A pane event selected the same tick outranks the flash; free-text feedback is displaced. Baseline tuple is now 4-wide (PaneStatus, PaneAttention, String, String). Five new tests.
- 2.6 done — PopupState::Mailbox { pane, selected, scroll, area }; `i` under Panes focus opens the selected pane's inbox (free letter, the o-noun-popup precedent; rationale in a hotkey-mnemonics addendum). The renderer reads the mailbox fresh every frame; rows follow the msg list shape with state-carried colors; j/k nav, Enter jumps to the sender pane, d stamps seen (rewrite_msg_in's consumer), i/Esc close; row clicks select-and-jump; help.rs gained the row. Drift: per the UI Conventions section the user added to AGENTS.md mid-session, the popup anchors next to its trigger — materialize now records the selected row's screen y in FrameLayout.selected_row_screen_y and the inbox drops below it (shifting up near the bottom edge), never centered. The ui_snapshot mailbox fixtures write into a private temp XDG_RUNTIME_DIR (they initially littered the real /run/user).
- 2.7 done — mark_delivered_seen_locked stamps every delivered line seen in one locked read-modify-write; drain_due reads the recipient's status once before draining and stamps only when it is running — a pane the snapshot saw idle that a direct send has since fed (status running) has consumed its delivered messages, while messages this pass delivers wait for a later pass (read-first keeps them from stamping themselves). Replied: cmd_send takes the sender pane as a parameter (cmd_msg_in resolves TMUX_PANE; injectable like the dir), and an explicit --thread stamps the message with that id replied. Drift, re-derived intent: the plan said "in the recipient's mailbox", but the only mailbox holding the threaded message is the replying pane's own (the reply author is the original recipient; the reply's --to pane has no copy) — the stamp writes there, where the inbox popup and msg list read it.
- 2.7.1 done (drift fix, found writing 2.8) — design decision 2 assigned the mailbox the activity log's lifecycle and made the dead-pane sweep clear the surviving partner's @pane_pair_with; neither half ever landed (1.3/1.4 registered the keys but skipped the file/partner duties). clear_agent_pane_state and clear_dead_agent_metadata now remove the mailbox file next to the activity log; the sweep reads the dead pane's partner pointer before unsetting its own options (the only place it lives) and clears both pair keys on the survivor. The hook-side teardown does not pay the partner read — division of duties per the plan.
- 2.8 done — state-management.md: six @pane_* rows with update triggers plus the mailbox file in the per-pane file-state table; AGENTS.md: courier-worker note in Core Data Flow, workers.rs Key Modules entry names the courier loop; README: read-receipt line in Agent messaging. hotkey-mnemonics.md already carried the inbox addendum from 2.6.
- 2.9 done — fmt, clippy -D warnings, full suite 2443 green, courier suite 8/8 single-threaded (-- --ignored --test-threads=1), release build, pushed. Phase 2 complete; Phase 3 deferred (needs its own spikes).

Session notes for the next session:

- The user reported a full tmux freeze, resolved by killing tmux-agent-sidebar. Verified this session never deployed anything to the plugin clone (the deployed binary's size/mtime matched no build made here) and its tests use scoped servers only. If the freeze recurs, get TMUX_AGENT_SIDEBAR_DEBUG=1 traces and find out which checkout the deployed binary was built from before blaming the courier worker.
- Phase 2 is fully shipped on feat/agent-messaging-courier (through e905453). Nothing has been deployed to the plugin clone from this work. Phase 3 items each need their own spike/plan before starting.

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
5. The delivery ladder is a pure decision plus an executor. `LadderInput {status, wait_reason, foreground_cmd, frame, prev_frame, agent}` → `Deliver | Hold(reason)` is a pure function (unit-testable); the executor polls readiness and applies the decision. `Staged` is an executor-only outcome (it requires the post-paste frame) and never comes from the decision function. Gates in order: pane exists → foreground shell (is_shell_command, src/tmux/query.rs:842 — the generalized drive_refusal) → waiting with permission-class reason (is_permission_wait_reason, src/cli/hook/handlers/status_priority.rs:17) → dialog frame (generalized prompt_refusal patterns) → readiness (glyph fast path / stable frame; a `running` recipient skips readiness entirely — spike P2 proved mid-turn queueing is the mechanism on all four harnesses) → paste → frame re-check → Enter.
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

## Ground rules for every step

- Read the referenced file and lines before editing. If the code has drifted from a line ref, re-derive the anchor by searching for the quoted symbol and note the drift in the commit message.
- Every step ends green: `cargo fmt`, `cargo clippy`, `cargo test` pass, then commit with the suggested conventional prefix. Do not batch debugging across steps.
- Unit tests never touch tmux: the IPC gate (src/tmux/commands.rs:20-28) fails every tmux call under `cargo test` unless a scoped server is running. Integration tests use the ScopedServer fixture and MUST run with `--test-threads=1` (they mutate process-global env). Never target the user's live tmux server.
- Any rendered frame a test asserts must use `insta::assert_snapshot!` inline snapshots — never substring checks (AGENTS.md UI test rule).
- Comments and docs in English, no emojis; match the surrounding comment style (module docs explain why, not what).

## Phase 1 — courier (fine-grained steps)

Shippable alone: two agents exchange a round trip from a shell while the human supervises by watching panes. Steps in order:

### 1.1 Extract composer readiness (feat(msg): extract composer readiness leaf)

Files: new src/composer.rs; edit src/worktree/env.rs; edit src/main.rs (module list).

- Move verbatim from src/worktree/env.rs:61-105 into src/composer.rs: the consts PROMPT_POLL, PROMPT_MAX_WAIT, READY_GLYPHS, PROMPT_REFUSALS and the fns ready_glyph, prompt_refused, prompt_ready. Make them pub(crate).
- In env.rs delete the moved items and add `use crate::composer::{prompt_ready, prompt_refused, PROMPT_MAX_WAIT, PROMPT_POLL};`.
- Declare `mod composer;` in src/main.rs next to the other top-level modules (match the existing ordering style).
- Move the three env.rs tests that cover these fns (glyph_agents_are_ready_the_moment_the_input_line_draws, other_agents_wait_for_a_stable_frame, the_trust_dialog_refuses_delivery) into a tests module in composer.rs.

Verify: `cargo test composer` and `cargo test worktree` green; fmt, clippy; commit.

### 1.2 Spike extensions to the composer signatures (feat(msg): add hermes/agy composer signatures)

Files: src/composer.rs only.

- READY_GLYPHS: add ("hermes", "❯") and ("agy", ">") — spike-verified idle composers (spike §probe matrix).
- PROMPT_REFUSALS: add "Do you trust the contents of this project?" (agy first-run trust dialog) and "Requesting permission for:" (agy permission-dialog header). Both strings appear verbatim in the spike captures.
- In the composer.rs module doc, state the ordering invariant: the refusal check must run before the readiness glyph everywhere (claude's trust dialog renders the same ❯ the input line uses — that is why PROMPT_REFUSALS predates the glyph check in env.rs today).
- Tests: prompt_ready true for ("hermes", "❯ ", None) and ("agy", "> ", None); prompt_refused true for both new strings.

Verify: `cargo test composer`; fmt, clippy; commit.

### 1.3 Register the six pane options (feat(msg): register msg pane options)

Files: src/tmux/options.rs, src/tmux/query.rs.

- Add after the existing PANE_* consts (options.rs:15-146 block):

  pub const PANE_MSG_UNREAD: &str = "@pane_msg_unread";
  pub const PANE_MSG_QUEUED: &str = "@pane_msg_queued";
  pub const PANE_MSG_LAST: &str = "@pane_msg_last";
  pub const PANE_PAIR_WITH: &str = "@pane_pair_with";
  pub const PANE_PAIR_THREAD: &str = "@pane_pair_thread";
  pub const PANE_ACCEPT_MSGS: &str = "@pane_accept_msgs";

- Append all six to AGENT_PANE_META_KEYS (options.rs:168-195).
- In clear_agent_pane_state (query.rs:770-794): hoist the local KEYS const to a pub(crate) const CLEAR_AGENT_PANE_KEYS at module level (same contents), append all six msg keys, and have clear_agent_pane_state reference it. Rationale: the KEYS list is currently invisible to tests; hoisting makes the parity enforceable.
- New parity test (options.rs or query.rs tests): for every entry in AGENT_PANE_META_KEYS assert it also appears in CLEAR_AGENT_PANE_KEYS. This turns the manual duty documented at options.rs:166-167 into a failing test.
- Do NOT touch the list-panes format string in this step — that is step 2.1.

Verify: `cargo test tmux`; `grep -c PANE_MSG src/tmux/options.rs` shows the constants; fmt, clippy; commit.

### 1.4 Message format and mailbox storage (feat(msg): mailbox format and storage)

Files: new src/msg.rs; src/main.rs (`mod msg;`).

- MsgState enum {Queued, Staged, Delivered, Seen, Replied, Refused} with as_str/from_str (from_str unknown → None; callers drop the line with a debug::log).
- MsgLine struct: epoch: u64, id: String, from_pane: String, from_agent: String, kind: String, thread: String, state: MsgState, hold: String, body: String.
- serialize: fields 0-8 pipe-joined, body last. Escape the body: `\` → `\\`, `\n` → literal `\n` two chars, `\r` dropped. Parse with splitn(10, '|'); fewer than 10 fields → reject; decode the body; reject the line when decoded byte length != field 8 (truncated write detection) — debug::log and skip.
- mailbox_path(pane) — read src/activity.rs:19-22 first and mirror its encoding exactly (pane % → _ under runtime_dir).
- append_mailbox(pane, line) and read_mailbox(pane) -> Vec<MsgLine> in file order (oldest first; list prints reversed), with in-place trim keeping the newest 200 lines — copy the pattern from read_activity_log (src/activity.rs:68-97).
- rewrite_msg(pane, id, state, hold): read all lines under the lock, replace the matching id, rewrite the file in place via open_read_write_private + seek(0) + set_len — mirror the activity-log writer's in-place pattern.
- Every file op wrapped in with_pane_lock("msg", pane) (src/paths.rs:133); opens only via the paths.rs helpers (open_append_private / open_read / open_read_write_private).
- msg_id(): epoch millis + 4 hex chars from a process-local AtomicU16 counter. Comment the honest caveat: unique per process; cross-process collisions resolve by append order, and ids only need uniqueness within one mailbox.
- provenance_header(agent, title, pane, thread): the exact spike format `[message from {agent} ({title}, pane {pane}) - reply via: tmux-agent-sidebar msg send --to {pane} --thread {thread} "<text>"]`; drop the parenthetical when title is empty; run agent and title through crate::cli::sanitize_tmux_value.
- Unit tests: round-trip; body containing pipes and newlines; truncated-body rejection; rewrite transitions; header exact-string for known inputs (with and without title).

Verify: `cargo test msg`; fmt, clippy; commit.

### 1.5 Delivery ladder decision (feat(msg): delivery ladder decision)

Files: src/msg.rs; src/cli/hook/handlers/status_priority.rs (one visibility change).

- Widen is_permission_wait_reason from pub(in crate::cli::hook) to pub(crate) in status_priority.rs:17. Pure function, no behavior change.
- In msg.rs: LadderInput { pane: &str, status: &str, wait_reason: &str, foreground_cmd: &str, frame: &str, prev_frame: Option<&str>, agent: &str }; Decision enum { Deliver, Hold(&'static str) }; hold-reason constants with stable string values (mailbox contract, never rename): HOLD_SHELL="shell", HOLD_WAITING="waiting", HOLD_DIALOG="dialog", HOLD_NOT_READY="not-ready", HOLD_PANE_GONE="pane-gone".
- decide(input) -> Decision, gates in order:
  1. is_shell_command(foreground_cmd) → Hold(HOLD_SHELL). Empty foreground_cmd → proceed (tmux unset; agent TUIs report their own process name).
  2. status == "waiting" && is_permission_wait_reason(wait_reason) → Hold(HOLD_WAITING).
  3. prompt_refused(frame) → Hold(HOLD_DIALOG).
  4. status == "running" → Deliver — skip readiness entirely; spike P2 proved mid-turn queueing on all four harnesses.
  5. prompt_ready(agent, frame, prev_frame) → Deliver, else Hold(HOLD_NOT_READY).
- Truth-table unit tests: each hold; running-skips-readiness; empty-foreground proceeds; ready-by-glyph; ready-by-stable-frame.

Verify: `cargo test msg`; fmt, clippy; commit.

### 1.6 Delivery executor (feat(msg): delivery executor)

Files: src/msg.rs.

- MsgTmux trait: pane_exists(&str) -> bool; current_command(&str) -> String; pane_options(&str) -> (String, String) (status, wait_reason); capture(&str) -> String; paste(&str, &str) -> Result<(), String>; enter(&str) -> Result<(), String>; set_msg_options(&str, delivered_id: &str, queue_empty: bool). RealMsgTmux implements it over tmux:: fns: display_message("#{pane_current_command}"), get_pane_options, run_tmux_capture_raw(["capture-pane", "-p", "-t", pane]), paste_to_pane, send_key(pane, "Enter"), apply_pane_options.
- deliver(to, msg, tmux: &dyn MsgTmux) -> DeliveryOutcome {Delivered, Staged, Held(&'static str)}:
  1. pane_exists false → Held(HOLD_PANE_GONE).
  2. Poll loop (PROMPT_POLL interval, 8s cap = PROMPT_MAX_WAIT): each iteration builds LadderInput from fresh display_message + pane_options + capture (with prev frame); a Hold returns immediately; Deliver exits the loop. Poll timeout → Held(HOLD_NOT_READY).
  3. paste(to, header + "\n" + body).
  4. Re-capture; prompt_refused now → rewrite_msg(state Staged, hold dialog), return Staged. DO NOT Enter. This is the spike P3 / TOCTOU backstop.
  5. enter(to); rewrite_msg(state Delivered, hold ""); set_msg_options (unread+1 under the same with_pane_lock("msg", pane) section as the rewrite; @pane_msg_last = id; @pane_msg_queued unset when no queued lines remain); return Delivered.
- Fake MsgTmux (in the tests module) records calls; unit tests: staged-on-dialog (paste ok, post-paste capture contains the trust string, enter never called, state Staged); each hold path; unread increment and queue-empty unset.

Verify: `cargo test msg`; fmt, clippy; commit.

### 1.7 The msg CLI (feat(msg): msg send/list/pair/unpair/id)

Files: new src/cli/msg.rs; src/cli/mod.rs.

- cmd_msg(args) -> i32 resolves the runtime dir then delegates to cmd_msg_in(dir, args) — the cmd_todo_in pattern (src/cli/todo.rs:28-52). Usage const in the todo style.
- Subcommand send --to <pane> [--thread <id>] [--kind note|task|reply] [--stdin] <text...>:
  - Resolve --to: starts with '%' → literal pane id; otherwise fetch one list-panes -a listing (tmux::fetch_pane_listing) and match rows on @pane_agent (case-insensitive), @pane_session_title substring, or window name. Zero matches → exit 1; more than one → exit 2 listing the candidates.
  - Body: remaining args joined with spaces, or stdin when --stdin (read_stdin_json's isatty discipline does not apply here — read raw). Cap 4096 bytes → exit 2.
  - Consent: when TMUX_PANE is set AND that pane's @pane_agent is non-empty, this is an agent-initiated send: require recipient @pane_accept_msgs == "1" or global @sidebar_msg_accept == "1", else exit 1 with "recipient has not consented" on stderr. Human sends (no TMUX_PANE) skip the gate.
  - Append the queued line (thread defaults to the msg's own id), run deliver() once, rewrite the state, print "delivered" or "queued (hold: <reason>)", exit 0 in both cases (queued is not an error).
- list [--pane <id>] [--state <state>] [--since <epoch>]: defaults to TMUX_PANE's mailbox when set, else every tmux-agent-msg-*.log in the runtime dir (read_dir). Prints `<id>\t<state>\t<from_agent>\t<kind>\t<first line of body>` newest first.
- pair <a> <b> / unpair <a>: resolve both panes (same resolution), apply_pane_options Set/Unset of PANE_PAIR_WITH and PANE_PAIR_THREAD on both sides in one call each, then notify_sidebars_of_pane for both. Thread id: --thread value or a fresh msg id.
- id: prints a fresh msg_id.
- Dispatch: `"msg" => msg::cmd_msg(rest),` in the match (src/cli/mod.rs:30-63), `|msg` appended to the usage string (:52-59), `mod msg;` at the top. tests/conf_wiring.rs include_str!s src/cli/mod.rs — read it and extend whatever it pins to include the new arm.

Verify: `cargo test conf_wiring`; a manual smoke on a scoped server (the next step automates it); fmt, clippy; commit.

### 1.8 Integration suite (test(msg): courier integration suite)

Files: new tests/msg_courier_tests.rs.

- Copy ScopedServer verbatim from tests/hook_pipeline_tests.rs:17-87 (Drop kill-server, TMUX_TMPDIR pinning, TMUX/TMUX_PANE removal, -f /dev/null). Add the file doc comment explaining --test-threads=1.
- Invoke the real binary via env!("CARGO_BIN_EXE_tmux-agent-sidebar") with the fixture's TMUX_TMPDIR inherited and TMUX/TMUX_PANE removed — the same resolution path the hook tests rely on.
- Cases:
  a. delivered_idle_to_idle: new-window running `sleep 200`; set @pane_agent=spike-agent (deliberately NOT in READY_GLYPHS so the stable-frame path runs — the sleep pane's frame is stable) and @pane_status=idle; msg send --to <pane> hello → exit 0, stdout "delivered"; capture-pane contains "hello"; the mailbox line reads state=delivered.
  b. hold_on_shell: send --to the default zsh pane → exit 0, "queued (hold: shell)"; mailbox state=queued hold=shell.
  c. hold_on_waiting: set @pane_status=waiting + @pane_wait_reason=permission on a pane → "queued (hold: waiting)".
  d. consent_refused: sender pane has @pane_agent set and TMUX_PANE env pointing at it; recipient without @pane_accept_msgs → exit 1, no mailbox file created.
  e. human_skips_consent: same recipient, no TMUX_PANE in the sender env → delivered.
  f. list_round_trip: after (a), msg list --pane <pane> prints the id and body.
  g. pair_unpair: msg pair %a %b → both panes carry @pane_pair_with; msg unpair %a clears both.
  h. body_cap: a 5 KB body → exit 2.
  i. ambiguous_target: two panes with the same @pane_agent → exit 2.

Verify: `cargo test --test msg_courier_tests --test-threads=1`; fmt, clippy; commit.

### 1.9 Phase 1 docs and final gates (docs: document the msg subcommand)

- AGENTS.md: add msg to the CLI subcommand list; one-line entries in Key Modules for src/msg.rs (mailbox + delivery ladder) and src/cli/msg.rs.
- README: a short non-technical "Agent messaging" section — what it does, the consent option, one send/list example.
- Final gates: cargo fmt; cargo clippy; cargo test (courier suite single-threaded); cargo build --release. Push the branch.

## Phase 2 — sidebar integration (fine-grained steps)

### 2.1 Snapshot fields (feat(msg): expose msg state in the snapshot) — DONE, see ledger

Files: src/tmux/query.rs; test pane-line builders.

- Append q(PANE_MSG_UNREAD), q(PANE_MSG_QUEUED), q(PANE_MSG_LAST), q(PANE_PAIR_WITH) after q(PANE_FLAGGED) in the format builder (query.rs:100-121).
- FieldIndex: add MSG_UNREAD=30, MSG_QUEUED=31, MSG_LAST=32, PAIR_WITH=33 (absolute 36-39); MIN_FIELDS 32 → 36 (:34).
- PaneInfo gains msg_unread: u32, msg_queued: bool, msg_last: String, pair_with: String; parse_pane_line fills them following the existing tail-optional pattern (u32 parse failure → 0; queued is "1").
- Update every synthetic pane-line builder in tests/ (the compiler and failing parse tests point at them — test_helpers.rs and panes_tests.rs build these lines). Parse tests: a full 40-field line; the MIN_FIELDS boundary.

Verify: `cargo test tmux` and `cargo test panes_tests`; fmt, clippy; commit.

### 2.2 Courier worker (feat(msg): sidebar drains queued messages) — DONE, see ledger

Files: src/msg.rs, src/app/workers.rs.

- drain_due(to, tmux: &dyn MsgTmux) -> usize in src/msg.rs: read the mailbox, for each queued message oldest-first run deliver(); stop at the first Held; return the delivered count.
- workers.rs: a single-in-flight AtomicBool (the git/port worker pattern); in the snapshot-apply path, when any pane has msg_queued && status idle, spawn the drain thread. Doc comment the pacing: the delivered message flips the recipient to running, so the next queued message waits for the next idle window — desired behavior.
- Unit test: drain_due with the fake executor delivers the first message, stops on the second's hold.

Verify: `cargo test msg workers`; fmt, clippy; commit.

### 2.3 Row badge and pair glyph (feat(msg): unread badge and pair glyph on rows) — DONE, see ledger

Files: src/ui/panes/row.rs (+ row body submodule as needed), src/ui/icons.rs.

- Unread badge (e.g. ✉ + count) in the badge slot next to PermissionMode::badge; pair indicator when pair_with is non-empty. Pick glyphs consistent with icons.rs conventions.
- Run the affected insta tests, eyeball every diff, then cargo insta accept. Never accept unreviewed.

Verify: `cargo test ui_snapshot`; fmt, clippy; commit.

### 2.4 Mark-read on focus (feat(msg): focus clears unread) — DONE, see ledger

- Find where user focus clears PANE_ATTENTION (search state/refresh.rs and app/input.rs for the unset); clear PANE_MSG_UNREAD at the same site via apply_pane_options.
- Comment the benign race: a concurrent courier increment can be clobbered by the focus clear — user-focused means the user saw it.

Verify: `cargo test state`; fmt, clippy; commit.

### 2.5 Chyron flash (feat(msg): chyron flash on message delivery) — DONE, see ledger

Files: src/state/chyron.rs.

- Track per-pane msg_last the same way attention transitions are diffed; on change, emit a ChyronKind::Info banner "msg from <agent> (<title>)" using the snapshot row's fields.
- Test in chyron's existing test style.

Verify: `cargo test chyron`; fmt, clippy; commit.

### 2.6 Inbox popup (feat(msg): inbox popup) — DONE, see ledger (keybinding chosen: `i`; popup anchored per UI Conventions)

Files: src/state/popup.rs, src/ui/panes/popups.rs, src/app/input.rs, src/ui/panes/click_targets.rs, src/ui/help.rs.

- PopupState::Mailbox { pane: String, selected: usize } + open/close accessors — the one-popup invariant holds by construction (src/state/popup.rs:111-221).
- Render arm: read the mailbox fresh each frame (cheap runtime file), rows in the msg list format, selected row highlighted.
- Input routing at the top of app/input.rs (copy the help/repo popup arm shape): j/k move, Enter jumps (tmux::select_pane to the message's from_pane, then close), d rewrites that message to seen, esc closes.
- Click targets: row → jump.
- Opening keybinding: consult docs/hotkey-mnemonics.md — the letter budget is nearly spent, so prefer a chord or the popup-menu path over a fresh letter. Add the key to help.rs HELP_SECTIONS and hotkey-mnemonics.md.
- insta snapshots: empty mailbox, filled mailbox, selection moved.

Verify: `cargo test ui_snapshot`; fmt, clippy; commit.

### 2.7 Seen and replied stamps (feat(msg): read receipts)

- seen: during each courier pass, mailbox messages with state=delivered whose recipient status == running are rewritten to seen (passive upgrade on the pass, no extra memory).
- replied: in cmd_msg send, when --thread t is given, set any message with id == t in the recipient's mailbox to replied.
- Fake-executor unit tests for both.

Verify: `cargo test msg`; fmt, clippy; commit.

### 2.8 Phase 2 docs (docs: sidebar messaging surfaces)

- docs/state-management.md: the six @pane_* rows in the per-pane table with update triggers (msg CLI / courier worker / focus clear).
- AGENTS.md: Core Data Flow note for the courier worker.
- README: one line on the badge and inbox.
- docs/hotkey-mnemonics.md: the chosen key and rationale (if not already done in 2.6).

### 2.9 Phase 2 gates

- cargo fmt; cargo clippy; cargo test (courier suite single-threaded; reviewed snapshot diffs); cargo build --release. Push.

## Phase 3 — polish (deferred, no steps yet)

Each item needs its own spike/plan before implementation; do not start them until Phase 1/2 have shipped and the flows are real: rate limiting (per-pair sliding window with a chattiness hold), native fast paths (Claude's messaging socket as an opportunistic envelope behind the same mailbox state), MCP egress wrapper, codex probe (untested harness; its app-server turn/steer may deserve a native adapter), cross-machine via SSH.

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

## Manual smoke test (phase 2, hand-run)

What changed: agents in tmux panes can exchange messages, delivered by pasting into the recipient's composer; the sidebar shows unread badges, flashes the chyron, drains queued messages once the pane frees up, and has an inbox popup (`i`) with seen/replied stamps.

Setup:

```sh
cargo build --release
cp target/release/tmux-agent-sidebar ~/.tmux/plugins/tmux-agent-sidebar/bin/tmux-agent-sidebar
```

Then toggle the sidebar off → on with prefix + e in a scratch window (no conf changed, so a binary copy is enough; versions match, so no wizard). Sidebar renders and lists panes. In that window: split a second pane and run `claude` in one pane, leave the other at the zsh prompt; get the pane ids with `tmux list-panes -F '#{pane_id} #{pane_current_command}'` — call the claude pane %A, the zsh pane %B below. Leaveovers: the two claude sessions you start, plus @pane_msg_* options and mailbox files that die with the panes when you close them.

Journey:

1. From any shell: `tmux-agent-sidebar msg send --to %A "please check the failing test"`. Prints `delivered`; the text plus a `[message from human ...]` header appear in claude's input box and submit.
2. Look at the sidebar: claude's row shows a ✉1 badge, and the chyron flashed "msg from human (...)".
3. Jump into claude's pane, then come back: the ✉ badge is gone.
4. Select claude's row and press `i`: the inbox popup lists "delivered · human: please check...". Press `d`: the row flips to a dimmed "seen". `Esc` closes.
5. From %B's zsh prompt: `tmux-agent-sidebar msg send --to %B "note to self"`. Prints `queued (hold: shell)` — a shell is in the foreground, so nothing was pasted.
6. Still in %B: `tmux-agent-sidebar msg list` (defaults to this pane). The "note to self" line shows state `queued`.
7. From %B: `tmux-agent-sidebar msg send --to %A --thread <id-from-step-6> "on it"`. Prints `delivered` into claude; `msg list` in %B now shows the "note to self" line as `replied`.
8. In %B run `claude`; once its composer is up, within a few seconds the sidebar's courier pastes "note to self" (+ header) into it and submits, and %B's row shows ✉1.
9. From any shell: `tmux-agent-sidebar msg pair %A %B` — both rows gain a muted ⇄ glyph. `tmux-agent-sidebar msg unpair %A` — both glyphs gone.

Report back: pass/fail per step; for a failure, the step number, what happened vs. expected, and a screenshot or the terminal output.

The step most likely to leak is 8 — it is the only place the new courier worker runs against the live server (pacing, glyph readiness, the unresolved freeze report); if tmux freezes, kill the sidebar and report, and the deployed binary can be reverted by rebuilding main and copying it over the same path.
