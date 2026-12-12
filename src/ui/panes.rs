mod chyron;
mod click_targets;
mod popups;
mod project_todo;
mod row;
mod row_collector;
mod todo;

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};

use crate::state::{
    AppState, Focus, PopupState, RemoveConfirmChoice, RemoveConfirmTarget, RepoFilter, SpawnField,
    SpawnModalAction, SpawnModalTarget,
};
use crate::ui::paint_background;

pub(super) const SPAWN_BUTTON: &str = "+";

/// Width of the clickable region around the `×` marker. One column of
/// slack on either side makes it comfortable to hit without stealing
/// clicks from adjacent branch text.
pub(super) const REMOVE_MARKER_HIT_WIDTH: u16 = 3;

use super::text::{display_width, truncate_to_width};

/// Compute a popup Rect centered inside `area`, clamped so it never
/// exceeds the parent (a narrow sidebar can't end up with a popup wider
/// than its own pane, which used to crash ratatui).
fn center_popup(area: Rect, desired_width: u16, desired_height: u16) -> Rect {
    let width = desired_width.min(area.width);
    let height = desired_height.min(area.height);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect::new(x, y, width, height)
}

/// Place a popup directly below screen row `anchor_y`, left-aligned to
/// `area`, and shift upward when it would overflow the bottom edge.
fn anchor_below(area: Rect, anchor_y: u16, desired_width: u16, desired_height: u16) -> Rect {
    let width = desired_width.min(area.width);
    let height = desired_height.min(area.height);
    let below = anchor_y.saturating_add(1);
    let bottom = area.y.saturating_add(area.height);
    let y = if below + height <= bottom {
        below
    } else {
        bottom.saturating_sub(height).max(area.y)
    };
    Rect::new(area.x, y, width, height)
}

/// Place a popup so its bottom edge sits directly above screen row
/// `anchor_y`, left-aligned to `area`, clamped to the top edge when the
/// space above is too short. The move picker uses this instead of
/// [`anchor_below`] because the TODO panel is docked to the sidebar's
/// bottom edge: below the item's row there is no room (the shift-up
/// fallback would cover the item), and covering the item would hide
/// what is being moved.
fn anchor_above(area: Rect, anchor_y: u16, desired_width: u16, desired_height: u16) -> Rect {
    let width = desired_width.min(area.width);
    let height = desired_height.min(area.height);
    let y = anchor_y.saturating_sub(height).max(area.y);
    Rect::new(area.x, y, width, height)
}

struct PaneLayout {
    header_area: Rect,
    list_area: Rect,
    /// Bottom TODO panel, pinned to the very bottom of the sidebar;
    /// zero-height while hidden. Its position is the stable anchor of
    /// the stacked pair.
    todo_area: Rect,
    /// Project TODO section, stacked directly above the manual panel;
    /// zero-height while hidden or when the project has no checklist.
    project_todo_area: Rect,
}

impl PaneLayout {
    /// Stack the bottom panels under the fixed header row: the manual
    /// TODO panel is pinned to the very bottom so its position never
    /// jumps when focus moves between projects (the project section's
    /// height is the volatile one — it appears, disappears, and
    /// resizes with the focused repo's file), and the project section
    /// stacks on top of it.
    fn compute(area: Rect, todo_height: u16, project_height: u16) -> Self {
        // Never let the panels crowd out the header row. The manual
        // panel claims its budget first; the project section takes
        // what remains.
        let todo_height = todo_height.min(area.height.saturating_sub(1));
        let project_height =
            project_height.min(area.height.saturating_sub(1).saturating_sub(todo_height));
        // One header row: the toolbar, or the chyron while it overlays
        // the toolbar. The row is always reserved so neither state
        // shifts the list.
        let header_area = Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: 1.min(area.height),
        };
        let list_area = Rect {
            x: area.x,
            y: area.y + header_area.height,
            width: area.width,
            height: area
                .height
                .saturating_sub(header_area.height)
                .saturating_sub(todo_height)
                .saturating_sub(project_height),
        };
        let todo_area = Rect {
            x: area.x,
            y: area.y + area.height.saturating_sub(todo_height),
            width: area.width,
            height: todo_height,
        };
        let project_todo_area = Rect {
            x: area.x,
            y: todo_area.y.saturating_sub(project_height),
            width: area.width,
            height: project_height,
        };
        Self {
            header_area,
            list_area,
            todo_area,
            project_todo_area,
        }
    }
}

/// Minimum agents-panel height the expanded Vercel-style spawn modal
/// needs: the content runs through the error/status row at inner
/// offset 10, so the inner area needs 11 rows and the popup 13 total.
/// Height 12 used to pick the expanded layout and then clamp the popup
/// to an inner height of 10 — where the reserved error/status row never
/// rendered, exactly where inline feedback matters most on a short
/// terminal (audit 2026-11-25 L-UI-1) — so 12 now falls back to the
/// compact layout.
const SPAWN_MODAL_EXPANDED_MIN_HEIGHT: u16 = 16;

/// Border rows contributed to the total popup height (top + bottom).
const POPUP_BORDER_ROWS: u16 = 2;

// Row offsets inside the inner area of the compact popup. REPO, MODE,
// and AGENT always render; NAME only for worktree spawns, so the
// folder layout is one row shorter and the error/status row moves up.
// The tappable action row (M-03 2026-12-08) sits between the fields
// and the status row in both orientations.
const COMPACT_REPO_Y: u16 = 0;
const COMPACT_MODE_Y: u16 = 1;
const COMPACT_AGENT_Y: u16 = 2;
const COMPACT_NAME_Y: u16 = 3;
const COMPACT_ACTION_Y: u16 = 4;
const COMPACT_ACTION_FOLDER_Y: u16 = 3;
const COMPACT_ERROR_Y: u16 = 5;
const COMPACT_ERROR_FOLDER_Y: u16 = 4;

// Row offsets inside the inner area of the expanded Vercel popup.
// Each section is label → value with a blank spacer between them.
// Same conditional-NAME rule as the compact layout; the action row
// reuses the trailing blank spacer before the status row.
const EXP_REPO_LABEL_Y: u16 = 1;
const EXP_REPO_VALUE_Y: u16 = 2;
const EXP_MODE_LABEL_Y: u16 = 4;
const EXP_MODE_VALUE_Y: u16 = 5;
const EXP_AGENT_LABEL_Y: u16 = 7;
const EXP_AGENT_VALUE_Y: u16 = 8;
const EXP_NAME_LABEL_Y: u16 = 10;
const EXP_NAME_VALUE_Y: u16 = 11;
const EXP_ACTION_Y: u16 = 12;
const EXP_ACTION_FOLDER_Y: u16 = 9;
const EXP_ERROR_Y: u16 = 13;
const EXP_ERROR_FOLDER_Y: u16 = 10;

pub(super) fn render_spawn_input_popup(frame: &mut Frame, state: &mut AppState, area: Rect) {
    let PopupState::SpawnInput {
        input,
        target_repo,
        kind_idx,
        agent_idx,
        field,
        anchor_y,
        error,
        working,
        ..
    } = &state.popup
    else {
        return;
    };
    let input = input.clone();
    let target_repo = target_repo.clone();
    let field = *field;
    let anchor_y = *anchor_y;
    let error = error.clone();
    let working = *working;
    let kind = crate::worktree::SPAWN_MODES
        .get(*kind_idx)
        .copied()
        .unwrap_or("");
    let has_name = *kind_idx == 1;
    let agent = crate::worktree::AGENTS
        .get(*agent_idx)
        .copied()
        .unwrap_or("");
    let theme = &state.theme;

    let popup_width = area.width.min(32).max(area.width.min(14));
    let compact = area.height < SPAWN_MODAL_EXPANDED_MIN_HEIGHT;
    // The NAME row exists only for worktree spawns; the folder layout
    // is one section shorter in both orientations.
    let content_rows: u16 = if compact {
        if has_name { 6 } else { 5 }
    } else if has_name {
        13
    } else {
        10
    };
    // The bottom row is either the in-flight status or the inline error.
    let status_rows: u16 = u16::from(working.is_some() || error.is_some());
    let popup_height = content_rows + status_rows + POPUP_BORDER_ROWS;
    let popup_rect = match anchor_y {
        Some(y) => anchor_below(area, y, popup_width, popup_height),
        None => center_popup(area, popup_width, popup_height),
    };
    state.popup.set_spawn_input_area(Some(popup_rect));

    frame.render_widget(Clear, popup_rect);
    paint_background(frame, theme, popup_rect);
    let title_trunc =
        truncate_to_width(" Spawn agent ", popup_rect.width.saturating_sub(2) as usize);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent))
        .title(Span::styled(
            title_trunc,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup_rect);
    frame.render_widget(block, popup_rect);

    // Row 0 is left blank as a top gutter in expanded mode. Content
    // rows get one column of left padding so they don't hug the border.
    let render_at = |frame: &mut Frame, y_offset: u16, spans: Vec<Span<'_>>| {
        if y_offset < inner.height {
            let row = Rect::new(
                inner.x + 1,
                inner.y + y_offset,
                inner.width.saturating_sub(2),
                1,
            );
            frame.render_widget(Paragraph::new(Line::from(spans)), row);
        }
    };

    let label_style = |target: SpawnField| {
        let base = Style::default().add_modifier(Modifier::BOLD);
        if field == target {
            base.fg(theme.accent)
        } else {
            base.fg(theme.text_muted)
        }
    };
    let value_style = |target: SpawnField| {
        if field == target {
            Style::default().fg(theme.text_active)
        } else {
            Style::default().fg(theme.text_muted)
        }
    };

    let content_width = inner.width.saturating_sub(2) as usize;
    let visible_input = tail_fit(&input, content_width.saturating_sub(1));
    let mut name_spans: Vec<Span<'_>> =
        vec![Span::styled(visible_input, value_style(SpawnField::Name))];
    if field == SpawnField::Name {
        name_spans.push(Span::styled("█", Style::default().fg(theme.accent)));
    }
    let agent_value = truncate_to_width(agent, content_width);
    let kind_value = truncate_to_width(kind, content_width);
    let repo_value = truncate_to_width(&target_repo, content_width);
    // A working status renders in the muted color at the same row the
    // inline error uses; the two never show together (dispatch clears
    // the error, and keys are swallowed until the result lands).
    let status_spans = if let Some(status) = working {
        Some(vec![Span::styled(
            truncate_to_width(status, content_width),
            Style::default().fg(theme.text_muted),
        )])
    } else {
        error.as_ref().map(|err| {
            vec![Span::styled(
                truncate_to_width(err, content_width),
                Style::default().fg(theme.status_error),
            )]
        })
    };

    // M-03 2026-12-08: tappable action row (the phone path to
    // confirm/cancel, which on a keyboard are Enter/Esc) plus tap
    // targets on the field rows (tap = focus, and on REPO/MODE/AGENT
    // one tap cycles the value forward). Rewritten every frame; stale
    // entries after a close are unreachable (routing is gated on
    // `is_spawn_input_open`).
    state.layout.spawn_modal_targets.clear();
    let action_y = if compact {
        if has_name {
            COMPACT_ACTION_Y
        } else {
            COMPACT_ACTION_FOLDER_Y
        }
    } else if has_name {
        EXP_ACTION_Y
    } else {
        EXP_ACTION_FOLDER_Y
    };
    let confirm_label = "[ Spawn ]";
    let cancel_label = "[ Cancel ]";
    let mut record_target = |rect: Rect, action: SpawnModalAction| {
        state
            .layout
            .spawn_modal_targets
            .push(SpawnModalTarget { rect, action });
    };
    let action_spans = vec![
        Span::styled(
            confirm_label,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(cancel_label, Style::default().fg(theme.text_muted)),
    ];

    if compact {
        render_at(
            frame,
            COMPACT_REPO_Y,
            vec![Span::styled(repo_value, value_style(SpawnField::Repo))],
        );
        record_target(
            field_row_rect(inner, COMPACT_REPO_Y),
            SpawnModalAction::Field(SpawnField::Repo),
        );
        render_at(
            frame,
            COMPACT_MODE_Y,
            vec![Span::styled(kind_value, value_style(SpawnField::Mode))],
        );
        record_target(
            field_row_rect(inner, COMPACT_MODE_Y),
            SpawnModalAction::Field(SpawnField::Mode),
        );
        render_at(
            frame,
            COMPACT_AGENT_Y,
            vec![Span::styled(agent_value, value_style(SpawnField::Agent))],
        );
        record_target(
            field_row_rect(inner, COMPACT_AGENT_Y),
            SpawnModalAction::Field(SpawnField::Agent),
        );
        if has_name {
            render_at(frame, COMPACT_NAME_Y, name_spans);
            record_target(
                field_row_rect(inner, COMPACT_NAME_Y),
                SpawnModalAction::Field(SpawnField::Name),
            );
        }
        render_at(frame, action_y, action_spans);
        record_target(
            Rect::new(
                inner.x + 1,
                inner.y + action_y,
                confirm_label.len() as u16,
                1,
            ),
            SpawnModalAction::Confirm,
        );
        record_target(
            Rect::new(
                inner.x + 1 + confirm_label.len() as u16 + 2,
                inner.y + action_y,
                cancel_label.len() as u16,
                1,
            ),
            SpawnModalAction::Cancel,
        );
        if let Some(status) = status_spans {
            let error_y = if has_name {
                COMPACT_ERROR_Y
            } else {
                COMPACT_ERROR_FOLDER_Y
            };
            render_at(frame, error_y, status);
        }
    } else {
        render_at(
            frame,
            EXP_REPO_LABEL_Y,
            vec![Span::styled("REPO", label_style(SpawnField::Repo))],
        );
        render_at(
            frame,
            EXP_REPO_VALUE_Y,
            vec![Span::styled(repo_value, value_style(SpawnField::Repo))],
        );
        record_target(
            field_row_rect(inner, EXP_REPO_VALUE_Y),
            SpawnModalAction::Field(SpawnField::Repo),
        );
        render_at(
            frame,
            EXP_MODE_LABEL_Y,
            vec![Span::styled("MODE", label_style(SpawnField::Mode))],
        );
        render_at(
            frame,
            EXP_MODE_VALUE_Y,
            vec![Span::styled(kind_value, value_style(SpawnField::Mode))],
        );
        record_target(
            field_row_rect(inner, EXP_MODE_VALUE_Y),
            SpawnModalAction::Field(SpawnField::Mode),
        );
        render_at(
            frame,
            EXP_AGENT_LABEL_Y,
            vec![Span::styled("AGENT", label_style(SpawnField::Agent))],
        );
        render_at(
            frame,
            EXP_AGENT_VALUE_Y,
            vec![Span::styled(agent_value, value_style(SpawnField::Agent))],
        );
        record_target(
            field_row_rect(inner, EXP_AGENT_VALUE_Y),
            SpawnModalAction::Field(SpawnField::Agent),
        );
        if has_name {
            render_at(
                frame,
                EXP_NAME_LABEL_Y,
                vec![Span::styled("NAME", label_style(SpawnField::Name))],
            );
            render_at(frame, EXP_NAME_VALUE_Y, name_spans);
            record_target(
                field_row_rect(inner, EXP_NAME_VALUE_Y),
                SpawnModalAction::Field(SpawnField::Name),
            );
        }
        render_at(frame, action_y, action_spans);
        record_target(
            Rect::new(
                inner.x + 1,
                inner.y + action_y,
                confirm_label.len() as u16,
                1,
            ),
            SpawnModalAction::Confirm,
        );
        record_target(
            Rect::new(
                inner.x + 1 + confirm_label.len() as u16 + 2,
                inner.y + action_y,
                cancel_label.len() as u16,
                1,
            ),
            SpawnModalAction::Cancel,
        );
        if let Some(status) = status_spans {
            let error_y = if has_name {
                EXP_ERROR_Y
            } else {
                EXP_ERROR_FOLDER_Y
            };
            render_at(frame, error_y, status);
        }
    }
}

/// The padded content row at `y` inside a spawn modal's inner area —
/// the tap target recorded for a field row (M-03 2026-12-08). Same
/// geometry `render_at` draws at, so the tap lands on what the user
/// sees.
fn field_row_rect(inner: Rect, y: u16) -> Rect {
    Rect::new(inner.x + 1, inner.y + y, inner.width.saturating_sub(2), 1)
}

/// Keep only the trailing `max_width` display cells of `text` so the
/// cursor at the end stays visible in a narrow input box. Prepends `…`
/// when truncation is applied.
fn tail_fit(text: &str, max_width: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    if max_width == 0 {
        return String::new();
    }
    if display_width(text) <= max_width {
        return text.to_string();
    }
    let budget = max_width.saturating_sub(1);
    let mut taken = 0usize;
    let mut byte_start = text.len();
    for (i, ch) in text.char_indices().rev() {
        let w = ch.width().unwrap_or(0);
        if taken + w > budget {
            break;
        }
        taken += w;
        byte_start = i;
    }
    let mut out = String::with_capacity(3 + (text.len() - byte_start));
    out.push('…');
    out.push_str(&text[byte_start..]);
    out
}

pub(super) fn render_remove_confirm_popup(frame: &mut Frame, state: &mut AppState, area: Rect) {
    let (label, has_worktree, warning, error, working) = match &state.popup {
        PopupState::RemoveConfirm {
            label,
            has_worktree,
            warning,
            error,
            working,
            ..
        } => (
            label.clone(),
            *has_worktree,
            warning.clone(),
            error.clone(),
            *working,
        ),
        _ => return,
    };
    let theme = &state.theme;

    // Narrow-friendly: put the pane label in the title, keep option
    // rows short enough to fit in ~16 columns. The consequence block
    // grows the popup; an in-flight status or inline error reserves one
    // more row (the two never show together — same contract as the
    // spawn modal). Folder spawns have no worktree to remove, so the
    // dialog degenerates to a plain window-close confirm.
    let option_rows: u16 = if has_worktree { 3 } else { 2 };
    let popup_height: u16 =
        option_rows + 2 + warning.len() as u16 + u16::from(error.is_some() || working.is_some());
    let popup_rect = center_popup(area, area.width.min(28), popup_height);
    state.popup.set_remove_confirm_area(Some(popup_rect));
    frame.render_widget(Clear, popup_rect);
    paint_background(frame, theme, popup_rect);
    let title_text = format!(" {label} ");
    let title = truncate_to_width(&title_text, popup_rect.width.saturating_sub(2) as usize);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.status_error))
        .title(Span::styled(title, Style::default().fg(theme.status_error)));
    let inner = block.inner(popup_rect);
    frame.render_widget(block, popup_rect);

    let render_row = |frame: &mut Frame, y_offset: u16, text: &str, style: Style| {
        if y_offset < inner.height {
            let row = Rect::new(inner.x, inner.y + y_offset, inner.width, 1);
            let truncated = truncate_to_width(text, row.width as usize);
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(truncated, style))),
                row,
            );
        }
    };

    // M-03 2026-12-08: the option rows are tappable with key parity —
    // record each rendered row's rect for the click router. Rewritten
    // every frame; stale entries after a close are unreachable (routing
    // is gated on `is_remove_confirm_open`).
    state.layout.remove_confirm_targets.clear();
    let mut record_row = |y_offset: u16, choice: RemoveConfirmChoice| {
        if y_offset < inner.height {
            state
                .layout
                .remove_confirm_targets
                .push(RemoveConfirmTarget {
                    rect: Rect::new(inner.x, inner.y + y_offset, inner.width, 1),
                    choice,
                });
        }
    };

    if has_worktree {
        render_row(
            frame,
            0,
            "[y] remove worktree",
            Style::default().fg(theme.status_error),
        );
        record_row(0, RemoveConfirmChoice::WindowAndWorktree);
        render_row(
            frame,
            1,
            "[c] close window only",
            Style::default().fg(theme.text_active),
        );
        record_row(1, RemoveConfirmChoice::WindowOnly);
        render_row(
            frame,
            2,
            "[n] cancel",
            Style::default().fg(theme.text_muted),
        );
        record_row(2, RemoveConfirmChoice::Cancel);
    } else {
        render_row(
            frame,
            0,
            "[y] close window",
            Style::default().fg(theme.status_error),
        );
        record_row(0, RemoveConfirmChoice::WindowAndWorktree);
        render_row(
            frame,
            1,
            "[n] cancel",
            Style::default().fg(theme.text_muted),
        );
        record_row(1, RemoveConfirmChoice::Cancel);
    }
    // Force-remove consequences (`worktree remove --force` + `branch -D`
    // run while the agent is still working) — the user must see what is
    // unrecoverable before pressing y. Folder spawns instead show the
    // static "window only" notice.
    let warning_style = Style::default().fg(theme.status_error);
    for (i, line) in warning.iter().enumerate() {
        render_row(frame, option_rows + i as u16, line, warning_style);
    }
    // The bottom row is either the in-flight status or the inline error —
    // same contract as the spawn modal (dispatch clears the error before
    // the operation starts, and keys are swallowed until the result lands).
    if let Some(status) = working {
        render_row(
            frame,
            option_rows + warning.len() as u16,
            status,
            Style::default().fg(theme.text_muted),
        );
    } else if let Some(err) = error {
        render_row(
            frame,
            option_rows + warning.len() as u16,
            &err,
            warning_style,
        );
    }
}

pub(super) fn render_repo_popup(frame: &mut Frame, state: &mut AppState, area: Rect) {
    // Copy the palette out first: the copy-target write-back below
    // needs `&mut state` while the styles still reference the theme.
    let theme = state.theme.clone();
    let repos = state.repo_names();
    // `repo_names` always leads with the "All" sentinel, so this is
    // defensive only.
    if repos.is_empty() {
        state.notices.copy_targets.clear();
        return;
    }

    // The menu merges the old standalone notices popup (version /
    // plugin / missing-hooks, with click-to-copy prompt slots) above the
    // repo list. When no notice exists the menu is just the repo list,
    // as before.
    let show_notices = crate::ui::notices::has_info(state);
    let repo_header = show_notices;
    let max_name_len = repos.iter().map(|r| display_width(r)).max().unwrap_or(3);

    // Width: padding(1 left + 1 right) + widest content + borders(2).
    // The floor of 12 keeps tiny menus readable, but the
    // `.min(area.width)` must apply LAST — on a narrow sidebar a `.max`
    // applied after the min would push the popup wider than its own
    // pane (the same clamp-order bug `center_popup`/`anchor_below`
    // already guard against).
    let max_inner = area.width.saturating_sub(4) as usize;
    let (notices_widest, notices_count) = if show_notices {
        crate::ui::notices::section_metrics(state, max_inner)
    } else {
        (0, 0)
    };
    let content_widest = max_name_len
        .max(if repo_header {
            display_width("Repos")
        } else {
            0
        })
        .max(notices_widest);
    let popup_width = (content_widest + 4).max(12).min(area.width as usize) as u16;

    // Height: section lines + a blank separator + optional "Repos"
    // header + one row per repo + the footer (divider + Help entry,
    // M-03 2026-12-08) + borders(2), anchored below the single header
    // row and clamped to the space that remains.
    let repo_start_row = if show_notices {
        notices_count + 1 + 1
    } else {
        0
    };
    let inner_rows = repo_start_row + repos.len() + crate::state::REPO_MENU_FOOTER_ROWS;
    let height_budget = area.height.saturating_sub(1);
    let popup_height = ((inner_rows as u16) + 2).min(height_budget);

    if popup_height < 5 || popup_width < 2 {
        // The viewport cannot fit the menu's minimum shape (borders +
        // the Help footer + one list row): leaving the popup
        // open-but-unrendered silently eats every key, and Enter applies
        // a filter change the user never saw (audit 2026-11-19 B4).
        // Refuse it instead — the popup closes and the user reopens once
        // the sidebar has the rows for it.
        state.close_repo_popup();
        state.notices.copy_targets.clear();
        return;
    }

    // Right-aligned, below the header row.
    let popup_x = area.x + area.width.saturating_sub(popup_width);
    let popup_y = area.y + 1;
    let popup_rect = Rect::new(popup_x, popup_y, popup_width, popup_height);
    state.popup.set_repo_area(Some(popup_rect));

    frame.render_widget(Clear, popup_rect);
    paint_background(frame, &theme, popup_rect);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent));
    let inner = block.inner(popup_rect);
    frame.render_widget(block, popup_rect);

    let inner_width = inner.width as usize;

    // Notices section first: same content the old popup rendered, with
    // its copy slots materialized at the menu's absolute coords. Rows
    // the popup's height clips must not keep live click targets.
    let mut row = 0usize;
    if show_notices {
        let (notices_lines, slots) = crate::ui::notices::section_lines(state, inner_width);
        for line in &notices_lines {
            if row >= inner.height as usize {
                break;
            }
            let line_rect = Rect::new(inner.x, inner.y + row as u16, inner.width, 1);
            frame.render_widget(Paragraph::new(vec![line.clone()]), line_rect);
            row += 1;
        }
        crate::ui::notices::materialize_copy_targets(state, &slots, inner, 0);
        // Blank separator between the sections.
        if row < inner.height as usize {
            row += 1;
        }
    } else {
        state.notices.copy_targets.clear();
    }

    if repo_header && row < inner.height as usize {
        let line_rect = Rect::new(inner.x, inner.y + row as u16, inner.width, 1);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(
                    " {}",
                    truncate_to_width("Repos", inner_width.saturating_sub(1))
                ),
                Style::default().fg(theme.accent),
            ))),
            line_rect,
        );
        row += 1;
    }

    // The repo list: selection index maps to `repo_start_row + i`. One
    // past the list sits the footer's Help entry (`== repos.len()`, M-03
    // 2026-12-08).
    let repo_start = row as u16;
    state.popup.set_repo_start(repo_start);
    // The footer's fixed rows (divider + Help) come off the bottom of
    // the list window: the list never renders into them and the
    // `N more ↓` indicator stands just above the divider.
    let visible_repo_rows = inner
        .height
        .saturating_sub(repo_start + crate::state::REPO_MENU_FOOTER_ROWS as u16)
        as usize;
    // A list longer than the window scrolls todo-style: the last row
    // then carries the `N more ↓` indicator instead of a repo, so every
    // repo stays reachable on a short sidebar (audit 2026-11-25 M-UI-3).
    // On a one-row window the list keeps its only row and the indicator
    // stands down — reserving the row left a blank popup while the keys
    // and selection kept operating invisibly (audit B-62).
    let list_rows = if repos.len() > visible_repo_rows && visible_repo_rows > 1 {
        visible_repo_rows - 1
    } else {
        visible_repo_rows
    };
    // The renderer owns the scroll: clamp it to the list and keep the
    // selection inside the window, so a popup opened on a filtered repo
    // deep in the list lands with the selection visible.
    //
    // The selection is clamped first: `repo_groups` can shrink on a
    // background snapshot while the popup is open, and an out-of-range
    // selected used to underflow the `N more ↓` math into a panic (debug)
    // or `usize::MAX more ↓` garbage (release) — audit B-19. One past the
    // list is the footer's Help entry and stays selectable.
    let selected = state.repo_popup_selected().min(repos.len());
    state.set_repo_popup_selected(selected);
    let max_scroll = repos.len().saturating_sub(list_rows);
    let mut scroll = state.repo_popup_scroll().min(max_scroll);
    if selected == repos.len() {
        // The Help entry is the fixed footer: selecting it parks the
        // list at its bottom so the last repos stay visible above the
        // divider.
        scroll = max_scroll;
    } else if selected < scroll {
        scroll = selected;
    } else if list_rows > 0 && selected >= scroll + list_rows {
        scroll = selected + 1 - list_rows;
    }
    state.popup.set_repo_scroll(scroll);
    for (i, name) in repos.iter().enumerate().skip(scroll).take(list_rows) {
        let is_highlighted = i == selected;
        let is_current = match &state.global.repo_filter {
            RepoFilter::All => i == 0,
            RepoFilter::Repo(n) => *n == *name,
        };

        let truncated = truncate_to_width(name, inner_width.saturating_sub(1));
        let text = format!(" {}", truncated);
        let text_dw = display_width(&text);
        let padding = " ".repeat(inner_width.saturating_sub(text_dw));

        let style = if is_highlighted {
            Style::default()
                .fg(theme.text_active)
                .bg(theme.selection_bg)
        } else if is_current {
            Style::default().fg(theme.text_active)
        } else {
            Style::default().fg(theme.text_muted)
        };

        let line_rect = Rect::new(
            inner.x,
            inner.y + repo_start + (i - scroll) as u16,
            inner.width,
            1,
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!("{}{}", text, padding),
                style,
            ))),
            line_rect,
        );
    }

    // The scroll indicator, in the row the list gave up: what the
    // window hides above and below (same convention as the TODO
    // panel's `↑1 · 1 more ↓`). Shown whenever the list overflowed —
    // including at the bottom, where only the hidden head remains. On
    // a one-row window the list kept its row, so there is no reserved
    // indicator row and it stands down rather than painting over the
    // popup border (audit B-62).
    let indicator_row_reserved = usize::from(repo_start) + list_rows < inner.height as usize;
    if list_rows > 0 && repos.len() > visible_repo_rows && indicator_row_reserved {
        let above = scroll;
        let below = repos.len().saturating_sub(scroll + list_rows);
        let indicator = match (above > 0, below > 0) {
            (true, true) => format!(" ↑{above} · {below} more ↓"),
            (true, false) => format!(" ↑{above}"),
            (false, true) => format!(" {below} more ↓"),
            (false, false) => String::new(),
        };
        let truncated = truncate_to_width(&indicator, inner_width.saturating_sub(1));
        let line_rect = Rect::new(
            inner.x,
            inner.y + repo_start + list_rows as u16,
            inner.width,
            1,
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                truncated,
                Style::default().fg(theme.text_muted),
            ))),
            line_rect,
        );
    }

    // The menu's footer: a divider, then the Help entry (M-03
    // 2026-12-08 — on a phone keyboard `?` is Shift+/, unreachable, so
    // the dropdown is help's tappable path). Fixed rows at the popup's
    // bottom: always visible and tappable even when the list overflows,
    // which the wheel cannot scroll (popup-open wheel events stand
    // down). Rendered last so it wins any overlap with a list the
    // height clamp squeezed.
    let footer_start = inner
        .height
        .saturating_sub(crate::state::REPO_MENU_FOOTER_ROWS as u16) as usize;
    let divider_rect = Rect::new(inner.x, inner.y + footer_start as u16, inner.width, 1);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            // Border-inactive, not text: the divider separates, it does
            // not read.
            "─".repeat(inner.width as usize),
            Style::default().fg(theme.border_inactive),
        ))),
        divider_rect,
    );

    let help_selected = selected == repos.len();
    let help_label = " Help";
    let help_pad = " ".repeat(inner_width.saturating_sub(display_width(help_label)));
    let help_style = if help_selected {
        Style::default()
            .fg(theme.text_active)
            .bg(theme.selection_bg)
    } else {
        Style::default().fg(theme.text_muted)
    };
    let help_rect = Rect::new(inner.x, inner.y + footer_start as u16 + 1, inner.width, 1);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!("{help_label}{help_pad}"),
            help_style,
        ))),
        help_rect,
    );
}

/// The "move to list" picker (`m` on a todo item): anchored just above
/// the todo item being moved — the spawn modal's below-the-row trick
/// mirrored for a bottom-docked panel, where below the row there is no
/// room and covering the item would hide what is being moved. One row
/// per other list; same scrolling contract as the repo popup — the
/// renderer owns the scroll clamp and reserves the last row for the
/// `N more ↓` indicator when the list overflows — but no notices
/// section, so every inner row above the indicator is a pickable list.
pub(super) fn render_todo_move_popup(frame: &mut Frame, state: &mut AppState, area: Rect) {
    let theme = state.theme.clone();
    let item_index = match &state.popup {
        PopupState::TodoMoveList { item_index, .. } => *item_index,
        _ => return,
    };
    let targets = state.todo_move_targets();
    let names: Vec<String> = targets
        .iter()
        .map(|&index| state.todos.lists[index].display_name().to_string())
        .collect();
    if names.is_empty() {
        state.close_todo_move_popup();
        return;
    }

    // Width: padding(1 left + 1 right) + widest name + borders(2),
    // floored at 12 and clamped to the sidebar (same clamp order as the
    // repo popup — the `.min(area.width)` must apply last).
    let max_name_len = names.iter().map(|n| display_width(n)).max().unwrap_or(3);
    let popup_width = (max_name_len + 4).max(12).min(area.width as usize) as u16;
    let popup_height = ((names.len() as u16) + 2).max(3).min(area.height);
    if popup_height < 3 || popup_width < 2 {
        // A <=3-row sidebar cannot fit the picker: leaving it open but
        // unrendered would eat every key (audit 2026-11-19 B4's rule).
        state.close_todo_move_popup();
        return;
    }
    // Anchor just above the item's first rendered row — read from this
    // frame's row targets, so scroll shifts while the picker is open
    // keep it attached. Falls back to the panel's top edge when the row
    // is not among the targets (scrolled out of view, or the panel has
    // not rendered yet).
    let anchor_y = state
        .layout
        .todo_row_targets
        .iter()
        .find(|target| target.index == item_index)
        .map(|target| target.rect.y)
        .unwrap_or(state.layout.todo_area.y);
    let popup_rect = anchor_above(area, anchor_y, popup_width, popup_height);
    state.popup.set_todo_move_area(Some(popup_rect));

    frame.render_widget(Clear, popup_rect);
    paint_background(frame, &theme, popup_rect);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent));
    let inner = block.inner(popup_rect);
    frame.render_widget(block, popup_rect);

    let inner_width = inner.width as usize;
    let visible_rows = inner.height as usize;
    let list_rows = if names.len() > visible_rows && visible_rows > 1 {
        visible_rows - 1
    } else {
        visible_rows
    };
    // The renderer owns the scroll: clamp to the list and keep the
    // selection inside the window (the same contract the repo popup's
    // list lives by; an out-of-range selection must not underflow the
    // indicator math — audit B-19).
    let selected = state
        .todo_move_popup_selected()
        .min(names.len().saturating_sub(1));
    state.set_todo_move_popup_selected(selected);
    let max_scroll = names.len().saturating_sub(list_rows);
    let mut scroll = state.todo_move_popup_scroll().min(max_scroll);
    if selected < scroll {
        scroll = selected;
    } else if list_rows > 0 && selected >= scroll + list_rows {
        scroll = selected + 1 - list_rows;
    }
    state.set_todo_move_popup_scroll(scroll);
    for (i, name) in names.iter().enumerate().skip(scroll).take(list_rows) {
        let is_highlighted = i == selected;
        let truncated = truncate_to_width(name, inner_width.saturating_sub(1));
        let text = format!(" {}", truncated);
        let text_dw = display_width(&text);
        let padding = " ".repeat(inner_width.saturating_sub(text_dw));
        let style = if is_highlighted {
            Style::default()
                .fg(theme.text_active)
                .bg(theme.selection_bg)
        } else {
            Style::default().fg(theme.text_muted)
        };
        let line_rect = Rect::new(inner.x, inner.y + (i - scroll) as u16, inner.width, 1);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!("{}{}", text, padding),
                style,
            ))),
            line_rect,
        );
    }

    // The scroll indicator in the row the list gave up (same convention
    // as the repo popup; stands down on a one-row window — audit B-62).
    let indicator_row_reserved = list_rows < visible_rows;
    if list_rows > 0 && names.len() > visible_rows && indicator_row_reserved {
        let above = scroll;
        let below = names.len().saturating_sub(scroll + list_rows);
        let indicator = match (above > 0, below > 0) {
            (true, true) => format!(" ↑{above} · {below} more ↓"),
            (true, false) => format!(" ↑{above}"),
            (false, true) => format!(" {below} more ↓"),
            (false, false) => String::new(),
        };
        let truncated = truncate_to_width(&indicator, inner_width.saturating_sub(1));
        let line_rect = Rect::new(inner.x, inner.y + list_rows as u16, inner.width, 1);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                truncated,
                Style::default().fg(theme.text_muted),
            ))),
            line_rect,
        );
    }
}

/// Inter-agent inbox for one pane (`i` under Panes focus). The mailbox
/// file is read fresh every frame — a delivery that lands while the
/// popup is open appears on the next tick without any refresh plumbing.
/// Rows follow the `msg list` shape (state, sender, first body line)
/// with the state carrying the color; `Enter` jumps to the sender,
/// `d` stamps the selected message seen, `Esc` closes.
pub(super) fn render_mailbox_popup(frame: &mut Frame, state: &mut AppState, area: Rect) {
    let theme = state.theme.clone();
    let Some(pane) = state.mailbox_popup_pane().map(str::to_string) else {
        return;
    };
    let messages = state.mailbox_popup_messages().unwrap_or_default();

    // Row text is computed before the geometry so the width fits the
    // widest row (capped to the sidebar). The pane label in the header
    // resolves like the rows do: session title, else agent label.
    let pane_label = state
        .pane_by_id(&pane)
        .map(crate::state::chyron_label)
        .unwrap_or_else(|| pane.clone());
    let header = format!("inbox — {pane_label}");
    let rows: Vec<(String, ratatui::style::Color)> = messages
        .iter()
        .map(|m| {
            let hold = if m.hold.is_empty() {
                String::new()
            } else {
                format!(" ({})", m.hold)
            };
            let first_line = m.body.lines().next().unwrap_or("");
            let text = format!(
                "{}{} · {}: {}",
                m.state.as_str(),
                hold,
                m.from_agent,
                first_line
            );
            let color = match m.state {
                crate::msg::MsgState::Queued => theme.status_waiting,
                crate::msg::MsgState::Staged => theme.status_error,
                crate::msg::MsgState::Delivered => theme.text_active,
                crate::msg::MsgState::Seen | crate::msg::MsgState::Replied => theme.text_muted,
                crate::msg::MsgState::Refused => theme.text_inactive,
            };
            (text, color)
        })
        .collect();

    let widest = rows
        .iter()
        .map(|(text, _)| display_width(text))
        .chain(std::iter::once(display_width(&header)))
        .max()
        .unwrap_or(3);
    // Width: padding(1 + 1) + widest + borders(2), clamped to the
    // sidebar (same clamp order as the repo popup — `.min` last).
    let popup_width = (widest + 4).max(14).min(area.width as usize) as u16;
    // Height: header + one row per message (or the empty-mailbox line)
    // + borders(2), clamped.
    let content_rows = rows.len().max(1) + 1;
    let popup_height = ((content_rows as u16) + 2).max(3).min(area.height);
    if popup_height < 3 || popup_width < 2 {
        // Cannot fit: close rather than eat every key (audit
        // 2026-11-19 B4's rule).
        state.close_mailbox_popup();
        return;
    }
    let popup_rect = match state.layout.selected_row_screen_y {
        // Popovers open next to the control that opened them (UI
        // conventions): the trigger is the selected row, so the inbox
        // drops below it — and shifts up when the row sits near the
        // sidebar's bottom edge, like every anchored popover here.
        Some(anchor_y) => anchor_below(area, anchor_y, popup_width, popup_height),
        // No frame yet (or the selection is scrolled away): fall back
        // to below the header row, the repo menu's anchor.
        None => anchor_below(area, area.y, popup_width, popup_height),
    };
    state.set_mailbox_popup_area(Some(popup_rect));

    frame.render_widget(Clear, popup_rect);
    paint_background(frame, &theme, popup_rect);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent));
    let inner = block.inner(popup_rect);
    frame.render_widget(block, popup_rect);

    let inner_width = inner.width as usize;
    let header_rect = Rect::new(inner.x, inner.y, inner.width, 1);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(
                " {}",
                truncate_to_width(&header, inner_width.saturating_sub(1))
            ),
            Style::default().fg(theme.accent),
        ))),
        header_rect,
    );

    if rows.is_empty() {
        let empty_rect = Rect::new(inner.x, inner.y + 1, inner.width, 1);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " no messages",
                Style::default().fg(theme.text_muted),
            ))),
            empty_rect,
        );
        return;
    }

    // The renderer owns the scroll: clamp and keep the selection inside
    // the window (the repo/todo picker contract; B-19's underflow guard).
    let visible_rows = (inner.height as usize).saturating_sub(1);
    let list_rows = if rows.len() > visible_rows && visible_rows > 1 {
        visible_rows - 1
    } else {
        visible_rows
    };
    let selected = state.mailbox_popup_selected().min(rows.len() - 1);
    state.set_mailbox_popup_selected(selected);
    let max_scroll = rows.len().saturating_sub(list_rows);
    let mut scroll = state.mailbox_popup_scroll().min(max_scroll);
    if selected < scroll {
        scroll = selected;
    } else if list_rows > 0 && selected >= scroll + list_rows {
        scroll = selected + 1 - list_rows;
    }
    state.set_mailbox_popup_scroll(scroll);
    for (i, (text, color)) in rows.iter().enumerate().skip(scroll).take(list_rows) {
        let is_highlighted = i == selected;
        let truncated = truncate_to_width(text, inner_width.saturating_sub(1));
        let body = format!(" {}", truncated);
        let padding = " ".repeat(inner_width.saturating_sub(display_width(&body)));
        let style = if is_highlighted {
            Style::default().fg(*color).bg(theme.selection_bg)
        } else {
            Style::default().fg(*color)
        };
        let line_rect = Rect::new(inner.x, inner.y + 1 + (i - scroll) as u16, inner.width, 1);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!("{}{}", body, padding),
                style,
            ))),
            line_rect,
        );
    }

    // Scroll indicator in the row the list gave up (repo popup's
    // convention; stands down on a one-row window — audit B-62).
    let indicator_row_reserved = list_rows < visible_rows;
    if list_rows > 0 && rows.len() > visible_rows && indicator_row_reserved {
        let above = scroll;
        let below = rows.len().saturating_sub(scroll + list_rows);
        let indicator = match (above > 0, below > 0) {
            (true, true) => format!(" ↑{above} · {below} more ↓"),
            (true, false) => format!(" ↑{above}"),
            (false, true) => format!(" {below} more ↓"),
            (false, false) => String::new(),
        };
        let truncated = truncate_to_width(&indicator, inner_width.saturating_sub(1));
        let line_rect = Rect::new(inner.x, inner.y + 1 + list_rows as u16, inner.width, 1);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                truncated,
                Style::default().fg(theme.text_muted),
            ))),
            line_rect,
        );
    }
}

fn render_header_into(frame: &mut Frame, state: &mut AppState, area: Rect) {
    // The chyron overlays the toolbar while an event is alive; the
    // toolbar owns the row the rest of the time. Either way the row is
    // reserved, so the list never shifts.
    //
    // Both branches share the row geometry: the overview button owns
    // the left columns and the menu button the right ones, so the
    // banner's room is the row minus both. It is stamped every frame
    // so the chyron's display-window math (state/chyron.rs) measures
    // the width the banner actually renders at — measuring against the
    // full row width closed the window before an overflowing banner
    // finished scrolling (audit 2026-11-25 H-UI-1).
    let button_w = (chyron::BUTTON_WIDTH as u16).min(area.width);
    let overview_w = crate::state::OVERVIEW_BUTTON_WIDTH.min(area.width);
    let banner_w = area
        .width
        .saturating_sub(button_w)
        .saturating_sub(overview_w);
    state.layout.banner_width = Some(banner_w);
    if let Some((banner_text, banner_kind, banner_frame)) = state.chyron.visible_banner_at(state) {
        // The banner leaves the overview button's left columns and the
        // menu button's corner free, so both stay visible — and
        // clickable — over it.
        if banner_w > 0
            && let Some(line) =
                chyron::render_chyron(state, &banner_text, banner_kind, banner_frame, banner_w)
        {
            let banner_area = Rect::new(area.x + overview_w, area.y, banner_w, area.height);
            frame.render_widget(Paragraph::new(vec![line]), banner_area);
        }
        let overview_area = Rect::new(area.x, area.y, overview_w, area.height);
        let overview_line = Line::from(chyron::overview_button_spans(state));
        frame.render_widget(Paragraph::new(vec![overview_line]), overview_area);
        let button_x = area.x + area.width.saturating_sub(button_w);
        let button_area = Rect::new(button_x, area.y, button_w, area.height);
        let button_line = Line::from(chyron::menu_button_spans(state));
        frame.render_widget(Paragraph::new(vec![button_line]), button_area);
        // Same contract as the toolbar branch: the click column is
        // width - button width. Written on chyron frames too so a
        // first-frame banner still leaves the button clickable.
        state.layout.menu_button_col = Some(area.width.saturating_sub(button_w));
    } else {
        let (line, menu_btn_col) = chyron::render_secondary_header(state, area.width);
        state.layout.menu_button_col = menu_btn_col;
        frame.render_widget(Paragraph::new(vec![line]), area);
    }
}

fn compute_scroll_offset(state: &mut AppState, total_lines: usize, list_area: Rect) -> usize {
    state.scrolls.panes.total_lines = total_lines;
    state.scrolls.panes.visible_height = list_area.height as usize;
    // Clamp a stale offset to the new content size. When the list shrinks
    // (view switch, agents disappearing) the offset can point past the
    // last line and render an empty panel; the activity and git panels
    // already clamp the same way.
    state.scrolls.panes.scroll(0);

    // Auto-scroll to keep selected agent visible — only while the
    // viewport is still following the selection: a wheel scroll handed
    // the viewport to the user, and re-anchoring here used to snap it
    // back as soon as the selection reached an edge (audit B-17).
    if state.scrolls.panes.follow_selection
        && state.focus_state.sidebar_focused
        && state.focus_state.focus == Focus::Panes
    {
        let mut first_line: Option<usize> = None;
        let mut last_line: Option<usize> = None;
        for (i, mapping) in state.layout.line_to_row.iter().enumerate() {
            if *mapping == Some(state.global.selected_pane_row) {
                if first_line.is_none() {
                    first_line = Some(i);
                }
                last_line = Some(i);
            }
        }
        if let (Some(first), Some(last)) = (first_line, last_line) {
            let visible_h = list_area.height as usize;
            let offset = state.scrolls.panes.offset;
            let row_height = last - first + 1;
            if row_height > visible_h {
                // A row taller than the viewport cannot satisfy both
                // anchors: the old two-branch logic alternated top- and
                // bottom-anchoring every frame — the viewport ping-ponged
                // at ~5 Hz while the cursor rested on the tall row (audit
                // 2026-11-25 M-UI-1). Bring the row in from whichever
                // side it is fully off-screen, then leave the user's
                // wheel alone while any part of it is visible.
                if last < offset || first >= offset + visible_h {
                    state.scrolls.panes.offset = first.saturating_sub(1);
                }
            } else if first < offset {
                state.scrolls.panes.offset = first.saturating_sub(1);
            } else if last >= offset + visible_h {
                state.scrolls.panes.offset = (last + 1).saturating_sub(visible_h);
            }
        }
    }

    state.scrolls.panes.offset
}

fn render_pane_rows(
    frame: &mut Frame,
    lines: Vec<Line<'static>>,
    scroll_offset: usize,
    list_area: Rect,
) {
    let paragraph = Paragraph::new(lines).scroll((scroll_offset as u16, 0));
    frame.render_widget(paragraph, list_area);
}

fn render_flash_banner_into(frame: &mut Frame, state: &mut AppState, area: Rect) {
    // Render flash banner (spawn / remove feedback) before popups so
    // popups stay on top.
    if let Some((kind, text)) = state.take_flash() {
        let flash_y = area.y + area.height.saturating_sub(1);
        let flash_rect = Rect::new(area.x, flash_y, area.width, 1);
        // Record where the banner painted so click routing can keep the
        // covered row inert for the banner's lifetime (audit 2026-11-19
        // B2). Cleared on the first banner-free frame.
        state.layout.flash_rect = Some(flash_rect);
        frame.render_widget(Clear, flash_rect);
        paint_background(frame, &state.theme, flash_rect);
        let theme = &state.theme;
        // Severity travels with the message from the reporter (audit
        // 2026-11-25 L-UI-3) — no substring sniffing.
        let color = match kind {
            crate::state::FlashKind::Error => theme.status_error,
            crate::state::FlashKind::Info => theme.accent,
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(text, Style::default().fg(color)))),
            flash_rect,
        );
    } else {
        state.layout.flash_rect = None;
    }
}

pub fn draw_agents(frame: &mut Frame, state: &mut AppState, area: Rect) {
    // Collect the agent rows up front: the TODO panel sizes itself to
    // the rows the agent list doesn't use, so it needs the rendered line
    // count before the layout is computed. Width drives the row count,
    // not height, so `area.width` matches the later `list_area`.
    let row_collector::CollectedRows {
        lines,
        line_to_row,
        pending_spawn,
        pending_remove,
        pending_header,
        pending_window_header,
    } = row_collector::collect(state, area.width);
    let todo_height = todo::panel_height(state, area, lines.len());
    let project_height = project_todo::panel_height(state, area, lines.len(), todo_height);
    let layout = PaneLayout::compute(area, todo_height, project_height);
    state.layout.todo_area = layout.todo_area;
    state.layout.project_todo_area = layout.project_todo_area;
    state.layout.toolbar_row = layout.header_area.y;
    render_header_into(frame, state, layout.header_area);

    state.layout.line_to_row = line_to_row;
    let scroll_offset = compute_scroll_offset(state, lines.len(), layout.list_area);
    click_targets::materialize(
        state,
        pending_spawn,
        pending_remove,
        pending_header,
        pending_window_header,
        scroll_offset,
        layout.list_area,
    );
    render_pane_rows(frame, lines, scroll_offset, layout.list_area);

    todo::render_todo_panel(frame, state, layout.todo_area);
    project_todo::render_project_todo_panel(frame, state, layout.project_todo_area);

    render_flash_banner_into(frame, state, area);
    popups::render_if_open(frame, state, area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_layout_splits_area_into_header_and_list() {
        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 20,
        };
        let layout = PaneLayout::compute(area, 0, 0);
        assert_eq!(layout.header_area.x, 0);
        assert_eq!(layout.header_area.y, 0);
        assert_eq!(layout.header_area.width, 40);
        assert_eq!(layout.header_area.height, 1);
        assert_eq!(layout.list_area.y, 1);
        assert_eq!(layout.list_area.height, 19);
        assert_eq!(layout.list_area.width, 40);
    }

    #[test]
    fn pane_layout_handles_tiny_area() {
        // Only 1 row available — the header takes it, the list collapses.
        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 1,
        };
        let layout = PaneLayout::compute(area, 0, 0);
        assert_eq!(layout.header_area.height, 1);
        assert_eq!(layout.list_area.height, 0);
    }

    #[test]
    fn pane_layout_handles_zero_height() {
        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 0,
        };
        let layout = PaneLayout::compute(area, 0, 0);
        assert_eq!(layout.header_area.height, 0);
        assert_eq!(layout.list_area.height, 0);
    }

    #[test]
    fn pane_layout_reserves_todo_panel_at_bottom() {
        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 20,
        };
        let layout = PaneLayout::compute(area, 6, 0);
        assert_eq!(layout.list_area.y, 1);
        assert_eq!(layout.list_area.height, 13);
        assert_eq!(layout.todo_area.y, 14);
        assert_eq!(layout.todo_area.height, 6);
    }

    #[test]
    fn pane_layout_stacks_project_section_above_the_todo_panel() {
        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 20,
        };
        let layout = PaneLayout::compute(area, 6, 4);
        assert_eq!(layout.list_area.height, 9, "header + 6 + 4 off 20");
        assert_eq!(layout.todo_area.y, 14, "manual panel pinned to the bottom");
        assert_eq!(layout.todo_area.height, 6);
        assert_eq!(
            layout.project_todo_area.y, 10,
            "project section stacks above"
        );
        assert_eq!(layout.project_todo_area.height, 4);
    }

    #[test]
    fn pane_layout_gives_the_todo_panel_priority_on_short_areas() {
        // The budget is shared under the header: the manual panel keeps
        // its rows first, the project section takes what remains, and
        // the list collapses before either panel is squeezed out.
        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 5,
        };
        let layout = PaneLayout::compute(area, 10, 10);
        assert_eq!(layout.header_area.height, 1);
        assert_eq!(layout.todo_area.height, 4);
        assert_eq!(layout.todo_area.y, 1);
        assert_eq!(layout.project_todo_area.height, 0);
        assert_eq!(layout.list_area.height, 0);
    }

    #[test]
    fn pane_layout_clamps_todo_panel_to_header_space() {
        // A panel taller than the pane leaves the header row intact
        // and collapses the list to zero.
        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 5,
        };
        let layout = PaneLayout::compute(area, 10, 0);
        assert_eq!(layout.header_area.height, 1);
        assert_eq!(layout.todo_area.height, 4);
        assert_eq!(layout.list_area.height, 0);
    }

    #[test]
    fn pane_layout_respects_non_zero_origin() {
        let area = Rect {
            x: 5,
            y: 10,
            width: 30,
            height: 15,
        };
        let layout = PaneLayout::compute(area, 0, 0);
        assert_eq!(layout.header_area.x, 5);
        assert_eq!(layout.header_area.y, 10);
        assert_eq!(layout.list_area.x, 5);
        assert_eq!(layout.list_area.y, 11);
        assert_eq!(layout.list_area.height, 14);
    }

    #[test]
    fn spawn_target_rects_cover_rendered_spawn_buttons() {
        // Contract between the repo-header render in row_collector (title
        // padded so SPAWN_BUTTON sits at the right edge) and the
        // click-target math in click_targets::materialize (rect anchored
        // at list_area.x + width - btn_width): every rendered `+` glyph
        // must land inside one of the registered RepoSpawnTarget rects,
        // mirroring the remove-`×` column contract test in
        // ui/panes/row.rs.
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::layout::Position;

        let mut state = AppState::new("%99".into());
        let pane = crate::tmux::PaneInfo {
            pane_id: "%1".into(),
            pane_active: false,
            status: crate::tmux::PaneStatus::Running,
            attention: crate::tmux::PaneAttention::None,
            agent: crate::tmux::AgentType::Claude,
            path: "/tmp/myrepo".into(),
            launch_cwd: String::new(),
            current_command: String::new(),
            prompt: String::new(),
            prompt_is_response: false,
            started_at: None,
            wait_reason: String::new(),
            permission_mode: crate::tmux::PermissionMode::Default,
            subagents: vec![],
            pane_pid: None,
            worktree: crate::tmux::WorktreeMetadata::default(),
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
            msg_unread: 0,
            msg_queued: false,
            msg_last: String::new(),
            pair_with: String::new(),
        };
        state.repo_groups = vec![crate::group::RepoGroup {
            name: "myrepo".into(),
            has_focus: false,
            panes: vec![(
                pane,
                crate::group::PaneGitInfo {
                    repo_root: Some("/tmp/myrepo".into()),
                    branch: None,
                    is_worktree: false,
                    ..Default::default()
                },
            )],
        }];

        let area = Rect::new(0, 0, 40, 10);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| draw_agents(frame, &mut state, area))
            .unwrap();
        let buf = terminal.backend().buffer();

        assert_eq!(
            state.layout.repo_spawn_targets.len(),
            1,
            "a repo group with a repo_root must register exactly one spawn target"
        );
        let target = &state.layout.repo_spawn_targets[0];
        assert_eq!(target.repo_name, "myrepo");
        assert_eq!(target.rect.width, SPAWN_BUTTON.len() as u16);
        assert_eq!(
            target.rect.x,
            area.x + area.width - SPAWN_BUTTON.len() as u16,
            "spawn rect must pin to the right edge of the list area"
        );

        let mut rendered_buttons = 0;
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                if buf[(x, y)].symbol() == SPAWN_BUTTON {
                    rendered_buttons += 1;
                    assert!(
                        target.rect.contains(Position { x, y }),
                        "rendered `+` at ({x},{y}) is not covered by the spawn target rect {:?}",
                        target.rect
                    );
                }
            }
        }
        assert_eq!(
            rendered_buttons, 1,
            "exactly one `+` spawn button should render"
        );
    }

    #[test]
    fn move_popup_anchors_above_the_selected_item() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut state = AppState::new("%99".into());
        state.todos.set_items(vec![crate::todo::TodoItem {
            text: "a".into(),
            done: false,
        }]);
        state.todos.lists.push(crate::todo::TodoList {
            name: "Work".into(),
            named: true,
            items: Vec::new(),
        });
        state.open_todo_move_popup();

        let area = Rect::new(0, 0, 40, 12);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| {
                // The panel renders first, bottom-docked like the real
                // layout, building the row targets the picker anchors
                // against. The popup's bottom edge must sit directly
                // above the item's row — attached to it, never covering
                // it.
                super::todo::render_todo_panel(frame, &mut state, Rect::new(0, 8, 40, 4));
                super::render_todo_move_popup(frame, &mut state, area);
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut lines = Vec::new();
        for y in 0..buf.area.height {
            let mut line = String::new();
            for x in 0..buf.area.width {
                line.push_str(buf[(x, y)].symbol());
            }
            lines.push(line.trim_end().to_string());
        }
        insta::assert_snapshot!(lines.join("\n"), @"






        ╭──────────╮
        │ Work     │
        ╰──────────╯default · 1/1───────────────
        [ ] a
        ");
    }

    #[test]
    fn list_mode_swaps_the_todos_header_icon() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut state = AppState::new("%99".into());
        state.todos.set_items(vec![crate::todo::TodoItem {
            text: "a".into(),
            done: false,
        }]);
        state.todos.list_mode = true;

        let area = Rect::new(0, 0, 40, 3);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| super::todo::render_todo_panel(frame, &mut state, area))
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut lines = Vec::new();
        for y in 0..buf.area.height {
            let mut line = String::new();
            for x in 0..buf.area.width {
                line.push_str(buf[(x, y)].symbol());
            }
            lines.push(line.trim_end().to_string());
        }
        insta::assert_snapshot!(lines.join("\n"), @"
        ─ # todos · default · 1/1───────────────
        [ ] a
        ");
    }

    #[test]
    fn move_popup_without_targets_closes_itself() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut state = AppState::new("%99".into());
        state.todos.set_items(vec![crate::todo::TodoItem {
            text: "a".into(),
            done: false,
        }]);
        state.todos.lists.push(crate::todo::TodoList {
            name: "Work".into(),
            named: true,
            items: Vec::new(),
        });
        state.open_todo_move_popup();
        assert!(state.is_todo_move_popup_open());
        // The other list disappears under the open picker (an external
        // rewrite collapsed the file to one list).
        state.todos.lists.remove(1);

        let area = Rect::new(0, 0, 40, 12);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| super::render_todo_move_popup(frame, &mut state, area))
            .unwrap();

        assert!(
            !state.is_todo_move_popup_open(),
            "no rows to pick: the popup must not linger open and eat keys"
        );
    }
}
