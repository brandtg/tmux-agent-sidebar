# Audit: Mobile Usability

**Date:** 2026-12-08  
**Audited commit:** `177a037` (`main`, v1.7.1)  
**Mode:** Read-only code audit (two parallel sweeps: narrow-width layout behavior; input/glyph/color compatibility) plus a live rendering rig (scoped, config-clean tmux server, seeded fake-agent panes, worktree release build). Every finding cites code at `HEAD`.  
**Scope:** "Mobile usability" = connecting to a tmux session through a phone SSH client (Termius, Blink, Termux, termius-style web clients, etc.): portrait ~40–70 cols, landscape ~90–120 cols, touchscreen input, on-screen keyboard, no reliable Shift/Ctrl/arrow key rows unless the client draws one.

---

## Summary & Triage Overview

The mobile *plumbing* is real and well-built: popup-vs-split thresholding, auto-hide on phone attach with layout replay, display-width-aware truncation with explicit priority budgets, and a touch-capable click map. The row renderer is the best-tested surface in the suite (snapshots at 28 cols — narrower than any phone).

The "janky" feeling comes from five things, in order of impact:

| Priority | Count | What's in it |
|---|---:|---|
| **P1 — High-Impact Mobile Jank** | **2** | Popup renders the desktop row layout verbatim at phone widths (no compact adaptation); one tap on an agent row selects AND immediately jumps out of the sidebar — a mistap ejects the user |
| **P2 — Ergonomics, Discoverability, Fidelity** | **5** | Zero on-screen key affordances with help gated behind `?` (Shift+/); Shift/BackTab/F2/Home/End-dependent bindings; icon set is a global desktop choice (nerd = guaranteed tofu on phones) with no per-client fallback; sidebar lacks bracketed paste so multi-line pastes silently lose newlines; mobile plumbing (popup launch, auto-hide e2e, phone-width popup render) has no pipeline test coverage |
| **P3 — Low, Polish, Edge Cases** | **5** | No TERM/16-color fallback; multi-client auto-hide flip-flop (documented); 5 Hz repaint cadence during animations over slow links; unhandled SIGINT may leave raw mode + alt screen on the client (needs smoke test); overview grid degrades to a single column below 40 cols |

---

## Status (updated 2026-12-11, branch `audit/mobile-usability`)

Four findings were implemented on this branch; the audit body below is left as written for future readers.

- **M-01 — done.** Popup mode now renders compact one-line rows by default. The density is a popup-local override (`AppState::popup_compact_override` / `effective_compact`), deliberately never touching the shared `@sidebar_compact` option, so a phone toggle neither broadcasts to desktop sidebars nor gets reverted by the option sync. Wheel-scroll granularity and remove-marker placement follow the same effective flag. Locked by a 54x18 phone-geometry snapshot (`snapshot_popup_mode_defaults_to_compact_rows`).
- **M-02 — done.** In popup mode the first tap on an agent row only selects it; tapping the already-selected row (or Enter) jumps. Desktop keeps the documented single-click jump.
- **M-03 — done.** The spawn modal gained a tappable `[ Spawn ]` / `[ Cancel ]` action row plus tappable field rows (tap = focus; on REPO/MODE/AGENT one tap also cycles the value forward); the remove-confirm option rows are tappable with exact `y`/`c`/`n` key parity; taps stand down while an operation is in flight. For the help affordance, the first pass put a `?` button on the toolbar; that was superseded by moving help into the repo-menu dropdown as an always-visible footer row with keyboard parity (`j`/`k` + Enter) and click-anywhere-to-close on the overlay ("move help to a repo-menu footer with mouse close"). M-04's letter aliases and a first-run hint strip remain open.
- **M-07 — done.** `tests/toggle_pipeline_tests.rs` drives a real scoped server through split open → phone-width `maintain-width` (hide + pre-sidebar layout replay + `@sidebar_auto_hidden` marker) → desktop-width restore (reopen + marker clear), and the popup frame is snapshot-locked at 54x18.

Everything else (M-04, M-05, M-06, M-08–M-12) remains open, per the Recommended Order below.

---

## Methodology

- **Code sweeps:** one pass over narrow-width layout behavior (`toggle.rs` popup/auto-hide, `ui/panes/row*` truncation budgets, `overview.rs` grid math, `switch.rs`, `layouts.rs` replay, resize handling), one pass over the input model (`app/input.rs` and every modal handler), glyph inventory (`icons.rs` + all hardcoded Unicode), color theme (`colors.rs`), and tmux options the plugin sets.
- **Live rig:** scoped server (`tmux -f /dev/null`, private socket under `/tmp/opencode`), seeded with five fake-agent panes across two repos (`exec -a <agent> sleep 3600` keeps the liveness sweeps from wiping the seeded `@pane_*` state), with the repo's own `maintain-width` and toggle hooks registered. Captured the split-pane sidebar at its default width. The phone popup flow was verified by code path (`popup_command`, `toggle.rs:1430-1463`), not captured live.

---

## What's Already Mobile-Aware (credit where due)

- **Popup threshold:** windows narrower than `@sidebar_popup_max_width` (default 100) open the sidebar as a tmux popup instead of a split pane; the decision uses both window width and the pressing client's width (`src/cli/toggle.rs:118-119`, `should_use_popup_for_client` at `:1387-1403`; keybinding forwards `#{client_width}` per `agent-sidebar.conf:261`).
- **Auto-hide / auto-restore:** a phone attaching, switching windows, or resizing below the threshold closes the split sidebar and replays the saved layout so real panes keep the viewport; a wide client driving the window reopens it (`cmd_maintain_width` at `src/cli/toggle.rs:819-952`, hooks at `agent-sidebar.conf:412-415`). Per-window marking (`@sidebar_auto_hidden`), idempotent, manual closes never undone.
- **Toggle-all stays uniform** by forcing splits even on narrow windows (`--force-split`, `src/cli/toggle.rs:13-14,118`).
- **Truncation is display-width aware everywhere** with explicit priority budgets: status icon and attention color survive longest, title sacrifices first (`src/ui/panes/row/status.rs:47-63`), compact rows drop badges → subagent counts → branch in that order (`row.rs:205-242`), ports yield with a 2-col gap (`row.rs:267`), nothing clips mid-glyph (`src/ui/text.rs:96-116`).
- **Popup-mode awareness exists** (forced sidebar focus, TODO baseline shrinks 10→6 rows: `src/app/setup.rs:18-20`, `src/ui/panes/todo.rs:17-19,227-231`) — but see M-01: the row layout itself does not change.
- **Overview grid degrades gracefully:** `MIN_CELL_WIDTH = 40` → single column below 40 cols; hint tails drop by budget (`src/cli/overview.rs:97-100,1559-1566,1697-1735`).
- **Switcher hints degrade by width** with five variants chosen to fit; the old `chars.len()` display-width bug (audit B-60) is fixed (`src/cli/switch.rs:884-899,920-980`).
- **Touch works:** the app enables SGR mouse capture itself (`src/main.rs:77`), so taps reach it regardless of tmux's `mouse` option; wheel/trackpad scroll, tappable group headers, `+`/`×` buttons, checkbox toggles, chyron clicks, and outside-click-to-close popups are all wired (`src/state/layout.rs:656-1074`).
- **Conservative terminal surface:** no terminal queries (no DSR/kitty probing — nothing that can hang a client), no graphics protocols, alt-screen only (`src/main.rs:76-95`).
- **`ascii` icon preset exists** (`src/ui/icons.rs:46-54`) — see M-05 for why it doesn't help by default.

---

## Findings

### M-01 · P1 · The popup renders the desktop layout verbatim at phone widths

`popup_command` is `display-popup -E -w 90% -h 90%` — fixed percentages, identical rendering inside (`src/cli/toggle.rs:1430-1463`). A 60-col portrait client gets a ~54-col popup drawing the same rows, chyron, previews, and headers the desktop split pane draws. The only popup-specific adaptations are focus semantics and the TODO baseline (`src/app/setup.rs:18-20`); there is no popup-only compact row set — compact mode is the manual `c` toggle or `@sidebar_default_compact_view` (`src/ui/panes/row.rs:111-119`).

Compounding this, the **fresh-install default `@sidebar_width` is `15%`** (`src/cli/toggle.rs:1123`, `agent-sidebar.conf:212`): on a 120-col desktop window that is an 18-col split pane. Rig capture at that width (Appendix):

```
☰             ⓘ ▾
▾ tmux-agent-sid…+
  ◐ Refactor the …
    main
    Auth refactor
  ● Investigate t…
    main
    Flaky tests
┃ ○ Summarize the…
┃   main
    Waiting for p…
```

Titles, session titles, and branch names are all reduced to ~10 visible characters; the chyron reads `Waiting for p…`. Three-line rows (status / branch / title) spend ~20 of the ~28 available columns on structure. On the phone side the popup is wider (54 cols), but the same layout means previews wrap to ~2 lines of ~50 chars and every row is still three lines tall — vertical space on a 18–20-row portrait client is the scarce resource, and nothing adapts to that.

**Suggested direction:** in popup mode (or below some width), default to compact rows and/or `@sidebar_preview_lines 1`; consider deriving popup size from the threshold instead of fixed 90%. The building blocks (`c` toggle, compact renderer, preview clamp) all exist — this is a policy change, not new rendering.

### M-02 · P1 · One tap jumps out of the sidebar

A single click on an agent row selects **and immediately jumps** to the pane (`handle_mouse_click` → `activate_selected_pane`, `src/state/layout.rs:1059-1072` → `src/state/focus.rs:235-282`). There is no select-then-confirm step. On a desktop this is a deliberate mouse gesture; on a phone it is a mistap away from being ejected from the sidebar mid-scan — and the docs advertise it as the convention ("Agent rows — click to select and jump to the pane", `website/src/content/docs/reference/keybindings.md:306`). The switcher has the same one-click-jump behavior (`src/cli/switch.rs:794-818`).

**Suggested direction:** first tap selects, second tap (or tap on the already-selected row) jumps — at minimum in popup mode, where the sidebar is the whole viewport and re-entry costs a key press.

### M-03 · P2 · No on-screen affordances; help is gated behind Shift+/

The main sidebar screen shows **no key hints at all** — the header is just `☰`, search, and the menu button (`src/ui/panes/chyron.rs:133-158,209-217`). The TODO panel explicitly renders none ("`?` documents the flow", `src/ui/panes/todo.rs:508`). The spawn modal shows field labels but no key legend (`src/ui/panes.rs:158-359`), and its confirm/cancel is keyboard-only: `Enter`/`Esc`, with outside-click closing but no clickable buttons (`src/app/input.rs:64-99`). The remove-confirm dialog does self-document (`[y]/[c]/[n]` text, `src/ui/panes.rs:443-475`) but its letters are not clickable either.

The single help surface — the full key reference overlay — opens only via `?`, which is Shift+/ (`src/app/input.rs:358-360`): on a phone keyboard without a visible Shift row, the help is unreachable until the user reads the docs. A first-time mobile user sees a list and no way to discover `j`/`k`, `a`, `/`, or `o`.

**Suggested direction:** a one-line hint strip or first-run notice in popup mode; make remove-confirm and spawn-modal actions clickable (the click-target machinery already exists — `src/ui/panes/click_targets.rs`); consider a visible help affordance in the header (`?` is already the documented glyph).

### M-04 · P2 · Bindings that assume a desktop keyboard

The daily loop (`j`/`k`, `Enter`, `q`, `/`, `a`, single-letter toggles) is phone-friendly — every binding is single-key or Ctrl+key, nothing needs Alt. But these are not:

- **Shift chords:** `?` (help), `G`/`Z`/`T`/`D`/`H`, `]`/`[` (Shift+; on US layout) — `src/app/input.rs:225-265,347-360`.
- **`BackTab`** (Shift+Tab): the only reverse-field movement in the spawn modal and switcher (`src/app/input.rs:85-86`, `src/cli/switch.rs:695-784`).
- **`F2`**: TODO edit alias (`src/app/input.rs:483`) — no F-row on phones, though `e` exists as the friendly alias.
- **`Home`/`End`, `PageUp`/`PageDown`**: text entry and list paging (`src/app/input.rs:296-297,379-436`) — absent from most phone keyboards unless the client draws a key row. Arrows + Backspace cover the text basics.
- **Spawn modal REPO field cycles only via `←`/`→`** (`src/state/popup.rs:708-710,733+`) — no letter aliases, no tappable cycle, and the field is inert to clicks.

**Suggested direction:** letter aliases for the highest-value Shift chords (at minimum `?`); tappable or letter-cycled REPO/MODE/AGENT fields in the spawn modal.

### M-05 · P2 · Icon set is a global desktop choice; no per-client fallback

Three icon surfaces: status icons (`src/ui/icons.rs:17-29`), agent glyphs, and a dozen hardcoded decorative glyphs (`⎇` worktree mark `src/group.rs:9`, `◼◻` task progress `src/ui/panes/row/body.rs:25-27`, `↻` resume `src/ui/panes/todo.rs:486-492`, `ⓘ`/`☰` header buttons, `▸▾` fold markers, `┃` selection gutter).

- The **default** status set is common Unicode (`● ◎ ◐ ○ ✕ · ✓`) — mostly safe on phones.
- The **`nerd` preset** is Font Awesome private-use codepoints (`\u{f111}` etc., `src/ui/icons.rs:34-45`) — guaranteed tofu on any phone without a Nerd Font, and the choice is set server-side (`@sidebar_icon_set`), shared by every client. Note the conf comment claims nerd is the default; the code default is the Unicode set (`icons.rs:17-29` — preset() returns None when unset).
- The **`ascii` preset** (`* + ~ - x . *`, `icons.rs:46-54`) is the safe mobile path but must be configured by the desktop user; there is no per-client override because tmux options are server-global.
- The decorative glyphs have no fallback mechanism at all.

**Suggested direction:** document the `ascii` preset as the mobile-friendly setting; consider auditing the medium-risk codepoints (`⎇` U+23C7, `◼◻` U+25FC/FB, `↻` U+21BB) for ASCII fallbacks in a narrow/ascii mode.

### M-06 · P2 · No bracketed paste outside the overview — multi-line pastes lose newlines

Only the overview grid enables bracketed paste (`src/cli/overview.rs:647-652`, with paste-Enter burst debounce at `:167-217`). The sidebar, switcher, search, and TODO inputs run plain raw mode: a pasted newline arrives as `0x0A`, which parses as `Char('j')`+CONTROL and is dropped by the `!ctrl` guards (`src/app/input.rs:450-453` is explicit about this). Multi-line paste into TODO add/edit or search silently concatenates lines; single-line paste types fine. Phone users paste prompts and commands from the on-screen clipboard constantly.

**Suggested direction:** enable `EnableBracketedPaste` in the main TUI session (as the overview already does) and treat a bracketed multi-line block in the search/TODO inputs as one paste (join or take first line — whatever matches the field's semantics).

### M-07 · P2 · Mobile plumbing has no end-to-end test coverage

Row-level narrow rendering is the best-covered surface in the suite (snapshot suite renders almost exclusively at 28/34/40 cols — `tests/ui_snapshot.rs`, row unit tests at 30/40 cols in `src/ui/panes/row.rs:717-763,799-835`). But the *mobile flow itself* is verified only at the predicate level:

- `should_auto_hide` / `should_hide_for_narrow_client` / `should_restore_sidebar` are pure-unit tested (`src/cli/toggle.rs:2157-2252`), but no test drives a real sub-100-col window through attach → auto-hide → popup.
- The pipeline tests are wide-only by construction: `tests/toggle_pipeline_tests.rs:7-9,30-31,57-60` spawns a 160x40 window and explicitly does not cover popups ("no non-interactive invocation from a test").
- No test renders the popup TUI at phone widths, `grid_dims` below 40 cols, or the switcher popup at its real 32–40-col default (`@sidebar_switch_width` 80% of a 40-col client).

**Suggested direction:** a pipeline test that resizes a window below the threshold with a split sidebar open and asserts the auto-hide + saved-layout replay; a TestBackend snapshot of the popup-mode frame at 54x18 (the real phone geometry) to lock the M-01 layout behavior.

### M-08 · P3 · No TERM detection or limited-color fallback

Every theme color is `Color::Indexed` 256 (`src/ui/colors.rs:78-132`); truecolor only via user `@sidebar_color_*` overrides (`:366-383`). ratatui emits SGR unconditionally; there is no `TERM` check, no dumb/16-color degradation path. Most phone clients negotiate `xterm-256color` through tmux, so this is fine in practice — a genuinely 16-color terminal gets whatever it improvises, with no mitigation in code.

### M-09 · P3 · Multi-client auto-hide can flip-flop (documented)

Hide/restore decisions use only the firing client's width (`src/cli/toggle.rs:985-1023,1040-1060`). With a desktop and a phone attached to the same window: a desktop `after-select-window` reopens the split on a marked window even while the phone is attached, and the next phone-driven event re-hides it. Last-driver-wins — oscillation, not corruption. The behavior is deliberate and documented (`src/cli/toggle.rs:776-818`, `agent-sidebar.conf:378-394`). Worth knowing when a phone+desktop co-attach session feels unstable.

### M-10 · P3 · 5 Hz repaint cadence during animations

While any agent animates (running/done pulses, chyron, working modal), the loop repaints at 5 Hz (`src/app.rs:131-132,245-270,304-322`); a static frame idles at the 1 s refresh cadence. Over a slow mobile SSH link that is a continuous stream of small redraws. Ratatui's diffing keeps frames small, but a phone on cellular pays per-frame round trips.

**Suggested direction:** consider halving the animation cadence, or gating pulses on viewport width — low priority, measure first.

### M-11 · P3 · Unhandled SIGINT may leave the client in a broken terminal state

There is no Ctrl-C arm (every `c` binding is `!ctrl`-guarded, `src/app/input.rs:332`) and no SIGINT handler — only SIGUSR1 is wired (`src/main.rs:113-118,132-134`). crossterm raw mode leaves ISIG enabled, so Ctrl-C raises SIGINT whose default disposition kills the process **without running `TuiSession::drop`** (the symmetric teardown at `src/main.rs:19-39`) — potentially leaving raw mode + alternate screen on the client. Ctrl-C is the natural panic exit on a phone where `q` may be undiscovered. *Inferred from code; needs a smoke test on a real client before fixing.*

**Suggested direction:** smoke-test Ctrl-C on Termius/Blink; if confirmed, either handle SIGINT with the same teardown path or document `q` as the only exit.

### M-12 · P3 · Overview grid on short landscape clients

`grid_dims` prioritizes height over width: columns grow while `rows*8 > height`, so cells can end thinner than `MIN_CELL_WIDTH = 40` on short windows (`src/cli/overview.rs:1555-1566` — the comment acknowledges "cells just get small"). Below 40 cols the grid is a single column of full-width cells. Graceful degradation, no overflow; noted because landscape-phone users will land here often.

---

## Evidence Appendix

Rig: scoped config-clean server (`tmux -f /dev/null`), 120x30 window, two repos seeded with five fake-agent panes (waiting/running/idle/error/background), repo's own `maintain-width` + toggle hooks. Split sidebar at the fresh-install default width (15% of 120 = 18 cols):

```
☰             ⓘ ▾
▾ tmux-agent-sid…+
  ◐ Refactor the …
    main
    Auth refactor
  ● Investigate t…
    main
    Flaky tests
┃ ○ Summarize the…
┃   main
    Waiting for p…

▾ tzcalc         +
  ✕ Fix the timez…
    brandtg/polis…
    DST bug
  ◎ Run the full …
    brandtg/polis…
    Benchmarks
```

Observations: header shows no key affordances (M-03); every text field truncates to ~10 chars (M-01); the chyron `Waiting for p…` loses its payload (M-01); group/branch names truncate mid-word with ellipsis (correct behavior, but the budget is too small to be useful).

---

## Recommended Order

1. **M-01** — popup-mode compact rows (policy on top of existing renderers; biggest perceived-quality win per line changed).
2. **M-02** — two-tap jump in popup mode (touch safety).
3. **M-03** — clickable modal actions + a hint affordance (discoverability).
4. **M-07** — lock the above with a phone-geometry pipeline test + popup snapshot.
5. **M-04/M-05/M-06** — letter aliases, ascii-preset docs, bracketed paste.
6. **M-11** — smoke test, then SIGINT teardown if confirmed.
7. **M-08/M-09/M-10/M-12** — document or defer; measure before optimizing.