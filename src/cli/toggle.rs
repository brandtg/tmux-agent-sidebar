use std::collections::{HashMap, HashSet};

use crate::tmux;

pub(crate) fn cmd_toggle(args: &[String]) -> i32 {
    let mut create_only = false;
    let mut force_split = false;
    let mut positional = Vec::new();

    for arg in args {
        if arg == "--create-only" {
            create_only = true;
        } else if arg == "--force-split" {
            force_split = true;
        } else {
            positional.push(arg.as_str());
        }
    }

    let window_id = match positional.first() {
        Some(id) => *id,
        None => return 0,
    };
    let pane_path = positional.get(1).copied().unwrap_or("~");
    // Optional third argument: the width of the client that pressed the
    // key (`#{client_width}`, forwarded by the keybinding). The keybinding
    // context always has a client, so this is present for every real
    // toggle press and absent for `--create-only` hook callers.
    let client_width = positional.get(2).and_then(|s| s.trim().parse::<u32>().ok());

    run_toggle(
        window_id,
        pane_path,
        client_width,
        create_only,
        force_split,
        None,
    )
}

/// The toggle-all open sweep's hoisted state (audit 2026-11-25 M-cli-2):
/// the `@sidebar_mode` read ran once for the whole sweep, and the
/// has-sidebar check comes from the sweep's own server-wide listing —
/// per window the sweep used to pay a mode read plus a `list-panes`
/// probe.
struct SweepContext<'a> {
    mode: &'a str,
    windows_with_sidebars: &'a HashSet<String>,
}

/// One window's toggle body, shared by the manual `toggle` command and
/// the toggle-all open sweep (which passes a [`SweepContext`]).
fn run_toggle(
    window_id: &str,
    pane_path: &str,
    client_width: Option<u32>,
    create_only: bool,
    mut force_split: bool,
    sweep: Option<&SweepContext<'_>>,
) -> i32 {
    // One window-targeted probe replaces six serial `display-message`
    // spawns (audit 2026-11-16 J2): the jump path lands here right
    // after `select_pane`, and each probe was its own tmux client
    // round trip on the caller's thread.
    let probe = tmux::display_message(
        window_id,
        "#{window_width}|#{@sidebar_width}|#{@sidebar_width_max}|#{@sidebar_position}|#{@sidebar_popup_max_width}|#{@sidebar_auto_create}",
    );
    let mut settings = probe.splitn(6, '|');
    let window_width: u32 = settings.next().unwrap_or("").parse().unwrap_or(0);
    let width_setting = settings.next().unwrap_or("").to_string();
    let width_max = settings.next().unwrap_or("").to_string();
    let sidebar_position = SidebarPosition::from_setting(settings.next().unwrap_or(""));
    let popup_max_width = settings.next().unwrap_or("").to_string();
    let auto_create = settings.next().unwrap_or("").to_string();

    let sidebar_width =
        sidebar_width_cells_with(window_id, &width_setting, &width_max, window_width);

    // Mobile viewport: windows narrower than `@sidebar_popup_max_width`
    // open as a tmux popup instead of a split pane. Auto-create stays a
    // no-op here — an unprompted popup on every new window would be
    // hostile. `toggle-all` passes `--force-split` so the global sweep
    // still creates split panes on narrow windows: it is an explicit
    // "same state everywhere" action, and a silently skipped window is
    // exactly the inconsistency the sweep exists to prevent (a window
    // sized down by a small client at sweep time would otherwise stay
    // sidebar-less after growing back). Popups never touch pane layout,
    // which also keeps the layout-recalculation path (implicated in
    // tmux's evbuffer-underflow SIGSEGV during heavy pane output) out of
    // the mobile flow entirely. Resolved before the existing-sidebar
    // check because the toggle-off path needs it too: on a narrow
    // viewport the popup replaces a desktop split pane in the same
    // keystroke.

    // Auto-create decision: `--create-only` runs from the new-window
    // hook and from the toggle-all sweep. A recorded mode
    // (`@sidebar_mode`, written globally by toggle-all) outranks
    // `@sidebar_auto_create`, so prefix+E means "sidebars always
    // on/off everywhere" — including windows created after the sweep,
    // not just the ones that existed at press time. Explicit
    // per-window `toggle` presses (no `--create-only`) never consult
    // the mode.
    if create_only {
        let mode = match sweep {
            Some(ctx) => ctx.mode.to_string(),
            None => read_global_option(tmux::SIDEBAR_MODE),
        };
        let decision = auto_create_decision(&mode, &auto_create);
        if create_only_skips(&decision, force_split) {
            return 0;
        }
        if let AutoCreateDecision::ForceSplit = decision {
            force_split = true;
        }
    }

    let use_popup =
        !force_split && should_use_popup_for_client(&popup_max_width, window_width, client_width);

    // Check for existing sidebar
    let existing_sidebar = match sweep {
        // The sweep's listing already knows which windows carry a
        // sidebar, and `--create-only` never closes one — only the
        // existence matters on this path. The set can be stale against
        // concurrent activity; the end-of-sweep dedupe heals any second
        // sidebar a race slips past it.
        Some(ctx) => ctx
            .windows_with_sidebars
            .contains(window_id)
            .then(String::new),
        None => find_window_sidebar(window_id),
    };

    if let Some(sidebar_pane) = existing_sidebar {
        if create_only {
            return 0;
        }
        close_sidebar(&sidebar_pane, window_id);
        // A narrow viewport: mobile usually attaches to a session the
        // desktop already set up, so the first toggle press in a narrow
        // viewport lands on a live split-pane sidebar. Reopen it as the
        // popup right away instead of demanding a second press.
        if use_popup {
            record_last_window_width(window_id, window_width);
            return open_popup(window_id, pane_path);
        }
        return 0;
    }

    if use_popup {
        if create_only {
            return 0;
        }
        record_last_window_width(window_id, window_width);
        return open_popup(window_id, pane_path);
    }

    open_split_sidebar(
        window_id,
        pane_path,
        sidebar_position,
        &sidebar_width,
        window_width,
        // The sweep defers its dedupe to the single end-of-sweep scan
        // (audit 2026-11-25 M-cli-2); every other caller keeps the
        // inline collapse that guards concurrent creates.
        sweep.is_none(),
    )
}

/// Create a window's split-pane sidebar: the shared open path for the
/// `toggle` command and the `maintain-width` restore. Resolves the
/// target pane from the current geometry, snapshots the pre-sidebar
/// layout (the legacy close-path fallback on windows whose live layout
/// cannot be rebuilt), records the width before the split (so the
/// maintain-width hook the split fires sees last == current and cannot
/// insta-hide the pane just created), role-tags and dedupes the new
/// pane, and puts focus back.
fn open_split_sidebar(
    window_id: &str,
    pane_path: &str,
    sidebar_position: SidebarPosition,
    sidebar_width: &str,
    window_width: u32,
    dedupe_duplicates: bool,
) -> i32 {
    let pane_geometry_output = tmux::run_tmux(&[
        "list-panes",
        "-t",
        window_id,
        "-F",
        "#{pane_left} #{pane_width} #{pane_id}",
    ])
    .unwrap_or_default();

    let target_pane = target_pane_for_position(&pane_geometry_output, sidebar_position)
        .unwrap_or_else(|| window_id.to_string());
    let split_flags = split_window_flags(sidebar_position);

    // Remember active pane
    let active_pane = tmux::display_message(window_id, "#{pane_id}");

    // The pre-split writes — auto-hide marker clear, width recording,
    // layout snapshot — chain into one tmux client process (audit
    // 2026-11-25 M-cli-2). See `chain_pre_split_writes` for why all
    // three must precede the split.
    let layout = tmux::display_message(window_id, "#{window_layout}");
    chain_pre_split_writes(window_id, window_width, &layout);

    // Find our own binary path
    let self_bin = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(|s| s.to_string()))
        .unwrap_or_else(|| "tmux-agent-sidebar".to_string());

    // Create sidebar pane
    let sidebar_pane = tmux::run_tmux(&[
        "split-window",
        split_flags,
        "-l",
        sidebar_width,
        "-t",
        &target_pane,
        "-c",
        pane_path,
        "-P",
        "-F",
        "#{pane_id}",
        // A lone trailing positional is the shell-command: tmux runs it
        // via `sh -c`, so the path needs quoting (a path with a space or
        // a metacharacter would fail — or run — as shell syntax; audit
        // 2026-11-19 C1). Verified on tmux 3.8.
        &crate::cli::setup::shell_quote(&self_bin),
    ])
    .map(|s| s.trim().to_string())
    .unwrap_or_default();

    if !sidebar_pane.is_empty() {
        // Role tag and focus restore chain into one tmux client process
        // (the `select_pane` pattern — audit 2026-11-25 M-cli-2). The
        // `@pane_role` tag only lands after `split-window` returns, so
        // two concurrent creates (e.g. double-pressed keys, stacked
        // hooks) can both pass the existing-sidebar check above and
        // split; collapse any duplicate to the first-listed pane unless
        // the caller defers to a sweep's own end-of-run dedupe.
        let mut argv: Vec<&str> = vec![
            "set",
            "-t",
            &sidebar_pane,
            "-p",
            "--",
            tmux::PANE_ROLE,
            "sidebar",
            ";",
        ];
        if !active_pane.is_empty() {
            argv.extend(["select-pane", "-t", &active_pane]);
        } else {
            argv.extend(["select-pane", "-t", window_id, "-l"]);
        }
        let _ = tmux::run_tmux(&argv);
        if dedupe_duplicates {
            dedupe_window_sidebars();
        }
    } else {
        // The split failed: the focus restore still runs, and the
        // failure is no longer silent — the keybinding reports it and
        // the sweep's window is honestly unserviced (audit 2026-11-25
        // L-cli-2).
        crate::debug::log(&format!(
            "toggle: split-window failed for window {window_id}"
        ));
        if !active_pane.is_empty() {
            let _ = tmux::run_tmux(&["select-pane", "-t", &active_pane]);
        } else {
            let _ = tmux::run_tmux(&["select-pane", "-t", window_id, "-l"]);
        }
        return 1;
    }

    0
}

/// Run several tmux commands as one client process, chaining them with
/// tmux's `;` separator (the `select_pane` pattern): N round trips
/// become one, in the same order.
fn run_chained(commands: &[Vec<&str>]) {
    let mut argv: Vec<&str> = Vec::new();
    for (index, command) in commands.iter().enumerate() {
        if index > 0 {
            argv.push(";");
        }
        argv.extend(command.iter().copied());
    }
    let _ = tmux::run_tmux(&argv);
}

/// The pre-split window writes — auto-hide marker clear, width
/// recording, layout snapshot — chained into one tmux client process
/// (audit 2026-11-25 M-cli-2). All three must precede the split:
///
/// - the marker clear consumes any auto-hide marker on the window: the
///   maintain-width restore calls this path to complete its own inverse,
///   and a manual open must not leave a marker a later upward crossing
///   could act on;
/// - the width recording lands before the split (which fires the
///   maintain-width hook) so the hook sees last == current and cannot
///   insta-hide the pane this command is about to create — relevant for
///   the toggle-all sweep, which force-splits windows a small client may
///   already have shrunk. A failed `#{window_width}` query is not
///   recorded: the next crossing would be measured from a phantom zero;
/// - the layout snapshot is the legacy close-path fallback (see
///   `restore_window_layout`): tmux redistributes a killed pane's space
///   to its layout-tree neighbors rather than undoing the original
///   split, so without a restore every toggle cycle shaves a few columns
///   off the panes next to the sidebar. The live preservation path
///   (`layout_without_pane`) handles tmux 3.8+; this snapshot backs the
///   older-tmux/zoomed/floating fallback. An empty read (tmux failed to
///   answer) writes nothing, same as the old dedicated helper.
fn chain_pre_split_writes(window_id: &str, window_width: u32, layout: &str) {
    let width_value = tmux::sanitize_option_value(&window_width.to_string());
    let layout_value = tmux::sanitize_option_value(layout);
    let mut commands: Vec<Vec<&str>> = vec![vec![
        "set",
        "-wu",
        "-t",
        window_id,
        "--",
        tmux::SIDEBAR_AUTO_HIDDEN,
    ]];
    if window_width != 0 {
        commands.push(vec![
            "set",
            "-w",
            "-t",
            window_id,
            "--",
            tmux::SIDEBAR_LAST_WINDOW_WIDTH,
            &width_value,
        ]);
    }
    if !layout_value.is_empty() {
        commands.push(vec![
            "set",
            "-w",
            "-t",
            window_id,
            "--",
            tmux::SIDEBAR_SAVED_LAYOUT,
            &layout_value,
        ]);
    }
    run_chained(&commands);
}

/// First role-tagged sidebar pane in `window_id`, or `None`. Panes
/// without the `@pane_role = sidebar` tag are never returned. Shared by
/// the toggle paths and the maintain-width hook.
fn find_window_sidebar(window_id: &str) -> Option<String> {
    let pane_id_role_format = pane_id_role_format();
    let panes_output = tmux::run_tmux(&["list-panes", "-t", window_id, "-F", &pane_id_role_format])
        .unwrap_or_default();

    panes_output.lines().find_map(|line| {
        let parts: Vec<&str> = line.splitn(2, '|').collect();
        if parts.len() >= 2 && parts[1] == "sidebar" {
            Some(parts[0].to_string())
        } else {
            None
        }
    })
}

/// Kill the sidebar pane, preserving the arrangement the window currently
/// has. The live layout tree is captured *before* the kill (while it
/// still carries the sidebar leaf), with the sidebar dropped and the
/// surviving panes rescaled proportionally to the full window — so panes
/// the user resized or rearranged while the sidebar was open keep their
/// proportions, and no stored layout is forced over them.
///
/// Legacy fallbacks (tmux < 3.8 with classic layout strings, zoomed or
/// floating-pane windows, unparseable layouts): the recorded builtin base
/// if any, then the pre-sidebar snapshot from open time.
fn close_sidebar(sidebar_pane: &str, window_id: &str) {
    let live_layout = crate::cli::layouts::layout_without_pane(window_id, sidebar_pane);
    let _ = tmux::run_tmux(&["kill-pane", "-t", sidebar_pane]);
    let restored = match &live_layout {
        Some(layout) => {
            let applied = tmux::run_tmux(&["select-layout", "-t", window_id, layout]).is_some();
            if applied {
                let _ = tmux::run_tmux(&[
                    "set",
                    "-wu",
                    "-t",
                    window_id,
                    "--",
                    tmux::SIDEBAR_SAVED_LAYOUT,
                ]);
            }
            applied
        }
        None => false,
    };
    if !restored && !crate::cli::layouts::restore_base_builtin(window_id) {
        restore_window_layout(window_id);
    }
    // Whatever closed this sidebar — the manual toggle, the toggle-all
    // sweep, the popup view's session sweep, the duplicate collapse —
    // the auto-hide restore must not second-guess it. The maintain-width
    // hide re-writes the marker right after its own close call, so this
    // clear makes the hide the only path that leaves one behind. The
    // arrangement snapshot goes with it (see clear_close_path_state).
    clear_close_path_state(window_id);
}

/// Write the auto-hide marker on `window_id`: its last sidebar close was
/// the maintain-width auto-hide, so the same hook's restore direction
/// may reopen the split once a wide viewport drives the window again.
fn set_auto_hidden_marker(window_id: &str) {
    let _ = tmux::set_window_option(window_id, tmux::SIDEBAR_AUTO_HIDDEN, "1");
}

/// Clear the close-path window state in one chained client: the
/// auto-hide marker (every close path clears it so only an auto-hide
/// ever leaves one behind) and the arrangement snapshot (the replay's
/// baseline describes the sidebar-bearing layout; once the sidebar is
/// gone it is stale by one pane, and the next open re-snapshots from
/// scratch on the hook's first firing).
fn clear_close_path_state(window_id: &str) {
    run_chained(&[
        vec![
            "set",
            "-wu",
            "-t",
            window_id,
            "--",
            tmux::SIDEBAR_AUTO_HIDDEN,
        ],
        vec![
            "set",
            "-wu",
            "-t",
            window_id,
            "--",
            crate::cli::layouts::SIDEBAR_LAYOUT_SNAPSHOT,
        ],
    ]);
}

/// Legacy close-path fallback: apply the saved pre-sidebar layout, then
/// clear the snapshot. Used when `layout_without_pane` cannot rebuild the
/// live tree (tmux < 3.8, zoomed/floating windows, parse failure). A
/// failed `select-layout` (panes opened or closed since the snapshot)
/// leaves the option in place: it is stale, but a fresh snapshot
/// overwrites it on the next open and a matching one still restores
/// correctly.
fn restore_window_layout(window_id: &str) {
    let layout = saved_window_layout(window_id);
    if layout.is_empty() {
        return;
    }
    if !saved_layout_matches_window(window_id, &layout) {
        // Stale-size snapshot: another client was the latest active one
        // when the sidebar opened, and the window has since changed size.
        // Replaying the layout would pin the panes at the snapshot's
        // dimensions inside the current window, leaving the dotted
        // dead-space border around them until the terminal is resized
        // again (and shrinking the window outright when no bigger client
        // is attached). Skip the restore; tmux's default redistribution
        // of the killed pane's space is size-safe.
        return;
    }
    let restored = tmux::run_tmux(&["select-layout", "-t", window_id, &layout]).is_some();
    if restored {
        let _ = tmux::run_tmux(&[
            "set",
            "-wu",
            "-t",
            window_id,
            "--",
            tmux::SIDEBAR_SAVED_LAYOUT,
        ]);
    }
}

fn saved_window_layout(window_id: &str) -> String {
    tmux::display_message(window_id, &format!("#{{{}}}", tmux::SIDEBAR_SAVED_LAYOUT))
}

/// Parse a `WxH` pair such as `180x53`.
fn parse_dimensions(s: &str) -> Option<(u32, u32)> {
    let (width, height) = s.split_once('x')?;
    Some((width.trim().parse().ok()?, height.trim().parse().ok()?))
}

/// Dimensions a tmux layout string was captured at. Two serializations
/// exist across tmux versions: the classic `checksum,WxH,cells...` form,
/// where the pair right after the checksum is the window size the layout
/// belongs to, and the JSON tree form `{"V":2,"L":{...}}` (tmux 3.8),
/// whose root tree object carries the window size in `"w"`/`"h"`.
/// Returns `None` for anything that matches neither grammar.
fn layout_dimensions(layout: &str) -> Option<(u32, u32)> {
    if layout.trim_start().starts_with('{') {
        return json_layout_dimensions(layout);
    }
    parse_dimensions(layout.split(',').nth(1)?)
}

/// Root `"w"`/`"h"` of a JSON layout tree. The size lives on the root
/// tree object under `L`; child cells carry their own `w`/`h`, so the
/// lookup must stay on that object rather than scan the whole string.
fn json_layout_dimensions(layout: &str) -> Option<(u32, u32)> {
    let value: serde_json::Value = serde_json::from_str(layout).ok()?;
    let tree = value.get("L").unwrap_or(&value);
    let width = tree.get("w")?.as_u64()?;
    let height = tree.get("h")?.as_u64()?;
    Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?))
}

/// Pure core of [`saved_layout_matches_window`] so the comparison is
/// unit-testable without a tmux server.
fn dimensions_match(current: &str, layout: &str) -> bool {
    match (parse_dimensions(current), layout_dimensions(layout)) {
        (Some(current), Some(saved)) => current == saved,
        _ => false,
    }
}

/// Whether the saved layout can still be applied to `window_id` as it is
/// now. The snapshot is taken at open time, but the window can change
/// size while the sidebar is up (a smaller client attached, became the
/// latest active one, and detached again). A size mismatch means the
/// snapshot is stale and must not be replayed — see
/// [`restore_window_layout`].
fn saved_layout_matches_window(window_id: &str, layout: &str) -> bool {
    let current = tmux::display_message(window_id, "#{window_width}x#{window_height}");
    dimensions_match(&current, layout)
}

/// Restore the saved layout after the TUI's own pane is gone. The TUI
/// closes by exiting its process, so the restore cannot run inline —
/// the pane (and this process) is still alive when the command would
/// execute, and the saved layout's cell count wouldn't match. A
/// server-side background `run-shell` survives the pane and applies
/// the layout a moment later; `&&` keeps the snapshot when the restore
/// is skipped (e.g. the user re-opened the sidebar before the job
/// fired, so the fresh snapshot must survive).
pub(crate) fn schedule_restore_after_pane_exit(pane_id: &str) {
    let window_id = tmux::display_message(pane_id, "#{window_id}");
    if window_id.is_empty() {
        return;
    }
    // Mirror `close_sidebar`: clear the auto-hide marker and rolling
    // arrangement snapshot so quitting the TUI with `q` leaves no stale
    // state behind.
    clear_close_path_state(&window_id);

    // Preserve the live arrangement, mirroring `close_sidebar`: compute
    // the surviving tree now (while the TUI's pane still exists) and
    // apply it once the pane has actually exited.
    if let Some(layout) = crate::cli::layouts::layout_without_pane(&window_id, pane_id) {
        let command = scheduled_restore_command(&window_id, &layout);
        let _ = tmux::run_tmux(&["run-shell", "-b", &command]);
        return;
    }

    // Legacy fallbacks (tmux < 3.8, zoomed/floating windows, unparseable
    // layout): rebuild the recorded builtin base a moment later, falling
    // back to the saved pre-sidebar layout snapshot if `--restore-base`
    // fails.
    let base = tmux::display_message(
        &window_id,
        &format!("#{{{}}}", crate::cli::layouts::SIDEBAR_LAYOUT_BASE),
    );
    let layout = saved_window_layout(&window_id);
    if !base.trim().is_empty() {
        let self_bin = std::env::current_exe()
            .ok()
            .and_then(|p| p.to_str().map(|s| s.to_string()))
            .unwrap_or_else(|| "tmux-agent-sidebar".to_string());
        let command = scheduled_restore_base_command(&window_id, &self_bin, &layout);
        let _ = tmux::run_tmux(&["run-shell", "-b", &command]);
        return;
    }
    if layout.is_empty() {
        return;
    }
    let command = scheduled_restore_command(&window_id, &layout);
    let _ = tmux::run_tmux(&["run-shell", "-b", &command]);
}

/// Shell expression that restores `layout` (guarded by its recorded
/// dimensions when parseable) and unsets `@sidebar_saved_layout` on
/// success. Shared by [`scheduled_restore_command`] and the fallback
/// branch of [`scheduled_restore_base_command`].
fn saved_layout_restore_expr(window_id: &str, layout: &str) -> String {
    let restore = format!(
        "tmux select-layout -t {window_id} '{layout}' && tmux set -wu -t {window_id} -- {}",
        tmux::SIDEBAR_SAVED_LAYOUT
    );
    // Guard with the snapshot's own dimensions: by the time the job fires
    // the window may have changed size (see restore_window_layout). A
    // failed guard skips both the restore and the clear, which also
    // preserves a snapshot written by a concurrent re-open — same
    // contract as the inline path's failed `select-layout`.
    match layout_dimensions(layout) {
        Some((width, height)) => format!(
            "[ \"$(tmux display-message -t {window_id} -p '##{{window_width}}x##{{window_height}}')\" = \"{width}x{height}\" ] && {restore}"
        ),
        // Unparseable layout: keep the historical unconditional restore.
        // `select-layout` still rejects it if the cell count drifted.
        None => restore,
    }
}

/// Shell command behind [`schedule_restore_after_pane_exit`] when a
/// `@sidebar_layout_base` is recorded: attempts `layouts --restore-base`,
/// falling back to the saved pre-sidebar layout snapshot if the base
/// rebuild fails (matching `close_sidebar`).
fn scheduled_restore_base_command(window_id: &str, self_bin: &str, saved_layout: &str) -> String {
    let quoted_bin = crate::cli::setup::shell_quote(self_bin);
    if saved_layout.is_empty() {
        format!("sleep 0.3 && {quoted_bin} layouts --restore-base {window_id} || true")
    } else {
        let fallback = saved_layout_restore_expr(window_id, saved_layout);
        format!(
            "sleep 0.3 && ({quoted_bin} layouts --restore-base {window_id} || ({fallback})) || true"
        )
    }
}

/// Shell command behind [`schedule_restore_after_pane_exit`]. The
/// layout string only ever contains tmux's own layout grammar
/// (digits, `x`, `,`, `[`, `]`, `{`, `}`, checksum hex), so single-quote
/// wrapping is safe.
///
/// The size guard's format is written `##{...}` because tmux expands
/// formats in a `run-shell` command against the job's target pane
/// before executing it: an unescaped `#{window_width}` would be baked
/// in as a literal at job-creation time — measured against whatever
/// pane is "current" then, often not this window — leaving the guard
/// comparing a stale value that never matches, so every close skips
/// the restore and tmux paints `'...' returned 1` across the status
/// line. `##` survives that expansion and defers the expansion to the
/// inner `display-message -t <window>`, which measures the window at
/// fire time. The trailing `|| true` keeps an intentionally skipped
/// restore (stale snapshot, or `select-layout` rejecting a drifted
/// cell count) from surfacing as that same error.
fn scheduled_restore_command(window_id: &str, layout: &str) -> String {
    format!(
        "sleep 0.3 && {} || true",
        saved_layout_restore_expr(window_id, layout)
    )
}

/// What `toggle --create-only` (new-window hook, toggle-all sweep)
/// should do, given the recorded system-level mode (`@sidebar_mode`)
/// and the auto-create setting (`@sidebar_auto_create`). Extracted as a
/// pure function so the precedence rule is directly unit-testable.
#[derive(Debug, Eq, PartialEq)]
enum AutoCreateDecision {
    /// Do not create a sidebar.
    Skip,
    /// Create a split-pane sidebar, ignoring the popup threshold.
    ForceSplit,
    /// Create with normal popup-threshold semantics.
    Default,
}

fn auto_create_decision(mode: &str, auto_create: &str) -> AutoCreateDecision {
    match mode.trim() {
        "open" => AutoCreateDecision::ForceSplit,
        "closed" => AutoCreateDecision::Skip,
        _ => {
            if auto_create.trim().eq_ignore_ascii_case("off") {
                AutoCreateDecision::Skip
            } else {
                AutoCreateDecision::Default
            }
        }
    }
}

/// Whether `--create-only` should return without creating a sidebar for
/// `decision`. A `Skip` (recorded `closed` mode, or auto-create off) is
/// overridden when `--force-split` was passed: the toggle-all sweep is
/// an explicit "create now" instruction, and a recorded `closed` mode
/// must not veto it. Extracted as a pure function so the override rule
/// is directly unit-testable.
fn create_only_skips(decision: &AutoCreateDecision, force_split: bool) -> bool {
    matches!(decision, AutoCreateDecision::Skip) && !force_split
}

pub(crate) fn cmd_toggle_all(_args: &[String]) -> i32 {
    let pane_id_role_format = pane_id_role_format();
    let has_sidebar = tmux::run_tmux(&["list-panes", "-a", "-F", &pane_id_role_format])
        .map(|output| any_sidebar_pane(&output))
        .unwrap_or(false);

    if has_sidebar {
        close_all_sidebars();
    } else {
        let _ = tmux::run_tmux(&["set", "-g", tmux::SIDEBAR_MODE, "open"]);
        // One server-wide listing drives the whole open sweep: the
        // per-window paths, the hoisted `@sidebar_mode` read, and the
        // has-sidebar set all come from here. The sweep used to pay a
        // mode read plus a per-window `list-panes` probe on top of this
        // listing for every window (audit 2026-11-25 M-cli-2).
        let all_windows = tmux::run_tmux(&[
            "list-panes",
            "-a",
            "-F",
            "#{window_id}|#{pane_current_path}|#{@pane_role}",
        ])
        .unwrap_or_default();
        let mode = read_global_option(tmux::SIDEBAR_MODE);
        let sidebars = windows_with_sidebars(&all_windows);
        let sweep = SweepContext {
            mode: &mode,
            windows_with_sidebars: &sidebars,
        };
        for (window_id, pane_path) in unique_window_paths(&all_windows) {
            run_toggle(
                &window_id,
                &pane_path,
                None,
                /* create_only */ true,
                /* force_split */ true,
                Some(&sweep),
            );
        }
        // Two overlapping sweeps (e.g. a double-pressed key) both observe
        // "no sidebar" before either creates one and both split every
        // window, leaving two sidebar panes side by side. The create path
        // cannot distinguish its own pane from a concurrent one, so
        // collapse any duplicates afterwards; the kept pane is the first
        // in tmux's own listing order. This is also the sweep's one
        // dedupe scan: the per-create collapse inside
        // `open_split_sidebar` is deferred here so the sweep pays a
        // single server-wide scan instead of one per window (audit
        // 2026-11-25 M-cli-2).
        dedupe_window_sidebars();
    }

    0
}

/// The deliberate `toggle-all` close: record nothing, close every
/// role-tagged sidebar pane across all sessions and windows (restoring
/// each window's layout via the normal close path), and pin the global
/// `closed` mode so windows created while the sweep runs stay
/// sidebar-less too. "Off everywhere" is sticky until the next
/// `toggle-all` open.
fn close_all_sidebars() {
    let _ = tmux::run_tmux(&["set", "-g", tmux::SIDEBAR_MODE, "closed"]);
    let all_panes =
        tmux::run_tmux(&["list-panes", "-a", "-F", &pane_window_role_format()]).unwrap_or_default();
    for line in all_panes.lines() {
        if let Some((sidebar_pane, window_id)) = parse_sidebar_close_target(line) {
            close_sidebar(&sidebar_pane, &window_id);
        }
    }
}

fn read_global_option(key: &str) -> String {
    read_global_option_value(key).unwrap_or_default()
}

fn read_global_option_value(key: &str) -> Option<String> {
    tmux::run_tmux(&["show", "-gv", key])
}

/// Resolve the owning session id (`$N`) of `window_id`. `None` when the
/// window no longer exists or tmux fails to answer — callers skip their
/// session-scoped bookkeeping rather than guess.
fn window_session_id(window_id: &str) -> Option<String> {
    let session_id = tmux::display_message(window_id, "#{session_id}");
    if session_id.is_empty() {
        None
    } else {
        Some(session_id)
    }
}

/// Kill every sidebar pane beyond the first in its window, restoring
/// each removed pane's window layout via the normal close path, and
/// pin the surviving sidebar back to the configured width. The restore
/// replays a snapshot taken by whichever overlapping sweep saved last;
/// when it cannot apply (stale cell count), tmux hands the killed
/// pane's space to its neighbors and the survivor drifts wide — the
/// resize makes the outcome deterministic even without the user's
/// layout-change width hook.
fn dedupe_window_sidebars() {
    let all_panes =
        tmux::run_tmux(&["list-panes", "-a", "-F", &pane_window_role_format()]).unwrap_or_default();
    for (survivor_pane, duplicate_pane, window_id) in duplicate_sidebar_targets(&all_panes) {
        close_sidebar(&duplicate_pane, &window_id);
        let target = sidebar_width_cells(&window_id);
        if !target.is_empty() {
            let _ = tmux::run_tmux(&["resize-pane", "-t", &survivor_pane, "-x", &target]);
        }
    }
}

// ─── maintain-width (auto-hide a split sidebar on a shrink) ─────────

/// Auto-hide/restore entry point (`maintain-width <window_id>
/// [client_width]`), wired to the tmux `window-layout-changed`,
/// `client-resized`, `client-session-changed`, and `after-select-window`
/// hooks. Responsive behavior, media-query style: sidebar visibility is
/// a pure function of the viewport currently driving the window. When a
/// window with a split-pane sidebar shrinks below the popup threshold —
/// a phone client attached, or an existing small client shrank the
/// window — the split pane would degenerate into a sliver, so the
/// window's own sidebar closes (the surviving panes take the reclaimed
/// columns via the normal close path) and the window is marked
/// `@sidebar_auto_hidden`. The mirror direction undoes exactly that: a
/// marked window whose viewport is wide again — an upward threshold
/// crossing, or an at/above-threshold client selecting the window —
/// reopens its split sidebar
/// through the normal create path and clears the mark. Manual closes
/// and the toggle-all sweep clear the mark, so only an auto-hide is
/// ever restored. Per-window state only (one boolean option), and both
/// directions are deliberately cheap and idempotent under multi-hook
/// double fires: concurrent instances read the same width and close the
/// same pane (the second kill/restore is a no-op), and the crossing
/// rules debounce every event that does not actually cross.
///
/// The optional `client_width` argument is `#{client_width}` forwarded
/// by the hook — the terminal width of the client that drove the event
/// (an attaching or window-switching phone client, or a client that was
/// resized). When it is below the popup threshold the hide fires even
/// if the window's own crossing memory says otherwise: the crossing
/// record lives on the window and can be stale (written by a popup
/// toggle on the phone, or by a forced `toggle-all` split on a
/// narrow-shaped window), while a sub-threshold *client* driving this
/// window is direct evidence of a small viewport looking at it. Hook
/// contexts without a client (server-side layout churn) pass nothing
/// and fall back to the crossing rule alone.
///
/// For windows with a split sidebar the hook also drives the
/// arrangement replay (`cli::layouts::maintain_window_layout`): the
/// rolling `#{window_layout}` snapshot is refreshed on constant-size
/// layout changes and rescaled — sidebar pinned at the configured
/// width — whenever the window changes size, which is what keeps pane
/// proportions stable across session switches (`window-size latest`
/// resizes a stale-sized window on arrival, and tmux's redistribution
/// re-carves every pane when it does).
pub(crate) fn cmd_maintain_width(args: &[String]) -> i32 {
    let Some(window_id) = args.first().map(String::as_str) else {
        return 0;
    };
    let client_width = args.get(1).and_then(|s| s.trim().parse::<u32>().ok());

    let probe = tmux::display_message(
        window_id,
        &format!(
            "#{{window_width}}|#{{{}}}|#{{{}}}|#{{{}}}|#{{{}}}",
            tmux::SIDEBAR_LAST_WINDOW_WIDTH,
            tmux::SIDEBAR_POPUP_MAX_WIDTH,
            tmux::SIDEBAR_AUTO_HIDE,
            tmux::SIDEBAR_AUTO_HIDDEN,
        ),
    );
    let mut fields = probe.splitn(5, '|');
    let current_width: u32 = fields.next().unwrap_or("").trim().parse().unwrap_or(0);
    if current_width == 0 {
        // Window gone (or tmux too busy to answer): nothing to measure,
        // and a 0 recording would poison the next crossing decision.
        return 0;
    }
    let last_width: Option<u32> = fields.next().unwrap_or("").trim().parse().ok();
    let threshold = popup_max_width_from_setting(fields.next().unwrap_or(""));
    // `@sidebar_auto_hide` gates the hide path only. Unset/empty means on
    // (the conf seeds it, but hand-rolled configs may not); anything but
    // an explicit `on` switches the feature off.
    let auto_hide = fields.next().unwrap_or("");
    let auto_hidden = fields.next().unwrap_or("").trim() == "1";

    let sidebar_pane = find_window_sidebar(window_id);

    // Record the observation before acting when the width changed: the
    // close below changes the layout, which re-fires this hook, and the
    // recording turns that second run into a no-op (last == current, no
    // crossing). Skipping the write when `last_width == Some(current_width)`
    // avoids an unnecessary tmux spawn on constant-width layout churn.
    if last_width != Some(current_width) {
        record_last_window_width(window_id, current_width);
    }

    let narrow_client =
        should_hide_for_narrow_client(client_width, threshold, sidebar_pane.is_some());
    let crossing = should_auto_hide(last_width, current_width, threshold, sidebar_pane.is_some());
    if auto_hide_enabled(auto_hide) && (narrow_client || crossing) {
        // Narrow viewport detected: hide this window's sidebar so the
        // real panes keep the whole viewport. Either a client narrower
        // than the popup threshold drove this event (a phone attached,
        // switched to this window, or resized), or the window itself
        // just crossed the threshold downward. The close drops the
        // sidebar and rescales the surviving panes proportionally; the
        // restore direction below brings the sidebar back when a wide
        // viewport drives the window again.
        close_sidebar(
            &sidebar_pane.expect("checked by both hide predicates"),
            window_id,
        );
        // Record that this close was the auto-hide's doing so the
        // restore direction can undo it exactly once. `close_sidebar`
        // clears the marker (every close path does); this re-write makes
        // the hide the only path that leaves one behind.
        set_auto_hidden_marker(window_id);
        return 0;
    }

    // Restore direction, the mirror image of the hide above: a window
    // whose last sidebar close was the auto-hide reopens its split
    // sidebar once a wide viewport is driving it again — the window
    // regrew past the threshold (an upward crossing: the phone went
    // away and the desktop client became the latest one), or an
    // at/above-threshold client selected the window (the direct inverse
    // of the narrow-client hide, for windows that stayed wide while
    // hidden). The marker keeps the restore from second-guessing manual
    // closes and toggle-all sweeps, and every close path clears it, so
    // each auto-hide is undone at most once.
    if sidebar_pane.is_none()
        && auto_hide_enabled(auto_hide)
        && should_restore_sidebar(
            auto_hidden,
            last_width,
            current_width,
            threshold,
            client_width,
            sidebar_pane.is_some(),
        )
    {
        let restore_probe = tmux::display_message(
            window_id,
            "#{@sidebar_width}|#{@sidebar_width_max}|#{@sidebar_position}|#{pane_current_path}",
        );
        let mut settings = restore_probe.splitn(4, '|');
        let width_setting = settings.next().unwrap_or("").to_string();
        let width_max = settings.next().unwrap_or("").to_string();
        let sidebar_position = SidebarPosition::from_setting(settings.next().unwrap_or(""));
        let pane_path = settings.next().unwrap_or("");
        let sidebar_width =
            sidebar_width_cells_with(window_id, &width_setting, &width_max, current_width);
        return open_split_sidebar(
            window_id,
            if pane_path.is_empty() { "~" } else { pane_path },
            sidebar_position,
            &sidebar_width,
            current_width,
            // Not the toggle-all sweep: keep the inline collapse that
            // guards concurrent creates (audit 2026-11-25 M-cli-2).
            true,
        );
    }

    // A window that gained columns while a sidebar was open: tmux grows
    // existing panes to distribute the new space, so a percentage sidebar
    // keeps eating columns on a bigger screen. Re-pin an oversize sidebar
    // to the resolved target (percentage, capped by
    // `@sidebar_width_max`) — but only on an actual window-width change
    // and only when a max is configured, so pane-level layout churn and
    // configs without a cap behave exactly as before.
    //
    // The arrangement replay runs first: it restores the window's
    // recorded proportions — sidebar pinned at the target — on every
    // size change, which subsumes the re-clamp on windows it services.
    // Skip `reclamp_sidebar_width` when replay already pinned the
    // sidebar; keep it as the fallback for the shapes replay skips
    // (no snapshot yet, `@sidebar_layout_replay` off, tmux < 3.8,
    // zoomed or floating panes, or unpinned proportional replay).
    if let Some(sidebar_pane) = &sidebar_pane {
        let replayed = crate::cli::layouts::maintain_window_layout(window_id, sidebar_pane);
        if !replayed {
            reclamp_sidebar_width(window_id, sidebar_pane, current_width, last_width);
        }
    }

    0
}

/// Parse `@sidebar_auto_hide`. Empty (unset) means on — the conf seeds
/// `on`, but a hand-rolled config may omit the option — and only an
/// explicit, case-insensitive `on` enables the feature; anything else
/// (`off`, garbage) disables it.
fn auto_hide_enabled(setting: &str) -> bool {
    let setting = setting.trim();
    setting.is_empty() || setting.eq_ignore_ascii_case("on")
}

/// Pure decision core of [`cmd_maintain_width`]: the sweep fires only on
/// a *downward crossing* of the popup threshold — the window was at
/// least `threshold` wide when last observed and is now strictly below
/// it — while a role-tagged split-pane sidebar exists in the crossing
/// window. The sidebar gate keeps the (server-wide) response
/// conservative: a window shrinking below the threshold without a
/// sidebar is just as likely a desktop user resizing a spare terminal,
/// and tearing down every sidebar on the server off that signal alone
/// would be hostile.
///
/// Why crossing detection: `toggle-all --force-split` deliberately
/// creates split panes on narrow windows, and this command fires on
/// every layout change — a plain "narrow && sidebar exists" rule would
/// kill the sweep's sidebar the moment the layout settles. At creation
/// time the recorded width equals the current one, so no crossing is
/// seen. It also debounces the hook: only an actual threshold crossing
/// acts, not every firing while the window stays narrow.
///
/// A missing last width (nothing recorded yet) never hides — no crossing
/// is provable. A zero threshold (`@sidebar_popup_max_width` = 0, popup
/// mode disabled) and a zero current width (failed `#{window_width}`
/// query) suppress the hide as well.
fn should_auto_hide(
    last_width: Option<u32>,
    current: u32,
    threshold: u32,
    has_sidebar: bool,
) -> bool {
    match last_width {
        Some(last) => {
            threshold > 0 && current > 0 && has_sidebar && last >= threshold && current < threshold
        }
        None => false,
    }
}

/// Pure decision core for the client-driven hide path: the hook was
/// fired by an actual tmux client (attach, session change, window
/// switch, client resize) whose terminal is narrower than the popup
/// threshold. That client is looking at this window right now, so a
/// live split-pane sidebar must make way regardless of the window's
/// crossing memory — the record can be stale in every direction (a
/// popup toggle on the phone writes the narrow width; a forced
/// `toggle-all` split on a narrow-shaped window writes it too), while
/// the client's own width is read fresh from the event.
///
/// `None` (hook context without a client — server-side layout churn)
/// and a zero threshold or client width (disabled popup mode, failed
/// query) never hide.
fn should_hide_for_narrow_client(
    client_width: Option<u32>,
    threshold: u32,
    has_sidebar: bool,
) -> bool {
    match client_width {
        Some(client_width) => {
            threshold > 0 && client_width > 0 && has_sidebar && client_width < threshold
        }
        None => false,
    }
}

/// Pure decision core for the restore direction: the window's last
/// sidebar close was the auto-hide (`marker_set`) and a wide viewport is
/// driving it again, so the split sidebar should come back. Two
/// triggers, mirroring the hide direction: an *upward* crossing of the
/// threshold (the window regrew after the narrow client went away —
/// the crossing record debounces the hook exactly as on the hide side),
/// or an at/above-threshold *client* driving the window (an attach or
/// window switch onto a window that stayed wide while hidden — no
/// crossing is ever recorded in that shape).
///
/// The window itself must be at least `threshold` wide (under
/// `window-size smallest` a wide client can drive a narrow window; the
/// split would degenerate immediately), a sidebar must not already
/// exist, and a zero threshold or zero current width (disabled popup
/// mode, failed query) suppresses the restore.
fn should_restore_sidebar(
    marker_set: bool,
    last_width: Option<u32>,
    current: u32,
    threshold: u32,
    client_width: Option<u32>,
    has_sidebar: bool,
) -> bool {
    if !marker_set || has_sidebar || threshold == 0 || current < threshold {
        return false;
    }
    let upward_crossing = match last_width {
        Some(last) => last < threshold,
        None => false,
    };
    let wide_client = match client_width {
        Some(client_width) => client_width > 0 && client_width >= threshold,
        None => false,
    };
    upward_crossing || wide_client
}

/// Store `width` in the window-scoped [`SIDEBAR_LAST_WINDOW_WIDTH`]
/// option — the maintain-width hook's memory of the last width it
/// observed. Written on every hook firing and whenever a toggle opens a
/// split sidebar or a popup, so each crossing decision is measured from
/// the latest observation and a stale recording can never insta-hide a
/// freshly created sidebar.
fn record_last_window_width(window_id: &str, width: u32) {
    if width == 0 {
        // A failed `#{window_width}` query must not be recorded: the
        // next crossing would be measured from a phantom zero.
        return;
    }
    let _ = tmux::set_window_option(
        window_id,
        tmux::SIDEBAR_LAST_WINDOW_WIDTH,
        &tmux::sanitize_option_value(&width.to_string()),
    );
}

/// Apply [`SIDEBAR_WIDTH_MAX`] to an already-resolved cell count. An
/// unset, `0`, or unparseable setting means no cap — a typo degrades to
/// today's uncapped behavior instead of zeroing the sidebar.
fn clamp_width_max(cells: u32, max_setting: &str) -> u32 {
    let max = width_max_from_setting(max_setting);
    if max > 0 { cells.min(max) } else { cells }
}

/// Resolve `@sidebar_width` into absolute cells for `window_id`,
/// converting a percentage against the window's current width, then
/// clamping to `@sidebar_width_max` when one is configured. Falls back
/// to the raw setting (or `15%` when unset, matching
/// `agent-sidebar.conf`) when the window width cannot be queried — an
/// unresolvable percentage passes through unclamped. Shared with the
/// sidebar-aware layout paths (`cli::layouts`), which re-pin the
/// sidebar to this same resolution.
pub(crate) fn sidebar_width_cells(window_id: &str) -> String {
    let probe = tmux::display_message(
        window_id,
        &format!(
            "#{{{}}}|#{{{}}}|#{{window_width}}",
            tmux::SIDEBAR_WIDTH,
            tmux::SIDEBAR_WIDTH_MAX
        ),
    );
    let mut parts = probe.splitn(3, '|');
    let setting = parts.next().unwrap_or("");
    let max_setting = parts.next().unwrap_or("");
    let window_width: u32 = parts.next().unwrap_or("").trim().parse().unwrap_or(0);
    sidebar_width_cells_with(window_id, setting, max_setting, window_width)
}

/// [`sidebar_width_cells`] with the settings and window width already
/// probed (the cmd_toggle path batches them into one display-message);
/// identical resolution otherwise. Shared with `cli::layouts`, which
/// re-pins the sidebar to this same resolution on every layout apply.
pub(crate) fn sidebar_width_cells_with(
    _window_id: &str,
    setting: &str,
    max_setting: &str,
    window_width: u32,
) -> String {
    let setting = if setting.is_empty() { "15%" } else { setting };
    if !setting.ends_with('%') {
        return match setting.trim().parse::<u32>() {
            Ok(cells) => clamp_width_max(cells, max_setting).to_string(),
            // Not a cell count (garbage, or a unit tmux itself accepts) —
            // hand it to `split-window -l` verbatim, as before.
            Err(_) => setting.to_string(),
        };
    }
    let pct: u32 = setting.trim_end_matches('%').parse().unwrap_or(15);
    if window_width == 0 || pct == 0 {
        return setting.to_string();
    }
    clamp_width_max((window_width.saturating_mul(pct) / 100).max(1), max_setting).to_string()
}

/// Shrink an oversize split-pane sidebar back to the resolved
/// `@sidebar_width` after the window changed size. tmux distributes
/// window growth across existing panes, so a percentage sidebar keeps
/// widening with the screen even after creation — this re-pin is what
/// makes `@sidebar_width_max` hold on an already-open sidebar.
///
/// Fallback only, since the arrangement replay subsumes it on windows
/// it services (the replay pins the sidebar to the same target on
/// every size change): this path covers windows the replay skips —
/// no snapshot yet, `@sidebar_layout_replay` off, tmux < 3.8, zoomed
/// or floating panes — under the same gates as before.
///
/// Gated on an actual window-width change (the before/after pair from
/// [`record_last_window_width`]) so ordinary `window-layout-changed`
/// firings — a new pane, zoom, a manual pane resize — never touch pane
/// geometry, and on a positive `@sidebar_width_max` so configs without
/// the option keep today's behavior. The resize itself changes pane
/// widths only, so the hook's re-fire sees last == current and the
/// sweep stays idempotent. Never grows a sidebar that ended up narrower
/// than the target: reclaiming columns from the real panes on a shrunken
/// window is exactly what the max exists to avoid.
fn reclamp_sidebar_width(
    window_id: &str,
    sidebar_pane: &str,
    current_width: u32,
    last_width: Option<u32>,
) {
    if last_width == Some(current_width) {
        // No window resize since the last observation — nothing to
        // correct, and the tmux queries below stay unspent.
        return;
    }
    let probe = tmux::display_message(
        window_id,
        &format!(
            "#{{{}}}|#{{{}}}",
            tmux::SIDEBAR_WIDTH,
            tmux::SIDEBAR_WIDTH_MAX
        ),
    );
    let mut settings = probe.splitn(2, '|');
    let width_setting = settings.next().unwrap_or("");
    let max_setting = settings.next().unwrap_or("");
    if width_max_from_setting(max_setting) == 0 {
        return;
    }
    let target = sidebar_width_cells_with(window_id, width_setting, max_setting, current_width);
    let Ok(target_cells) = target.parse::<u32>() else {
        return;
    };
    let sidebar_width: u32 = tmux::display_message(sidebar_pane, "#{pane_width}")
        .parse()
        .unwrap_or(0);
    if sidebar_width == 0 || sidebar_width <= target_cells {
        return;
    }
    let _ = tmux::run_tmux(&["resize-pane", "-t", sidebar_pane, "-x", &target]);
}

/// Given `pane_window_role_format()` output, pick the sidebar panes to
/// close: every sidebar pane that is not the first sidebar of its
/// window. Returns `(survivor, duplicate, window)` triples — the
/// survivor is the first sidebar in tmux's own listing order. Extracted
/// as a pure function so the keep-first rule is directly unit-testable.
fn duplicate_sidebar_targets(output: &str) -> Vec<(String, String, String)> {
    let mut first: HashMap<String, String> = HashMap::new();
    let mut duplicates = Vec::new();

    for line in output.lines() {
        if let Some((sidebar_pane, window_id)) = parse_sidebar_close_target(line) {
            match first.get(&window_id) {
                None => {
                    first.insert(window_id, sidebar_pane);
                }
                Some(survivor) => {
                    duplicates.push((survivor.clone(), sidebar_pane, window_id));
                }
            }
        }
    }

    duplicates
}

fn any_sidebar_pane(output: &str) -> bool {
    output.lines().any(|line| {
        let parts: Vec<&str> = line.splitn(2, '|').collect();
        parts.len() >= 2 && parts[1] == "sidebar"
    })
}

/// Parse one `pane_window_role_format()` line into the
/// `(sidebar_pane, window_id)` pair to close. Returns `None` for
/// malformed lines and non-sidebar roles so regular panes are never
/// killed by the close sweep.
fn parse_sidebar_close_target(line: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = line.splitn(3, '|').collect();
    if parts.len() >= 3 && parts[2] == "sidebar" {
        Some((parts[0].to_string(), parts[1].to_string()))
    } else {
        None
    }
}

fn unique_window_paths(output: &str) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    let mut windows = Vec::new();

    for line in output.lines() {
        let mut parts = line.splitn(3, '|');
        let Some(window_id) = parts.next() else {
            continue;
        };
        let Some(pane_path) = parts.next() else {
            continue;
        };
        // An optional third field (`#{@pane_role}`) rides along on the
        // toggle-all listing; `windows_with_sidebars` consumes it.
        if seen.insert(window_id.to_string()) {
            windows.push((window_id.to_string(), pane_path.to_string()));
        }
    }

    windows
}

/// Windows that already carry a role-tagged sidebar pane, from the
/// toggle-all sweep's one server-wide listing. The sweep's per-window
/// toggle consults this set instead of spawning a `list-panes` probe per
/// window (audit 2026-11-25 M-cli-2); the end-of-sweep dedupe heals any
/// window a race slips past the stale set.
fn windows_with_sidebars(output: &str) -> HashSet<String> {
    output
        .lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.splitn(3, '|').collect();
            if parts.len() >= 3 && parts[2] == "sidebar" {
                Some(parts[0].to_string())
            } else {
                None
            }
        })
        .collect()
}

/// Which side of the window the sidebar pane is created on, driven by
/// the `@sidebar_position` tmux option. Shared with `cli::layouts`,
/// which inserts the sidebar leaf on this same side when rebuilding a
/// builtin arrangement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SidebarPosition {
    Left,
    Right,
}

impl SidebarPosition {
    /// Parse the raw `@sidebar_position` option value. Only an explicit
    /// (case-insensitive, whitespace-tolerant) `right` selects the right
    /// side; everything else — including unset, empty, or invalid values
    /// — falls back to the historical default of `left`, so a typo never
    /// moves the sidebar somewhere unexpected.
    pub(crate) fn from_setting(setting: &str) -> Self {
        if setting.trim().eq_ignore_ascii_case("right") {
            Self::Right
        } else {
            Self::Left
        }
    }
}

/// Horizontal placement of one pane, parsed from a
/// `#{pane_left} #{pane_width} #{pane_id}` formatted `list-panes` line.
#[derive(Debug, Eq, PartialEq)]
struct PaneGeometry {
    left: u32,
    width: u32,
    pane_id: String,
}

/// Parse a single `list-panes` output line into a [`PaneGeometry`].
/// Returns `None` for malformed lines so callers can simply skip them.
fn parse_pane_geometry(line: &str) -> Option<PaneGeometry> {
    let mut parts = line.split_whitespace();
    let left = parts.next()?.parse().ok()?;
    let width = parts.next()?.parse().ok()?;
    let pane_id = parts.next()?.to_string();
    Some(PaneGeometry {
        left,
        width,
        pane_id,
    })
}

/// Pick the pane the sidebar splits from: the leftmost pane for a left
/// sidebar, or the pane with the largest right edge (`left + width`) for
/// a right sidebar, so the new pane always lands at the window's outer
/// edge. Returns `None` when no line of `output` parses as geometry.
fn target_pane_for_position(output: &str, position: SidebarPosition) -> Option<String> {
    let panes = output.lines().filter_map(parse_pane_geometry);
    match position {
        SidebarPosition::Left => panes.min_by_key(|pane| pane.left),
        SidebarPosition::Right => panes.max_by_key(|pane| pane.left.saturating_add(pane.width)),
    }
    .map(|pane| pane.pane_id)
}

/// `split-window` flags for each placement: `-hfb` inserts the new pane
/// before the target (left of it), `-hf` after it (right of it). Both
/// `f` variants span the full window height.
fn split_window_flags(position: SidebarPosition) -> &'static str {
    match position {
        SidebarPosition::Left => "-hfb",
        SidebarPosition::Right => "-hf",
    }
}

/// Parse the raw `@sidebar_popup_max_width` option value. Unset, empty,
/// or invalid values fall back to the default of 100 columns; `0`
/// explicitly disables popup mode so the split-pane sidebar is always
/// used regardless of window width.
pub(crate) fn popup_max_width_from_setting(setting: &str) -> u32 {
    const DEFAULT_POPUP_MAX_WIDTH: u32 = 100;
    setting
        .trim()
        .parse::<u32>()
        .unwrap_or(DEFAULT_POPUP_MAX_WIDTH)
}

/// Parse the raw `@sidebar_width_max` option value. Returns the cap in
/// columns, or `0` when unset, empty, `0`, or invalid — no cap. Unlike
/// the popup threshold there is no default: an absent option must leave
/// the width untouched, and a typo degrades to the uncapped behavior
/// rather than zeroing the sidebar.
fn width_max_from_setting(setting: &str) -> u32 {
    setting.trim().parse::<u32>().unwrap_or(0)
}

/// Decide between the popup and split-pane sidebar for a window.
/// Popup mode applies when the window is strictly narrower than the
/// configured maximum — or when the client pressing the key is: a phone
/// client can toggle a window that is still sized for a wide client,
/// because `window-size latest` re-sizes the window asynchronously after
/// the attach. In that race the split would briefly degenerate and then
/// have to be torn down by the maintain-width hook; opening the popup
/// directly is the outcome the phone user wants anyway. A zero window
/// width (query failure) or a zero client width (unparseable argument)
/// keeps the classic split-pane behaviour, and a zero configured maximum
/// disables popup mode entirely.
fn should_use_popup_for_client(
    max_width_setting: &str,
    window_width: u32,
    client_width: Option<u32>,
) -> bool {
    let max_width = popup_max_width_from_setting(max_width_setting);
    if max_width == 0 {
        return false;
    }
    if window_width > 0 && window_width < max_width {
        return true;
    }
    match client_width {
        Some(client_width) => client_width > 0 && client_width < max_width,
        None => false,
    }
}

/// Open the sidebar as a tmux popup instead of a split pane. `-E`
/// tears the popup down when the sidebar exits, and tmux's default
/// Escape/C-c handling dismisses it earlier — either close kills the
/// TUI process. `-e` flags the TUI so it hides the bottom panel and
/// skips sidebar-pane-specific tmux queries that cannot resolve against
/// the popup's pseudo-pane.
///
/// This call blocks until the popup is dismissed — `display-popup`'s
/// invoking process owns the popup for its lifetime. That is the
/// standard keybinding pattern (the `run-shell` worker runs async, so
/// the client stays responsive), but it means invoking `toggle`
/// directly from a shell waits interactively, like any popup program.
///
/// No `-C`: when a popup is already open on the client, tmux treats a
/// re-invocation as a "modify" and ignores the command, so the toggle
/// key is a no-op while the popup is up (verified on tmux 3.7c, where
/// `-C` also suppresses the new command when no popup exists).
/// Build the `display-popup` argv for the mobile popup sidebar. When
/// `active_pane` is non-empty, `TMUX_PANE` is pinned to it: tmux does not
/// set `TMUX_PANE` for popup children at all (a popup has no real pane;
/// verified on tmux 3.7c), so without the override the TUI's startup guard
/// in `main.rs` exits 1 immediately and `-E` tears the popup down before it
/// is ever drawn. Anchoring to the window's active pane also lets
/// pane-addressed queries (focus tracking, git polling, worktree spawn)
/// resolve inside the popup.
fn popup_command(
    window_id: &str,
    start_directory: &str,
    self_bin: &str,
    active_pane: &str,
) -> Vec<String> {
    let mut args: Vec<String> = [
        "display-popup",
        "-E",
        "-w",
        "90%",
        "-h",
        "90%",
        "-d",
        start_directory,
        "-e",
        "SIDEBAR_POPUP=1",
    ]
    .iter()
    .copied()
    .map(String::from)
    .collect();
    if !active_pane.is_empty() {
        args.push("-e".to_string());
        args.push(format!("TMUX_PANE={active_pane}"));
    }
    args.push("-t".to_string());
    args.push(window_id.to_string());
    // Lone trailing positional = shell-command, run via `sh -c`: quote
    // the path (spaces / metacharacters would otherwise break or run as
    // shell syntax; audit 2026-11-19 C1). Verified on tmux 3.8.
    args.push(crate::cli::setup::shell_quote(self_bin));
    args
}

/// Kill every split-pane sidebar still running in `window_id`'s session.
///
/// Mobile normally attaches to a session the desktop already set up, so
/// entering the popup view can start with desktop sidebar panes still
/// live — in other windows, or in the popup's own window when the toggle
/// path did not just close one. Left running, they keep polling tmux and
/// racing the popup over shared global options while wasting the narrow
/// viewport's columns. Each kill replays that window's saved layout via
/// the normal close path; panes without the sidebar role are never
/// touched.
fn stop_session_sidebar_panes(window_id: &str) {
    let Some(session_id) = window_session_id(window_id) else {
        return;
    };
    let output = tmux::run_tmux(&[
        "list-panes",
        "-s",
        "-t",
        &session_id,
        "-F",
        &pane_window_role_format(),
    ])
    .unwrap_or_default();

    for line in output.lines() {
        if let Some((sidebar_pane, pane_window)) = parse_sidebar_close_target(line) {
            close_sidebar(&sidebar_pane, &pane_window);
        }
    }
}

fn open_popup(window_id: &str, start_directory: &str) -> i32 {
    // The popup replaces the desktop split-pane sidebars of the session:
    // stop the ones still running here before drawing the popup. Runs
    // before the anchor pane resolves so `TMUX_PANE` is never pinned to a
    // pane about to be killed.
    stop_session_sidebar_panes(window_id);

    let self_bin = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(|s| s.to_string()))
        .unwrap_or_else(|| "tmux-agent-sidebar".to_string());

    let active_pane = tmux::display_message(window_id, "#{pane_id}");
    let args = popup_command(window_id, start_directory, &self_bin, &active_pane);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    // display-popup blocks for the popup's whole lifetime by design; the
    // unbounded wait must not hit the render-path tmux deadline, or the
    // killed client makes this toggle exit 1 (a spurious "returned 1"
    // error on the user's status line) while the popup itself survives.
    let opened = tmux::run_tmux_blocking(&arg_refs).is_some();

    if opened { 0 } else { 1 }
}

/// Decide whether `cmd_auto_close` should kill the window's sidebar panes,
/// given the parsed pane listing and the raw session queries it performs.
/// Extracted as a pure function so the guard logic is directly
/// unit-testable without a running tmux server.
///
/// - `records`: the parsed `list-panes` output, or `None` if the tmux
///   call failed.
/// - `session_windows`: parsed value of `#{session_windows}`, or `None`
///   if the tmux call failed or the value was unparseable.
/// - `session_attached`: parsed value of `#{session_attached}`, or `None`
///   if the tmux call failed or the value was unparseable.
fn should_kill_window(
    records: Option<&[PaneExitRecord<'_>]>,
    session_windows: Option<u32>,
    session_attached: Option<u32>,
) -> bool {
    // `list-panes` failed or returned nothing: the window is either gone
    // already or tmux is too busy to answer. Do NOT treat "no output"
    // as "no non-sidebar panes" — that would let us kill a live window
    // whose query happened to race with another tmux command.
    let Some(records) = records else {
        return false;
    };
    if records.is_empty() {
        return false;
    }
    let mut sidebar_panes = records.iter().filter(|record| record.is_sidebar);
    if sidebar_panes.next().is_none() || records.iter().any(|record| !record.is_sidebar) {
        return false;
    }

    let Some(windows) = session_windows else {
        return false;
    };

    // Last window in the session: killing it destroys the session and
    // drops every attached client. One attached client is fine — that
    // matches normal tmux `exit` behaviour on the last pane. Two or
    // more means a shared session (e.g. several terminal tabs attached
    // to `main`) where we cannot tell which clients are "wanted", so
    // preserve the sidebar instead. A missing `session_attached` errs
    // on the side of preservation.
    match windows {
        0 => false,
        1 => matches!(session_attached, Some(n) if n <= 1),
        _ => true,
    }
}

pub(crate) fn cmd_auto_close(args: &[String]) -> i32 {
    let window_id = match args.first() {
        Some(id) => id.as_str(),
        None => return 0,
    };

    let pane_exit_format = pane_exit_format();
    let list_panes_output =
        tmux::run_tmux(&["list-panes", "-t", window_id, "-F", &pane_exit_format]);
    let records = list_panes_output.as_deref().map(parse_pane_exit_records);

    // Focus restore first: when a pane leaves, tmux's own next-active
    // pick can land on the sidebar (it participates in the last-panes
    // stack and list-order adjacency like any pane), trapping keyboard
    // focus in the monitor. If an agent pane remains, hand focus back to
    // the visually-first one — what tmux would have done with the
    // sidebar out of the rotation. Runs before the kill branch; when
    // only sidebar panes remain there is no agent pane to select and
    // this is a no-op.
    if let Some(records) = records.as_deref() {
        if let Some(target) = focus_restore_target(records) {
            let _ = tmux::run_tmux(&["select-pane", "-t", target]);
        }
    }

    let session_windows = tmux::run_tmux(&[
        "display-message",
        "-t",
        window_id,
        "-p",
        "#{session_windows}",
    ])
    .and_then(|s| s.trim().parse().ok());

    let session_attached = tmux::run_tmux(&[
        "display-message",
        "-t",
        window_id,
        "-p",
        "#{session_attached}",
    ])
    .and_then(|s| s.trim().parse().ok());

    if should_kill_window(records.as_deref(), session_windows, session_attached) {
        // Kill each role-tagged sidebar pane individually instead of
        // `kill-window` (audit 2026-11-26 M-cli-4): the listing proved
        // only sidebar panes remained, but a pane created between the
        // listing and the kill would be destroyed with the window.
        // Killing the panes actually seen leaves a raced-in pane alive;
        // when the last sidebar pane goes, tmux destroys the window —
        // and the session with its last window — exactly as
        // `kill-window` would.
        if let Some(records) = records.as_deref() {
            for record in records {
                if record.is_sidebar {
                    let _ = tmux::run_tmux(&["kill-pane", "-t", record.pane_id]);
                }
            }
        }
    }

    0
}

/// `list-panes` format for the pane-exited / after-kill-pane path: pane
/// id, role, layout index, active flag. None of them contains `|`
/// (pane ids are `%N`, role values are sanitized, index/active are
/// numeric), so `splitn(4, '|')` is exact.
fn pane_exit_format() -> String {
    format!(
        "#{{pane_id}}|#{{{}}}|#{{pane_index}}|#{{pane_active}}",
        tmux::PANE_ROLE
    )
}

/// Close-path `list-panes` format: pane id and role, for the sweeps that
/// only need to tell sidebar panes from the rest.
fn pane_id_role_format() -> String {
    format!("#{{pane_id}}|#{{{}}}", tmux::PANE_ROLE)
}

/// One pane record from [`pane_exit_format`] output.
#[derive(Debug, PartialEq, Eq)]
struct PaneExitRecord<'a> {
    pane_id: &'a str,
    is_sidebar: bool,
    /// `#{pane_index}` — the pane's position in the window's layout
    /// order. `None` when unparseable; such a record is never a focus
    /// restore candidate.
    index: Option<u32>,
    is_active: bool,
}

/// Parse [`pane_exit_format`] output. A line that cannot be split into
/// its four fields is treated as a non-sidebar pane with no index and no
/// active flag: the kill guard must never act on a listing it cannot
/// fully parse (an unparseable pane counts as a real pane to preserve),
/// and an unparseable listing disables the focus restore (the active
/// flag may be wrong).
fn parse_pane_exit_records(output: &str) -> Vec<PaneExitRecord<'_>> {
    output
        .lines()
        .map(|line| {
            let mut fields = line.splitn(4, '|');
            let pane_id = fields.next().unwrap_or("");
            let role = fields.next().unwrap_or("");
            let index = fields.next().and_then(|s| s.trim().parse().ok());
            let is_active = fields.next() == Some("1");
            let complete = !pane_id.is_empty() && line.matches('|').count() == 3;
            PaneExitRecord {
                pane_id,
                is_sidebar: complete && role == "sidebar",
                index: if complete { index } else { None },
                is_active: complete && is_active,
            }
        })
        .collect()
}

/// Decide which pane should receive focus after a pane left the window,
/// or `None` to leave focus alone. Extracted as a pure function so the
/// rule is directly unit-testable without a running tmux server.
///
/// tmux's own next-active pick after a pane dies (window.c
/// `window_lost_pane`) walks the recently-active stack and then
/// list-order adjacency — the sidebar competes in both, and because
/// `split-window -b` momentarily selects it at creation it sits in the
/// stack permanently. When that pick lands on the sidebar, keyboard
/// focus is trapped in the monitor while agent panes remain. The restore
/// hands focus to the visually-first agent pane (lowest
/// `#{pane_index}`): the pane beside the sidebar in the common
/// sidebar-plus-splits layout, and tmux's own "remaining pane" behavior
/// everywhere else.
///
/// Returns `None` when there is nothing to correct: no sidebar pane, no
/// agent pane, or an agent pane already active (the user's focus is
/// where it belongs — never steal it).
fn focus_restore_target<'a>(records: &[PaneExitRecord<'a>]) -> Option<&'a str> {
    // No agent pane: either the window is sidebar-only (auto-close owns
    // it) or the listing is empty — nothing to focus.
    if !records.iter().any(|record| !record.is_sidebar) {
        return None;
    }
    // No sidebar pane in the listing: not our window (or the sidebar
    // itself just left) — the active pane, whatever it is, is not
    // something we placed.
    if !records.iter().any(|record| record.is_sidebar) {
        return None;
    }
    // An agent pane already holds focus: tmux's pick was fine.
    if records
        .iter()
        .any(|record| !record.is_sidebar && record.is_active)
    {
        return None;
    }
    records
        .iter()
        .filter(|record| !record.is_sidebar && record.index.is_some())
        .min_by_key(|record| record.index)
        .map(|record| record.pane_id)
}

/// Close-path `list-panes` format: pane id, window id, role. None of
/// the three ever contains `|` (pane/window ids are `%N`/`@N`, and
/// option values are sanitized), so `splitn(3, '|')` is exact.
fn pane_window_role_format() -> String {
    format!("#{{pane_id}}|#{{window_id}}|#{{{}}}", tmux::PANE_ROLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_sidebar_pane_detects_sidebar_anywhere() {
        let output = "%1|pane\n%2|sidebar\n%3|pane";
        assert!(any_sidebar_pane(output));
    }

    #[test]
    fn any_sidebar_pane_returns_false_without_sidebar() {
        let output = "%1|pane\n%2|main";
        assert!(!any_sidebar_pane(output));
    }

    #[test]
    fn unique_window_paths_deduplicates_windows_and_keeps_spaces() {
        let output = "%1|/Users/me/My Project\n%1|/Users/me/My Project\n%2|/tmp/another project";
        assert_eq!(
            unique_window_paths(output),
            vec![
                ("%1".to_string(), "/Users/me/My Project".to_string()),
                ("%2".to_string(), "/tmp/another project".to_string()),
            ]
        );
    }

    #[test]
    fn unique_window_paths_skips_malformed_lines() {
        let output = "bad-line\n%1|/tmp";
        assert_eq!(
            unique_window_paths(output),
            vec![("%1".to_string(), "/tmp".to_string())]
        );
    }

    #[test]
    fn unique_window_paths_tolerates_the_role_suffix() {
        // The toggle-all listing carries `#{@pane_role}` as a third
        // field; the path must not swallow it.
        let output = "%1|/tmp/repo|sidebar\n%2|/tmp/other|";
        assert_eq!(
            unique_window_paths(output),
            vec![
                ("%1".to_string(), "/tmp/repo".to_string()),
                ("%2".to_string(), "/tmp/other".to_string()),
            ]
        );
    }

    #[test]
    fn windows_with_sidebars_picks_only_role_tagged_panes() {
        // M-cli-2: the sweep's has-sidebar set comes from its own
        // listing — only `sidebar`-tagged panes mark a window, and a
        // window with several panes is marked once.
        let output = "%1|/tmp/a|sidebar\n%2|/tmp/b|\n%1|/tmp/c|sidebar\n%3|/tmp/d|popup";
        let windows = windows_with_sidebars(output);
        assert_eq!(windows, HashSet::from(["%1".to_string()]));
    }

    // ─── sidebar placement ───────────────────────────────────────────

    #[test]
    fn sidebar_position_parses_right_only() {
        assert_eq!(
            SidebarPosition::from_setting("right"),
            SidebarPosition::Right
        );
        assert_eq!(
            SidebarPosition::from_setting(" RIGHT "),
            SidebarPosition::Right
        );
        assert_eq!(SidebarPosition::from_setting("left"), SidebarPosition::Left);
        assert_eq!(SidebarPosition::from_setting(""), SidebarPosition::Left);
        assert_eq!(
            SidebarPosition::from_setting("invalid"),
            SidebarPosition::Left
        );
    }

    #[test]
    fn target_pane_for_left_position_uses_leftmost_pane() {
        let output = "40 80 %3\n0 20 %1\n20 20 %2";

        assert_eq!(
            target_pane_for_position(output, SidebarPosition::Left),
            Some("%1".to_string())
        );
    }

    #[test]
    fn target_pane_for_right_position_uses_largest_right_edge() {
        let output = "0 20 %1\n20 20 %2\n40 80 %3";

        assert_eq!(
            target_pane_for_position(output, SidebarPosition::Right),
            Some("%3".to_string())
        );
    }

    #[test]
    fn target_pane_for_position_skips_malformed_lines() {
        let output = "bad-line\n0 nope %1\n12 30 %2";

        assert_eq!(
            target_pane_for_position(output, SidebarPosition::Left),
            Some("%2".to_string())
        );
        assert_eq!(target_pane_for_position("", SidebarPosition::Right), None);
    }

    #[test]
    fn split_window_flags_match_tmux_side_semantics() {
        assert_eq!(split_window_flags(SidebarPosition::Left), "-hfb");
        assert_eq!(split_window_flags(SidebarPosition::Right), "-hf");
    }

    // ─── layout save/restore ──────────────────────────────────────────

    #[test]
    fn saved_layout_option_format_round_trips_through_display_message() {
        // `saved_window_layout` interpolates the option name into a
        // format string: `#{@sidebar_saved_layout}` must expand the
        // window-scoped user option (verified by the tmux format
        // grammar — `#{...}` wraps the name verbatim).
        assert_eq!(tmux::SIDEBAR_SAVED_LAYOUT, "@sidebar_saved_layout");
        assert_eq!(
            format!("#{{{}}}", tmux::SIDEBAR_SAVED_LAYOUT),
            "#{@sidebar_saved_layout}"
        );
    }

    #[test]
    fn scheduled_restore_command_targets_window_and_quotes_layout() {
        // The inner format must be `##`-escaped: tmux expands formats in
        // a `run-shell` command before executing it, so a bare
        // `#{window_width}` would collapse to a stale literal (of
        // whatever pane was current at job creation) and the guard would
        // never match — surfacing as `'...' returned 1` on every close.
        // `##` reaches the inner `display-message` intact so the window
        // is measured at fire time. `|| true` keeps an intentionally
        // skipped restore from reporting a nonzero exit the same way.
        let command = scheduled_restore_command("@5", "b2c4,237x58,0,0[237x58,0,0,0]");
        assert_eq!(
            command,
            "sleep 0.3 && [ \"$(tmux display-message -t @5 -p '##{window_width}x##{window_height}')\" = \"237x58\" ] \
             && tmux select-layout -t @5 'b2c4,237x58,0,0[237x58,0,0,0]' \
             && tmux set -wu -t @5 -- @sidebar_saved_layout || true"
        );
    }

    #[test]
    fn scheduled_restore_command_without_dimensions_restores_unconditionally() {
        // A layout that defies tmux's own serialization grammar has no
        // size to guard with; the historical behavior (restore, and let
        // `select-layout` reject a drifted cell count) applies. The
        // trailing `|| true` silences that rejection for the same reason
        // as above: the snapshot is kept, nothing for the user to act on.
        let command = scheduled_restore_command("@5", "not-a-layout");
        assert_eq!(
            command,
            "sleep 0.3 && tmux select-layout -t @5 'not-a-layout' \
             && tmux set -wu -t @5 -- @sidebar_saved_layout || true"
        );
    }

    // ─── stale layout size guard ──────────────────────────────────────

    #[test]
    fn layout_dimensions_parses_size_after_checksum() {
        assert_eq!(
            layout_dimensions("b2c4,237x58,0,0[237x58,0,0,0]"),
            Some((237, 58))
        );
        // Nested cells (two panes) keep the same checksum,WxH prefix.
        assert_eq!(
            layout_dimensions("cebf,180x53,0,0{33x53,0,0,16,146x53,34,0,5}"),
            Some((180, 53))
        );
    }

    #[test]
    fn layout_dimensions_rejects_malformed_strings() {
        assert_eq!(layout_dimensions(""), None);
        assert_eq!(layout_dimensions("onlyonefield"), None);
        assert_eq!(layout_dimensions("chk,notdims,0,0"), None);
        assert_eq!(layout_dimensions("chk,180xnope,0,0"), None);
    }

    #[test]
    fn layout_dimensions_parses_json_layout_root_size() {
        // tmux 3.8 serializes `#{window_layout}` as a JSON tree; the
        // guard must read the window size from the root object or every
        // restore is rejected and toggle cycles drift (the regression
        // behind "closing the sidebar makes the neighbor pane wider").
        let multi = r#"{"V":2,"L":{"t":"h","w":178,"h":51,"x":0,"y":0,"c":[{"t":"p","w":89,"h":51,"x":0,"y":0,"l":1,"i":0,"I":"%0"},{"t":"v","w":88,"h":51,"x":90,"y":0,"c":[{"t":"p","w":88,"h":25,"x":90,"y":0,"l":0,"i":1,"I":"%1"},{"t":"p","w":88,"h":25,"x":90,"y":26,"a":true,"i":2,"I":"%2"}]}]}}"#;
        assert_eq!(layout_dimensions(multi), Some((178, 51)));
        let single = r#"{"V":2,"L":{"t":"p","w":178,"h":51,"x":0,"y":0,"a":true,"i":0,"I":"%0"}}"#;
        assert_eq!(layout_dimensions(single), Some((178, 51)));
    }

    #[test]
    fn layout_dimensions_rejects_malformed_json() {
        assert_eq!(layout_dimensions("{\"V\":2,\"L\":{\"t\":\"h\"}}"), None);
        assert_eq!(layout_dimensions("{not json"), None);
        // Child-cell sizes must not be mistaken for the root size: this
        // root has no "w"/"h" of its own.
        assert_eq!(
            layout_dimensions("{\"V\":2,\"L\":{\"c\":[{\"t\":\"p\",\"w\":89,\"h\":51}]}}"),
            None
        );
    }

    #[test]
    fn dimensions_match_accepts_json_layouts() {
        let layout = r#"{"V":2,"L":{"t":"h","w":178,"h":51,"x":0,"y":0,"c":[{"t":"p","w":89,"h":51,"x":0,"y":0,"i":0,"I":"%0"}]}}"#;
        assert!(dimensions_match("178x51", layout));
        // A window resized since the snapshot is still stale — the JSON
        // root's own "w" decides, not the nested cells.
        assert!(!dimensions_match("226x62", layout));
    }

    #[test]
    fn scheduled_restore_command_guards_with_json_layout_dimensions() {
        let command = scheduled_restore_command(
            "@5",
            r#"{"V":2,"L":{"t":"h","w":237,"h":58,"x":0,"y":0,"c":[]}}"#,
        );
        assert!(command.contains(r#""237x58""#), "{command}");
    }

    #[test]
    fn dimensions_match_requires_the_snapshot_size() {
        assert!(dimensions_match("226x62", "ba1d,226x62,0,0,0"));
        // The regression this guards: window grew past the snapshot after
        // a small client detached, and replaying pinned the panes at the
        // stale 180x52 cells inside the larger window.
        assert!(!dimensions_match("226x62", "b67d,180x52,0,0,0"));
        // Unresolvable current size (window gone / tmux hiccup) never
        // restores.
        assert!(!dimensions_match("", "ba1d,226x62,0,0,0"));
        assert!(!dimensions_match("226x62", "garbage"));
    }

    #[test]
    fn parse_sidebar_close_target_extracts_pane_and_window() {
        assert_eq!(
            parse_sidebar_close_target("%9|@5|sidebar"),
            Some(("%9".to_string(), "@5".to_string()))
        );
    }

    #[test]
    fn parse_sidebar_close_target_skips_regular_panes_and_malformed_lines() {
        assert_eq!(parse_sidebar_close_target("%1|@5|pane"), None);
        // `@pane_role` unset renders as an empty third field.
        assert_eq!(parse_sidebar_close_target("%1|@5|"), None);
        assert_eq!(parse_sidebar_close_target("%1|sidebar"), None);
        assert_eq!(parse_sidebar_close_target(""), None);
    }

    #[test]
    fn pane_window_role_format_has_three_fields() {
        assert_eq!(
            pane_window_role_format(),
            "#{pane_id}|#{window_id}|#{@pane_role}"
        );
    }

    // ─── auto-create decision (mode vs auto_create precedence) ───────

    #[test]
    fn auto_create_mode_open_forces_split_and_outranks_auto_create() {
        assert_eq!(
            auto_create_decision("open", "off"),
            AutoCreateDecision::ForceSplit
        );
        assert_eq!(
            auto_create_decision("open", "on"),
            AutoCreateDecision::ForceSplit
        );
        assert_eq!(
            auto_create_decision(" open ", "off"),
            AutoCreateDecision::ForceSplit
        );
    }

    #[test]
    fn auto_create_mode_closed_skips_and_outranks_auto_create() {
        assert_eq!(
            auto_create_decision("closed", "on"),
            AutoCreateDecision::Skip
        );
        assert_eq!(
            auto_create_decision("closed", "off"),
            AutoCreateDecision::Skip
        );
    }

    #[test]
    fn auto_create_unset_mode_falls_back_to_auto_create() {
        assert_eq!(auto_create_decision("", "on"), AutoCreateDecision::Default);
        assert_eq!(
            auto_create_decision("", ""),
            AutoCreateDecision::Default,
            "conf seeds @sidebar_auto_create; unset still defaults to create"
        );
        assert_eq!(auto_create_decision("", "off"), AutoCreateDecision::Skip);
        assert_eq!(
            auto_create_decision("garbage", "OFF"),
            AutoCreateDecision::Skip
        );
    }

    // ─── toggle-all dedupe ────────────────────────────────────────────

    #[test]
    fn duplicate_sidebar_targets_keeps_first_sidebar_per_window() {
        let output = "%1|@0|sidebar\n%2|@0|sidebar\n%3|@1|sidebar";
        assert_eq!(
            duplicate_sidebar_targets(output),
            vec![("%1".to_string(), "%2".to_string(), "@0".to_string())]
        );
    }

    #[test]
    fn duplicate_sidebar_targets_ignores_regular_panes_and_malformed_lines() {
        // Regular panes and malformed lines never count as the "first"
        // sidebar of a window, so they neither dedupe nor shield a
        // duplicate: %4 is still a duplicate of %2 on @0.
        let output = "%1|@0|pane\n%2|@0|sidebar\n%1|@0|\nbad\n%4|@0|sidebar";
        assert_eq!(
            duplicate_sidebar_targets(output),
            vec![("%2".to_string(), "%4".to_string(), "@0".to_string())]
        );
    }

    #[test]
    fn duplicate_sidebar_targets_empty_when_single_sidebar_per_window() {
        let output = "%1|@0|sidebar\n%2|@1|sidebar";
        assert!(duplicate_sidebar_targets(output).is_empty());
    }

    // ─── popup mode (mobile viewport) ─────────────────────────────────
    #[test]
    fn popup_max_width_defaults_on_missing_or_invalid_setting() {
        assert_eq!(popup_max_width_from_setting(""), 100);
        assert_eq!(popup_max_width_from_setting("   "), 100);
        assert_eq!(popup_max_width_from_setting("abc"), 100);
        assert_eq!(popup_max_width_from_setting("-5"), 100);
    }

    #[test]
    fn popup_max_width_parses_explicit_values() {
        assert_eq!(popup_max_width_from_setting("120"), 120);
        assert_eq!(popup_max_width_from_setting(" 80 "), 80);
        // Explicit zero disables popup mode.
        assert_eq!(popup_max_width_from_setting("0"), 0);
    }

    #[test]
    fn should_use_popup_true_below_default_threshold() {
        // Missing option → default 100 → narrow windows use the popup.
        assert!(should_use_popup_for_client("", 80, None));
        assert!(should_use_popup_for_client("", 99, None));
    }

    #[test]
    fn should_use_popup_false_at_or_above_threshold() {
        assert!(!should_use_popup_for_client("", 100, None));
        assert!(!should_use_popup_for_client("", 120, None));
    }

    #[test]
    fn should_use_popup_respects_custom_threshold() {
        assert!(should_use_popup_for_client("60", 59, None));
        assert!(!should_use_popup_for_client("60", 60, None));
    }

    #[test]
    fn should_use_popup_zero_threshold_disables_popup_mode() {
        assert!(!should_use_popup_for_client("0", 40, None));
    }

    #[test]
    fn should_use_popup_zero_window_width_keeps_split_pane() {
        // A failed `#{window_width}` query must not silently switch the
        // user's desktop sidebar into popup mode.
        assert!(!should_use_popup_for_client("", 0, None));
    }

    #[test]
    fn client_width_below_threshold_selects_popup_despite_wide_window() {
        // A phone client pressing the toggle on a window that is still
        // sized for a wide client (window-size latest catches up
        // asynchronously after the attach) must get the popup, not a
        // split that instantly degenerates.
        assert!(should_use_popup_for_client("", 320, Some(60)));
        assert!(should_use_popup_for_client("", 320, Some(99)));
    }

    #[test]
    fn client_width_at_or_above_threshold_keeps_split_pane() {
        assert!(!should_use_popup_for_client("", 320, Some(100)));
        assert!(!should_use_popup_for_client("", 320, Some(237)));
    }

    #[test]
    fn window_width_below_threshold_wins_even_for_wide_client() {
        // The window is the harder constraint: a 60-column window cannot
        // host a split sidebar no matter who is asking.
        assert!(should_use_popup_for_client("", 60, Some(320)));
    }

    #[test]
    fn zero_or_missing_client_width_keeps_window_only_decision() {
        // `--create-only` callers pass no client width; an unparseable or
        // zero expansion must not invent one.
        assert!(!should_use_popup_for_client("", 320, None));
        assert!(!should_use_popup_for_client("", 320, Some(0)));
    }

    #[test]
    fn zero_threshold_disables_client_popup_decision_too() {
        // @sidebar_popup_max_width = 0 means "always split", even for a
        // narrow client.
        assert!(!should_use_popup_for_client("0", 320, Some(60)));
    }

    #[test]
    fn narrow_client_hides_sidebar_below_threshold() {
        // The client-driven hide: a phone driving the window is direct
        // evidence of a small viewport, regardless of crossing memory.
        assert!(should_hide_for_narrow_client(Some(60), 100, true));
        assert!(should_hide_for_narrow_client(Some(99), 100, true));
    }

    #[test]
    fn wide_or_unknown_client_never_hides() {
        assert!(!should_hide_for_narrow_client(Some(100), 100, true));
        assert!(!should_hide_for_narrow_client(Some(320), 100, true));
        assert!(!should_hide_for_narrow_client(None, 100, true));
        assert!(!should_hide_for_narrow_client(Some(0), 100, true));
    }

    #[test]
    fn narrow_client_without_sidebar_is_a_noop() {
        assert!(!should_hide_for_narrow_client(Some(60), 100, false));
    }

    #[test]
    fn zero_threshold_disables_client_hide() {
        assert!(!should_hide_for_narrow_client(Some(60), 0, true));
    }

    #[test]
    fn popup_command_pins_active_pane_as_tmux_pane() {
        // Without this override the popup'd TUI never starts: display-popup
        // leaves TMUX_PANE unset, so main.rs's startup guard exits 1 and -E
        // closes the popup instantly (the "mobile toggle flashes and exits 1"
        // regression).
        let args = popup_command("@5", "~", "/bin/tmux-agent-sidebar", "%9");
        let expected = [
            "display-popup",
            "-E",
            "-w",
            "90%",
            "-h",
            "90%",
            "-d",
            "~",
            "-e",
            "SIDEBAR_POPUP=1",
            "-e",
            "TMUX_PANE=%9",
            "-t",
            "@5",
            "/bin/tmux-agent-sidebar",
        ];
        assert_eq!(args, expected);
    }

    #[test]
    fn popup_command_quotes_a_shell_unsafe_bin_path() {
        // The lone trailing positional is the shell-command — tmux runs it
        // via `sh -c` — so a path holding a space or metacharacter must
        // arrive quoted (audit 2026-11-19 C1). A safe path passes through
        // unquoted (see popup_command_pins_active_pane_as_tmux_pane).
        let args = popup_command("@5", "~", "/opt/my tools/bin", "");
        assert_eq!(args.last().map(String::as_str), Some("'/opt/my tools/bin'"));
    }

    #[test]
    fn popup_command_skips_tmux_pane_when_unresolved() {
        // Pane resolution failing means the window is already gone; the
        // launch itself will fail on the target, so do not pass a bogus
        // empty TMUX_PANE=.
        let args = popup_command("@5", "~", "/bin/tmux-agent-sidebar", "");
        assert!(
            !args.iter().any(|arg| arg.starts_with("TMUX_PANE=")),
            "unexpected TMUX_PANE override: {args:?}"
        );
        assert_eq!(
            args.last().map(String::as_str),
            Some("/bin/tmux-agent-sidebar")
        );
    }

    // ─── maintain-width (auto-hide on shrink) ─────────────────────────

    #[test]
    fn auto_hide_fires_on_downward_crossing_with_sidebar() {
        assert!(should_auto_hide(Some(120), 99, 100, true));
        // Last seen exactly at the threshold counts as "wide": a
        // split-pane sidebar is correct AT the threshold, only strictly
        // below it is popup territory.
        assert!(should_auto_hide(Some(100), 99, 100, true));
    }

    #[test]
    fn auto_hide_never_fires_without_a_downward_crossing() {
        // Staying below the threshold — the common case, since the hook
        // fires on every layout change while the window stays narrow.
        assert!(!should_auto_hide(Some(80), 79, 100, true));
        assert!(!should_auto_hide(Some(80), 80, 100, true));
        // Growing back above the threshold.
        assert!(!should_auto_hide(Some(80), 150, 100, true));
        // No movement at all.
        assert!(!should_auto_hide(Some(100), 100, 100, true));
    }

    #[test]
    fn auto_hide_requires_a_sidebar_pane() {
        // A crossing on a sidebar-less window only records the width.
        assert!(!should_auto_hide(Some(120), 80, 100, false));
    }

    // ─── @sidebar_width_max ──────────────────────────────────────────

    #[test]
    fn width_max_parses_positive_columns_only() {
        assert_eq!(width_max_from_setting("60"), 60);
        assert_eq!(width_max_from_setting(" 80 "), 80);
        // Unset, 0, and garbage all mean "no cap" — never a zero-width
        // sidebar.
        assert_eq!(width_max_from_setting(""), 0);
        assert_eq!(width_max_from_setting("0"), 0);
        assert_eq!(width_max_from_setting("wide"), 0);
        assert_eq!(width_max_from_setting("-5"), 0);
    }

    #[test]
    fn width_max_caps_the_resolved_cell_count() {
        assert_eq!(clamp_width_max(80, "60"), 60);
        assert_eq!(clamp_width_max(40, "60"), 40);
        assert_eq!(clamp_width_max(40, ""), 40);
        assert_eq!(clamp_width_max(40, "0"), 40);
        assert_eq!(clamp_width_max(40, "bogus"), 40);
    }

    #[test]
    fn width_max_below_one_column_clamps_to_the_cap() {
        // A cap of 1 is honored literally: the user asked for a sliver.
        assert_eq!(clamp_width_max(80, "1"), 1);
    }

    #[test]
    fn auto_hide_skips_when_no_last_width_recorded() {
        // Nothing recorded yet (fresh install, option cleared): no
        // crossing is provable, so never hide.
        assert!(!should_auto_hide(None, 80, 100, true));
    }

    #[test]
    fn auto_hide_skips_on_query_failure_or_disabled_popup() {
        // A failed `#{window_width}` query (parsed as 0) must not hide a
        // live sidebar on a transient tmux hiccup.
        assert!(!should_auto_hide(Some(120), 0, 100, true));
        // `@sidebar_popup_max_width` = 0 disables popup mode outright:
        // there is no threshold to cross and no popup the next toggle
        // could open, so the split pane stays.
        assert!(!should_auto_hide(Some(120), 80, 0, true));
    }

    #[test]
    fn auto_hide_threshold_defaults_from_popup_max_width() {
        // The threshold is resolved through popup_max_width_from_setting,
        // so an unset/invalid `@sidebar_popup_max_width` falls back to
        // the default of 100 and the crossing compares against that.
        let threshold = popup_max_width_from_setting("");
        assert!(should_auto_hide(Some(100), 99, threshold, true));
        assert!(!should_auto_hide(Some(99), 98, threshold, true));
        let zero = popup_max_width_from_setting("0");
        assert!(!should_auto_hide(Some(50), 40, zero, true));
    }

    #[test]
    fn auto_hide_setting_defaults_on_and_rejects_non_on() {
        assert!(auto_hide_enabled(""), "unset option means default on");
        assert!(auto_hide_enabled("on"));
        assert!(
            auto_hide_enabled("  ON  "),
            "case-insensitive, trim-tolerant"
        );
        assert!(!auto_hide_enabled("off"));
        assert!(!auto_hide_enabled("0"));
        assert!(!auto_hide_enabled("garbage"));
    }

    // ─── auto-hide restore direction ─────────────────────────────────

    #[test]
    fn restore_fires_on_upward_crossing_with_marker() {
        // The window regrew past the threshold (the phone went away and
        // the desktop client became the latest one) after an auto-hide.
        assert!(should_restore_sidebar(
            true,
            Some(80),
            120,
            100,
            None,
            false
        ));
    }

    #[test]
    fn restore_needs_the_marker() {
        // A manual close or toggle-all sweep left no marker: never
        // second-guessed.
        assert!(!should_restore_sidebar(
            false,
            Some(80),
            120,
            100,
            None,
            false
        ));
    }

    #[test]
    fn restore_fires_for_a_wide_client_without_a_crossing() {
        // No crossing memory at all, but a desktop client selected the
        // window — the direct inverse of the narrow-client hide, for
        // windows that stayed wide while hidden.
        assert!(should_restore_sidebar(
            true,
            None,
            120,
            100,
            Some(180),
            false
        ));
        // Crossing memory pointing the wrong way (the window was
        // already wide when last observed, so no crossing) still allows
        // the wide-client trigger.
        assert!(should_restore_sidebar(
            true,
            Some(150),
            120,
            100,
            Some(180),
            false
        ));
    }

    #[test]
    fn restore_ignores_narrow_clients_and_narrow_windows() {
        // A phone client still driving: no restore.
        assert!(!should_restore_sidebar(
            true,
            None,
            120,
            100,
            Some(60),
            false
        ));
        // The window itself is still narrow (window-size smallest with
        // the phone attached): the split would degenerate immediately.
        assert!(!should_restore_sidebar(
            true,
            Some(80),
            90,
            100,
            Some(180),
            false
        ));
    }

    #[test]
    fn restore_skips_without_a_trigger() {
        // Server-side churn while the window is wide, no client context,
        // no crossing recorded.
        assert!(!should_restore_sidebar(true, None, 120, 100, None, false));
        // Not an upward crossing (the window was already wide).
        assert!(!should_restore_sidebar(
            true,
            Some(150),
            120,
            100,
            None,
            false
        ));
        // A zero-width client is a failed query, not a signal.
        assert!(!should_restore_sidebar(
            true,
            None,
            120,
            100,
            Some(0),
            false
        ));
    }

    #[test]
    fn restore_requires_no_existing_sidebar() {
        assert!(!should_restore_sidebar(
            true,
            Some(80),
            120,
            100,
            None,
            true
        ));
    }

    #[test]
    fn restore_suppressed_on_zero_threshold_or_width() {
        assert!(!should_restore_sidebar(true, Some(80), 120, 0, None, false));
        assert!(!should_restore_sidebar(true, Some(80), 0, 100, None, false));
    }

    // ─── responsive auto-hide is stateless ───────────────────────────

    #[test]
    fn create_only_skip_is_overridden_by_force_split() {
        // The toggle-all sweep passes `--force-split`: a recorded
        // `closed` mode must not veto an explicit "create now".
        assert!(create_only_skips(&AutoCreateDecision::Skip, false));
        assert!(!create_only_skips(&AutoCreateDecision::Skip, true));
        assert!(!create_only_skips(&AutoCreateDecision::ForceSplit, false));
        assert!(!create_only_skips(&AutoCreateDecision::Default, true));
    }

    // ─── should_kill_window / parse_pane_exit_records / focus_restore_target ──

    #[test]
    fn parse_pane_exit_records_extracts_fields() {
        let records = parse_pane_exit_records("%1|sidebar|0|1\n%2|pane|1|0\n%3||2|0");
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].pane_id, "%1");
        assert!(records[0].is_sidebar);
        assert_eq!(records[0].index, Some(0));
        assert!(records[0].is_active);
        assert_eq!(records[1].pane_id, "%2");
        assert!(!records[1].is_sidebar);
        assert_eq!(records[1].index, Some(1));
        assert!(!records[1].is_active);
        // `@pane_role` unset renders as an empty role: a regular pane.
        assert_eq!(records[2].pane_id, "%3");
        assert!(!records[2].is_sidebar);
        assert_eq!(records[2].index, Some(2));
    }

    #[test]
    fn parse_pane_exit_records_treats_truncated_lines_as_preserved_non_sidebar() {
        // A truncated record (fewer than four fields) must count as
        // non-sidebar — the kill guard never acts on a listing it cannot
        // fully parse — and must carry no index or active flag so it can
        // neither receive nor claim focus.
        let records = parse_pane_exit_records("%1|sidebar|0|1\nsidebar");
        assert!(records[0].is_sidebar);
        assert!(!records[1].is_sidebar);
        assert_eq!(records[1].index, None);
        assert!(!records[1].is_active);
    }

    #[test]
    fn should_kill_window_kills_when_only_sidebar_and_other_windows_exist() {
        // Classic intended path: sidebar alone in a window, session has
        // other windows to fall back on. Attached-client count is
        // irrelevant because killing this window does not end the
        // session.
        let only_sidebar = parse_pane_exit_records("%1|sidebar|0|1");
        assert!(should_kill_window(Some(&only_sidebar), Some(2), None));
        assert!(should_kill_window(Some(&only_sidebar), Some(2), Some(0)));
        assert!(should_kill_window(Some(&only_sidebar), Some(2), Some(5)));
    }

    #[test]
    fn should_kill_window_skips_when_non_sidebar_pane_remains() {
        // Another pane with `@pane_role` explicitly set to something
        // non-sidebar (e.g. a spawn-marked pane) keeps the window alive.
        assert!(!should_kill_window(
            Some(&parse_pane_exit_records("%1|sidebar|0|1\n%2|pane|1|0")),
            Some(5),
            Some(1)
        ));
        // `@pane_role` unset renders as an empty role — that pane is a
        // regular user pane, not a sidebar, so the window must stay.
        assert!(!should_kill_window(
            Some(&parse_pane_exit_records("%1|sidebar|0|1\n%2||1|0")),
            Some(5),
            Some(1)
        ));
        assert!(!should_kill_window(
            Some(&parse_pane_exit_records("%1||0|0\n%2|sidebar|1|0")),
            Some(5),
            Some(1)
        ));
    }

    #[test]
    fn should_kill_window_skips_when_list_panes_failed() {
        // `list-panes` failure must never be treated as "window is empty" —
        // that used to let a busy-tmux race kill a live window.
        assert!(!should_kill_window(None, Some(5), Some(1)));
    }

    #[test]
    fn should_kill_window_skips_when_list_panes_empty() {
        // Whitespace-only output (e.g. window already gone) must not
        // trigger a kill either.
        assert!(!should_kill_window(
            Some(&parse_pane_exit_records("")),
            Some(5),
            Some(1)
        ));
        assert!(!should_kill_window(
            Some(&parse_pane_exit_records("   \n")),
            Some(5),
            Some(1)
        ));
    }

    #[test]
    fn should_kill_window_kills_last_window_when_single_client_attached() {
        // One client attached to a single-window session: destroying
        // the session only detaches the same client that just kept the
        // session alive, which matches tmux's standard `exit` behaviour
        // on the last pane — the user expects the sidebar to go with it.
        assert!(should_kill_window(
            Some(&parse_pane_exit_records("%1|sidebar|0|1")),
            Some(1),
            Some(1)
        ));
    }

    #[test]
    fn should_kill_window_kills_last_window_when_detached() {
        // No clients attached: killing the session harms no one, and
        // a stranded sidebar in a detached session is pointless anyway.
        assert!(should_kill_window(
            Some(&parse_pane_exit_records("%1|sidebar|0|1")),
            Some(1),
            Some(0)
        ));
    }

    #[test]
    fn should_kill_window_preserves_last_window_when_multiple_clients_attached() {
        // Core regression guard (0dc6e99): killing the last window of
        // a session drops every attached client. With multiple terminal
        // tabs sharing a single `main` session, that manifested as every
        // tab dying at once. Keep the sidebar stranded rather than nuke
        // the session.
        assert!(!should_kill_window(
            Some(&parse_pane_exit_records("%1|sidebar|0|1")),
            Some(1),
            Some(2)
        ));
        assert!(!should_kill_window(
            Some(&parse_pane_exit_records("%1|sidebar|0|1")),
            Some(1),
            Some(7)
        ));
    }

    #[test]
    fn should_kill_window_preserves_last_window_when_attached_query_failed() {
        // Without knowing how many clients are attached we cannot prove
        // the kill is safe. Better a lingering sidebar pane than a
        // mass-disconnect.
        assert!(!should_kill_window(
            Some(&parse_pane_exit_records("%1|sidebar|0|1")),
            Some(1),
            None
        ));
    }

    #[test]
    fn should_kill_window_skips_when_session_windows_query_failed() {
        // If we cannot prove the session has other windows, err on the
        // side of preservation. Better to leave a lingering sidebar
        // pane than to destroy a live workspace.
        assert!(!should_kill_window(
            Some(&parse_pane_exit_records("%1|sidebar|0|1")),
            None,
            Some(1)
        ));
        assert!(!should_kill_window(
            Some(&parse_pane_exit_records("%1|sidebar|0|1")),
            Some(0),
            Some(1)
        ));
    }

    // ─── focus_restore_target ──────────────────────────────────────────

    #[test]
    fn focus_restore_picks_the_lowest_index_agent_pane() {
        // Sidebar holds focus after a pane left: hand it to the
        // visually-first agent pane.
        let records = parse_pane_exit_records("%1|sidebar|0|1\n%2|pane|1|0\n%3|pane|2|0");
        assert_eq!(focus_restore_target(&records), Some("%2"));
    }

    #[test]
    fn focus_restore_skips_unparseable_index_records() {
        // A truncated record has no index; the lowest *known* index
        // among the parseable agent panes wins.
        let records = parse_pane_exit_records("%1|sidebar|0|1\ntruncated\n%3|pane|2|0");
        assert_eq!(focus_restore_target(&records), Some("%3"));
        // Only unparseable records: nothing trustworthy to focus.
        let records = parse_pane_exit_records("%1|sidebar|0|1\ntruncated");
        assert_eq!(focus_restore_target(&records), None);
    }

    #[test]
    fn focus_restore_is_a_noop_when_an_agent_pane_is_active() {
        // tmux's own pick landed on a real pane: never steal focus.
        let records = parse_pane_exit_records("%1|sidebar|0|0\n%2|pane|1|1\n%3|pane|2|0");
        assert_eq!(focus_restore_target(&records), None);
    }

    #[test]
    fn focus_restore_is_a_noop_without_a_sidebar() {
        // Not our window (or the sidebar itself just left): the active
        // pane is not something we placed.
        let records = parse_pane_exit_records("%1|pane|0|1\n%2|pane|1|0");
        assert_eq!(focus_restore_target(&records), None);
    }

    #[test]
    fn focus_restore_is_a_noop_without_agent_panes() {
        // Sidebar-only window: auto-close owns the teardown, and there
        // is nothing left to focus.
        let records = parse_pane_exit_records("%1|sidebar|0|1");
        assert_eq!(focus_restore_target(&records), None);
    }

    #[test]
    fn focus_restore_is_a_noop_on_an_empty_listing() {
        assert_eq!(focus_restore_target(&parse_pane_exit_records("")), None);
    }
}
