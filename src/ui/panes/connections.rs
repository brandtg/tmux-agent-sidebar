//! The Connections section of the header menu: every client attached to
//! this tmux server, with a per-row detach action and — while mobile
//! (phone-width) clients are attached — a detach-all-mobile action row.
//!
//! Same composable-lines contract as the notices section
//! (`src/ui/notices/section.rs`): the menu renderer asks for the metrics
//! first, sizes the popup, then requests the lines at the final inner
//! width so the right-edge label slots line up with the popup border.

use ratatui::{
    style::Style,
    text::{Line, Span},
};

use crate::state::{AppState, ConnectionClickTarget};
use crate::tmux::{self, ClientInfo};
use crate::ui::text::{display_width, truncate_to_width};

const SECTION_INDENT: &str = "   ";
const ITEM_INDENT: &str = "     ";
const DETACH_LABEL: &str = "[detach]";
const DETACH_MOBILE_LABEL: &str = "[detach mobile]";

/// Maximum display width of the clickable labels (`[detach]` /
/// `[detach mobile]`). Used to reserve constant space so the hit region
/// does not shift between label variants.
pub(super) const LABEL_MAX_WIDTH: usize = DETACH_MOBILE_LABEL.len();

/// A clickable detach row: `row` is the line index the slot sits on
/// (relative to the section's first line); `tty` names the client the
/// row detaches, `None` marks the detach-all-mobile action row.
pub(super) struct ConnectionSlot {
    pub(super) row: usize,
    pub(super) tty: Option<String>,
}

/// One client row's body: tty, session, dimensions, and the `mobile`
/// tag for phone-width clients. Empty segments are dropped, so a
/// control-mode client with no session still reads cleanly.
fn client_body(client: &ClientInfo, mobile: bool) -> String {
    let mut parts = vec![client.tty.clone()];
    if !client.session.is_empty() {
        parts.push(client.session.clone());
    }
    if client.width > 0 {
        parts.push(format!("{}x{}", client.width, client.height));
    }
    if mobile {
        parts.push("mobile".to_string());
    }
    parts.join(" · ")
}

/// The section's header row text: `Connections (N)`.
fn header_text(state: &AppState) -> String {
    format!("{}Connections ({})", SECTION_INDENT, state.clients.len())
}

/// Whether the section shows the detach-all-mobile action row: mobile
/// clients are attached and this sidebar is not itself the popup on a
/// phone (in popup mode the action would detach the user's own client).
fn shows_detach_all(state: &AppState) -> bool {
    !state.popup_mode && !state.mobile_clients().is_empty()
}

/// Width (display columns) and line count the section renders at, given
/// the widest inner width it is allowed to use. Call before [`lines`] so
/// the menu can size itself. `(0, 0)` when there are no clients.
pub(super) fn metrics(state: &AppState, max_inner_width: usize) -> (usize, usize) {
    if state.clients.is_empty() {
        return (0, 0);
    }
    let mut widest = 0usize;
    let mut count = 0usize;
    let header = header_text(state);
    let header_width = if shows_detach_all(state) {
        display_width(&header) + 2 + LABEL_MAX_WIDTH
    } else {
        display_width(&header)
    };
    widest = widest.max(header_width.min(max_inner_width));
    count += 1;
    for client in &state.clients {
        let mobile = tmux::is_mobile_client(client, state.global.popup_max_width);
        let body = format!("{}{}", ITEM_INDENT, client_body(client, mobile));
        // The slot covers `LABEL_MAX_WIDTH` ending at the right edge; a
        // row only keeps its label when the body leaves room for it.
        let row_width = display_width(&body) + 2 + LABEL_MAX_WIDTH;
        widest = widest.max(row_width.min(max_inner_width));
        count += 1;
    }
    (widest, count)
}

/// Build the section lines at exactly `inner_width` display columns.
/// Returns the lines plus the click slots; the caller offsets them into
/// screen coordinates and drops any that fall outside the clipped
/// popup. Empty when there are no clients or no width to render at.
pub(super) fn lines(
    state: &AppState,
    inner_width: usize,
) -> (Vec<Line<'static>>, Vec<ConnectionSlot>) {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut slots: Vec<ConnectionSlot> = Vec::new();
    if inner_width == 0 || state.clients.is_empty() {
        return (lines, slots);
    }
    let theme = &state.theme;

    let push_padded = |lines: &mut Vec<Line<'static>>, text: String, style: Style| {
        let padding = " ".repeat(inner_width.saturating_sub(display_width(&text)));
        lines.push(Line::from(Span::styled(
            format!("{}{}", text, padding),
            style,
        )));
    };

    // Header row, with the detach-all-mobile slot pinned right when the
    // action applies.
    let header = header_text(state);
    if shows_detach_all(state) && inner_width >= display_width(&header) + 2 + LABEL_MAX_WIDTH {
        let head_width = display_width(&header);
        let gap = inner_width - head_width - DETACH_MOBILE_LABEL.len();
        slots.push(ConnectionSlot {
            row: lines.len(),
            tty: None,
        });
        lines.push(Line::from(vec![
            Span::styled(header, Style::default().fg(theme.accent)),
            Span::raw(" ".repeat(gap)),
            Span::styled(
                DETACH_MOBILE_LABEL.to_string(),
                Style::default().fg(theme.status_waiting),
            ),
        ]));
    } else {
        push_padded(&mut lines, header, Style::default().fg(theme.accent));
    }

    // One row per client: mobile clients read amber, the rest muted.
    for client in &state.clients {
        let mobile = tmux::is_mobile_client(client, state.global.popup_max_width);
        let body = format!("{}{}", ITEM_INDENT, client_body(client, mobile));
        let body_style = Style::default().fg(if mobile {
            theme.status_waiting
        } else {
            theme.text_muted
        });
        if inner_width >= display_width(&body) + 2 + LABEL_MAX_WIDTH {
            let body_width = display_width(&body);
            let gap = inner_width - body_width - DETACH_LABEL.len();
            slots.push(ConnectionSlot {
                row: lines.len(),
                tty: Some(client.tty.clone()),
            });
            lines.push(Line::from(vec![
                Span::styled(truncate_to_width(&body, inner_width), body_style),
                Span::raw(" ".repeat(gap)),
                Span::styled(
                    DETACH_LABEL.to_string(),
                    Style::default().fg(theme.status_waiting),
                ),
            ]));
        } else {
            // Too narrow for the label: the row stays visible but
            // inert — truncation keeps it inside the border.
            push_padded(
                &mut lines,
                truncate_to_width(&body, inner_width),
                body_style,
            );
        }
    }

    (lines, slots)
}

/// Materialize the section's click slots into absolute-rect targets,
/// dropping any whose row was clipped by the popup height.
pub(super) fn materialize_targets(
    state: &mut AppState,
    slots: &[ConnectionSlot],
    inner: ratatui::layout::Rect,
    section_first_row: usize,
) {
    let label_slot_start = inner.width.saturating_sub(LABEL_MAX_WIDTH as u16);
    state.layout.connection_targets = slots
        .iter()
        .filter(|slot| section_first_row + slot.row < inner.height as usize)
        .map(|slot| ConnectionClickTarget {
            area: ratatui::layout::Rect::new(
                inner.x + label_slot_start,
                inner.y + (section_first_row + slot.row) as u16,
                LABEL_MAX_WIDTH as u16,
                1,
            ),
            tty: slot.tty.clone(),
        })
        .collect();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmux::ClientInfo;

    fn state_with_clients(clients: &[(&str, u32, bool)]) -> AppState {
        let mut state = AppState::new("%0".to_string());
        state.clients = clients
            .iter()
            .map(|(tty, width, control)| ClientInfo {
                tty: tty.to_string(),
                width: *width,
                height: 40,
                session: "work".to_string(),
                termname: "xterm-256color".to_string(),
                control_mode: *control,
            })
            .collect();
        state
    }

    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn empty_without_clients() {
        let state = AppState::new("%0".to_string());
        assert_eq!(metrics(&state, 60), (0, 0));
        let (lines, slots) = lines(&state, 60);
        assert!(lines.is_empty());
        assert!(slots.is_empty());
    }

    #[test]
    fn renders_header_and_rows_with_slots() {
        let state = state_with_clients(&[("/dev/pts/35", 60, false), ("/dev/pts/1", 318, false)]);
        let (lines, slots) = lines(&state, 60);
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        assert_eq!(texts.len(), 3);
        assert!(texts[0].starts_with("   Connections (2)"));
        assert!(texts[0].trim_end().ends_with("[detach mobile]"));
        assert!(texts[1].contains("/dev/pts/35 · work · 60x40 · mobile"));
        assert!(texts[1].trim_end().ends_with("[detach]"));
        assert!(texts[2].contains("/dev/pts/1 · work · 318x40"));
        assert!(!texts[2].contains("mobile"));
        // Header slot detaches all mobile; the two rows detach by tty.
        assert_eq!(slots.len(), 3);
        assert_eq!(slots[0].tty, None);
        assert_eq!(slots[1].tty.as_deref(), Some("/dev/pts/35"));
        assert_eq!(slots[2].tty.as_deref(), Some("/dev/pts/1"));
    }

    #[test]
    fn no_detach_all_row_without_mobile_clients() {
        let state = state_with_clients(&[("/dev/pts/1", 318, false)]);
        let (lines, slots) = lines(&state, 60);
        assert!(line_text(&lines[0]).trim_end() == "   Connections (1)");
        // Only the per-row slot remains.
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].tty.as_deref(), Some("/dev/pts/1"));
    }

    #[test]
    fn popup_mode_hides_the_detach_all_row() {
        let mut state = state_with_clients(&[("/dev/pts/35", 60, false)]);
        state.popup_mode = true;
        let (_, slots) = lines(&state, 60);
        // The sidebar's own client is listed, but the bulk action —
        // which would detach it — is not offered.
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].tty.as_deref(), Some("/dev/pts/35"));
    }

    #[test]
    fn narrow_viewports_drop_labels_not_rows() {
        let state = state_with_clients(&[("/dev/pts/35", 60, false)]);
        let (lines, slots) = lines(&state, 20);
        // Header + one client row still render; the labels (and their
        // slots) do not fit.
        assert_eq!(lines.len(), 2);
        assert!(slots.is_empty());
        for line in &lines {
            assert!(display_width(&line_text(line)) <= 20);
        }
    }

    #[test]
    fn control_clients_render_without_a_session() {
        let mut state = state_with_clients(&[]);
        state.clients.push(ClientInfo {
            tty: "/dev/pts/9".to_string(),
            width: 0,
            height: 0,
            session: String::new(),
            termname: "tmux-control".to_string(),
            control_mode: true,
        });
        let (lines, _) = lines(&state, 60);
        let row_text = line_text(&lines[1]);
        assert!(row_text.contains("/dev/pts/9"));
        assert!(!row_text.contains("0x0"));
    }

    #[test]
    fn metrics_counts_every_line() {
        let state = state_with_clients(&[("/dev/pts/35", 60, false), ("/dev/pts/1", 318, false)]);
        let (_, count) = metrics(&state, 80);
        assert_eq!(count, 3);
    }
}
