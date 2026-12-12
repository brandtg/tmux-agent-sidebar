# Inter-agent messaging: delivery spike

- Date: 2026-12-12
- Status: complete — all probes executed, go/no-go resolved (GO).
- Ground truth: ea56357 (docs/agent-messaging). Companion to docs/agent-messaging-exploration.md.
- Method: a scoped tmux server (`-f /dev/null`, throwaway `TMUX_TMPDIR`, killed after the run — the hook_pipeline_tests fixture pattern), one window per harness, driven by an agent (this session) through the same primitives the courier would use: `set-buffer` + `paste-buffer -p -d` + `send-keys Enter`. Prompts were single-command scale; scratch dir /tmp/opencode/msgspike/work; server torn down and verified gone after the run.

## TL;DR

Every risky unknown resolved in favor of the design. Idle→idle delivery works on all four installed harnesses with the existing bracketed-paste primitive. Mid-turn input queues reliably on all four — the "hold until idle" fallback is a nice-to-have, not a correctness requirement. The one real hazard was proven real: injecting while a permission dialog is up does not inject text — the Enter approves the dialog. The hold rule is mandatory and detectable with signals the sidebar already computes. And an unplanned finding: told to reply via a nonexistent `msg send` subcommand, three of four harnesses immediately tried to run it — the reply CLI is a safety feature, not just ergonomics.

## Probe matrix

Installed: claude 2.1.346, opencode 2.5.0, hermes 0.23.6, agy 1.5.19. Codex: not installed — untested, marked N/A below.

| Probe | claude | opencode | hermes | agy |
| --- | --- | --- | --- | --- |
| Boot dialog | folder trust (aria + enter) | none | none | folder trust |
| Idle composer signature | `❯ ` glyph | bordered box, `╹` cursor, placeholder text | `❯ ` glyph | `> ` glyph |
| P1 idle→idle, 3-line paste | one composer block; one Enter submits once | collapses to "[Pasted ~3 lines]" placeholder; full text delivered on submit | one composer block | one composer block |
| P2 mid-turn queue | queued (composer cleared); delivered at turn end; agent held the pending instruction and ran it after the sleep | queued; processed as the next turn segment ("P2-QUEUED-OC" replied) | queued; processed after turn end ("P2-QUEUED-HM") | accepted during a "Loading…" state; processed ("P2-QUEUED-AG") |
| P3 paste vs permission dialog | N/A — config default is `auto` mode, no dialog appears (trust dialog is the boot-time case) | N/A — no dialog observed | N/A — terminal tool auto-approved | CONFIRMED DANGER: see below |
| Reply attempt from provenance header | ran `tmux-agent-sidebar msg send --to %0 …` → failed "unknown subcommand 'msg'" | improvised raw `tmux send-keys` to pane %0 — a zsh prompt; "P1-ACK-OC: command not found" | interrupted before attempting (local model was slow) | ran `msg send` → failed; retried with `which`; gave up and printed the ack |
| Interrupt semantics | C-c interrupts the turn | C-c exits the whole TUI (pane drops to shell; resume hint printed) | C-c interrupts cleanly, stays in TUI | esc cancels |

## The P3 receipt (why the hold rule is non-negotiable)

agy, default (prompting) mode, permission dialog up ("Run this command? > 1. Yes, run command …"). The courier sequence — paste text, then Enter — produced:

- the pasted text was swallowed: modal dialogs do not feed the composer, so nothing malicious was even delivered;
- the Enter approved the default dialog option. The command ran.

A naive courier does not need hostile text to cause harm; its Enter alone answers the human's approval dialog. Conversely this also shows why hold-on-waiting is cheap to get right: the sidebar already classifies permission-class wait reasons (src/cli/hook/handlers/status_priority.rs:17-36) and maintains agy waiting via the capture-scan worker (src/app/workers.rs:312-560) when hooks are silent.

Corollary (TOCTOU): the dialog can appear between the courier's readiness check and its Enter. Delivery should re-verify waiting-state immediately before the Enter — or treat the capture-pane frame as the last gate — because the cost of losing the race is an approved dialog, demonstrated above.

## Answered open questions (exploration doc §Open questions)

1. Mid-turn stdin: queues reliably on all four tested harnesses. Claude even preserves ordering and acts on the queued message autonomously post-turn. Codex untested (not installed). "Hold until idle" remains a policy choice, not a correctness requirement.
2. Paste-while-waiting: proven dangerous (agy Enter-approves). Both boot trust dialogs (claude, agy) likewise swallow paste and capture Enter/keys. Hold rule mandatory. Detection signals exist for every harness today.
3. Readiness detection: glyph fast path generalizes — claude and hermes use `❯ `, agy uses `> `. OpenCode needs the stable-frame path plus its box signature. `prompt_refused` (src/worktree/env.rs) should gain the agy trust-dialog pattern ("Do you trust the contents of this project?"); claude's is already covered.

## Unplanned receipts

- The reply path wants to exist. Given a provenance header naming `tmux-agent-sidebar msg send`, three of four harnesses attempted it within one turn (claude, agy ran it; opencode, finding no subcommand, improvised `tmux send-keys` into a shell pane and executed "P1-ACK-OC" as a zsh command). Two implications: the `msg send` subcommand must ship with the courier — without it, agents hallucinate delivery mechanisms that type into shells; and the shell-gate rule (never deliver while foreground is a shell) protects against exactly this class of stray send, from both sides.
- Provenance headers are honored cross-harness. Claude, opencode and agy parsed the header, extracted the reply instruction, and acted on it — no harness-specific prompt engineering.
- Live pipeline observation: the hook pipeline tracked the claude pane on the scoped server throughout (@pane_status=idle, @pane_attention=done after the turn, @pane_agent=claude, @pane_session_id bound, @pane_permission_mode=auto) — the observability half of the courier already works end-to-end in a real cross-harness drive.
- opencode auto-titled its session from the delivered message; the sidebar's session-title poll picks such titles up with no new wiring.

## Caveats

- One machine, one user config. All harnesses ran with this user's defaults (claude and agy in auto-approve modes, hermes terminal auto-approved, local GLM models for opencode/hermes/agy). A harness configured for manual approvals everywhere would surface more dialogs — which is exactly the case the hold rule covers.
- Prompt scale was single-command; long multi-turn sessions, compaction mid-delivery, and concurrent human typing were not probed.
- Codex absent: its app-server steer path (turn/steer) may make it the best citizen of the four; needs a follow-up probe if codex gets installed.

## Verdict

GO. Spike 1 of the phasing in docs/agent-messaging-exploration.md is done; Step 2 (the courier: `msg send` CLI + mailbox files + delivery ladder with the shell and permission gates) is unblocked. The two hardening items the spike adds to Step 2: re-verify waiting-state immediately before the Enter (TOCTOU), and ship `msg send` in the same change as delivery — agents will reach for it the moment a provenance header names it.
