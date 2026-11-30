use crate::cli::plugin_state;
use crate::session;
use crate::state::AppState;
use crate::ui;

/// Construct and prime the initial [`AppState`] before the event loop starts.
///
/// Equivalent to the original `run_app` prelude in `src/main.rs`: installs the
/// color theme/icons from tmux options, loads global filter state, resolves
/// the Claude plugin install version once at startup, seeds session names
/// synchronously so `/rename` labels render on the first frame, and performs
/// the single startup refresh pass.
pub(super) fn init_state(tmux_pane: String) -> AppState {
    let mut state = AppState::new(tmux_pane);
    state.theme = ui::colors::ColorTheme::from_tmux();
    state.icons = ui::icons::StatusIcons::from_tmux();
    // The `toggle` subcommand launches the sidebar inside a tmux popup on
    // narrow (mobile) viewports with `SIDEBAR_POPUP=1`. Popup mode forces
    // window-active/focused semantics so the compact viewport stays readable.
    state.popup_mode = std::env::var("SIDEBAR_POPUP").as_deref() == Ok("1");
    state.global.load_from_tmux();
    // Landing defaults (`@sidebar_default_*`) apply only to values no
    // live tmux option carries yet; see GlobalState::apply_default_view.
    state.global.apply_default_view_from_tmux();
    // Hold the stale-repo-filter reset for the git-info cold window
    // (audit B-15): the refresh below groups with an empty
    // `git_info_cache`, so worktree/subdir panes group under raw cwd
    // basenames and an active `@sidebar_repo_filter` would read as
    // stale and get globally wiped. The event loop releases the hold
    // when the git-info worker's first reply merges.
    state.global.hold_repo_filter_reset();
    // Load the shared manual TODO list. Every sidebar instance reads the
    // same file; `None` (no usable $HOME / $XDG_STATE_HOME) keeps it in
    // memory for this process.
    state.todos.attach(crate::paths::state_dir());
    // The panel's open/closed state is shared by default (`global` scope),
    // so a sidebar opened after the user opened the TODO panel in another
    // session lands with the panel already visible.
    state.sync_todo_visibility();
    // The project TODO section is shared too (always-global): a sidebar
    // opened after the user closed the section in another window lands
    // with it closed.
    state.sync_project_todos_visibility();
    // Populate session names synchronously before the refresh so
    // `/rename`-assigned labels show up on the very first frame —
    // `refresh` applies the map to every pane at the end of each pass.
    let scanned = session::scan_session_names();
    state.sessions.names = scanned.names;
    state.sessions.derived = scanned.derived;
    state.refresh();
    // Sync the TUI pane's reported cwd to the window's real panes (see
    // `track_own_pane_cwd`) from the very first snapshot, so a sidebar
    // opened from a stray directory never renames its window after it.
    state.apply_own_pane_cwd();

    // Reconcile the cursor against this window's tmux context, in every
    // mode. A popup needs it because it never sees the event loop's
    // focus-gain transition: it has no pane of its own, `TMUX_PANE` is
    // pinned to the window's active pane at popup-open time, and
    // `refresh` forces `sidebar_focused` true from this first pass on.
    // Pane mode needs it because the sidebar opens unfocused (`toggle`
    // restores focus to the pre-split pane), so the row adopted from the
    // shared `@sidebar_cursor` is just a placeholder indexing some other
    // window's list — reconciling here keeps it from ever being the
    // cursor this sidebar carries. When the context pane is unknown or
    // filtered out the call is a no-op and the adopted shared row rides
    // along, which is the intended landing behavior.
    state.select_focused_context_row();

    // Resolve the installed Claude Code plugin status once at startup,
    // matching the version_notice pattern. Restart the sidebar after a
    // /plugin install, /plugin uninstall, or /plugin update to pick up
    // the new state.
    state.notices.claude_plugin_status = plugin_state::installed_plugin_status();
    // Likewise resolve whether the user still has legacy
    // tmux-agent-sidebar/hook.sh entries in ~/.claude/settings.json so
    // the notices popup can warn about duplicate hook execution.
    state.notices.claude_settings_has_residual_hooks =
        plugin_state::claude_settings_has_residual_hooks();
    // The `@sidebar_agents` allow-list narrows which agents the notices
    // system evaluates (e.g. `set -g @sidebar_agents "claude,opencode"`
    // silences the Codex missing-hooks warning for non-Codex users).
    // Empty/unset means "evaluate every supported agent".
    state.notices.enabled_agents = crate::state::parse_enabled_agents(
        crate::tmux::get_option(crate::tmux::SIDEBAR_AGENTS).as_deref(),
    );
    // Notice inputs are static after the two lines above, so compute
    // them once here instead of from the per-tick refresh loop. This
    // also decouples the ⓘ badge from `focused_pane_id`, so killing
    // the last agent pane no longer drops outstanding setup warnings.
    state.refresh_notices();

    state
}
