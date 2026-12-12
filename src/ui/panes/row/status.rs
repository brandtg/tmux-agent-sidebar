use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};

use super::ctx::RowCtx;
use crate::tmux::PaneStatus;
use crate::ui::icons::StatusIcons;
use crate::ui::text::{display_width, elapsed_label, truncate_to_width};

pub(super) fn status_row(
    pane: &crate::tmux::PaneInfo,
    ctx: &RowCtx,
    icons: &StatusIcons,
    spinner_frame: usize,
    now: u64,
) -> Line<'static> {
    let theme = ctx.theme;

    let (icon, pulse_color) = running_icon_for(&pane.status, spinner_frame, icons);
    let icon_color = pulse_color
        .or_else(|| theme.attention_color(pane.attention, spinner_frame))
        .unwrap_or_else(|| theme.status_color(&pane.status));
    let title_raw: &str = if pane.session_name.is_empty() {
        pane.agent.label()
    } else {
        &pane.session_name
    };
    let badge = pane.permission_mode.badge();
    let elapsed = elapsed_label(pane.started_at, now);

    // Badge slot, left to right: the permission mode, then the
    // inter-agent unread count, then the pair marker. The unread badge
    // uses the accent — the same hue as every other "something wants
    // your eye" affordance; the pair marker is metadata, so it reads at
    // the muted shade and stays quiet.
    let mut badge_spans: Vec<(String, Color)> = Vec::new();
    if !badge.is_empty() {
        badge_spans.push((
            format!(" {}", badge),
            permission_badge_color(&pane.permission_mode, theme),
        ));
    }
    if pane.msg_unread > 0 {
        badge_spans.push((format!(" ✉{}", pane.msg_unread), theme.accent));
    }
    if !pane.pair_with.is_empty() {
        badge_spans.push((" ⇄".to_string(), theme.text_muted));
    }

    let title_fg = theme.agent_color(&pane.agent);
    let elapsed_fg = if pane.status.is_active() {
        theme.text_active
    } else {
        theme.text_muted
    };

    let badge_width: usize = badge_spans
        .iter()
        .map(|(text, _)| display_width(text))
        .sum();
    let fixed_width = display_width(icon) + 1 + badge_width;
    // User-supplied session names (set via `/rename`) can be arbitrarily
    // long; cap the title to the space left after reserving room for the
    // icon, badge, and elapsed label so they stay visible instead of
    // being pushed off-screen.
    let elapsed_width = display_width(&elapsed);
    let elapsed_gap = usize::from(elapsed_width > 0);
    let title_budget = ctx
        .inner_width
        .saturating_sub(fixed_width + elapsed_gap + elapsed_width);
    let title = truncate_to_width(title_raw, title_budget);

    let left_width = fixed_width + display_width(&title);
    // The elapsed needs a separator column before it when it renders at
    // all: with the title budget collapsed, the old budget let it sit
    // flush against the badge (`●  plan12m34s`, audit B-62). Reserving
    // the column truncates the elapsed one char earlier instead; when
    // nothing at all fits, the elapsed drops.
    let available_for_elapsed = ctx
        .inner_width
        .saturating_sub(left_width)
        .saturating_sub(elapsed_gap);
    let elapsed = truncate_to_width(&elapsed, available_for_elapsed);
    let elapsed_width = display_width(&elapsed);

    let mut left_spans: Vec<Span<'static>> = Vec::with_capacity(3);
    left_spans.push(Span::styled(
        icon.to_string(),
        ctx.apply_bg(Style::default().fg(icon_color)),
    ));
    left_spans.push(Span::styled(
        format!(" {}", title),
        ctx.apply_bg(Style::default().fg(title_fg)),
    ));
    for (text, color) in badge_spans {
        left_spans.push(Span::styled(text, ctx.apply_bg(Style::default().fg(color))));
    }

    let right_spans = vec![Span::styled(
        elapsed,
        ctx.apply_bg(Style::default().fg(elapsed_fg)),
    )];

    ctx.row_line_split(left_spans, left_width, right_spans, elapsed_width)
}

pub(super) fn permission_badge_color(
    mode: &crate::tmux::PermissionMode,
    theme: &crate::ui::colors::ColorTheme,
) -> Color {
    use crate::tmux::PermissionMode;
    match mode {
        PermissionMode::BypassPermissions => theme.badge_danger,
        PermissionMode::Auto => theme.badge_auto,
        PermissionMode::DontAsk => theme.badge_auto,
        PermissionMode::Plan => theme.badge_plan,
        PermissionMode::AcceptEdits => theme.badge_auto,
        PermissionMode::Defer => theme.badge_auto,
        PermissionMode::Default => theme.text_muted,
    }
}

pub(super) fn running_icon_for<'a>(
    status: &PaneStatus,
    spinner_frame: usize,
    icons: &'a StatusIcons,
) -> (&'a str, Option<Color>) {
    use crate::SPINNER_PULSE;

    match status {
        PaneStatus::Running => {
            let color_idx = SPINNER_PULSE[spinner_frame % SPINNER_PULSE.len()];
            (icons.status_icon(status), Some(Color::Indexed(color_idx)))
        }
        _ => (icons.status_icon(status), None),
    }
}
