# Follow-up Note: Per-Instance Redundant Polling — Sharing Candidates

**Date:** 2026-12-12
**Context:** the CIFS freeze fix landed on `fix/cifs-git-probe-freeze` (`6b893c2`): non-repo paths no longer get the `git status`/`rev-list` probe storm, no-git-info paths re-probe on a 60s negative TTL, a resolve that hits the git subprocess deadline backs its path off for 30s, and the render thread stopped touching the pane cwd every tick (chdir skip, throttled checklist discovery, cached-path `.git` walk skip).
**Status:** Candidate 1 (the shared stamped store) is implemented on `fix/cifs-git-probe-freeze` — `src/git_info_store.rs` plus the git-info worker's adopt/persist hooks. The remaining candidates are fallbacks only; the other pollers (ps/lsof, SQLite titles, version fetch) still run per instance and revisit on the triggers below.

---

## Observation

Every sidebar instance independently polls the whole server's pane set, even though all instances see the same pane set (`list-panes -a`):

- **git-info resolver worker** (`git_info_poll_loop`, `src/app/workers.rs`): per distinct pane cwd, a `rev-parse` per TTL (plus `status`/`rev-list` for real repos). Anchors come from `grouping_anchors` (`src/app.rs`): every pane of every session, not just the instance's own window.
- **port-scan worker** (`port_scan_loop`): full-system `ps` plus per-pane `lsof`, every 10s, per instance.
- **session-name worker** (`session_poll_loop`): SQLite probes over `~/.claude`, `~/.hermes`, `~/.gemini`, and the OpenCode db, every 10s, per instance.
- **version check**: a GitHub fetch at startup, per instance.

The redundancy multiplies by instance count: on a machine with 10 sidebars and ~5-8 distinct pane paths, each path is probed ~10x per TTL cycle machine-wide. The git probes were the visible symptom of this pattern (git is the expensive spawn on a slow mount), not a special case — the same per-instance duplication applies to `ps`/`lsof`, the SQLite scans, and the version fetch.

## Why the design is this way (not an oversight)

- Each sidebar renders the whole server, and repo grouping / worktree splitting needs the repo root of every pane: `grouping_anchors` feeds the resolver from `repo_groups` + `other_windows`, both built from the full `list-panes -a` parse. A per-window probe set would render every other window's rows grouped by raw cwd basename with no branch/dirty labels.
- Instances are standalone processes with no leader election or shared derived-data store. tmux options are the coordination bus, but they carry user settings (`@sidebar_*` globals: filters, folds, cursor) and hook-driven per-pane state (`@pane_*`) — derived data like `git_info_cache` is deliberately local and never persisted.
- The duplication is uniform: every instance runs the same worker set. Deduplicating it is a change to instance topology, not to one worker.

## Why not fix it now

- On healthy local disks the probes cost single-digit ms each — redundant but cheap, and each worker is already coalesced (one request in flight per worker, TTL-gated).
- The pathological corner — a path that can never succeed, probed every 10s forever by every instance, plus render-thread blocking on the same mount (the 2026-12-12 freeze) — is fixed at the source by `6b893c2`. What remains is bounded, graceful redundancy.
- Prior-art caution: `docs/analysis-open-weights-failure-modes-2026-11-28.md` documents how bolted-on coordination machinery (elections, sidecar state machines) creates secondary race windows and fix-PR sagas. Its guidance — question ownership and simplify before adding machinery — argues against sharing until the cost is real.

## Candidate designs, if the triggers below fire

This is one machine and one tmux server — no election and no daemon are needed. The shape to build is a shared, stamped git-info store:

1. **Shared git-info store in the runtime/state folder.** Each sidebar instance writes the entries it resolves (path → stamped `PaneGitInfo`) into a shared file and reads the other instances' entries before probing: a fresh entry from any process suppresses a local probe. No locks, no election, no daemon — writes are atomic (temp + rename, the TODO panel's pattern), entries carry their resolution timestamp, and a reader trusts any entry younger than its TTL. Two processes racing on the same path is idempotent (both resolve the same data) and eventually consistent (a whole-file rewrite race loses an update, which only re-stamps an entry older — it re-probes on the next cycle). Worst case is today's duplicate probe; expected case drops to ~1 probe per path per cycle machine-wide instead of per instance. The precedent shape exists: the hook-side worktree probe cache (`src/cli/hook/context/location.rs`, audit 2026-11-16 #5) is an on-disk, stamped, TTL-gated cross-process cache. Runtime dir fits the ephemeral data (that cache lives there; the TODO file uses the state dir). Note: instances are per-window sidebars that each see the whole server (`list-panes -a`), so "one writer per session" is not a topology that exists — the design works per instance regardless.
2. **Optional refinement: `flock` around the probe + write.** A non-blocking try-lock (`paths::lock_exclusive`, fail-open by convention) on a stale path would suppress duplicate probes during races. Correctness does not require it (design 1 is already idempotent/eventually consistent); add it only if duplicate probes become a measurable cost.
3. **Leader-probed, tmux as the bus.** Publish per-pane git info into `@pane_git_*` options, read through the existing `list-panes` parse. Heavier than it looks: every publish is a server round-trip (the hook path batches writes for a reason), and the election/failover questions design 1 answers for free. Kept only as a fallback if the file-based store proves wrong.
4. **Standalone polling daemon.** Cleanest dedup (one poller for the whole machine), but it introduces a lifecycle question the codebase has deliberately avoided so far: the sidebar's lifecycle is owned by the tmux entry script (toggle opens/closes panes), and a daemon needs its own start/stop/crash story.
5. **Do nothing.** The current per-instance polling is bounded and degrades gracefully; `6b893c2` removed the failure mode that made the duplication dangerous.

## Revisit triggers

- The redundant load becomes measurable: substantially more sidebars per machine, heavier per-path probes, or slow local disks.
- A freeze/stall of the same family reappears despite `6b893c2` (re-check the negative TTL and backoff behavior first — the fix's knobs are `GIT_INFO_NEGATIVE_TTL` and `GIT_INFO_TIMEOUT_BACKOFF` in `src/app/workers.rs`).
- The per-pane probe surface grows beyond today's set (git info, ps/lsof, SQLite titles).
