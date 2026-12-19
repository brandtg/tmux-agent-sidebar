use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};

use super::SPAWN_BUTTON;
use super::row;
use crate::state::{AppState, Focus};
use crate::tmux::{PaneAttention, PaneStatus};
use crate::ui::text::{display_width, truncate_to_width};

#[derive(Debug, Default)]
pub(super) struct CollectedRows {
    pub lines: Vec<Line<'static>>,
    pub line_to_row: Vec<Option<usize>>,
    pub pending_spawn: Vec<(usize, String, String, String)>,
    pub pending_remove: Vec<(usize, u16, String)>,
    /// `(line_idx, group_name)` for every rendered group header — the
    /// click target that folds the group. Expanded and collapsed
    /// headers both register; the whole row is the target.
    pub pending_header: Vec<(usize, String)>,
    /// `(line_idx, session_name, window_index)` for every rendered
    /// window header (`index:name`) — the click target that jumps the
    /// tmux client to that window. The whole row is the target.
    pub pending_window_header: Vec<(usize, String, i64)>,
}

pub(super) fn collect(state: &AppState, width: u16) -> CollectedRows {
    let width = width as usize;
    let theme = &state.theme;
    // Lowered once for the whole pass: every row ORs four to five fields
    // against it (audit 2026-11-19 B6).
    let query_lower = state.search.lowercased_query();

    let mut collected = CollectedRows::default();
    // The pane the active bar names. `focused_pane_id` rules as before;
    // while the cursor hides on a non-agent pane and `w` keeps the
    // window rows hidden, the window's first agent stands in for it
    // (see `resolve_proxy_focus`) so the "where am I" cue survives. With
    // `w` on, the window row carries its own marker instead. The proxy
    // outranks a preserved stale focus — it is derived from the same
    // snapshot that knows where the cursor actually is.
    let proxy_focus = if state.global.show_windows {
        None
    } else {
        state.focus_state.proxy_focused_pane_id.clone()
    };
    let effective_focus = proxy_focus.or_else(|| state.focus_state.focused_pane_id.clone());
    // The focused pane's window, for lighting the group's window header
    // (the `@sidebar_session_windows` / `@sidebar_worktree_windows`
    // level) the way the group title lights for the whole group.
    // Agents and process panes live in separate collections
    // (`repo_groups` vs `other_windows`), so both are probed; pane ids
    // are unique tmux-wide, so at most one matches.
    let focused_window_key = effective_focus.as_ref().and_then(|fid| {
        state
            .repo_groups
            .iter()
            .flat_map(|group| group.panes.iter())
            .find(|(p, _)| p.pane_id == *fid)
            .map(|(p, _)| (p.tmux_session.clone(), p.window_index))
            .or_else(|| {
                state
                    .other_windows
                    .values()
                    .flatten()
                    .find(|w| w.pane_id == *fid)
                    .map(|w| (w.session_name.clone(), w.window_index))
            })
    });
    let mut first_group = true;
    let mut row_index: usize = 0;

    // The same plan the cursor's target list consumes from
    // `group::plan_group_rows` (audit 2026-11-21 F-10): repo filter,
    // fold, search lowering (a group-name hit keeps the whole group,
    // otherwise each row's own fields decide), and the window bucket
    // are decided once, so `line_to_row` and the selection index can
    // never disagree about which pane a row is.
    let plan_ctx = crate::group::RowPlanContext {
        repo_filter: &state.global.repo_filter,
        collapsed_groups: &state.global.collapsed_groups,
        group_by: state.global.group_by,
        show_windows: state.global.show_windows,
        all_windows: &state.other_windows,
    };
    for group in &state.repo_groups {
        let plan = crate::group::plan_group_rows(
            group,
            &plan_ctx,
            state.search_matches_group(&query_lower, group),
            |pane, git| state.search_matches_pane(&query_lower, pane, git),
            |window| state.search_matches_window(&query_lower, window),
        );
        if !plan.passes_repo_filter {
            continue;
        }
        let filtered_panes = plan.filtered_panes;
        let matched_windows = plan.matched_windows;
        // A group with no matching agent panes is skipped entirely —
        // unless one of its non-agent window panes still matches the
        // search (a finished task, a failed run, an idle shell), in
        // which case the group header and window section render without
        // agent rows.
        if filtered_panes.is_empty() && matched_windows.is_empty() {
            continue;
        }
        let collapsed = plan.collapsed;
        let ordered_rows = plan.rows;

        if !first_group {
            // Separate repo groups, but do not add a leading blank before
            // the first repo so the list starts immediately below the header.
            collected.lines.push(Line::from(""));
            collected.line_to_row.push(None);
        }
        first_group = false;

        // A focused agent pane lights the header. In session mode a
        // focused process pane does too: the user is still in that
        // session, but `group.panes` only holds agent panes, so a
        // pane-id membership check against it alone would drop the
        // accent the moment they sat in a plain shell. Session-mode
        // process panes bucket under the tmux session name (see
        // `group_window_key`), and pane ids are unique tmux-wide, so
        // only the owning session's bucket can match. Repo mode keeps
        // the agent-only rule: its bucket key is a git-resolved repo
        // root, not a session the user sits in.
        let group_has_focused_pane = effective_focus.as_ref().is_some_and(|fid| {
            group.panes.iter().any(|(p, _)| p.pane_id == *fid)
                || (state.global.group_by == crate::state::GroupBy::Session
                    && state
                        .other_windows
                        .get(&group.name)
                        .is_some_and(|windows| windows.iter().any(|w| &w.pane_id == fid)))
        });

        // Plain group header at column 0. In repo mode a `[+]` spawn
        // button rides right-aligned on the same row, rendered only when
        // the group has a resolved repo_root — panes outside a git repo
        // get a plain title. Session groups are not a spawn target (a
        // session is not a repo to spawn into), so they always render a
        // plain title.
        // Every header is a fold: expanded ones carry a `▾` marker,
        // collapsed ones `▸` plus a vim-fold-style summary of what
        // expanding would reveal under the active filters — `(N panes)`
        // plus the eye-catching status segments (waiting / done / error)
        // that are nonzero. The summary is computed from the filtered
        // row set, so it never promises rows the active filter would
        // hide. The badge reserves its width first and the name is what
        // truncates, so on a narrow pane the counts survive; when even
        // a sliver of name would not fit next to the badge, the badge is
        // dropped rather than overflowing the row.
        let marker = if collapsed { "▸ " } else { "▾ " };
        let base_title = format!("{marker}{}", group.name);
        let badge_segments: Vec<(String, Color)> = if !collapsed {
            Vec::new()
        } else {
            let (mut waiting, mut done, mut error) = (0usize, 0usize, 0usize);
            for (pane, _) in &filtered_panes {
                match pane.status {
                    PaneStatus::Waiting => waiting += 1,
                    PaneStatus::Error => error += 1,
                    _ => {}
                }
                if pane.attention == PaneAttention::Done {
                    done += 1;
                }
            }
            // Window rows add to the total and to `error` when their
            // tracked task finished with a recorded non-zero exit code;
            // they have no waiting analogue.
            for window in &matched_windows {
                let finished_error = state
                    .pane_state(&window.pane_id)
                    .and_then(|s| s.window_finished.as_ref())
                    .is_some_and(|f| f.exit_code.is_some_and(|code| code != 0));
                if finished_error {
                    error += 1;
                }
                if window.attention == PaneAttention::Done {
                    done += 1;
                }
            }
            let total = filtered_panes.len() + matched_windows.len();
            let mut segments = vec![(
                format!(" ({} pane{})", total, if total == 1 { "" } else { "s" }),
                theme.text_muted,
            )];
            if waiting > 0 {
                segments.push((format!(" · {waiting} waiting"), theme.status_waiting));
            }
            // The done color is the same pulsing green the row icons
            // breathe, so a collapsed group's "come look" cue animates
            // in step with the rest of the list.
            if done > 0 {
                let color = theme
                    .attention_color(PaneAttention::Done, state.spinner_frame)
                    .unwrap_or(theme.text_muted);
                segments.push((format!(" · {done} done"), color));
            }
            if error > 0 {
                segments.push((format!(" · {error} error"), theme.status_error));
            }
            segments
        };
        let badge_text: String = badge_segments
            .iter()
            .map(|(text, _)| text.as_str())
            .collect();
        let badge_width = display_width(&badge_text);
        let title_color = if group_has_focused_pane {
            theme.accent
        } else {
            theme.text_active
        };
        let repo_root = match state.global.group_by {
            crate::state::GroupBy::Repo => group
                .panes
                .iter()
                .find_map(|(_, git)| git.repo_root.clone()),
            crate::state::GroupBy::Session => None,
        };
        let button_allowance = if repo_root.is_some() {
            SPAWN_BUTTON.len()
        } else {
            0
        };
        // The `+` button must stay visible: the title is truncated to
        // the space left of the button (and of the badge, when one is
        // shown). An untruncated long repo name used to push the button
        // past the panel edge — the row then rendered no `+` at all
        // while the click target (anchored at the right edge by
        // `click_targets::materialize`) stayed live.
        let title_budget = width.saturating_sub(button_allowance);
        let keep_badge = badge_width > 0 && title_budget >= badge_width + 3;
        let title = if keep_badge {
            truncate_to_width(&base_title, title_budget.saturating_sub(badge_width))
        } else {
            truncate_to_width(&base_title, title_budget)
        };
        let shown_width = display_width(&title) + if keep_badge { badge_width } else { 0 };
        let pad_width = width
            .saturating_sub(shown_width)
            .saturating_sub(button_allowance);
        if let Some(ref root) = repo_root {
            // The `+` click spawns into the group's own tmux session
            // (the focused pane's, else the first pane's) — not the
            // session the sidebar lives in.
            let session = group
                .panes
                .iter()
                .find(|(p, _)| p.pane_active)
                .or_else(|| group.panes.first())
                .map(|(p, _)| p.tmux_session.clone())
                .unwrap_or_default();
            collected.pending_spawn.push((
                collected.lines.len(),
                group.name.clone(),
                root.clone(),
                session,
            ));
        }
        // The whole header row is a click target for folding the group
        // (both directions). Registered before the line is pushed so the
        // recorded line index matches; the `+` spawn button above keeps
        // its slice of the row because `handle_mouse_click` matches it
        // first.
        collected
            .pending_header
            .push((collected.lines.len(), group.name.clone()));

        let header_selected = collapsed
            && state.focus_state.sidebar_focused
            && state.focus_state.focus == Focus::Panes
            && row_index == state.global.selected_pane_row;
        let header_bg = if header_selected {
            Some(theme.selection_bg)
        } else {
            None
        };
        let header_style = |fg: Color| match header_bg {
            Some(bg) => Style::default().fg(fg).bg(bg),
            None => Style::default().fg(fg),
        };
        let mut spans: Vec<Span<'static>> = vec![Span::styled(title, header_style(title_color))];
        if keep_badge {
            spans.extend(
                badge_segments
                    .into_iter()
                    .map(|(text, color)| Span::styled(text, header_style(color))),
            );
        }
        if button_allowance > 0 {
            let pad_style = header_bg
                .map(|bg| Style::default().bg(bg))
                .unwrap_or_default();
            spans.push(Span::styled(" ".repeat(pad_width), pad_style));
            let button_color = if group_has_focused_pane {
                theme.accent
            } else {
                theme.text_active
            };
            spans.push(Span::styled(SPAWN_BUTTON, header_style(button_color)));
        } else if let Some(bg) = header_bg
            && pad_width > 0
        {
            // Fill the rest of the row width so the selection highlight
            // spans the full collapsed header bar.
            spans.push(Span::styled(" ".repeat(pad_width), Style::default().bg(bg)));
        }
        collected.lines.push(Line::from(spans));
        if collapsed {
            collected.line_to_row.push(Some(row_index));
            row_index += 1;
            continue;
        }
        collected.line_to_row.push(None);

        // Agents and non-agent rows interleave in session → window →
        // pane order (see `group::ordered_group_rows`), so each window's
        // processes sit next to its agent instead of pooling below the
        // whole group. Window rows use a triangle status glyph
        // (see `row::window_row`), so they read as distinct without a
        // header line — unless the group's window level is on (the
        // session-mode `@sidebar_session_windows` or its repo-mode
        // counterpart `@sidebar_worktree_windows`): then a muted
        // `index:name` line renders above each window's rows, turning
        // the group into a `Group > Window > agent|process` hierarchy —
        // and the header takes the accent while one of the window's
        // panes holds the terminal, the child level of the group title's
        // highlight.
        // Header lines map
        // to `None` in `line_to_row` like the group header, and are
        // emitted lazily per distinct window key so a window whose rows
        // are all filtered out (search, repo filter) leaves no empty
        // header behind.
        let window_headers = match state.global.group_by {
            crate::state::GroupBy::Repo => state.global.worktree_windows,
            crate::state::GroupBy::Session => state.global.session_windows,
        };
        let mut current_window: Option<(&str, i64)> = None;
        for row in ordered_rows {
            if window_headers {
                let key = row.window_key();
                if current_window != Some(key) {
                    current_window = Some(key);
                    let window_focused =
                        focused_window_key.as_ref().is_some_and(|(session, index)| {
                            session.as_str() == key.0 && *index == key.1
                        });
                    let header_line_idx = collected.lines.len();
                    collected.lines.push(row::window_header_row(
                        key.1,
                        row.window_name(),
                        width,
                        theme,
                        window_focused,
                    ));
                    collected.line_to_row.push(None);
                    // The header reads as tmux's own window selector, so
                    // it is also a click target: the whole row jumps the
                    // tmux client to that window.
                    collected.pending_window_header.push((
                        header_line_idx,
                        key.0.to_string(),
                        key.1,
                    ));
                }
            }
            match row {
                crate::group::GroupRow::Agent((pane, git_info)) => {
                    let is_selected = state.focus_state.sidebar_focused
                        && state.focus_state.focus == Focus::Panes
                        && row_index == state.global.selected_pane_row;

                    let is_active = effective_focus.as_ref() == Some(&pane.pane_id);

                    let pane_state = state.pane_state(&pane.pane_id);
                    let ports = pane_state.map(|s| s.ports.as_slice());
                    let task_progress = pane_state.and_then(|s| s.task_progress.as_ref());
                    let status_line_idx = collected.lines.len();
                    // Density: the shared compact flag on the desktop,
                    // compact-on by default in popup mode (M-01
                    // 2026-12-08). The remove-marker branch below keys
                    // off the same local so marker placement follows the
                    // rendered rows.
                    let compact = state.effective_compact();
                    let pane_lines = if compact {
                        row::compact_row(
                            pane,
                            git_info,
                            is_selected,
                            is_active,
                            pane.flagged,
                            width,
                            &state.icons,
                            theme,
                            state.spinner_frame,
                            state.now,
                        )
                    } else {
                        row::render_pane_lines_with_ports(
                            pane,
                            git_info,
                            ports,
                            task_progress,
                            is_selected,
                            is_active,
                            pane.flagged,
                            width,
                            &state.icons,
                            theme,
                            state.spinner_frame,
                            state.now,
                            state.global.preview_lines,
                        )
                    };
                    let pane_line_count = pane_lines.len();
                    collected.lines.extend(pane_lines);
                    for _ in 0..pane_line_count {
                        collected.line_to_row.push(Some(row_index));
                    }

                    // Register the trailing `×` remove marker when the
                    // pane is a sidebar-spawned worktree. In full mode
                    // the marker rides on the branch row
                    // (`status_line_idx + 1`, present only when the
                    // pane rendered >= 2 lines); in compact mode it is
                    // pinned to the status row itself.
                    let remove_eligible = if compact {
                        true
                    } else {
                        git_info.is_worktree && pane_line_count >= 2
                    };
                    if pane.sidebar_spawned
                        && remove_eligible
                        && let Some(x) = row::sidebar_remove_marker_col(
                            git_info,
                            ports,
                            true,
                            width.saturating_sub(2),
                        )
                    {
                        let line_idx = if compact {
                            status_line_idx
                        } else {
                            status_line_idx + 1
                        };
                        collected
                            .pending_remove
                            .push((line_idx, x, pane.pane_id.clone()));
                    }

                    row_index += 1;
                }
                crate::group::GroupRow::Window(window) => {
                    let runtime = state.pane_state(&window.pane_id);
                    let is_selected = state.focus_state.sidebar_focused
                        && state.focus_state.focus == Focus::Panes
                        && row_index == state.global.selected_pane_row;
                    let is_active =
                        window.session_attached && window.window_active && window.pane_active;
                    let finished = runtime.and_then(|s| s.window_finished.clone());
                    // Window rows are a single status line in both
                    // densities. Every returned line maps to this row so
                    // the whole card is clickable.
                    let lines = row::window_row(
                        window,
                        runtime.map(|s| s.ports.as_slice()),
                        finished.as_ref(),
                        is_selected,
                        is_active,
                        window.flagged,
                        width,
                        &state.icons,
                        theme,
                        state.spinner_frame,
                    );
                    let line_count = lines.len();
                    collected.lines.extend(lines);
                    for _ in 0..line_count {
                        collected.line_to_row.push(Some(row_index));
                    }
                    row_index += 1;
                }
            }
        }
    }

    // An applied search that matches nothing leaves an empty panel; say so
    // instead of rendering a blank box. This line is not a selectable row,
    // so it maps to `None` in `line_to_row`.
    if collected.lines.is_empty() && state.search.has_query() {
        collected.lines.push(Line::from(Span::styled(
            format!("  no matches for {}", state.search.query.trim()),
            Style::default().fg(theme.text_muted),
        )));
        collected.line_to_row.push(None);
    }

    collected
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::group::{PaneGitInfo, RepoGroup};
    use crate::state::{AppState, GroupBy};
    use crate::tmux::{
        AgentType, PaneAttention, PaneInfo, PaneStatus, PermissionMode, WorktreeMetadata,
    };

    fn make_pane(id: &str, status: PaneStatus) -> PaneInfo {
        PaneInfo {
            pane_id: id.into(),
            pane_active: false,
            status,
            attention: PaneAttention::None,
            agent: AgentType::Claude,
            path: "/tmp/repo".into(),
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

    fn make_window_pane(
        id: &str,
        status: PaneStatus,
        session: &str,
        window_index: i64,
    ) -> PaneInfo {
        let mut pane = make_pane(id, status);
        pane.tmux_session = session.into();
        pane.window_index = window_index;
        pane
    }

    fn other_window_in(
        pane_id: &str,
        name: &str,
        command: &str,
        session: &str,
        window_index: i64,
    ) -> crate::group::OtherWindow {
        let mut w = other_window(pane_id, name, command);
        w.session_name = session.into();
        w.window_index = window_index;
        w
    }

    #[test]
    fn collect_empty_repo_groups_produces_no_lines() {
        let state = AppState::new("%0".into());
        let collected = collect(&state, 40);
        assert!(collected.lines.is_empty());
        assert!(collected.line_to_row.is_empty());
        assert!(collected.pending_spawn.is_empty());
        assert!(collected.pending_remove.is_empty());
    }

    fn other_window(pane_id: &str, name: &str, command: &str) -> crate::group::OtherWindow {
        crate::group::OtherWindow {
            window_id: "@5".into(),
            window_index: 0,
            window_name: name.into(),
            window_active: false,
            session_name: "main".into(),
            session_attached: true,
            attention: crate::tmux::PaneAttention::None,
            pane_id: pane_id.into(),
            pane_active: true,
            pane_pid: None,
            command: command.into(),
            command_args: None,
            path: "/tmp/repo".into(),
            git_info: PaneGitInfo::default(),
            status: crate::tmux::classify_window_status(command),
            pane_title: String::new(),
            flagged: false,
        }
    }

    fn line_text(line: &ratatui::text::Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn collect_renders_window_section_when_enabled() {
        let mut state = AppState::new("%0".into());
        state.global.show_windows = true;
        state.repo_groups = vec![RepoGroup {
            name: "repo".into(),
            has_focus: false,
            panes: vec![(make_pane("%1", PaneStatus::Idle), PaneGitInfo::default())],
        }];
        state.other_windows.insert(
            "/tmp/repo".into(),
            vec![other_window("%10", "cargo test", "cargo")],
        );

        let collected = collect(&state, 40);
        let text = collected
            .lines
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");

        assert!(text.contains("cargo"), "window row missing:\n{text}");
        assert!(text.contains('\u{25B2}'), "window glyph missing:\n{text}");
        // Layout: repo header, agent status, agent idle hint, then the
        // window card (maps to row index 1). No sub-header line.
        assert_eq!(
            collected.line_to_row,
            vec![None, Some(0), Some(0), Some(1)],
            "the window card must be selectable as row 1"
        );
    }

    #[test]
    fn collect_window_rows_stay_single_line_in_compact_mode() {
        // Density contract: compact mode is strictly one line per row, so
        // the window arm's `expanded = !compact` flag must keep the line
        // map at exactly one entry per row.
        let mut state = AppState::new("%0".into());
        state.global.show_windows = true;
        state.global.compact = true;
        state.repo_groups = vec![RepoGroup {
            name: "repo".into(),
            has_focus: false,
            panes: vec![(make_pane("%1", PaneStatus::Idle), PaneGitInfo::default())],
        }];
        state.other_windows.insert(
            "/tmp/repo".into(),
            vec![other_window("%10", "cargo test", "cargo")],
        );

        let collected = collect(&state, 40);
        // Header, one compact agent line, one window line.
        assert_eq!(
            collected.line_to_row,
            vec![None, Some(0), Some(1)],
            "compact density keeps every row to a single line"
        );
    }

    #[test]
    fn collect_interleaves_window_rows_after_their_window_agent() {
        // w mode: an agent plus two server panes in window 0, an agent
        // in window 1 with its own server. Rows must render in session
        // → window → pane order (agent, server1, server2, agent2,
        // server3) — not all agents first, all windows after.
        let mut state = AppState::new("%0".into());
        state.global.show_windows = true;
        let mut agent1 = make_window_pane("%1", PaneStatus::Running, "main", 0);
        agent1.prompt = "fix auth".into();
        let mut agent2 = make_window_pane("%2", PaneStatus::Running, "main", 1);
        agent2.prompt = "fix ui".into();
        state.repo_groups = vec![RepoGroup {
            name: "repo".into(),
            has_focus: false,
            panes: vec![
                (agent1, PaneGitInfo::default()),
                (agent2, PaneGitInfo::default()),
            ],
        }];
        state.other_windows.insert(
            "/tmp/repo".into(),
            vec![
                other_window_in("%10", "backend", "node", "main", 0),
                other_window_in("%11", "frontend", "npm", "main", 0),
                other_window_in("%12", "tests", "cargo", "main", 1),
            ],
        );

        let collected = collect(&state, 40);
        let text = collected
            .lines
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        let pos = |needle: &str| {
            text.lines()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("{needle:?} missing:\n{text}"))
        };
        assert!(
            pos("fix auth") < pos("node")
                && pos("node") < pos("npm")
                && pos("npm") < pos("fix ui")
                && pos("fix ui") < pos("cargo"),
            "rows must interleave by window:\n{text}"
        );

        // Selection targets follow the same order: window-0 cards sit
        // between the two agents, window-1's card after agent2.
        assert_eq!(
            collected.line_to_row,
            vec![
                None,
                Some(0),
                Some(0),
                Some(1),
                Some(2),
                Some(3),
                Some(3),
                Some(4)
            ],
            "line_to_row must match the interleaved render order"
        );
    }

    #[test]
    fn collect_collapsed_group_renders_header_only() {
        let mut state = AppState::new("%0".into());
        state.repo_groups = vec![
            RepoGroup {
                name: "backend".into(),
                has_focus: false,
                panes: vec![(make_pane("%1", PaneStatus::Idle), PaneGitInfo::default())],
            },
            RepoGroup {
                name: "frontend".into(),
                has_focus: false,
                panes: vec![(make_pane("%2", PaneStatus::Idle), PaneGitInfo::default())],
            },
        ];
        state.global.collapsed_groups.insert("backend".into());
        state.rebuild_row_targets();

        let collected = collect(&state, 40);
        let text = collected
            .lines
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            text.contains("▸ backend (1 pane)"),
            "collapsed header missing its fold summary:\n{text}"
        );
        assert!(
            text.contains("▾ frontend"),
            "expanded group missing:\n{text}"
        );
        assert_eq!(
            collected.line_to_row,
            vec![Some(0), None, None, Some(1), Some(1)],
            "the collapsed header and the expanded group's agent row are selectable"
        );
        // Every rendered header is a fold click target, collapsed or not.
        assert_eq!(
            collected.pending_header,
            vec![(0, "backend".to_string()), (2, "frontend".to_string())],
            "both headers must register fold click targets"
        );
    }

    #[test]
    fn collect_collapsed_badge_segments_reflect_status_counts() {
        // The badge describes what expanding would reveal under the
        // active filters: waiting/error segments only when nonzero, and
        // under a search filter the total narrows to the matching rows.
        let mut state = AppState::new("%0".into());
        state.repo_groups = vec![RepoGroup {
            name: "backend".into(),
            has_focus: false,
            panes: vec![
                (make_pane("%1", PaneStatus::Waiting), PaneGitInfo::default()),
                (make_pane("%2", PaneStatus::Running), PaneGitInfo::default()),
                (make_pane("%3", PaneStatus::Error), PaneGitInfo::default()),
            ],
        }];
        state.global.collapsed_groups.insert("backend".into());

        let badge_text = |state: &AppState| {
            let collected = collect(state, 60);
            line_text(&collected.lines[0])
        };
        assert_eq!(
            badge_text(&state),
            "▸ backend (3 panes) · 1 waiting · 1 error",
            "nonzero status segments render in the badge"
        );
    }

    #[test]
    fn collect_collapsed_session_group_badge_counts_window_panes() {
        // Both grouping modes fold: a collapsed session group's badge
        // counts its agent panes plus its process panes (when the w
        // level renders them).
        let mut state = AppState::new("%0".into());
        state.global.group_by = GroupBy::Session;
        state.global.show_windows = true;
        state.repo_groups = vec![RepoGroup {
            name: "work".into(),
            has_focus: false,
            panes: vec![(make_pane("%1", PaneStatus::Idle), PaneGitInfo::default())],
        }];
        state.other_windows.insert(
            "work".into(),
            vec![other_window("%10", "dev server", "node")],
        );
        state.global.collapsed_groups.insert("work".into());

        let collected = collect(&state, 60);
        let text = collected
            .lines
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("▸ work (2 panes)"),
            "session fold must count process panes:\n{text}"
        );
        assert_eq!(
            collected.line_to_row,
            vec![Some(0)],
            "the collapsed session header is selectable"
        );
    }

    #[test]
    fn collect_selected_collapsed_group_highlights_header() {
        let mut state = AppState::new("%0".into());
        state.focus_state.sidebar_focused = true;
        state.focus_state.focus = Focus::Panes;
        state.repo_groups = vec![RepoGroup {
            name: "backend".into(),
            has_focus: false,
            panes: vec![(make_pane("%1", PaneStatus::Idle), PaneGitInfo::default())],
        }];
        state.global.collapsed_groups.insert("backend".into());
        state.rebuild_row_targets();
        state.global.selected_pane_row = 0;

        let collected = collect(&state, 40);
        assert_eq!(collected.line_to_row, vec![Some(0)]);
        assert!(
            collected.lines[0]
                .spans
                .iter()
                .all(|span| span.style.bg == Some(state.theme.selection_bg)),
            "selected collapsed header should fill selection_bg across the row"
        );
    }

    #[test]
    fn collect_expanded_header_carries_no_badge() {
        let mut state = AppState::new("%0".into());
        state.repo_groups = vec![RepoGroup {
            name: "backend".into(),
            has_focus: false,
            panes: vec![(make_pane("%1", PaneStatus::Idle), PaneGitInfo::default())],
        }];

        let collected = collect(&state, 60);
        assert_eq!(line_text(&collected.lines[0]), "▾ backend");
    }

    #[test]
    fn collect_hides_window_section_when_disabled() {
        let mut state = AppState::new("%0".into());
        state.global.show_windows = false;
        state.repo_groups = vec![RepoGroup {
            name: "repo".into(),
            has_focus: false,
            panes: vec![(make_pane("%1", PaneStatus::Idle), PaneGitInfo::default())],
        }];
        state.other_windows.insert(
            "/tmp/repo".into(),
            vec![other_window("%10", "cargo test", "cargo")],
        );

        let collected = collect(&state, 40);
        let text = collected
            .lines
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            !text.contains("cargo test") && !text.contains('\u{25B2}'),
            "window section must be hidden:\n{text}"
        );
    }

    #[test]
    fn collect_session_mode_renders_agentless_session_windows() {
        // The w-mode session-manager view: a session without agents still
        // renders its header and its plain windows, and is not a spawn
        // target (a session is not a repo to spawn into).
        let mut state = AppState::new("%0".into());
        state.global.group_by = GroupBy::Session;
        state.global.show_windows = true;
        state.repo_groups = vec![RepoGroup {
            name: "solo".into(),
            has_focus: false,
            panes: vec![],
        }];
        state.other_windows.insert(
            "solo".into(),
            vec![other_window("%10", "cargo test", "cargo")],
        );

        let collected = collect(&state, 40);
        let text = collected
            .lines
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");

        assert!(text.contains("solo"), "session header missing:\n{text}");
        assert!(text.contains("cargo"), "window row missing:\n{text}");
        assert!(
            collected.pending_spawn.is_empty(),
            "session headers must not register spawn targets"
        );
    }

    #[test]
    fn collect_session_mode_header_stays_accent_for_focused_process_pane() {
        // The user sits in a plain shell (process pane) of session
        // "main": the header must keep its accent even though the
        // focused pane is not an agent row — and only that session's
        // header lights up, since a process pane belongs to exactly one
        // session. Works with `w` off: the bucket lookup does not go
        // through the rendered window rows.
        let mut state = AppState::new("%0".into());
        state.global.group_by = GroupBy::Session;
        state.repo_groups = vec![
            RepoGroup {
                name: "main".into(),
                has_focus: false,
                panes: vec![(make_pane("%1", PaneStatus::Idle), PaneGitInfo::default())],
            },
            RepoGroup {
                name: "other".into(),
                has_focus: false,
                panes: vec![(make_pane("%2", PaneStatus::Idle), PaneGitInfo::default())],
            },
        ];
        state.other_windows.insert(
            "main".into(),
            vec![other_window("%10", "dev server", "node")],
        );
        state.focus_state.focused_pane_id = Some("%10".into());

        let collected = collect(&state, 40);
        let title_fg = |name: &str| {
            collected
                .lines
                .iter()
                .find(|l| line_text(l) == format!("▾ {name}"))
                .expect("title line")
                .spans
                .first()
                .expect("title span")
                .style
                .fg
        };
        assert_eq!(title_fg("main"), Some(state.theme.accent));
        assert_eq!(title_fg("other"), Some(state.theme.text_active));
    }

    #[test]
    fn collect_proxy_focus_lights_cursor_window_agent_and_header() {
        // w off, cursor on a process pane sharing window 0 with two
        // agents: the first agent carries the active bar and the group
        // header accents; the second agent stays dark. The cursor pane id
        // (what `find_focused_pane_from` would resolve when the process
        // pane shares the sidebar's window) matches no agent row, so the
        // proxy is what lights the bar.
        let mut state = AppState::new("%0".into());
        state.global.show_windows = false;
        let a1 = make_window_pane("%1", PaneStatus::Idle, "main", 0);
        let mut a2 = make_window_pane("%2", PaneStatus::Idle, "main", 0);
        a2.agent = AgentType::Codex;
        state.repo_groups = vec![RepoGroup {
            name: "repo".into(),
            has_focus: false,
            panes: vec![(a1, PaneGitInfo::default()), (a2, PaneGitInfo::default())],
        }];
        let mut cursor = other_window("%10", "nvim", "nvim");
        cursor.window_active = true;
        state.other_windows.insert("/tmp/repo".into(), vec![cursor]);
        state.focus_state.focused_pane_id = Some("%10".into());
        state.resolve_proxy_focus(Some("main"));

        let collected = collect(&state, 40);
        let lines: Vec<String> = collected.lines.iter().map(line_text).collect();
        let claude = lines
            .iter()
            .find(|l| l.contains("claude"))
            .expect("claude row");
        assert!(
            claude.starts_with('\u{2503}'),
            "proxy must light the window's first agent:\n{claude:?}"
        );
        let codex = lines
            .iter()
            .find(|l| l.contains("codex"))
            .expect("codex row");
        assert!(
            codex.starts_with("  "),
            "the second agent stays dark:\n{codex:?}"
        );

        let title_fg = collected
            .lines
            .iter()
            .find(|l| line_text(l) == "▾ repo")
            .expect("title line")
            .spans
            .first()
            .expect("title span")
            .style
            .fg;
        assert_eq!(
            title_fg,
            Some(state.theme.accent),
            "the group holding the proxy accents its header"
        );
    }

    #[test]
    fn collect_session_mode_hides_agentless_sessions_when_windows_off() {
        let mut state = AppState::new("%0".into());
        state.global.group_by = GroupBy::Session;
        state.repo_groups = vec![RepoGroup {
            name: "solo".into(),
            has_focus: false,
            panes: vec![],
        }];
        state.other_windows.insert(
            "solo".into(),
            vec![other_window("%10", "cargo test", "cargo")],
        );

        let collected = collect(&state, 40);
        assert!(
            collected.lines.is_empty(),
            "w off keeps agent-less sessions out of the list"
        );
    }

    #[test]
    fn collect_session_mode_window_headers_nest_rows_under_their_window() {
        // @sidebar_session_windows on: each window's rows render under a
        // muted `index:name` header — the Session > Window >
        // agent|process level. Header lines are non-rows (`None` in
        // `line_to_row`), so selection still lands on agents/processes
        // only, in the same interleaved order as without the headers.
        let mut state = AppState::new("%0".into());
        state.global.group_by = GroupBy::Session;
        state.global.session_windows = true;
        state.global.show_windows = true;
        let mut agent1 = make_window_pane("%1", PaneStatus::Idle, "main", 0);
        agent1.window_name = "api".into();
        let mut agent2 = make_window_pane("%2", PaneStatus::Idle, "main", 1);
        agent2.window_name = "web".into();
        state.repo_groups = vec![RepoGroup {
            name: "main".into(),
            has_focus: false,
            panes: vec![
                (agent1, PaneGitInfo::default()),
                (agent2, PaneGitInfo::default()),
            ],
        }];
        state.other_windows.insert(
            "main".into(),
            vec![other_window_in("%10", "api", "node", "main", 0)],
        );

        let collected = collect(&state, 40);
        let lines: Vec<String> = collected.lines.iter().map(line_text).collect();

        // Session title, then per window: header, the window's agent
        // (status + idle hint), and its process card.
        assert_eq!(lines[0], "▾ main");
        assert_eq!(lines[1], " 0:api");
        assert_eq!(
            lines[5], " 1:web",
            "window 1's header precedes its rows:\n{lines:?}"
        );
        assert_eq!(
            collected.line_to_row,
            vec![
                None, // session header
                None, // window 0 header
                Some(0),
                Some(0), // agent in window 0
                Some(1), // process card in window 0
                None,    // window 1 header
                Some(2),
                Some(2), // agent in window 1
            ],
            "headers are non-rows; row targets keep the interleaved order"
        );
        // Every rendered window header is also a jump click target,
        // carrying the (session, window index) the click switches to.
        assert_eq!(
            collected.pending_window_header,
            vec![(1, "main".to_string(), 0), (5, "main".to_string(), 1)],
            "both window headers must register jump click targets"
        );
    }

    #[test]
    fn collect_session_mode_window_header_lights_for_focused_window() {
        // A focused agent lights its own window's `index:name` header in
        // the accent — the child level of the session title's highlight —
        // while sibling windows keep the dim ladder shade.
        let mut state = AppState::new("%0".into());
        state.global.group_by = GroupBy::Session;
        state.global.session_windows = true;
        state.global.show_windows = true;
        let mut agent1 = make_window_pane("%1", PaneStatus::Idle, "main", 0);
        agent1.window_name = "api".into();
        let mut agent2 = make_window_pane("%2", PaneStatus::Idle, "main", 1);
        agent2.window_name = "web".into();
        state.repo_groups = vec![RepoGroup {
            name: "main".into(),
            has_focus: false,
            panes: vec![
                (agent1, PaneGitInfo::default()),
                (agent2, PaneGitInfo::default()),
            ],
        }];
        state.focus_state.focused_pane_id = Some("%2".into());

        let collected = collect(&state, 40);
        let header_fg = |idx: usize| {
            collected.lines[idx]
                .spans
                .first()
                .expect("header span")
                .style
                .fg
        };
        // Lines: 0 session title, 1 window 0 header, 4 window 1 header.
        assert_eq!(header_fg(1), Some(state.theme.window_header));
        assert_eq!(
            header_fg(4),
            Some(state.theme.window_header_focus_color()),
            "the focused window's header takes the dimmed accent"
        );
        assert_ne!(
            header_fg(4),
            Some(state.theme.accent),
            "the focused window header must not render in the session title's full accent"
        );
    }

    #[test]
    fn collect_session_mode_stays_flat_without_the_window_level() {
        // Default (off): no window header lines — the group renders the
        // same flat interleaved list as before the option existed.
        let mut state = AppState::new("%0".into());
        state.global.group_by = GroupBy::Session;
        state.global.show_windows = true;
        let mut agent1 = make_window_pane("%1", PaneStatus::Idle, "main", 0);
        agent1.window_name = "api".into();
        let mut agent2 = make_window_pane("%2", PaneStatus::Idle, "main", 1);
        agent2.window_name = "web".into();
        state.repo_groups = vec![RepoGroup {
            name: "main".into(),
            has_focus: false,
            panes: vec![
                (agent1, PaneGitInfo::default()),
                (agent2, PaneGitInfo::default()),
            ],
        }];
        state.other_windows.insert(
            "main".into(),
            vec![other_window_in("%10", "api", "node", "main", 0)],
        );

        let collected = collect(&state, 40);
        assert_eq!(
            collected.line_to_row,
            vec![None, Some(0), Some(0), Some(1), Some(2), Some(2)],
            "flag off renders no window headers"
        );
    }

    #[test]
    fn collect_session_mode_window_headers_skip_fully_filtered_windows() {
        // The header emits lazily per window key, so a window whose only
        // row fails the search leaves no (empty) header behind.
        let mut state = AppState::new("%0".into());
        state.global.group_by = GroupBy::Session;
        state.global.session_windows = true;
        let mut visible = make_window_pane("%1", PaneStatus::Idle, "main", 0);
        visible.window_name = "api".into();
        visible.tmux_session = "api".into();
        let mut filtered = make_window_pane("%2", PaneStatus::Running, "main", 1);
        filtered.window_name = "web".into();
        state.search.query = "api".into();
        state.repo_groups = vec![RepoGroup {
            name: "main".into(),
            has_focus: false,
            panes: vec![
                (visible, PaneGitInfo::default()),
                (filtered, PaneGitInfo::default()),
            ],
        }];

        let collected = collect(&state, 40);
        let text = collected
            .lines
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("0:api"),
            "visible window keeps its header:\n{text}"
        );
        assert!(
            !text.contains("1:web"),
            "a window with no visible rows must not render a header:\n{text}"
        );
    }

    #[test]
    fn collect_repo_mode_window_headers_nest_rows_under_their_window() {
        // @sidebar_worktree_windows on (repo mode): each window's rows
        // render under a muted `index:name` header — the Repo > Window >
        // agent|process level, mirroring the session-mode level. The
        // option is mode-gated: session_windows stays off here, so only
        // the worktree flag can produce headers. Header lines are
        // non-rows (`None` in `line_to_row`), so selection still lands on
        // agents/processes only, in the same interleaved order as without
        // the headers.
        let mut state = AppState::new("%0".into());
        state.global.group_by = GroupBy::Repo;
        state.global.worktree_windows = true;
        state.global.show_windows = true;
        let mut agent1 = make_window_pane("%1", PaneStatus::Idle, "main", 0);
        agent1.window_name = "api".into();
        let mut agent2 = make_window_pane("%2", PaneStatus::Idle, "main", 1);
        agent2.window_name = "web".into();
        state.repo_groups = vec![RepoGroup {
            name: "repo".into(),
            has_focus: false,
            panes: vec![
                (agent1, PaneGitInfo::default()),
                (agent2, PaneGitInfo::default()),
            ],
        }];
        // Repo mode buckets non-agent panes by the group's repo key
        // (here the panes' grouping anchor, `path` with no launch cwd).
        state.other_windows.insert(
            "/tmp/repo".into(),
            vec![other_window_in("%10", "api", "node", "main", 0)],
        );

        let collected = collect(&state, 40);
        let lines: Vec<String> = collected.lines.iter().map(line_text).collect();

        // Repo title, then per window: header, the window's agent
        // (status + idle hint), and its process card.
        assert_eq!(lines[0], "▾ repo");
        assert_eq!(lines[1], " 0:api");
        assert_eq!(
            lines[5], " 1:web",
            "window 1's header precedes its rows:\n{lines:?}"
        );
        assert_eq!(
            collected.line_to_row,
            vec![
                None, // repo header
                None, // window 0 header
                Some(0),
                Some(0), // agent in window 0
                Some(1), // process card in window 0
                None,    // window 1 header
                Some(2),
                Some(2), // agent in window 1
            ],
            "headers are non-rows; row targets keep the interleaved order"
        );
        // Same jump registration as session mode — the session name
        // comes from the rows' `tmux_session`, not the group key.
        assert_eq!(
            collected.pending_window_header,
            vec![(1, "main".to_string(), 0), (5, "main".to_string(), 1)],
            "both window headers must register jump click targets"
        );
    }

    #[test]
    fn collect_repo_mode_stays_flat_without_the_window_level() {
        // Default (off): no window header lines — the group renders the
        // same flat interleaved list as before the option existed.
        let mut state = AppState::new("%0".into());
        state.global.group_by = GroupBy::Repo;
        state.global.show_windows = true;
        let mut agent1 = make_window_pane("%1", PaneStatus::Idle, "main", 0);
        agent1.window_name = "api".into();
        let mut agent2 = make_window_pane("%2", PaneStatus::Idle, "main", 1);
        agent2.window_name = "web".into();
        state.repo_groups = vec![RepoGroup {
            name: "repo".into(),
            has_focus: false,
            panes: vec![
                (agent1, PaneGitInfo::default()),
                (agent2, PaneGitInfo::default()),
            ],
        }];
        state.other_windows.insert(
            "/tmp/repo".into(),
            vec![other_window_in("%10", "api", "node", "main", 0)],
        );

        let collected = collect(&state, 40);
        assert_eq!(
            collected.line_to_row,
            vec![None, Some(0), Some(0), Some(1), Some(2), Some(2)],
            "flag off renders no window headers"
        );
    }

    #[test]
    fn collect_repo_mode_window_headers_do_not_leak_into_session_mode() {
        // Mode gating cuts both ways: `worktree_windows` on must not
        // produce headers while the panel is grouped by session — there
        // `session_windows` rules, and it stays off.
        let mut state = AppState::new("%0".into());
        state.global.group_by = GroupBy::Session;
        state.global.worktree_windows = true;
        state.global.show_windows = true;
        state.repo_groups = vec![RepoGroup {
            name: "main".into(),
            has_focus: false,
            panes: vec![(
                make_window_pane("%1", PaneStatus::Idle, "main", 0),
                PaneGitInfo::default(),
            )],
        }];
        state.other_windows.insert(
            "main".into(),
            vec![other_window_in("%10", "api", "node", "main", 0)],
        );

        let collected = collect(&state, 40);
        let text = collected
            .lines
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !text.contains("0:api"),
            "the repo-mode flag must not enable session-mode headers:\n{text}"
        );
    }

    #[test]
    fn collect_skips_group_when_search_excludes_all_panes() {
        let mut state = AppState::new("%0".into());
        // A query that matches no row field drops the whole group.
        state.search.query = "nomatch".into();
        state.repo_groups = vec![RepoGroup {
            name: "repo".into(),
            has_focus: false,
            panes: vec![(make_pane("%1", PaneStatus::Running), PaneGitInfo::default())],
        }];
        let collected = collect(&state, 40);
        // The "no matches" line renders, but no group rows or targets.
        assert!(collected.pending_spawn.is_empty());
        assert_eq!(collected.lines.len(), 1);
        assert!(line_text(&collected.lines[0]).contains("no matches"));
    }

    #[test]
    fn collect_records_pending_spawn_when_repo_root_present() {
        let mut state = AppState::new("%0".into());
        let git_info = PaneGitInfo {
            repo_root: Some("/tmp/repo".into()),
            branch: None,
            is_worktree: false,
            ..Default::default()
        };
        let mut pane = make_pane("%1", PaneStatus::Running);
        pane.tmux_session = "other-sess".into();
        state.repo_groups = vec![RepoGroup {
            name: "repo".into(),
            has_focus: false,
            panes: vec![(pane, git_info)],
        }];
        let collected = collect(&state, 40);
        assert_eq!(
            collected.pending_spawn.len(),
            1,
            "groups with a repo_root should emit a spawn target"
        );
        assert_eq!(collected.pending_spawn[0].1, "repo");
        assert_eq!(collected.pending_spawn[0].2, "/tmp/repo");
        assert_eq!(
            collected.pending_spawn[0].3, "other-sess",
            "the spawn target carries the group's tmux session"
        );
        // At least the header plus one pane row should have been pushed.
        assert!(!collected.lines.is_empty());
    }

    #[test]
    fn collect_pending_spawn_for_worktree_group_targets_main_repo_root() {
        // Deliberate contract (see Part B of the two-line-process-view
        // plan): the `+` button on a worktree group must spawn a NEW
        // worktree off the MAIN checkout, so it registers the main
        // `repo_root`, never the group's `worktree_root` (the key the
        // group itself is bucketed under). Pin this so nobody later
        // "fixes" the collector to key off the worktree path.
        let mut state = AppState::new("%0".into());
        let git_info = PaneGitInfo {
            repo_root: Some("/tmp/repo".into()),
            branch: None,
            is_worktree: true,
            worktree_root: Some("/tmp/repo-wt/tzcalc-m10".into()),
            ..Default::default()
        };
        state.repo_groups = vec![RepoGroup {
            name: "⎇ tzcalc-m10".into(),
            has_focus: false,
            panes: vec![(make_pane("%1", PaneStatus::Running), git_info)],
        }];
        let collected = collect(&state, 40);
        assert_eq!(
            collected.pending_spawn.len(),
            1,
            "worktree groups must still emit a spawn target"
        );
        assert_eq!(collected.pending_spawn[0].1, "⎇ tzcalc-m10");
        assert_eq!(
            collected.pending_spawn[0].2, "/tmp/repo",
            "the spawn target must be the main repo_root, not the worktree path"
        );
    }

    #[test]
    fn collect_no_pending_spawn_without_repo_root() {
        let mut state = AppState::new("%0".into());
        state.repo_groups = vec![RepoGroup {
            name: "raw-path".into(),
            has_focus: false,
            panes: vec![(make_pane("%1", PaneStatus::Running), PaneGitInfo::default())],
        }];
        let collected = collect(&state, 40);
        assert!(
            collected.pending_spawn.is_empty(),
            "groups without repo_root must not produce spawn targets"
        );
    }

    #[test]
    fn collect_pending_spawn_grows_with_repo_root_bearing_groups() {
        let mut state = AppState::new("%0".into());
        let with_root = |root: &str, name: &str, pane_id: &str| RepoGroup {
            name: name.into(),
            has_focus: false,
            panes: vec![(
                make_pane(pane_id, PaneStatus::Running),
                PaneGitInfo {
                    repo_root: Some(root.into()),
                    branch: None,
                    is_worktree: false,
                    ..Default::default()
                },
            )],
        };
        state.repo_groups = vec![
            with_root("/repo/a", "a", "%1"),
            with_root("/repo/b", "b", "%2"),
            with_root("/repo/c", "c", "%3"),
        ];
        let collected = collect(&state, 40);
        assert_eq!(collected.pending_spawn.len(), 3);
    }
}
