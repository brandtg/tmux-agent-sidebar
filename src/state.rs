use std::collections::HashMap;
use std::time::Instant;

use crate::ui::colors::ColorTheme;
use crate::ui::icons::StatusIcons;

mod chyron;
mod filter;
mod focus;
mod global;
mod layout;
mod notices;
mod pane_runtime;
mod popup;
mod project_todo;
mod refresh;
mod scroll;
mod search;
mod session;
mod timers;
mod todo;

pub use chyron::{
    CHYRON_END_HOLD_FRAMES, CHYRON_FADE_FRAMES, CHYRON_FLASH_FRAMES, CHYRON_FRAME,
    CHYRON_HOLD_FRAMES, CHYRON_LINGER_FRAMES, ChyronEvent, ChyronKind, ChyronPhase, ChyronState,
};
pub use filter::RepoFilter;
pub use focus::{Focus, FocusState};
pub use global::{GlobalState, GroupBy, TodoScope};
pub use layout::{
    FrameLayout, GroupHeaderTarget, GroupStart, HELP_BUTTON_MIN_WIDTH, HELP_BUTTON_WIDTH,
    OVERVIEW_BUTTON_WIDTH, RemoveConfirmTarget, RepoSpawnTarget, RowTarget, SpawnModalTarget,
    SpawnRemoveTarget, TodoRowTarget, WindowHeaderTarget,
};
pub(crate) use notices::debug_forced_display;
pub(crate) use notices::parse_enabled_agents;
pub use notices::{ClaudePluginNotice, NoticesCopyTarget, NoticesMissingHookGroup, NoticesState};
pub use pane_runtime::{PaneRuntimeMap, PaneRuntimeState, WindowFinished};
pub(crate) use popup::HelpCachedLine;
pub use popup::{PopupOpResult, PopupState, RemoveConfirmChoice, SpawnField, SpawnModalAction};
pub use project_todo::ProjectTodoState;
#[cfg(test)]
pub(crate) use refresh::{TaskProgressDecision, classify_task_progress};
pub use scroll::{ScrollState, ScrollStates};
pub use search::SearchState;
pub use session::SessionNamesState;
pub use timers::RefreshTimers;
pub use todo::{TodoEdit, TodoState};

/// Severity of a flash banner message, chosen by the reporter at the
/// call site. The renderer never re-derives it from the text (audit
/// 2026-11-25 L-UI-3: substring sniffing painted a success message
/// mentioning "failed" red).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashKind {
    /// Neutral or positive feedback.
    Info,
    /// Failure feedback.
    Error,
}

/// One flash banner entry: what to say, how to color it, and when it
/// stops showing.
#[derive(Debug, Clone)]
pub struct Flash {
    pub kind: FlashKind,
    pub text: String,
    pub expires: Instant,
}

pub struct AppState {
    pub now: u64,
    pub repo_groups: Vec<crate::group::RepoGroup>,
    /// Non-agent windows sharing a repo with the listed agents, keyed by
    /// the same repo key as `repo_groups`. Rebuilt every refresh.
    pub other_windows: indexmap::IndexMap<String, Vec<crate::group::OtherWindow>>,
    /// Sidebar focus + pane focus tracking (sidebar_focused, focus,
    /// focused_pane_id, prev_focused_pane_id).
    pub focus_state: FocusState,
    /// Transient one-line status banner for spawn / remove feedback,
    /// with the severity the reporter picked. Cleared by `take_flash`
    /// once the deadline passes.
    pub flash: Option<Flash>,
    pub spinner_frame: usize,
    /// Frame-scoped render output (pane_row_targets, line_to_row,
    /// menu_button_col). Rewritten every frame by
    /// the UI layer; consumed by mouse/keyboard handlers before the
    /// next render.
    pub layout: FrameLayout,
    pub tmux_pane: String,
    /// Scroll offsets for the agents list.
    pub scrolls: ScrollStates,
    pub theme: ColorTheme,
    pub icons: StatusIcons,
    /// Resolved git metadata per pane working directory, maintained by
    /// `git_info_poll_loop` (a background thread) and consumed by
    /// `group_panes_by_repo`. The first snapshot primes it synchronously;
    /// afterwards the render thread never spawns git for grouping.
    pub git_info_cache: HashMap<String, crate::group::PaneGitInfo>,
    /// Port-scan targets queued by `queue_port_scan_if_due`, drained by
    /// the event loop into the port-scan worker thread.
    pub pending_port_scan: Option<Vec<crate::port::PaneScanTarget>>,
    /// Antigravity pane ids (status `running`) queued for the approval-
    /// prompt capture scan. See [`AppState::queue_approval_scan_if_due`].
    /// Antigravity panes queued for the approval-prompt capture scan,
    /// each with its snapshot-time status (`true` = was waiting — the
    /// worker heals only these, audit 2026-11-25 M-state-4).
    pub pending_approval_scan: Option<Vec<(String, bool)>>,
    pub pane_states: PaneRuntimeMap,
    /// Periodic-refresh clocks (port scan, session-name scan, filter
    /// debounce, port-scan first-run flag).
    pub timers: RefreshTimers,
    /// Current popup state. At most one popup is open at a time; the enum
    /// variant encodes both which popup is open and its per-popup data.
    pub popup: PopupState,
    /// Sender for popup-driven worktree operations (spawn/remove) and
    /// popup-free worker ops (resume launches). The event loop wires it
    /// before the first frame; results come back on its receiver and
    /// are applied via [`AppState::apply_popup_op_result`]. `None` in
    /// unit-test builds, where dispatch is a no-op so no real git/tmux
    /// side effects fire.
    pub popup_op_tx: Option<std::sync::mpsc::Sender<PopupOpResult>>,
    /// Monotonic counter of dispatched popup ops. Each `start_popup_op`
    /// stamps its worker's result with the next value so a late result
    /// can be told apart from the op the popup is waiting for now
    /// (audit 2026-11-25 M-state-1).
    pub popup_op_seq: u64,
    /// The op id whose result may still mutate the popup: set when an
    /// op dispatches, cleared when its result applies or the popup is
    /// closed / replaced. A result carrying any other id is stale.
    pub popup_op_active: Option<u64>,
    /// All fields related to the ⓘ notices button and its popup — the button
    /// click region, cached hook/plugin diagnostics, per-agent copy targets,
    /// and the transient "copied" feedback label.
    pub notices: NoticesState,
    /// Update notice shown when a newer GitHub release is available.
    pub version_notice: Option<crate::version::UpdateNotice>,
    /// Shared state across sidebar instances, persisted to tmux global variables.
    pub global: GlobalState,
    /// Local text search over the agent list (`/`). Not shared across
    /// sidebar instances: the query is transient, and broadcasting it on
    /// every keystroke would refresh every open sidebar.
    pub search: SearchState,
    /// The top-row event channel: the most recent agent transition
    /// (turn finished / waiting / failed), rendered with a flash →
    /// fade → rest lifecycle. Transient like [`Self::search`].
    pub chyron: ChyronState,
    /// The group that swallowed the cursor. When every row the cursor
    /// could sit on is hidden behind collapsed headers,
    /// `selected_group_name()` has nothing to resolve against
    /// (`group_starts` only holds groups with visible rows) — this
    /// remembers the last group the cursor was inside, the way vim
    /// keeps the cursor line inside a closed fold, so `z` keeps
    /// toggling the right fold. Set when a fold takes the cursor's
    /// group; cleared by `rebuild_row_targets` the moment the cursor is
    /// back on a visible row, and across an empty list it survives only
    /// while the emptiness is fold-made (a filter- or search-emptied
    /// list clears it — audit 2026-11-21 F-13). Transient, like the
    /// cursor itself.
    pub collapsed_cursor_group: Option<String>,
    /// Manual TODO list panel: shared item list (backed by a file) plus
    /// selection and add-line buffer. Panel visibility follows the shared
    /// `@sidebar_todo_visible` flag by default.
    pub todos: TodoState,
    /// Project TODO section: the checklist file at the root of the
    /// focused project's repo, stacked above the manual panel and
    /// toggled by editing the file in place. Visibility follows the
    /// shared `@sidebar_project_todos_visible` flag (on by default).
    pub project_todos: ProjectTodoState,
    /// Maps session_id → session name, refreshed periodically by
    /// `session_poll_loop` (Claude `/rename` labels plus Hermes session
    /// titles).
    ///
    /// The map is re-applied to every pane on every tick: `apply_session_snapshot`
    /// rebuilds `repo_groups` with an empty `session_name`, so `refresh` has to
    /// re-apply the map each pass whether or not it changed. The walk itself is
    /// one HashMap lookup per pane; the filesystem scan lives in the polling
    /// thread.
    pub sessions: SessionNamesState,
    /// Running inside a tmux popup on a narrow (mobile) viewport. Set by
    /// the `toggle` subcommand via `SIDEBAR_POPUP=1`. The popup anchors to
    /// the window's active pane but always holds keyboard focus itself, so
    /// popup mode also forces window-active/focused semantics to keep the
    /// compact viewport readable.
    pub popup_mode: bool,
    /// Popup-local compact-density override, set by the `c` key while
    /// running in popup mode. `None` means "the popup default", which is
    /// compact on (M-01 2026-12-08: a phone viewport spends its rows on
    /// agents, not on three-line cards). The override deliberately never
    /// touches the shared `@sidebar_compact` option: a popup-local
    /// toggle must not broadcast to desktop sidebars, and the option
    /// sync (`GlobalState::apply_options`) would otherwise overwrite the
    /// forced default on the next frame. Desktop sidebars never read
    /// this field.
    pub popup_compact_override: Option<bool>,
    /// Whether the sidebar's window currently contains no pane other than
    /// the sidebar's own pane. Recomputed on every session snapshot;
    /// always false in popup mode (a popup has no pane of its own). The
    /// event loop self-closes the instance on this — a stranded sidebar
    /// would otherwise render full-window — because the pane-exited
    /// hook's `#{window_id}` expansion is unreliable: when the exiting
    /// pane is removed before the hook's format runs, it expands
    /// against the session's current window instead of the exited
    /// pane's window.
    pub window_has_no_other_panes: bool,
    /// The path the TUI's own pane should report as its working directory,
    /// recorded by the refresh loop (`state::refresh::track_own_pane_cwd`).
    /// tmux's `automatic-rename` derives the window name from the active
    /// pane's `pane_current_path`, so whenever the user focuses the sidebar
    /// the window would be renamed after the sidebar pane's own directory —
    /// the pane it happened to be opened from, not the window's real work.
    /// The app layer chdirs the TUI process to this path after every
    /// applied snapshot (`state::refresh::apply_own_pane_cwd`), making the
    /// sidebar pane invisible to the window's auto-name. `None` until the
    /// first snapshot with a real pane resolves one.
    pub own_pane_cwd: Option<String>,
    /// Set when the user presses `q` anywhere in the TUI. The event loop
    /// checks this after draining input and exits; `display-popup -E`
    /// tears the popup down when the process exits, and the pane-mode
    /// sidebar pane closes with the process.
    pub quit_requested: bool,
    /// Set by key handlers that changed a grouping-affecting value and
    /// want the next snapshot fetched immediately instead of waiting for
    /// the periodic tick. The event loop fires a snapshot request for it
    /// and clears it — the apply lands one loop iteration later, off the
    /// input thread (the `s` regroup used to run the whole sync refresh —
    /// `list-panes` *and* the process `ps` — inline on the keypress, the
    /// worst single-keystroke stall in the app; audit 2026-11-16 J5).
    pub snapshot_now: bool,
}

impl AppState {
    pub fn new(tmux_pane: String) -> Self {
        let global = GlobalState::new(tmux_pane.clone());
        Self {
            now: 0,
            repo_groups: vec![],
            other_windows: indexmap::IndexMap::new(),
            focus_state: FocusState::new(),
            flash: None,
            spinner_frame: 0,
            layout: FrameLayout::default(),
            tmux_pane,
            scrolls: ScrollStates::default(),
            theme: ColorTheme::default(),
            icons: StatusIcons::default(),
            git_info_cache: HashMap::new(),
            pending_port_scan: None,
            pending_approval_scan: None,
            pane_states: PaneRuntimeMap::new(),
            timers: RefreshTimers::default(),
            popup: PopupState::None,
            popup_op_tx: None,
            popup_op_seq: 0,
            popup_op_active: None,
            notices: NoticesState::default(),
            version_notice: None,
            global,
            search: SearchState::default(),
            chyron: ChyronState::default(),
            collapsed_cursor_group: None,
            todos: TodoState::default(),
            project_todos: ProjectTodoState::default(),
            sessions: SessionNamesState::default(),
            popup_mode: false,
            popup_compact_override: None,
            window_has_no_other_panes: false,
            own_pane_cwd: None,
            quit_requested: false,
            snapshot_now: false,
        }
    }

    // ─── Row density ─────────────────────────────────────────────────

    /// The density the agent list renders at: the shared compact flag
    /// on the desktop; compact-on by default in popup mode, with the
    /// popup-local `c` override on top (M-01 2026-12-08). Every density
    /// branch — row collection and wheel-scroll granularity — reads
    /// this instead of `global.compact`, so the secondary behaviors
    /// (remove-marker placement, one-line scroll notch) follow the
    /// rendered rows automatically.
    pub fn effective_compact(&self) -> bool {
        if self.popup_mode {
            self.popup_compact_override.unwrap_or(true)
        } else {
            self.global.compact
        }
    }

    /// The `c` key. On the desktop this flips and broadcasts the shared
    /// `@sidebar_compact` option (`GlobalState::toggle_compact`). In
    /// popup mode it flips only the popup-local override: the popup is
    /// an ephemeral view, the shared option is server-global, and a
    /// phone toggle must not leak to — or be reverted by the option
    /// sync of — desktop sidebars.
    pub fn toggle_compact_view(&mut self) {
        if self.popup_mode {
            let current = self.effective_compact();
            self.popup_compact_override = Some(!current);
        } else {
            self.global.toggle_compact();
        }
    }

    // ─── Flash banner ────────────────────────────────────────────────

    /// Neutral or positive feedback.
    pub fn set_flash(&mut self, msg: impl Into<String>) {
        self.set_flash_kind(FlashKind::Info, msg);
    }

    /// Failure feedback. The severity travels with the message instead
    /// of being sniffed out of the text at render time (audit
    /// 2026-11-25 L-UI-3).
    pub fn set_flash_error(&mut self, msg: impl Into<String>) {
        self.set_flash_kind(FlashKind::Error, msg);
    }

    fn set_flash_kind(&mut self, kind: FlashKind, msg: impl Into<String>) {
        self.flash = Some(Flash {
            kind,
            text: msg.into(),
            expires: std::time::Instant::now() + std::time::Duration::from_secs(4),
        });
    }

    /// Return the current flash (severity + text) if still valid,
    /// clearing it once the deadline passes. Called by the UI once per
    /// frame.
    pub fn take_flash(&mut self) -> Option<(FlashKind, String)> {
        match &self.flash {
            Some(flash) if std::time::Instant::now() < flash.expires => {
                Some((flash.kind, flash.text.clone()))
            }
            Some(_) => {
                self.flash = None;
                None
            }
            None => None,
        }
    }

    /// Whether the flash banner is still inside its display window — i.e.
    /// painted over the agents panel's bottom row. Click routing uses
    /// this to keep the covered row inert (see
    /// `FrameLayout::flash_rect`); `take_flash` only reports the text and
    /// must not consume the banner.
    pub fn flash_showing(&self) -> bool {
        matches!(&self.flash, Some(flash) if std::time::Instant::now() < flash.expires)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::{TaskProgress, TaskStatus};
    use crate::group::{PaneGitInfo, RepoGroup};
    use crate::tmux::{
        AgentType, PaneAttention, PaneInfo, PaneStatus, PermissionMode, WorktreeMetadata,
    };
    use std::fs;

    fn test_pane(id: &str) -> PaneInfo {
        PaneInfo {
            pane_id: id.into(),
            pane_active: false,
            status: PaneStatus::Running,
            attention: PaneAttention::None,
            agent: AgentType::Claude,
            path: "/tmp".into(),
            launch_cwd: String::new(),
            current_command: String::new(),
            prompt: String::new(),
            prompt_is_response: false,
            started_at: None,
            wait_reason: String::new(),
            permission_mode: PermissionMode::Default,
            subagents: vec![],
            pane_pid: None,
            worktree: WorktreeMetadata::default(),
            session_id: None,
            session_name: String::new(),
            tmux_session: String::new(),
            window_index: 0,
            window_name: String::new(),
            sidebar_spawned: false,
            bg_shell_cmd: None,
            bg_shell_pid: None,
            pane_title: String::new(),
            flagged: false,
        }
    }

    fn write_activity_log(pane_id: &str, contents: &str) -> String {
        let path = crate::activity::log_file_path(pane_id);
        fs::write(&path, contents).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn rebuild_row_targets_from_repo_groups() {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![
            RepoGroup {
                name: "dotfiles".into(),
                has_focus: true,
                panes: vec![
                    (test_pane("%1"), PaneGitInfo::default()),
                    (test_pane("%2"), PaneGitInfo::default()),
                ],
            },
            RepoGroup {
                name: "app".into(),
                has_focus: false,
                panes: vec![(test_pane("%3"), PaneGitInfo::default())],
            },
        ];
        state.rebuild_row_targets();

        assert_eq!(state.layout.pane_row_targets.len(), 3);
        assert_eq!(state.layout.pane_row_targets[0].pane_id, "%1");
        assert_eq!(state.layout.pane_row_targets[1].pane_id, "%2");
        assert_eq!(state.layout.pane_row_targets[2].pane_id, "%3");
    }

    #[test]
    fn selection_crosses_repo_groups() {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![
            RepoGroup {
                name: "dotfiles".into(),
                has_focus: true,
                panes: vec![(test_pane("%1"), PaneGitInfo::default())],
            },
            RepoGroup {
                name: "app".into(),
                has_focus: false,
                panes: vec![(test_pane("%5"), PaneGitInfo::default())],
            },
        ];
        state.rebuild_row_targets();

        // Start at first group
        assert_eq!(state.global.selected_pane_row, 0);
        assert_eq!(state.layout.pane_row_targets[0].pane_id, "%1");

        // Move to second group
        assert!(state.move_pane_selection(1));
        assert_eq!(state.global.selected_pane_row, 1);
        assert_eq!(state.layout.pane_row_targets[1].pane_id, "%5");
    }

    #[test]
    fn task_progress_hides_when_all_completed() {
        let mut state = AppState::new("%99".into());
        let pane_id = "%100".to_string();

        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(test_pane("%100"), PaneGitInfo::default())],
        }];

        let log_path = crate::activity::log_file_path(&pane_id);
        fs::write(
            &log_path,
            "10:00|TaskCreate|#1 A\n10:01|TaskCreate|#2 B\n10:02|TaskUpdate|completed #1\n10:03|TaskUpdate|completed #2\n",
        ).unwrap();

        state.refresh_task_progress();

        // All completed → hidden immediately
        assert!(state.pane_task_progress(&pane_id).is_none());
        // Dismissed count should be recorded
        assert_eq!(state.pane_task_dismissed_total(&pane_id), Some(2));

        // Calling refresh again should still be hidden (no flicker)
        state.refresh_task_progress();
        assert!(state.pane_task_progress(&pane_id).is_none());

        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn task_progress_reshows_when_new_tasks_added() {
        let mut state = AppState::new("%99".into());
        let pane_id = "%101".to_string();

        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(test_pane("%101"), PaneGitInfo::default())],
        }];

        // First: 1 task, completed → dismissed
        let log_path = crate::activity::log_file_path(&pane_id);
        fs::write(
            &log_path,
            "10:00|TaskCreate|#1 A\n10:01|TaskUpdate|completed #1\n",
        )
        .unwrap();
        state.refresh_task_progress();
        assert!(state.pane_task_progress(&pane_id).is_none());

        // Now add a new in-progress task → should re-show
        fs::write(
            &log_path,
            "10:00|TaskCreate|#1 A\n10:01|TaskUpdate|completed #1\n10:02|TaskCreate|#2 B\n10:03|TaskUpdate|in_progress #2\n",
        ).unwrap();
        state.refresh_task_progress();
        assert!(state.pane_task_progress(&pane_id).is_some());

        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn classify_task_progress_empty_clears() {
        let progress = TaskProgress { tasks: vec![] };
        assert_eq!(
            classify_task_progress(&progress, None),
            TaskProgressDecision::Clear
        );
    }

    #[test]
    fn classify_task_progress_in_progress_shows() {
        let progress = TaskProgress {
            tasks: vec![
                ("A".into(), TaskStatus::Completed),
                ("B".into(), TaskStatus::InProgress),
            ],
        };
        assert_eq!(
            classify_task_progress(&progress, None),
            TaskProgressDecision::Show
        );
    }

    #[test]
    fn classify_task_progress_completed_dismisses_once() {
        let progress = TaskProgress {
            tasks: vec![
                ("A".into(), TaskStatus::Completed),
                ("B".into(), TaskStatus::Completed),
            ],
        };
        assert_eq!(
            classify_task_progress(&progress, None),
            TaskProgressDecision::Dismiss { total: 2 }
        );
        assert_eq!(
            classify_task_progress(&progress, Some(2)),
            TaskProgressDecision::Skip
        );
    }

    #[test]
    fn classify_task_progress_completed_with_different_dismissal_dismisses_again() {
        let progress = TaskProgress {
            tasks: vec![
                ("A".into(), TaskStatus::Completed),
                ("B".into(), TaskStatus::Completed),
            ],
        };
        assert_eq!(
            classify_task_progress(&progress, Some(1)),
            TaskProgressDecision::Dismiss { total: 2 }
        );
    }

    #[test]
    fn refresh_now_updates_current_time() {
        let mut state = AppState::new("%99".into());
        state.refresh_now();
        assert!(state.now > 0);
    }

    #[test]
    fn refresh_task_progress_clears_empty_logs_and_dismissal() {
        let mut state = AppState::new("%99".into());
        let pane_id = "%202".to_string();
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(test_pane(&pane_id), PaneGitInfo::default())],
        }];
        state.set_pane_task_progress(
            &pane_id,
            Some(TaskProgress {
                tasks: vec![("stale".into(), TaskStatus::InProgress)],
            }),
        );
        state.set_pane_task_dismissed_total(&pane_id, Some(1));

        state.refresh_task_progress();

        assert!(state.pane_task_progress(&pane_id).is_none());
        assert_eq!(state.pane_task_dismissed_total(&pane_id), None);
    }

    #[test]
    fn refresh_task_progress_shows_in_progress_and_clears_dismissal() {
        let mut state = AppState::new("%99".into());
        let pane_id = "%203".to_string();
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(test_pane(&pane_id), PaneGitInfo::default())],
        }];
        state.set_pane_task_dismissed_total(&pane_id, Some(1));
        let log_path = write_activity_log(
            &pane_id,
            "10:00|TaskCreate|#1 A\n10:01|TaskUpdate|in_progress #1\n",
        );

        state.refresh_task_progress();

        assert_eq!(state.pane_task_dismissed_total(&pane_id), None);
        assert_eq!(
            state.pane_task_progress(&pane_id).map(|p| p.total()),
            Some(1)
        );
        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn refresh_task_progress_records_completed_dismissal() {
        let mut state = AppState::new("%99".into());
        let pane_id = "%204".to_string();
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(test_pane(&pane_id), PaneGitInfo::default())],
        }];
        let log_path = write_activity_log(
            &pane_id,
            "10:00|TaskCreate|#1 A\n10:01|TaskUpdate|completed #1\n",
        );

        state.refresh_task_progress();

        assert!(state.pane_task_progress(&pane_id).is_none());
        assert_eq!(state.pane_task_dismissed_total(&pane_id), Some(1));
        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn refresh_task_progress_skips_already_dismissed_completed_tasks() {
        let mut state = AppState::new("%99".into());
        let pane_id = "%205".to_string();
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(test_pane(&pane_id), PaneGitInfo::default())],
        }];
        let log_path = write_activity_log(
            &pane_id,
            "10:00|TaskCreate|#1 A\n10:01|TaskUpdate|completed #1\n",
        );

        state.refresh_task_progress();
        assert_eq!(state.pane_task_dismissed_total(&pane_id), Some(1));
        assert!(state.pane_task_progress(&pane_id).is_none());

        state.refresh_task_progress();
        assert_eq!(state.pane_task_dismissed_total(&pane_id), Some(1));
        assert!(state.pane_task_progress(&pane_id).is_none());
        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn refresh_task_progress_keeps_dismissal_across_unchanged_ticks_when_idle() {
        // Audit 2026-11-16 J6: an idle pane whose log never changes skips
        // the full-file re-read, and the dismissal record must survive
        // those cache-only ticks (the active-pane variant is pinned by
        // `skips_already_dismissed_completed_tasks`).
        let mut state = AppState::new("%99".into());
        let pane_id = "%221".to_string();
        let mut pane = test_pane(&pane_id);
        pane.status = PaneStatus::Idle;
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(pane, PaneGitInfo::default())],
        }];
        let log_path = write_activity_log(
            &pane_id,
            "10:00|TaskCreate|#1 A\n10:01|TaskUpdate|completed #1\n",
        );

        state.now = 100;
        state.refresh_task_progress();
        assert_eq!(state.pane_task_dismissed_total(&pane_id), Some(1));
        assert!(state.pane_task_progress(&pane_id).is_none());

        state.now = 105;
        state.refresh_task_progress();
        assert_eq!(state.pane_task_dismissed_total(&pane_id), Some(1));
        assert!(state.pane_task_progress(&pane_id).is_none());
        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn refresh_task_progress_drops_dismissals_for_inactive_panes() {
        let mut state = AppState::new("%99".into());
        let pane_id = "%206".to_string();
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(test_pane(&pane_id), PaneGitInfo::default())],
        }];
        let log_path = write_activity_log(
            &pane_id,
            "10:00|TaskCreate|#1 A\n10:01|TaskUpdate|completed #1\n",
        );
        state.refresh_task_progress();
        assert_eq!(state.pane_task_dismissed_total(&pane_id), Some(1));

        // Pane removed — both dismissed and inactive_since should be cleaned up
        // by `prune_pane_states_to_current_panes`, which `refresh()` runs via
        // `apply_session_snapshot` immediately before `refresh_task_progress`.
        state.repo_groups.clear();
        state.set_pane_inactive_since(&pane_id, Some(100));
        state.prune_pane_states_to_current_panes();
        state.refresh_task_progress();

        assert!(state.pane_state(&pane_id).is_none());
        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn pane_runtime_state_accessors_round_trip() {
        let mut state = AppState::new("%99".into());
        let pane_id = "%213";

        state.set_pane_ports(pane_id, vec![3000, 5173]);
        state.set_pane_command(pane_id, Some("npm run dev".into()));
        state.set_pane_task_progress(
            pane_id,
            Some(TaskProgress {
                tasks: vec![("A".into(), TaskStatus::InProgress)],
            }),
        );
        state.set_pane_task_dismissed_total(pane_id, Some(4));
        state.set_pane_inactive_since(pane_id, Some(123));

        assert_eq!(state.pane_ports(pane_id), Some(&[3000, 5173][..]));
        assert_eq!(state.pane_command(pane_id), Some("npm run dev"));
        assert_eq!(
            state.pane_task_progress(pane_id).map(|p| p.total()),
            Some(1)
        );
        assert_eq!(state.pane_task_dismissed_total(pane_id), Some(4));
        assert_eq!(state.pane_inactive_since(pane_id), Some(123));

        state.clear_pane_state(pane_id);
        assert!(state.pane_state(pane_id).is_none());
    }

    #[test]
    fn prune_pane_states_to_current_panes_drops_stale_entries() {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(test_pane("%1"), PaneGitInfo::default())],
        }];
        state.set_pane_ports("%1", vec![3000]);
        state.set_pane_command("%1", Some("npm run dev".into()));
        state.set_pane_ports("%2", vec![5173]);
        state.set_pane_task_dismissed_total("%2", Some(2));

        state.prune_pane_states_to_current_panes();

        assert_eq!(state.pane_ports("%1"), Some(&[3000][..]));
        assert_eq!(state.pane_command("%1"), Some("npm run dev"));
        assert!(state.pane_state("%2").is_none());
    }

    #[test]
    fn refresh_task_progress_dismisses_incomplete_tasks_when_agent_idle() {
        let mut state = AppState::new("%99".into());
        let pane_id = "%207".to_string();
        let mut pane = test_pane(&pane_id);
        pane.status = PaneStatus::Idle;
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(pane, PaneGitInfo::default())],
        }];
        // 5 out of 6 tasks completed — agent is idle so it won't update further
        let log_path = write_activity_log(
            &pane_id,
            "10:00|TaskCreate|#1 A\n10:01|TaskCreate|#2 B\n10:02|TaskCreate|#3 C\n10:03|TaskCreate|#4 D\n10:04|TaskCreate|#5 E\n10:05|TaskCreate|#6 F\n10:06|TaskUpdate|completed #1\n10:07|TaskUpdate|completed #2\n10:08|TaskUpdate|completed #3\n10:09|TaskUpdate|completed #4\n10:10|TaskUpdate|completed #5\n",
        );

        // First refresh: grace period starts, tasks still shown (not dismissed yet)
        state.now = 100;
        state.refresh_task_progress();
        assert!(state.pane_task_progress(&pane_id).is_some());
        assert!(state.pane_inactive_since(&pane_id).is_some());

        // After grace period (3s): should be dismissed
        state.now = 104;
        state.refresh_task_progress();
        assert!(state.pane_task_progress(&pane_id).is_none());
        assert_eq!(state.pane_task_dismissed_total(&pane_id), Some(6));
        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn refresh_task_progress_shows_incomplete_tasks_when_agent_running() {
        let mut state = AppState::new("%99".into());
        let pane_id = "%208".to_string();
        // test_pane defaults to PaneStatus::Running
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(test_pane(&pane_id), PaneGitInfo::default())],
        }];
        let log_path = write_activity_log(
            &pane_id,
            "10:00|TaskCreate|#1 A\n10:01|TaskCreate|#2 B\n10:02|TaskUpdate|completed #1\n10:03|TaskUpdate|in_progress #2\n",
        );

        state.refresh_task_progress();

        // Agent is running, so incomplete tasks should still be shown
        assert!(state.pane_task_progress(&pane_id).is_some());
        assert_eq!(
            state.pane_task_progress(&pane_id).map(|p| p.total()),
            Some(2)
        );
        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn refresh_task_progress_dismisses_incomplete_tasks_when_agent_error() {
        let mut state = AppState::new("%99".into());
        let pane_id = "%209".to_string();
        let mut pane = test_pane(&pane_id);
        pane.status = PaneStatus::Error;
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(pane, PaneGitInfo::default())],
        }];
        let log_path = write_activity_log(
            &pane_id,
            "10:00|TaskCreate|#1 A\n10:01|TaskUpdate|in_progress #1\n",
        );

        // First refresh: grace period starts, tasks still shown
        state.now = 100;
        state.refresh_task_progress();
        assert!(state.pane_task_progress(&pane_id).is_some());

        // After grace period: agent errored out — dismiss incomplete tasks
        state.now = 104;
        state.refresh_task_progress();
        assert!(state.pane_task_progress(&pane_id).is_none());
        assert_eq!(state.pane_task_dismissed_total(&pane_id), Some(1));
        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn refresh_task_progress_debounce_resets_when_agent_resumes() {
        // Simulates brief idle flicker: agent goes idle then returns to running
        // before the grace period expires — tasks should remain visible.
        let mut state = AppState::new("%99".into());
        let pane_id = "%210".to_string();
        let mut pane = test_pane(&pane_id);
        pane.status = PaneStatus::Idle;
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(pane, PaneGitInfo::default())],
        }];
        let log_path = write_activity_log(
            &pane_id,
            "10:00|TaskCreate|#1 A\n10:01|TaskCreate|#2 B\n10:02|TaskUpdate|completed #1\n",
        );

        // Agent is idle — grace timer starts, tasks still shown
        state.now = 100;
        state.refresh_task_progress();
        assert!(state.pane_task_progress(&pane_id).is_some());
        assert!(state.pane_inactive_since(&pane_id).is_some());

        // Agent returns to running before grace expires — timer resets
        let mut pane = test_pane(&pane_id);
        pane.status = PaneStatus::Running;
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(pane, PaneGitInfo::default())],
        }];
        state.now = 102;
        state.refresh_task_progress();
        assert!(state.pane_task_progress(&pane_id).is_some());
        assert!(state.pane_inactive_since(&pane_id).is_none());

        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn refresh_task_progress_debounce_exact_boundary() {
        // Grace period is 3 seconds. At exactly 3s the condition is >=,
        // so it should dismiss.
        let mut state = AppState::new("%99".into());
        let pane_id = "%211".to_string();
        let mut pane = test_pane(&pane_id);
        pane.status = PaneStatus::Idle;
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(pane, PaneGitInfo::default())],
        }];
        let log_path = write_activity_log(
            &pane_id,
            "10:00|TaskCreate|#1 A\n10:01|TaskUpdate|in_progress #1\n",
        );

        // t=100: grace timer starts
        state.now = 100;
        state.refresh_task_progress();
        assert!(state.pane_task_progress(&pane_id).is_some());

        // t=102 (2s elapsed): still within grace period — tasks shown
        state.now = 102;
        state.refresh_task_progress();
        assert!(state.pane_task_progress(&pane_id).is_some());

        // t=103 (exactly 3s): grace expired (>= 3) — dismissed
        state.now = 103;
        state.refresh_task_progress();
        assert!(state.pane_task_progress(&pane_id).is_none());
        assert_eq!(state.pane_task_dismissed_total(&pane_id), Some(1));

        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn refresh_task_progress_waiting_does_not_start_debounce() {
        // Waiting is an active state — inactive timer should not be set.
        let mut state = AppState::new("%99".into());
        let pane_id = "%212".to_string();
        let mut pane = test_pane(&pane_id);
        pane.status = PaneStatus::Waiting;
        state.repo_groups = vec![RepoGroup {
            name: "test".into(),
            has_focus: true,
            panes: vec![(pane, PaneGitInfo::default())],
        }];
        let log_path = write_activity_log(
            &pane_id,
            "10:00|TaskCreate|#1 A\n10:01|TaskUpdate|in_progress #1\n",
        );

        state.now = 100;
        state.refresh_task_progress();

        // Tasks shown and no inactive timer started
        assert!(state.pane_task_progress(&pane_id).is_some());
        assert!(state.pane_inactive_since(&pane_id).is_none());

        fs::remove_file(&log_path).ok();
    }

    // ─── ScrollState unit tests ─────────────────────────────────────

    #[test]
    fn scroll_state_clamps_to_max() {
        let mut s = ScrollState {
            offset: 0,
            total_lines: 10,
            visible_height: 4,
            follow_selection: true,
        };
        s.scroll(100);
        assert_eq!(s.offset, 6); // max = 10 - 4
    }

    #[test]
    fn scroll_state_clamps_to_zero() {
        let mut s = ScrollState {
            offset: 3,
            total_lines: 10,
            visible_height: 4,
            follow_selection: true,
        };
        s.scroll(-100);
        assert_eq!(s.offset, 0);
    }

    #[test]
    fn scroll_state_noop_when_content_fits() {
        let mut s = ScrollState {
            offset: 0,
            total_lines: 3,
            visible_height: 5,
            follow_selection: true,
        };
        s.scroll(1);
        assert_eq!(s.offset, 0);
    }

    #[test]
    fn scroll_state_exact_fit_no_scroll() {
        let mut s = ScrollState {
            offset: 0,
            total_lines: 5,
            visible_height: 5,
            follow_selection: true,
        };
        s.scroll(1);
        assert_eq!(s.offset, 0);
    }

    #[test]
    fn scroll_state_incremental() {
        let mut s = ScrollState {
            offset: 0,
            total_lines: 10,
            visible_height: 4,
            follow_selection: true,
        };
        s.scroll(1);
        assert_eq!(s.offset, 1);
        s.scroll(2);
        assert_eq!(s.offset, 3);
        s.scroll(-1);
        assert_eq!(s.offset, 2);
    }

    #[test]
    fn apply_session_snapshot_rebuilds_derived_state() {
        let mut state = AppState::new("%99".into());
        state.global.selected_pane_row = 3;

        let pane = test_pane("%1");
        let sessions = vec![crate::tmux::SessionInfo {
            session_name: "main".into(),
            windows: vec![crate::tmux::WindowInfo {
                window_id: "@0".into(),
                window_name: "project".into(),
                window_active: true,
                auto_rename: false,
                panes: vec![pane],
            }],
        }];

        state.focus_state.sidebar_focused = true;
        state.apply_session_snapshot(sessions, Vec::new(), Vec::new(), std::time::Instant::now());

        assert!(state.focus_state.sidebar_focused);
        assert_eq!(state.repo_groups.len(), 1);
        assert_eq!(state.layout.pane_row_targets.len(), 1);
        assert_eq!(state.global.selected_pane_row, 0);
        // focused_pane_id is set by find_focused_pane_from() from the
        // sidebar-window pane list, which is empty here, so focus is
        // preserved (unset) in this test.
    }

    // ─── handle_mouse_scroll tests ────────────────────────────────────

    #[test]
    fn mouse_scroll_in_agents_panel_scrolls_agents() {
        let mut state = AppState::new("%99".into());
        state.scrolls.panes = ScrollState {
            offset: 0,
            total_lines: 40,
            visible_height: 20,
            follow_selection: true,
        };
        state.handle_mouse_scroll(3, 0);
        assert_eq!(state.scrolls.panes.offset, 3);
    }

    #[test]
    fn wheel_scroll_parks_the_viewport_until_the_next_selection_move() {
        // Audit B-17: the render's auto-scroll used to snap the
        // viewport back to the selection right after every wheel notch.
        let mut state = AppState::new("%99".into());
        state.scrolls.panes.total_lines = 40;
        state.scrolls.panes.visible_height = 20;
        state.handle_mouse_scroll(9, 0);
        assert_eq!(state.scrolls.panes.offset, 9);
        assert!(
            !state.scrolls.panes.follow_selection,
            "the wheel owns the viewport"
        );

        // A keyboard selection move re-arms the auto-scroll; a blocked
        // move (at a boundary) does not.
        state.layout.pane_row_targets = vec![RowTarget {
            pane_id: "%1".into(),
            is_window: false,
        }];
        assert!(!state.move_pane_selection(-1), "at the top boundary");
        assert!(!state.scrolls.panes.follow_selection);
        state.layout.pane_row_targets.push(RowTarget {
            pane_id: "%2".into(),
            is_window: false,
        });
        assert!(state.move_pane_selection(1));
        assert!(
            state.scrolls.panes.follow_selection,
            "a selection move follows the selection again"
        );

        // The TODO panel's viewport parks the same way.
        state.todos.visible = true;
        state.layout.todo_area = ratatui::layout::Rect::new(0, 30, 40, 8);
        assert!(state.scrolls.todos.follow_selection);
        state.handle_mouse_scroll(3, 32);
        assert!(!state.scrolls.todos.follow_selection);
    }

    #[test]
    fn mouse_scroll_in_compact_agents_panel_advances_one_pane_per_notch() {
        let mut state = AppState::new("%99".into());
        state.global.compact = true;
        state.scrolls.panes = ScrollState {
            offset: 0,
            total_lines: 40,
            visible_height: 20,
            follow_selection: true,
        };
        // A compact row is one line, so a 3-line notch must collapse to a
        // single line — otherwise the wheel skips three panes at a time.
        state.handle_mouse_scroll(3, 0);
        assert_eq!(state.scrolls.panes.offset, 1);
    }

    #[test]
    fn mouse_scroll_up_in_compact_agents_panel_reverses_one_pane() {
        let mut state = AppState::new("%99".into());
        state.global.compact = true;
        state.scrolls.panes = ScrollState {
            offset: 5,
            total_lines: 40,
            visible_height: 20,
            follow_selection: true,
        };
        state.handle_mouse_scroll(-3, 0);
        assert_eq!(state.scrolls.panes.offset, 4);
    }

    #[test]
    fn mouse_scroll_up_in_agents_panel() {
        let mut state = AppState::new("%99".into());
        state.scrolls.panes = ScrollState {
            offset: 5,
            total_lines: 40,
            visible_height: 20,
            follow_selection: true,
        };
        state.handle_mouse_scroll(-3, 0);
        assert_eq!(state.scrolls.panes.offset, 2);
    }

    #[test]
    fn mouse_scroll_over_todo_panel_scrolls_todos_not_panes() {
        let mut state = AppState::new("%99".into());
        state.todos.visible = true;
        state.layout.todo_area = ratatui::layout::Rect::new(0, 30, 40, 8);
        state.scrolls.todos = ScrollState {
            offset: 0,
            total_lines: 40,
            visible_height: 8,
            follow_selection: true,
        };
        state.scrolls.panes = ScrollState {
            offset: 2,
            total_lines: 40,
            visible_height: 20,
            follow_selection: true,
        };

        state.handle_mouse_scroll(3, 32);

        assert_eq!(state.scrolls.todos.offset, 3);
        assert_eq!(state.scrolls.panes.offset, 2, "agent list untouched");
    }

    // ─── move_pane_selection edge cases ─────────────────────────────

    #[test]
    fn move_pane_selection_returns_false_when_empty() {
        let mut state = AppState::new("%99".into());
        assert!(!state.move_pane_selection(1));
        assert!(!state.move_pane_selection(-1));
    }

    #[test]
    fn move_pane_selection_boundary_returns() {
        let mut state = AppState::new("%99".into());
        state.layout.pane_row_targets = vec![
            RowTarget {
                pane_id: "%1".into(),
                is_window: false,
            },
            RowTarget {
                pane_id: "%2".into(),
                is_window: false,
            },
            RowTarget {
                pane_id: "%3".into(),
                is_window: false,
            },
        ];
        state.global.selected_pane_row = 0;

        assert!(!state.move_pane_selection(-1), "can't go below 0");
        assert!(state.move_pane_selection(1));
        assert!(state.move_pane_selection(1));
        assert_eq!(state.global.selected_pane_row, 2);
        assert!(!state.move_pane_selection(1), "can't go past end");
    }

    // ─── rebuild_row_targets clamp tests ────────────────────────────

    #[test]
    fn rebuild_row_targets_clamps_selection_when_shrinks() {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![RepoGroup {
            name: "project".into(),
            has_focus: true,
            panes: vec![
                (test_pane("%1"), PaneGitInfo::default()),
                (test_pane("%2"), PaneGitInfo::default()),
                (test_pane("%3"), PaneGitInfo::default()),
            ],
        }];
        state.global.selected_pane_row = 2;
        state.rebuild_row_targets();
        assert_eq!(state.global.selected_pane_row, 2);

        // Shrink to 1 pane
        state.repo_groups[0].panes = vec![(test_pane("%1"), PaneGitInfo::default())];
        state.rebuild_row_targets();
        assert_eq!(
            state.global.selected_pane_row, 0,
            "should clamp to last valid index"
        );
    }

    #[test]
    fn rebuild_row_targets_resets_cursor_when_empty() {
        let mut state = AppState::new("%99".into());
        state.global.selected_pane_row = 5;
        state.repo_groups = vec![];
        state.rebuild_row_targets();
        assert!(state.layout.pane_row_targets.is_empty());
        // Empty targets reset the cursor: a stale index would make the next,
        // larger view auto-scroll down to a meaningless row.
        assert_eq!(state.global.selected_pane_row, 0);
    }

    #[test]
    fn rebuild_row_targets_clamps_cursor_when_list_shrinks() {
        let mut state = AppState::new("%99".into());
        let mut p2 = test_pane("%2");
        p2.tmux_session = "lib".into();

        state.repo_groups = vec![
            RepoGroup {
                name: "app".into(),
                has_focus: true,
                panes: vec![(test_pane("%1"), PaneGitInfo::default())],
            },
            RepoGroup {
                name: "lib".into(),
                has_focus: true,
                panes: vec![(p2, PaneGitInfo::default())],
            },
        ];

        // Select the last row in the two-group view.
        state.rebuild_row_targets();
        state.global.selected_pane_row = 1;

        // Narrow to "app" — the cursor has nowhere to sit and clamps.
        state.global.repo_filter = RepoFilter::Repo("app".into());
        state.rebuild_row_targets();
        assert_eq!(state.global.selected_pane_row, 0);
        assert_eq!(state.layout.pane_row_targets[0].pane_id, "%1");
    }

    // ─── handle_mouse_click tests ────────────────────────────────────

    #[test]
    fn mouse_click_selects_agent_row() {
        let mut state = AppState::new("%99".into());
        state.layout.pane_row_targets = vec![
            RowTarget {
                pane_id: "%1".into(),
                is_window: false,
            },
            RowTarget {
                pane_id: "%2".into(),
                is_window: false,
            },
        ];
        // line_to_row: line 0 = group header (None), line 1 = agent 0, line 2 = agent 1
        state.layout.line_to_row = vec![None, Some(0), Some(1)];
        state.scrolls.panes.offset = 0;

        // row 0 = the header (toolbar, or chyron while one shows); rows
        // 1+ map into the agent list.
        state.handle_mouse_click(2, 5); // row 2 → line_index = (2-1) = 1 → agent row 0
        assert_eq!(state.global.selected_pane_row, 0);

        state.handle_mouse_click(3, 5); // row 3 → line_index = (3-1) = 2 → agent row 1
        assert_eq!(state.global.selected_pane_row, 1);
    }

    #[test]
    fn mouse_click_on_either_line_of_two_line_card_selects_row() {
        // Two-line process cards occupy two entries in `line_to_row`, both
        // mapped to the same row: the whole card is the click target, not
        // just its first line.
        let mut state = AppState::new("%99".into());
        state.layout.pane_row_targets = vec![
            RowTarget {
                pane_id: "%10".into(),
                is_window: true,
            },
            RowTarget {
                pane_id: "%11".into(),
                is_window: true,
            },
        ];
        // line_to_row: line 0 = group header (None), lines 1-2 = the
        // two-line card for row 0, lines 3-4 = the card for row 1.
        state.layout.line_to_row = vec![None, Some(0), Some(0), Some(1), Some(1)];
        state.scrolls.panes.offset = 0;
        state.global.selected_pane_row = 1;

        // row 0 = the header, rows 1+ = list lines.
        state.handle_mouse_click(3, 5); // row 3 → line_index = (3-1) = 2 → card 0, second line
        assert_eq!(state.global.selected_pane_row, 0);
        assert_eq!(
            state.focus_state.focused_pane_id.as_deref(),
            Some("%10"),
            "the second line must click through to activate_selected_pane"
        );

        state.global.selected_pane_row = 1;
        state.focus_state.focused_pane_id = None;
        state.handle_mouse_click(2, 5); // row 2 → line_index = (2-1) = 1 → card 0, first line
        assert_eq!(state.global.selected_pane_row, 0);
        assert_eq!(state.focus_state.focused_pane_id.as_deref(), Some("%10"));

        state.handle_mouse_click(5, 5); // row 5 → line_index = (5-1) = 4 → card 1, second line
        assert_eq!(state.global.selected_pane_row, 1);
        assert_eq!(state.focus_state.focused_pane_id.as_deref(), Some("%11"));
    }

    #[test]
    fn mouse_click_on_window_header_jumps_to_the_window() {
        // Window headers (`index:name`, the session_windows /
        // worktree_windows level) are non-rows: a click must neither
        // move the cursor nor activate a pane, but jump the tmux client
        // to the window the header names.
        let mut state = AppState::new("%99".into());
        state.layout.pane_row_targets = vec![RowTarget {
            pane_id: "%1".into(),
            is_window: false,
        }];
        // line 0 = group header, line 1 = window header, line 2 = blank
        // spacer, line 3 = agent row.
        state.layout.line_to_row = vec![None, None, None, Some(0)];
        state.layout.window_header_targets = vec![WindowHeaderTarget {
            rect: ratatui::layout::Rect::new(0, 1, 40, 1),
            session_name: "main".into(),
            window_index: 3,
        }];
        state.scrolls.panes.offset = 0;
        state.global.selected_pane_row = 0;

        state.handle_mouse_click(1, 4); // row 1 → line_index 0 → the window header

        assert_eq!(
            state.global.selected_pane_row, 0,
            "the jump must not move the cursor"
        );
        assert!(
            state.focus_state.focus_written_at.is_some(),
            "the click must route to the window jump"
        );

        // A click on a line with no target and no row (the blank
        // spacer) does nothing at all.
        state.focus_state.focus_written_at = None;
        state.handle_mouse_click(3, 4); // row 3 → line_index 2 → blank
        assert!(state.focus_state.focus_written_at.is_none());
    }

    #[test]
    fn mouse_click_on_chyron_selects_the_events_pane() {
        let mut state = AppState::new("%99".into());
        let mut event_pane = test_pane("%2");
        event_pane.attention = PaneAttention::Done;
        state.repo_groups = vec![RepoGroup {
            name: "app".into(),
            has_focus: true,
            panes: vec![(event_pane, PaneGitInfo::default())],
        }];
        state.layout.pane_row_targets = vec![
            RowTarget {
                pane_id: "%1".into(),
                is_window: false,
            },
            RowTarget {
                pane_id: "%2".into(),
                is_window: false,
            },
        ];
        state.layout.line_to_row = vec![None, Some(0), Some(1)];
        state.layout.toolbar_row = 0;
        state.chyron.current = Some(crate::state::ChyronEvent {
            pane_id: "%2".into(),
            kind: crate::state::ChyronKind::Done,
            label: "codex-ui".into(),
            shown_at: std::time::Instant::now(),
        });
        state.global.selected_pane_row = 0;

        state.handle_mouse_click(0, 5);
        assert_eq!(state.global.selected_pane_row, 1);
        assert_eq!(state.focus_state.focus, Focus::Panes);
    }

    #[test]
    fn mouse_click_on_menu_button_over_the_banner_toggles_menu() {
        // The banner leaves the button's corner columns live: a click
        // there opens the menu (dismissing the event) instead of
        // selecting the event's pane.
        let mut state = AppState::new("%99".into());
        let mut event_pane = test_pane("%1");
        event_pane.attention = PaneAttention::Done;
        state.repo_groups = vec![RepoGroup {
            name: "app".into(),
            has_focus: true,
            panes: vec![(event_pane, PaneGitInfo::default())],
        }];
        state.layout.pane_row_targets = vec![RowTarget {
            pane_id: "%1".into(),
            is_window: false,
        }];
        state.layout.line_to_row = vec![None, Some(0)];
        state.layout.toolbar_row = 0;
        state.layout.menu_button_col = Some(37);
        state.chyron.current = Some(crate::state::ChyronEvent {
            pane_id: "%1".into(),
            kind: crate::state::ChyronKind::Done,
            label: "claude".into(),
            shown_at: std::time::Instant::now(),
        });
        assert!(state.chyron.is_showing(&state));
        state.global.selected_pane_row = 0;

        // Click the banner body: selects the pane.
        state.handle_mouse_click(0, 5);
        assert_eq!(state.global.selected_pane_row, 0);

        // Click the button corner: opens the menu, dismisses the event.
        state.handle_mouse_click(0, 38);
        assert!(state.is_repo_popup_open());
        assert!(state.chyron.current.is_none());
        assert_eq!(state.global.selected_pane_row, 0, "no selection change");
    }

    #[test]
    fn mouse_click_on_blank_chyron_is_inert() {
        let mut state = AppState::new("%99".into());
        state.layout.pane_row_targets = vec![RowTarget {
            pane_id: "%1".into(),
            is_window: false,
        }];
        state.layout.line_to_row = vec![None, Some(0)];
        state.layout.toolbar_row = 0;
        state.global.selected_pane_row = 0;

        state.handle_mouse_click(0, 5);
        assert_eq!(state.global.selected_pane_row, 0, "no event, no selection");
    }

    #[test]
    fn mouse_click_on_help_button_toggles_the_help_overlay() {
        // M-03 2026-12-08: on a phone keyboard `?` (Shift+/) is
        // unreachable — the toolbar's `?` button is the tappable path to
        // the help overlay.
        let mut state = AppState::new("%99".into());
        state.layout.toolbar_row = 0;
        state.layout.menu_button_col = Some(37);
        state.layout.help_button_col = Some(35);

        state.handle_mouse_click(0, 35);
        assert!(state.is_help_open(), "first tap opens help");

        state.handle_mouse_click(0, 35);
        assert!(!state.is_help_open(), "second tap closes help");
    }

    #[test]
    fn help_button_column_is_inert_while_a_chyron_banner_shows() {
        // The `?` does not render over a banner; its layout column is
        // stale then, so the click must fall through to the chyron
        // handler instead of toggling help.
        let mut state = AppState::new("%99".into());
        let mut event_pane = test_pane("%1");
        event_pane.attention = PaneAttention::Done;
        state.repo_groups = vec![RepoGroup {
            name: "app".into(),
            has_focus: true,
            panes: vec![(event_pane, PaneGitInfo::default())],
        }];
        state.layout.pane_row_targets = vec![RowTarget {
            pane_id: "%1".into(),
            is_window: false,
        }];
        state.layout.line_to_row = vec![None, Some(0)];
        state.layout.toolbar_row = 0;
        state.layout.menu_button_col = Some(37);
        state.layout.help_button_col = Some(35);
        state.chyron.current = Some(crate::state::ChyronEvent {
            pane_id: "%1".into(),
            kind: crate::state::ChyronKind::Done,
            label: "claude".into(),
            shown_at: std::time::Instant::now(),
        });
        state.global.selected_pane_row = 0;

        state.handle_mouse_click(0, 35);
        assert!(!state.is_help_open(), "stale help column must not fire");
        assert_eq!(
            state.global.selected_pane_row, 0,
            "the click selected the event's pane instead"
        );
    }

    #[test]
    fn mouse_click_on_overview_glyph_spawns_the_grid() {
        // The header row's first columns are the `☰` overview button in
        // every state; clicking one routes to the overview spawner. The
        // spawn cannot succeed under test (no tmux IPC), so the failure
        // lands in the flash banner — proving the click reached the
        // overview action instead of the chyron or toolbar handlers.
        let mut state = AppState::new("%99".into());
        state.layout.toolbar_row = 0;
        state.handle_mouse_click(0, 0);
        assert!(state.take_flash().is_some());

        // A click past the button zone does not spawn anything.
        let mut state = AppState::new("%99".into());
        state.layout.toolbar_row = 0;
        state.handle_mouse_click(0, 5);
        assert!(state.take_flash().is_none());
    }

    #[test]
    fn mouse_click_on_secondary_header_toggles_repo_popup() {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![
            RepoGroup {
                name: "alpha".into(),
                has_focus: true,
                panes: vec![(test_pane("%1"), PaneGitInfo::default())],
            },
            RepoGroup {
                name: "beta".into(),
                has_focus: false,
                panes: vec![(test_pane("%2"), PaneGitInfo::default())],
            },
        ];
        state.layout.menu_button_col = Some(20);
        state.layout.toolbar_row = 0;

        state.handle_mouse_click(0, 19);
        assert!(!state.is_repo_popup_open());

        state.handle_mouse_click(0, 20);
        assert!(state.is_repo_popup_open());
    }

    #[test]
    fn mouse_click_on_repo_popup_title_row_does_not_confirm() {
        // Regression: clicking the popup's top border/title row used
        // to collapse to `item_index == 0` via `saturating_sub(1)` and
        // immediately switch the filter to the first repo.
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![
            RepoGroup {
                name: "alpha".into(),
                has_focus: true,
                panes: vec![(test_pane("%1"), PaneGitInfo::default())],
            },
            RepoGroup {
                name: "beta".into(),
                has_focus: false,
                panes: vec![(test_pane("%2"), PaneGitInfo::default())],
            },
        ];
        state.global.repo_filter = RepoFilter::Repo("beta".into());
        state.popup = PopupState::Repo {
            scroll: 0,
            selected: 2,
            area: Some(ratatui::layout::Rect::new(0, 3, 20, 5)),
            repo_start: 0,
        };

        // Click the top border row (row == area.y = 3).
        state.handle_mouse_click(3, 5);

        assert!(
            state.is_repo_popup_open(),
            "title-row click must keep the popup open"
        );
        assert_eq!(
            state.global.repo_filter,
            RepoFilter::Repo("beta".into()),
            "title-row click must not confirm a selection"
        );
    }

    #[test]
    fn mouse_click_on_repo_popup_item_row_confirms_selection() {
        // Companion to the regression test above: clicks on the item
        // rows (area.y + 1, area.y + 2, …) should still confirm.
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![
            RepoGroup {
                name: "alpha".into(),
                has_focus: true,
                panes: vec![(test_pane("%1"), PaneGitInfo::default())],
            },
            RepoGroup {
                name: "beta".into(),
                has_focus: false,
                panes: vec![(test_pane("%2"), PaneGitInfo::default())],
            },
        ];
        state.popup = PopupState::Repo {
            scroll: 0,
            selected: 0,
            area: Some(ratatui::layout::Rect::new(0, 3, 20, 5)),
            repo_start: 0,
        };

        // Click row area.y + 1 (first list entry = "All").
        state.handle_mouse_click(4, 5);

        assert!(!state.is_repo_popup_open());
        assert_eq!(state.global.repo_filter, RepoFilter::All);
    }

    #[test]
    fn mouse_click_with_scroll_offset() {
        let mut state = AppState::new("%99".into());
        state.layout.pane_row_targets = vec![
            RowTarget {
                pane_id: "%1".into(),
                is_window: false,
            },
            RowTarget {
                pane_id: "%2".into(),
                is_window: false,
            },
        ];
        // 5 lines total, scrolled down by 2
        state.layout.line_to_row = vec![None, Some(0), Some(0), None, Some(1)];
        state.scrolls.panes.offset = 2;

        // row 3 → line_index = (3-1) + 2 = 4 → agent row 1
        state.handle_mouse_click(3, 5);
        assert_eq!(state.global.selected_pane_row, 1);
    }

    #[test]
    fn mouse_click_out_of_bounds() {
        let mut state = AppState::new("%99".into());
        state.layout.pane_row_targets = vec![RowTarget {
            pane_id: "%1".into(),
            is_window: false,
        }];
        state.layout.line_to_row = vec![None, Some(0)];
        state.global.selected_pane_row = 0;

        state.handle_mouse_click(50, 5); // way beyond line_to_row
        assert_eq!(state.global.selected_pane_row, 0); // unchanged
    }

    // ─── StatusFilter / RepoFilter pure tests live in state/filter.rs ─

    #[test]
    fn repo_filter_all_shows_all_groups() {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![
            RepoGroup {
                name: "dotfiles".into(),
                has_focus: true,
                panes: vec![(test_pane("%1"), PaneGitInfo::default())],
            },
            RepoGroup {
                name: "app".into(),
                has_focus: false,
                panes: vec![(test_pane("%2"), PaneGitInfo::default())],
            },
        ];
        state.global.repo_filter = RepoFilter::All;
        state.rebuild_row_targets();

        assert_eq!(state.layout.pane_row_targets.len(), 2);
    }

    #[test]
    fn repo_filter_specific_repo() {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![
            RepoGroup {
                name: "dotfiles".into(),
                has_focus: true,
                panes: vec![(test_pane("%1"), PaneGitInfo::default())],
            },
            RepoGroup {
                name: "app".into(),
                has_focus: false,
                panes: vec![(test_pane("%2"), PaneGitInfo::default())],
            },
        ];
        state.global.repo_filter = RepoFilter::Repo("app".into());
        state.rebuild_row_targets();

        assert_eq!(state.layout.pane_row_targets.len(), 1);
        assert_eq!(state.layout.pane_row_targets[0].pane_id, "%2");
    }

    #[test]
    fn repo_filter_search_and_windows_compose_in_rebuild() {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![
            RepoGroup {
                name: "app".into(),
                has_focus: true,
                panes: vec![
                    (test_pane("%1"), PaneGitInfo::default()),
                    (test_pane("%3"), PaneGitInfo::default()),
                ],
            },
            RepoGroup {
                name: "lib".into(),
                has_focus: false,
                panes: vec![(test_pane("%2"), PaneGitInfo::default())],
            },
        ];
        state.global.repo_filter = RepoFilter::Repo("app".into());
        state.rebuild_row_targets();

        // Only the "app" group's rows render.
        assert_eq!(state.layout.pane_row_targets.len(), 2);
        assert_eq!(state.layout.pane_row_targets[0].pane_id, "%1");
        assert_eq!(state.layout.pane_row_targets[1].pane_id, "%3");
    }

    #[test]
    fn repo_filter_stale_name_resets() {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![RepoGroup {
            name: "app".into(),
            has_focus: true,
            panes: vec![(test_pane("%1"), PaneGitInfo::default())],
        }];
        state.global.repo_filter = RepoFilter::Repo("deleted-repo".into());
        state.rebuild_row_targets();

        assert_eq!(state.global.repo_filter, RepoFilter::All);
        assert_eq!(state.layout.pane_row_targets.len(), 1);
    }

    #[test]
    fn repo_names_returns_all_plus_groups() {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![
            RepoGroup {
                name: "alpha".into(),
                has_focus: true,
                panes: vec![],
            },
            RepoGroup {
                name: "beta".into(),
                has_focus: false,
                panes: vec![],
            },
        ];
        assert_eq!(state.repo_names(), vec!["All", "alpha", "beta"]);
    }

    #[test]
    fn effective_compact_follows_the_shared_flag_on_the_desktop() {
        let mut state = AppState::new("%99".into());
        assert!(!state.effective_compact());
        state.global.compact = true;
        assert!(state.effective_compact());
        // The popup override is never read off-popup.
        state.popup_compact_override = Some(false);
        assert!(state.effective_compact());
    }

    #[test]
    fn popup_defaults_to_compact_rows() {
        // M-01 2026-12-08: a phone viewport spends its rows on agents,
        // not on three-line cards. The default is compact-on regardless
        // of the shared flag, and the override starts unset.
        let mut state = AppState::new("%99".into());
        state.popup_mode = true;
        assert!(!state.global.compact, "desktop flag untouched");
        assert!(state.effective_compact());
        assert!(state.popup_compact_override.is_none());
    }

    #[test]
    fn c_in_popup_mode_flips_only_the_local_override() {
        // The shared @sidebar_compact option is server-global; a
        // popup-local toggle must not broadcast to (or be reverted by
        // the option sync of) desktop sidebars.
        let mut state = AppState::new("%99".into());
        state.popup_mode = true;
        assert!(state.effective_compact(), "popup default is compact");

        state.toggle_compact_view();
        assert_eq!(state.popup_compact_override, Some(false));
        assert!(!state.effective_compact());
        assert!(!state.global.compact, "shared flag untouched");

        state.toggle_compact_view();
        assert_eq!(state.popup_compact_override, Some(true));
        assert!(state.effective_compact());
    }

    #[test]
    fn c_on_the_desktop_still_broadcasts_the_shared_flag() {
        let mut state = AppState::new("%99".into());
        assert!(state.popup_compact_override.is_none());
        state.toggle_compact_view();
        assert!(state.global.compact);
        assert!(state.popup_compact_override.is_none());
    }
}
