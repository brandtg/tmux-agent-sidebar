use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};

use super::ctx::RowCtx;
use crate::ui::text::{display_width, truncate_to_width};

/// Left indent before the branch label inside [`branch_ports_row`].
const BRANCH_ROW_LEFT_PREFIX: &str = "  ";

/// Port-info prefix placed between the branch text and the port list
/// when both are shown on the same row.
const BRANCH_ROW_PORT_PREFIX: &str = "  ";

/// The remove marker's glyph.
const REMOVE_MARKER: &str = "×";

/// Whether the trailing `×` remove marker should even be considered
/// for this pane. Gated on sidebar-spawn + a visible worktree `+`
/// prefix so plain branches never get a spurious action affordance.
fn should_emit_remove_marker(git_info: &crate::group::PaneGitInfo, sidebar_spawned: bool) -> bool {
    sidebar_spawned && crate::ui::text::branch_label(git_info).starts_with("+ ")
}

/// Display width of the right cluster's movement/dirty pieces.
fn movement_dirty_width(git_info: &crate::group::PaneGitInfo) -> usize {
    let mut width = 0usize;
    if let Some((ahead, behind)) = git_info.ahead_behind {
        if ahead > 0 {
            width += display_width(&format!("↑{ahead}"));
        }
        if behind > 0 {
            width += display_width(&format!("↓{behind}"));
        }
    }
    if git_info.dirty_count > 0 {
        width += display_width(&format!("~{}", git_info.dirty_count));
    }
    width
}

/// Layout numbers for the branch/ports row's right-aligned cluster: the
/// display width it occupies (including the remove marker when it
/// fits), the port text truncated to the room left over, and whether
/// the remove marker fit. One computation for the renderer and the
/// click-target registration so the two can never disagree about a
/// clipped-off `×` (audit B-37: the marker used to overflow the row
/// off-screen while its click target stayed live over the port digits).
///
/// Priority order when the row is narrow: movement/dirty, then the `×`
/// (reserved first — it is the row's action affordance), then the ports
/// truncated lowest-first, then the branch label taking what remains.
fn right_cluster_plan(
    git_info: &crate::group::PaneGitInfo,
    ports: Option<&[u16]>,
    emit_remove_marker: bool,
    inner_width: usize,
) -> (usize, Option<String>, bool) {
    let mut width = movement_dirty_width(git_info);
    let has_ports = ports.is_some_and(|p| !p.is_empty());
    // The marker's glyph column plus the separator space before it (only
    // when something renders left of it). Reserving the separator
    // optimistically when ports exist but none fit only costs one spare
    // column.
    let marker_cost = usize::from(emit_remove_marker)
        + usize::from(emit_remove_marker && (width > 0 || has_ports));
    let port_budget = inner_width
        .saturating_sub(width + marker_cost)
        .saturating_sub(display_width(BRANCH_ROW_PORT_PREFIX));
    let ports_text = super::port_text_lowest_first(ports, port_budget);
    if let Some(text) = &ports_text {
        width += display_width(BRANCH_ROW_PORT_PREFIX) + display_width(text);
    }
    // The marker fits when its glyph (plus the separator, when the
    // cluster rendered something before it) stays inside the row.
    let marker_fits = emit_remove_marker && width + usize::from(width > 0) < inner_width;
    if marker_fits {
        width += usize::from(width > 0) + 1;
    }
    (width, ports_text, marker_fits)
}

/// Compute the column offset (within the full pane row) where the
/// trailing remove-`×` marker lands for a sidebar-spawned worktree.
/// The marker is pinned to the rightmost column of the row so it
/// mirrors the repo header's right-aligned `+` spawn button —
/// "action buttons always live at the right edge". Returns `None`
/// when the pane is not eligible, or when the row is too narrow to
/// render the marker at all — a clipped-off `×` must not keep a live
/// click target (audit B-37).
pub fn sidebar_remove_marker_col(
    git_info: &crate::group::PaneGitInfo,
    ports: Option<&[u16]>,
    sidebar_spawned: bool,
    inner_width: usize,
) -> Option<u16> {
    if !should_emit_remove_marker(git_info, sidebar_spawned) {
        return None;
    }
    let (_, _, marker_fits) = right_cluster_plan(git_info, ports, true, inner_width);
    if !marker_fits {
        return None;
    }
    // Row total width = marker(1) + space(1) + inner_width, so the
    // last column (0-indexed) is `inner_width + 1`.
    Some((inner_width + 1) as u16)
}

pub(super) fn branch_ports_row(
    git_info: &crate::group::PaneGitInfo,
    ports: Option<&[u16]>,
    sidebar_spawned: bool,
    ctx: &RowCtx,
) -> Option<Line<'static>> {
    let branch = crate::ui::text::branch_label(git_info);
    let has_ports = ports.is_some_and(|p| !p.is_empty());

    if branch.is_empty() && !has_ports {
        return None;
    }

    let theme = ctx.theme;
    let left_prefix = BRANCH_ROW_LEFT_PREFIX;

    // The sidebar-spawned remove affordance is pinned to the right
    // edge, mirroring the repo header's right-aligned `+` spawn
    // button. When ports are also present they stack to the left of
    // the `×`, separated by a single space.
    let emit_remove_marker = should_emit_remove_marker(git_info, sidebar_spawned);
    let (right_width, ports_text, marker_fits) =
        right_cluster_plan(git_info, ports, emit_remove_marker, ctx.inner_width);

    let mut right_spans: Vec<Span<'static>> = Vec::new();
    // Upstream movement and dirty count ride the same right-aligned
    // cluster as the ports label (they used to live on the Repos tab).
    // Only existing movement renders: a clean, synced branch adds
    // nothing, so short sidebars never lose branch text to it. The
    // widths are the plan's — the spans just render what it counted.
    if let Some((ahead, behind)) = git_info.ahead_behind {
        let mut pieces: Vec<(String, Color)> = Vec::new();
        if ahead > 0 {
            pieces.push((format!("↑{ahead}"), theme.diff_added));
        }
        if behind > 0 {
            pieces.push((format!("↓{behind}"), theme.diff_deleted));
        }
        for (text, color) in pieces {
            right_spans.push(Span::styled(text, ctx.apply_bg(Style::default().fg(color))));
        }
    }
    if git_info.dirty_count > 0 {
        let text = format!("~{}", git_info.dirty_count);
        right_spans.push(Span::styled(
            text,
            ctx.apply_bg(Style::default().fg(theme.text_muted)),
        ));
    }
    if let Some(text) = &ports_text {
        let display = format!("{}{}", BRANCH_ROW_PORT_PREFIX, text);
        right_spans.push(Span::styled(
            display,
            ctx.apply_bg(Style::default().fg(theme.port)),
        ));
    }
    if marker_fits {
        if !right_spans.is_empty() {
            right_spans.push(Span::styled(
                " ".to_string(),
                ctx.apply_bg(Style::default()),
            ));
        }
        right_spans.push(Span::styled(
            REMOVE_MARKER.to_string(),
            ctx.apply_bg(Style::default().fg(theme.status_error)),
        ));
    }

    let (left_spans, left_width) = if branch.is_empty() {
        (vec![], 0)
    } else {
        let left_room = ctx.inner_width.saturating_sub(right_width);
        let max_branch_width = left_room.saturating_sub(display_width(left_prefix));
        let truncated = truncate_to_width(&branch, max_branch_width);
        let text = format!("{}{}", left_prefix, truncated);
        let width = display_width(&text);
        (
            vec![Span::styled(
                text,
                ctx.apply_bg(Style::default().fg(theme.branch)),
            )],
            width,
        )
    };

    Some(ctx.row_line_split(left_spans, left_width, right_spans, right_width))
}
