use ratatui::{
    style::Style,
    text::{Line, Span},
};

use super::ctx::RowCtx;
use crate::tmux::PaneStatus;
use crate::ui::text::{
    display_width, truncate_to_width, wait_reason_label, wrap_text, wrap_text_char,
};

pub(super) fn task_progress_row(
    task_progress: Option<&crate::activity::TaskProgress>,
    ctx: &RowCtx,
) -> Option<Line<'static>> {
    use crate::activity::TaskStatus;
    let progress = task_progress?;
    if progress.is_empty() {
        return None;
    }

    let mut icons = String::with_capacity(progress.tasks.len() * 3);
    for (_, status) in &progress.tasks {
        let ch = match status {
            TaskStatus::Completed => "✔",
            TaskStatus::InProgress => "◼",
            TaskStatus::Pending => "◻",
        };
        icons.push_str(ch);
    }
    let summary = format!(
        "  {} {}/{}",
        icons,
        progress.completed_count(),
        progress.total()
    );
    // Truncate against the row's inner width: a long task-icon run on a
    // narrow sidebar used to overflow past the right edge (audit B-62).
    let summary = truncate_to_width(&summary, ctx.inner_width);
    let summary_dw = display_width(&summary);
    let task_color = ctx.theme.task_progress;
    Some(ctx.row_line(
        vec![Span::styled(
            summary,
            ctx.apply_bg(Style::default().fg(task_color)),
        )],
        summary_dw,
    ))
}

pub(super) fn subagent_rows(subagents: &[String], ctx: &RowCtx) -> Vec<Line<'static>> {
    if subagents.is_empty() {
        return Vec::new();
    }
    let theme = ctx.theme;
    let subagent_color = theme.subagent;
    let tree_color = theme.text_muted;
    let last_idx = subagents.len() - 1;
    let mut out = Vec::with_capacity(subagents.len());
    for (i, sa) in subagents.iter().enumerate() {
        let connector = if i == last_idx { "└ " } else { "├ " };
        let numbered = if sa.contains('#') {
            sa.clone()
        } else {
            format!("{} #{}", sa, i + 1)
        };
        let prefix = format!("  {}", connector);
        let prefix_dw = display_width(&prefix);
        let max_sa_w = ctx.inner_width.saturating_sub(prefix_dw);
        let truncated_sa = truncate_to_width(&numbered, max_sa_w);
        let text_dw = prefix_dw + display_width(&truncated_sa);
        out.push(ctx.row_line(
            vec![
                Span::styled(prefix, ctx.apply_bg(Style::default().fg(tree_color))),
                Span::styled(
                    truncated_sa,
                    ctx.apply_bg(Style::default().fg(subagent_color)),
                ),
            ],
            text_dw,
        ));
    }
    out
}

pub(super) fn wait_reason_row(
    wait_reason: &str,
    status: &PaneStatus,
    ctx: &RowCtx,
) -> Option<Line<'static>> {
    if wait_reason.is_empty() {
        return None;
    }
    let reason = wait_reason_label(wait_reason);
    // Truncate against the row's inner width (audit B-62).
    let text = truncate_to_width(&format!("  {}", reason), ctx.inner_width);
    let text_dw = display_width(&text);
    let reason_color = if matches!(status, PaneStatus::Error) {
        ctx.theme.status_error
    } else {
        ctx.theme.wait_reason
    };
    Some(ctx.row_line(
        vec![Span::styled(
            text,
            ctx.apply_bg(Style::default().fg(reason_color)),
        )],
        text_dw,
    ))
}

pub(super) fn background_hint_row(ctx: &RowCtx, cmd: &str) -> Line<'static> {
    const PREFIX: &str = "  $ ";
    let room = ctx.inner_width.saturating_sub(display_width(PREFIX));
    let shown = truncate_to_width(cmd.trim(), room);
    let text = format!("{PREFIX}{shown}");
    let text_dw = display_width(&text);
    ctx.row_line(
        vec![Span::styled(
            text,
            ctx.apply_bg(Style::default().fg(ctx.theme.status_running)),
        )],
        text_dw,
    )
}

pub(super) fn prompt_rows(
    pane: &crate::tmux::PaneInfo,
    ctx: &RowCtx,
    preview_lines: usize,
) -> Vec<Line<'static>> {
    let theme = ctx.theme;
    let is_response = pane.prompt_is_response;
    // Detail text stays in the muted gray on every agent — including the
    // focused one. `text_active` here made the focused agent's prompt
    // brighter than every surrounding row and flattened the visual
    // hierarchy the gray exists to create.
    let prompt_color = theme.text_inactive;
    let wrap_width = ctx.inner_width.saturating_sub(2);
    // Responses keep char-wrap so their spacing renders verbatim; user
    // prompts word-wrap.
    let wrapped = if is_response {
        wrap_text_char(&pane.prompt, wrap_width, preview_lines)
    } else {
        wrap_text(&pane.prompt, wrap_width, preview_lines)
    };

    let mut out = Vec::with_capacity(wrapped.len());
    for wl in wrapped.iter() {
        let indent = "  ";
        let text = format!("{indent}{wl}");
        let text_dw = display_width(&text);
        out.push(ctx.row_line(
            vec![Span::styled(
                text,
                ctx.apply_bg(Style::default().fg(prompt_color)),
            )],
            text_dw,
        ));
    }
    out
}

pub(super) fn idle_hint_row(ctx: &RowCtx) -> Line<'static> {
    // Same muted gray as the prompt rows: the hint recedes when the row
    // is active too — bright `text_active` made the idle agent's hint
    // out-shout its neighbors' prompts (audit B-62). Truncated against
    // the row's inner width like the other detail rows.
    let text = truncate_to_width("  Waiting for prompt…", ctx.inner_width);
    let text_dw = display_width(&text);
    ctx.row_line(
        vec![Span::styled(
            text,
            ctx.apply_bg(Style::default().fg(ctx.theme.text_inactive)),
        )],
        text_dw,
    )
}
