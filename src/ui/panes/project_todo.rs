//! Rendering for the project TODO section: the focused project's
//! checklist file, drawn as a flat list stacked above the manual TODO
//! panel,
//! behind its own `─` divider header.
//!
//! The panel deliberately mirrors [`super::todo`]'s visual language —
//! pinned `─ □ name · open/total ─` rule, `[ ]`/`[✓]` column, struck
//! graveyard below — so the two stacks read as one list family. It is
//! simpler: no add line, no inline editor, no resume glyph. Toggling
//! edits the project's file (see [`crate::project_todo`]).

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::state::{AppState, Focus, TodoRowTarget};
use crate::ui::colors::shade_color;
use crate::ui::text::{display_width, truncate_to_width, wrap_flow};

/// Baseline rows the section occupies when nothing else leaves spare
/// space, including its header. Slightly tighter than the manual
/// panel: its rows come from a file the user can consult directly.
const BASE_PANEL_HEIGHT: u16 = 8;
/// Tighter baseline for the narrow popup viewport (phones).
const POPUP_BASE_PANEL_HEIGHT: u16 = 5;
/// Columns used by the `[ ]` / `[✓]` marker plus one separating space.
const CHECKBOX_WIDTH: usize = 4;

/// Rows the section needs, clamped to what the layout can give it.
///
/// Same contract as the manual panel's sizing: content grows into rows
/// the agent list isn't using (after the manual TODO panel took its
/// share — `todo_height` is that panel's already-computed height), and
/// otherwise keeps a baseline window with internal scrolling. Hidden,
/// undiscovered, or an empty checklist all mean zero rows: no file,
/// nothing to show.
pub(super) fn panel_height(
    state: &AppState,
    area: Rect,
    agent_rows: usize,
    todo_height: u16,
) -> u16 {
    if !state.project_todos.visible || state.project_todos.path.is_none() {
        return 0;
    }
    if state.project_todos.total_count() == 0 && state.project_todos.error.is_none() {
        return 0;
    }
    let width = area.width as usize;
    let text_width = width.saturating_sub(CHECKBOX_WIDTH).max(1);
    let visible = state
        .project_todos
        .visible_indices(state.global.todo_hide_completed);

    let mut rows = 1usize; // header
    if state.project_todos.error.is_some() {
        rows += 1;
    }
    for &index in &visible {
        // Wrap off: every item is one line, truncated at render time.
        let text_rows = if !state.global.todo_wrap {
            1
        } else {
            match state.project_todos.cached_wrap(index, text_width) {
                Some(lines) => lines.len(),
                None => wrap_flow(
                    &state.project_todos.items[index].text,
                    text_width,
                    text_width,
                )
                .len(),
            }
        };
        rows += text_rows.max(1);
    }

    let baseline = if state.popup_mode {
        POPUP_BASE_PANEL_HEIGHT
    } else {
        BASE_PANEL_HEIGHT
    };
    // Rows the agent list doesn't use, after the manual panel's share.
    let spare = area
        .height
        .saturating_sub(agent_rows.min(area.height as usize) as u16)
        .saturating_sub(2)
        .saturating_sub(todo_height);
    let room = baseline.max(spare);
    (rows as u16)
        .min(room)
        .min(area.height.saturating_sub(3).saturating_sub(todo_height))
}

/// Render the section into `area` (already sized by [`panel_height`]).
/// Header pinned to the top, items scroll beneath it — the manual
/// panel's layout rules, minus the input rows.
pub(super) fn render_project_todo_panel(frame: &mut Frame, state: &mut AppState, area: Rect) {
    state.layout.project_todo_row_targets.clear();
    if area.height == 0 || area.width == 0 {
        return;
    }

    let width = area.width as usize;
    let hide_completed = state.global.todo_hide_completed;
    // Shared text-wrap flag — the same `w` toggle the manual panel uses.
    let wrap = state.global.todo_wrap;
    let visible = state.project_todos.visible_indices(hide_completed);
    let selected = state.project_todos.selected;
    let panel_focused =
        state.focus_state.sidebar_focused && state.focus_state.focus == Focus::ProjectTodos;
    let theme = &state.theme;

    // Accent discipline matches the manual panel: the accent marks the
    // panel that owns the keyboard; at rest everything is border gray.
    let chrome = Style::default().fg(theme.border_inactive);
    let accent = Style::default().fg(theme.accent);
    let error_style = Style::default().fg(theme.status_error);
    let text_style = Style::default().fg(theme.text_active);
    let done_text_style = Style::default()
        .fg(theme.text_inactive)
        .add_modifier(Modifier::CROSSED_OUT);
    let row_bg = shade_color(theme.selection_bg, 0.35);

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut ranges: Vec<(usize, usize, usize)> = Vec::new();

    if let Some(err) = &state.project_todos.error {
        lines.push(Line::from(Span::styled(
            truncate_to_width(&format!("  ! {err}"), width),
            error_style,
        )));
    }

    let text_width = width.saturating_sub(CHECKBOX_WIDTH).max(1);
    for &index in &visible {
        let item = &state.project_todos.items[index];
        let is_selected = panel_focused && index == selected;
        let checkbox = if item.done { "[✓]" } else { "[ ]" };
        let checkbox_style = if item.done || !panel_focused {
            chrome
        } else {
            accent
        };
        let body_style = if item.done {
            done_text_style
        } else {
            text_style
        };
        // The yank feedback: the copied row's text lights up in the
        // accent for a beat, the same in-place highlight the manual
        // panel's `y` gives. Done items keep their strike-through; the
        // highlight shifts their fg, it doesn't resurrect them.
        let yank_flashing = state.project_todos.yank_flash_active(index, &item.text);
        let body_style = if yank_flashing {
            if item.done {
                done_text_style.fg(theme.accent)
            } else {
                accent
            }
        } else {
            body_style
        };
        let row_style = if is_selected {
            body_style.bg(row_bg)
        } else {
            body_style
        };
        let checkbox_row_style = if is_selected {
            checkbox_style.bg(row_bg)
        } else {
            checkbox_style
        };
        let wrapped: Vec<String> = if !wrap {
            // Wrap off: the whole item on one line, `…`-truncated.
            vec![truncate_to_width(&item.text, text_width)]
        } else {
            match state.project_todos.cached_wrap(index, text_width) {
                Some(cached) => cached.to_vec(),
                None => wrap_flow(&item.text, text_width, text_width),
            }
        };
        let wrapped = if wrapped.is_empty() {
            vec![String::new()]
        } else {
            wrapped
        };
        let first_line = lines.len();
        for (i, chunk) in wrapped.iter().enumerate() {
            let prefix = if i == 0 {
                format!("{checkbox} ")
            } else {
                " ".repeat(CHECKBOX_WIDTH)
            };
            let prefix = truncate_to_width(&prefix, width);
            let prefix_width = display_width(&prefix);
            let mut spans = vec![Span::styled(prefix, checkbox_row_style)];
            spans.push(Span::styled(chunk.clone(), row_style));
            let used = prefix_width + display_width(chunk);
            if is_selected && used < width {
                spans.push(Span::styled(
                    " ".repeat(width - used),
                    Style::default().bg(row_bg),
                ));
            }
            lines.push(Line::from(spans));
        }
        ranges.push((index, first_line, lines.len() - 1));
    }
    // Same memo discipline as the manual panel: untouched while wrap is
    // off, so toggling back on finds its entries still valid.
    if wrap {
        state.project_todos.fill_wrap_cache(text_width, &visible);
    }

    // The items viewport is everything below the pinned header row.
    let items_area = Rect {
        x: area.x,
        y: area.y + 1,
        width: area.width,
        height: area.height.saturating_sub(1),
    };
    let visible_height = items_area.height as usize;
    state.scrolls.project_todos.total_lines = lines.len();
    state.scrolls.project_todos.visible_height = visible_height;
    state.scrolls.project_todos.scroll(0);

    if visible_height > 0 && panel_focused && state.scrolls.project_todos.follow_selection {
        // Auto-scroll with the same rule as the manual panel (audit
        // B-18): re-anchor only when the selected item is fully
        // off-screen, so a tall item doesn't shake the viewport.
        if let Some((_, start, end)) = ranges.iter().find(|(i, _, _)| *i == selected) {
            let offset = state.scrolls.project_todos.offset;
            if end - start + 1 > visible_height {
                if *end < offset || *start >= offset + visible_height {
                    state.scrolls.project_todos.offset = *start;
                }
            } else if *start < offset {
                state.scrolls.project_todos.offset = *start;
            } else if *end >= offset + visible_height {
                state.scrolls.project_todos.offset = (end + 1).saturating_sub(visible_height);
            }
        }
    }
    let offset = state.scrolls.project_todos.offset;

    // Header: the divider the user sees between the two lists. Carries
    // the file name so it reads as the project's own list, and the
    // scroll indicator inside the rule.
    let header_style = if panel_focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        chrome
    };
    let file_name = state
        .project_todos
        .file_name()
        .unwrap_or_else(|| "todos".to_string());
    let header = format!(
        "─ □ {file_name} · {}/{}",
        state.project_todos.open_count(),
        state.project_todos.total_count()
    );
    let header = truncate_to_width(&header, width);
    let mut spans = vec![Span::styled(header.clone(), header_style)];
    let fill = width.saturating_sub(display_width(&header));
    let indicator = scroll_indicator(lines.len(), visible_height, offset);
    let indicator_width = display_width(&indicator);
    if !indicator.is_empty() && indicator_width < fill {
        spans.push(Span::styled(
            "─".repeat(fill - indicator_width - 1),
            header_style,
        ));
        spans.push(Span::styled(format!(" {indicator}"), header_style));
    } else {
        spans.push(Span::styled("─".repeat(fill), header_style));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: 1,
        },
    );

    if visible_height > 0 {
        let paragraph = Paragraph::new(lines).scroll((offset as u16, 0));
        frame.render_widget(paragraph, items_area);
    }

    // Click targets, clipped to the visible window (same audit B-62
    // rule: a header-only panel registers nothing).
    if visible_height > 0 {
        for (index, start, end) in ranges {
            let first = start.max(offset);
            let last = end.min(offset + visible_height - 1);
            if first > last {
                continue;
            }
            state.layout.project_todo_row_targets.push(TodoRowTarget {
                rect: Rect::new(
                    area.x,
                    area.y + 1 + (first - offset) as u16,
                    area.width,
                    (last - first + 1) as u16,
                ),
                checkbox_rect: (start >= offset).then(|| {
                    Rect::new(
                        area.x,
                        area.y + 1 + (start - offset) as u16,
                        CHECKBOX_WIDTH as u16,
                        1,
                    )
                }),
                index,
            });
        }
    }
}

/// What the scroll hides — same compact form as the manual panel uses.
fn scroll_indicator(total_lines: usize, visible_height: usize, offset: usize) -> String {
    if total_lines <= visible_height {
        return String::new();
    }
    let above = offset;
    let below = total_lines.saturating_sub(offset + visible_height);
    let mut parts: Vec<String> = Vec::new();
    if above > 0 {
        parts.push(format!("↑{above}"));
    }
    if below > 0 {
        parts.push(format!("{below} more ↓"));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_todo::ProjectTodoItem;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;

    fn item(text: &str, done: bool, line: usize) -> ProjectTodoItem {
        ProjectTodoItem {
            text: text.into(),
            done,
            line,
            raw: format!("- [{}] {text}", if done { 'x' } else { ' ' }),
        }
    }

    fn project_state() -> AppState {
        let mut state = AppState::new("%99".into());
        state.project_todos.visible = true;
        state.project_todos.path = Some(std::path::PathBuf::from("/repo/todos.md"));
        state.project_todos.items = vec![
            item("wire the exporter", false, 1),
            item("ship it", true, 2),
        ];
        state
    }

    fn render_panel(state: &mut AppState, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_project_todo_panel(frame, state, area);
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(width as usize)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn renders_flat_list_behind_divider_header() {
        let mut state = project_state();
        let output = render_panel(&mut state, 30, 4);
        insta::assert_snapshot!(output, @"
        ─ □ todos.md · 1/2────────────
        [ ] wire the exporter         
        [✓] ship it
        ");
    }

    #[test]
    fn hidden_or_missing_file_renders_nothing() {
        // The layout hands the renderer a zero-height area when the
        // section is hidden (visibility check in `panel_height`) or no
        // file was discovered; the render must clear its click targets
        // and paint nothing.
        for hidden in [false, true] {
            let mut state = project_state();
            state.project_todos.visible = hidden;
            if !hidden {
                state.project_todos.path = None;
            }
            state.layout.project_todo_row_targets.push(TodoRowTarget {
                rect: Rect::new(0, 0, 1, 1),
                checkbox_rect: None,
                index: 0,
            });
            let backend = TestBackend::new(30, 0);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    render_project_todo_panel(frame, &mut state, area);
                })
                .unwrap();
            assert!(state.layout.project_todo_row_targets.is_empty());
        }
    }

    #[test]
    fn height_zero_for_hidden_missing_or_empty() {
        let area = Rect::new(0, 0, 40, 30);
        let mut state = project_state();
        assert!(panel_height(&state, area, 0, 0) >= 3);
        state.project_todos.visible = false;
        assert_eq!(panel_height(&state, area, 0, 0), 0);
        state.project_todos.visible = true;
        state.project_todos.path = None;
        assert_eq!(panel_height(&state, area, 0, 0), 0);
        state.project_todos.path = Some(std::path::PathBuf::from("/repo/todo.txt"));
        state.project_todos.items.clear();
        assert_eq!(panel_height(&state, area, 0, 0), 0, "empty checklist hides");
        state.project_todos.error = Some("read failed: boom".into());
        assert!(panel_height(&state, area, 0, 0) >= 2, "errors stay visible");
    }

    #[test]
    fn height_respects_the_manual_panels_share() {
        let area = Rect::new(0, 0, 40, 20);
        let state = project_state();
        // Agents fill the list: each panel keeps its baseline; the
        // project budget shrinks by the manual panel's height.
        let with_todo = panel_height(&state, area, 20, 10);
        let without_todo = panel_height(&state, area, 20, 0);
        assert!(
            with_todo <= without_todo,
            "the manual panel's share comes off the project's spare"
        );
    }

    #[test]
    fn wrap_off_renders_each_item_on_one_truncated_line() {
        // The project section shares the manual panel's wrap flag: `w`
        // under either focus truncates both. A long checklist line that
        // used to flow onto continuation rows collapses to one `…` line.
        let mut state = project_state();
        state.global.todo_hide_completed = true; // only the long item shows
        state.project_todos.items = vec![
            item(
                "wire the exporter and then keep describing the work at length",
                false,
                1,
            ),
            item("ship it", true, 2),
        ];
        let wrapped = render_panel(&mut state, 30, 4);
        insta::assert_snapshot!(wrapped, @"
        ─ □ todos.md · 1/2────────────
        [ ] wire the exporter and     
            then keep describing the  
            work at length
        ");

        state.global.todo_wrap = false;
        let truncated = render_panel(&mut state, 30, 3);
        insta::assert_snapshot!(truncated, @"
        ─ □ todos.md · 1/2────────────
        [ ] wire the exporter and the…
        ");
    }

    #[test]
    fn focused_selection_washes_the_row() {
        let mut state = project_state();
        state.focus_state.sidebar_focused = true;
        state.focus_state.focus = Focus::ProjectTodos;
        state.project_todos.selected = 1; // "ship it" (done, first visible when not hidden)
        let backend = TestBackend::new(30, 3);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_project_todo_panel(frame, &mut state, area);
            })
            .unwrap();
        let bg = terminal.backend().buffer().cell((0, 2)).unwrap().bg;
        assert_ne!(bg, ratatui::style::Color::Reset, "selection paints a wash");
    }

    /// Render the panel and dump the buffer WITH style annotations
    /// (`sym[fg:255,bg:239,bold]`) — same helper shape as the manual
    /// panel's `render_panel_styled`, so the yank-flash snapshots lock
    /// in the exact fg/bg of every cell.
    fn render_panel_styled(state: &mut AppState, width: u16, height: u16) -> String {
        let area = Rect::new(0, 0, width, height);
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_project_todo_panel(frame, state, area))
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let area = buf.area;
        let mut lines = Vec::new();
        for y in area.y..area.y + area.height {
            let mut line = String::new();
            for x in area.x..area.x + area.width {
                let cell = &buf[(x, y)];
                line.push_str(cell.symbol());
                let mut attrs = Vec::new();
                if let Color::Indexed(n) = cell.fg {
                    attrs.push(format!("fg:{n}"));
                }
                if let Color::Indexed(n) = cell.bg {
                    attrs.push(format!("bg:{n}"));
                }
                if cell.modifier.contains(Modifier::BOLD) {
                    attrs.push("bold".into());
                }
                if cell.modifier.contains(Modifier::CROSSED_OUT) {
                    attrs.push("crossed".into());
                }
                if !attrs.is_empty() {
                    line.push_str(&format!("[{}]", attrs.join(",")));
                }
            }
            lines.push(line.trim_end().to_string());
        }
        lines.join("\n").trim_end().to_string()
    }

    /// The yank-flash fixture: the panel focused, first item selected.
    fn flash_fixture() -> AppState {
        let mut state = project_state();
        state.focus_state.sidebar_focused = true;
        state.focus_state.focus = Focus::ProjectTodos;
        state.project_todos.selected = 0;
        state
    }

    #[test]
    fn yank_lights_the_row_instead_of_a_banner() {
        // Same in-place feedback contract as the manual panel's `y`:
        // the copied row's text lights up in the accent for a beat —
        // color instead of a banner row. The selection wash stays; the
        // checkbox column keeps its own accent, and the done item keeps
        // its strike-through.
        let mut state = flash_fixture();
        state.project_todos.yank_flash =
            Some((0, "wire the exporter".into(), std::time::Instant::now()));
        let output = render_panel_styled(&mut state, 30, 3);
        insta::assert_snapshot!(output, @"
        ─[fg:153,bold] [fg:153,bold]□[fg:153,bold] [fg:153,bold]t[fg:153,bold]o[fg:153,bold]d[fg:153,bold]o[fg:153,bold]s[fg:153,bold].[fg:153,bold]m[fg:153,bold]d[fg:153,bold] [fg:153,bold]·[fg:153,bold] [fg:153,bold]1[fg:153,bold]/[fg:153,bold]2[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]
        [[fg:153,bg:236] [fg:153,bg:236]][fg:153,bg:236] [fg:153,bg:236]w[fg:153,bg:236]i[fg:153,bg:236]r[fg:153,bg:236]e[fg:153,bg:236] [fg:153,bg:236]t[fg:153,bg:236]h[fg:153,bg:236]e[fg:153,bg:236] [fg:153,bg:236]e[fg:153,bg:236]x[fg:153,bg:236]p[fg:153,bg:236]o[fg:153,bg:236]r[fg:153,bg:236]t[fg:153,bg:236]e[fg:153,bg:236]r[fg:153,bg:236] [bg:236] [bg:236] [bg:236] [bg:236] [bg:236] [bg:236] [bg:236] [bg:236] [bg:236]
        [[fg:240]✓[fg:240]][fg:240] [fg:240]s[fg:244,crossed]h[fg:244,crossed]i[fg:244,crossed]p[fg:244,crossed] [fg:244,crossed]i[fg:244,crossed]t[fg:244,crossed]
        ");
    }

    #[test]
    fn yank_highlight_lapses_back_to_the_selection_style() {
        // Past the feedback window the row renders exactly like the
        // focused selection again — nothing stays lit.
        let mut state = flash_fixture();
        let lapsed = std::time::Instant::now()
            .checked_sub(crate::state::ProjectTodoState::YANK_FEEDBACK_DURATION)
            .expect("monotonic clock predates the test");
        state.project_todos.yank_flash = Some((0, "wire the exporter".into(), lapsed));
        let output = render_panel_styled(&mut state, 30, 3);
        insta::assert_snapshot!(output, @"
        ─[fg:153,bold] [fg:153,bold]□[fg:153,bold] [fg:153,bold]t[fg:153,bold]o[fg:153,bold]d[fg:153,bold]o[fg:153,bold]s[fg:153,bold].[fg:153,bold]m[fg:153,bold]d[fg:153,bold] [fg:153,bold]·[fg:153,bold] [fg:153,bold]1[fg:153,bold]/[fg:153,bold]2[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]─[fg:153,bold]
        [[fg:153,bg:236] [fg:153,bg:236]][fg:153,bg:236] [fg:153,bg:236]w[fg:255,bg:236]i[fg:255,bg:236]r[fg:255,bg:236]e[fg:255,bg:236] [fg:255,bg:236]t[fg:255,bg:236]h[fg:255,bg:236]e[fg:255,bg:236] [fg:255,bg:236]e[fg:255,bg:236]x[fg:255,bg:236]p[fg:255,bg:236]o[fg:255,bg:236]r[fg:255,bg:236]t[fg:255,bg:236]e[fg:255,bg:236]r[fg:255,bg:236] [bg:236] [bg:236] [bg:236] [bg:236] [bg:236] [bg:236] [bg:236] [bg:236] [bg:236]
        [[fg:240]✓[fg:240]][fg:240] [fg:240]s[fg:244,crossed]h[fg:244,crossed]i[fg:244,crossed]p[fg:244,crossed] [fg:244,crossed]i[fg:244,crossed]t[fg:244,crossed]
        ");
    }
}
