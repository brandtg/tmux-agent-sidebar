use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};

use crate::state::{AppState, Focus};
use crate::worktree::RemoveMode;

/// Dispatch a single crossterm [`Event`] into the [`AppState`], returning
/// `true` when a redraw should be scheduled.
pub(super) fn handle_event(ev: Event, state: &mut AppState) -> bool {
    match ev {
        // A resize tears the rendered frame: redraw at once (audit B-32).
        // Falling through to `_ => false` left the torn frame up for up
        // to a spinner tick.
        Event::Resize(_, _) => true,
        // Terminals with the Kitty keyboard protocol (or `extended-keys`)
        // deliver press AND release events; only presses act (audit
        // B-32) — a release dispatching through the same handlers
        // doubled keystrokes and un-did toggles.
        Event::Key(key) if key.kind != KeyEventKind::Release => handle_key_event(key, state),
        Event::Mouse(mouse) => match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                state.handle_mouse_click(mouse.row, mouse.column);
                true
            }
            MouseEventKind::ScrollDown => {
                state.handle_mouse_scroll(3, mouse.row);
                true
            }
            MouseEventKind::ScrollUp => {
                state.handle_mouse_scroll(-3, mouse.row);
                true
            }
            // Motion, drag, and button-release events mutate nothing; only
            // the kinds above change state, and only they may schedule a
            // redraw. Returning `true` for every mouse event used to force
            // a full frame render on each movement burst.
            _ => false,
        },
        _ => false,
    }
}

/// Dispatch a single [`KeyEvent`]. Split out from [`handle_event`] so that
/// unit tests can drive the keyboard path without constructing a real
/// terminal handle.
pub(super) fn handle_key_event(key: KeyEvent, state: &mut AppState) -> bool {
    if state.is_help_open() {
        match key.code {
            KeyCode::Esc | KeyCode::Char('?') => state.close_help_popup(),
            // The overlay is a full-sidebar modal: it scrolls like any
            // narrow column of text.
            KeyCode::Char('j') | KeyCode::Down => state.scroll_help(1),
            KeyCode::Char('k') | KeyCode::Up => state.scroll_help(-1),
            KeyCode::PageDown => state.scroll_help_page(1),
            KeyCode::PageUp => state.scroll_help_page(-1),
            // Unbound keys change nothing and must not force a full
            // frame render (audit 2026-11-19 A6; same rule in every
            // branch below).
            _ => return false,
        }
        return true;
    }
    if state.is_spawn_input_open() {
        // While the spawn runs on its worker thread the modal must not
        // accept input: no double-submit, no edits the result would
        // clobber. Esc stays live — a hung repo (stale NFS, blocked
        // index.lock) can hold the op for minutes, and eating the
        // universal dismiss key turned the modal into a lockout (audit
        // 2026-11-19 B1). The late result is dropped by the sink:
        // apply_popup_op_result only touches a popup that still matches.
        if state.is_spawn_input_working() {
            if key.code == KeyCode::Esc {
                state.close_spawn_input();
                return true;
            }
            // Swallowed with no state change — nothing to redraw. The
            // working indicator animates on its own spinner timer.
            return false;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => state.close_spawn_input(),
            KeyCode::Enter => state.confirm_spawn_input(),
            KeyCode::Tab | KeyCode::Down => state.spawn_input_next_field(),
            KeyCode::BackTab | KeyCode::Up => state.spawn_input_prev_field(),
            KeyCode::Left => state.spawn_input_cycle(-1),
            KeyCode::Right => state.spawn_input_cycle(1),
            KeyCode::Backspace => state.spawn_input_pop_char(),
            // Modifier guard: Ctrl-c/Ctrl-u/Ctrl-w are control chords,
            // not text — raw mode delivers them as Char + CONTROL and
            // typing their literal chars into the NAME field was never
            // the intent (audit B-58; same rule as every other text
            // input here).
            KeyCode::Char(c) if !ctrl => state.spawn_input_push_char(c),
            _ => return false,
        }
        return true;
    }
    if state.is_remove_confirm_open() {
        // Same rule as the spawn modal: Esc dismisses even while the
        // removal is running (audit 2026-11-19 B1).
        if state.is_remove_confirm_working() {
            if key.code == KeyCode::Esc {
                state.close_remove_confirm();
                return true;
            }
            return false;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') => state.close_remove_confirm(),
            KeyCode::Char('c') => state.confirm_remove(RemoveMode::WindowOnly),
            KeyCode::Enter | KeyCode::Char('y') => {
                state.confirm_remove(RemoveMode::WindowAndWorktree)
            }
            _ => return false,
        }
        return true;
    }
    if state.is_client_detach_confirm_open() {
        // Same y/n/Esc parity as the remove-confirm dialog: the warning
        // glyph's click opens this dialog, and the detach only runs on
        // confirm.
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') => state.close_client_detach_confirm(),
            KeyCode::Enter | KeyCode::Char('y') => state.confirm_client_detach(),
            _ => return false,
        }
        return true;
    }
    if state.is_repo_popup_open() {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => state.close_repo_popup(),
            KeyCode::Char('j') | KeyCode::Down => repo_popup_nav_down(state),
            KeyCode::Char('n') if ctrl => repo_popup_nav_down(state),
            KeyCode::Char('k') | KeyCode::Up => repo_popup_nav_up(state),
            KeyCode::Char('p') if ctrl => repo_popup_nav_up(state),
            KeyCode::Enter => state.confirm_repo_popup(),
            _ => return false,
        }
        return true;
    }
    if state.is_todo_move_popup_open() {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => state.close_todo_move_popup(),
            KeyCode::Char('j') | KeyCode::Down => todo_move_popup_nav_down(state),
            KeyCode::Char('n') if ctrl => todo_move_popup_nav_down(state),
            KeyCode::Char('k') | KeyCode::Up => todo_move_popup_nav_up(state),
            KeyCode::Char('p') if ctrl => todo_move_popup_nav_up(state),
            KeyCode::Enter => state.confirm_todo_move_popup(),
            _ => return false,
        }
        return true;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

    // Undo: a plain `u` (Google's ⌘Z, terminal-flavored) pops the newest
    // delete / clear-completed from the TODO undo history, from any focus
    // that is not a text input. The TODO add line, the new-list name
    // line, and the search line type `u` / `z` into their buffers instead
    // (they own the keyboard while open), list mode owns it outright, and
    // the popups above own theirs. With an empty history the arm is
    // inert — `u` is not bound anywhere else, so this is a transient
    // claim, not a global rebinding.
    let undo_key = (key.code == KeyCode::Char('u') && key.modifiers == KeyModifiers::NONE)
        || (key.code == KeyCode::Char('z') && ctrl);
    if undo_key {
        let input_open =
            state.todos.input_open() || state.todos.list_mode || state.search.is_active();
        if !input_open && state.undo_todo_last() {
            return true;
        }
    }

    // The TODO panel owns its keys while it has focus: j/k navigate items,
    // Ctrl-↑/↓ (and Ctrl-j/Ctrl-k) reorder the selected item within the
    // open block, Enter edits the selected task, Space toggles its
    // checkbox, a adds, x/d delete, D clears completed, H flips
    // hide-completed, and w flips text wrap; L enters list mode (c / r /
    // m / d on the lists, Esc back). Global keys it does not claim (q, c,
    // ?, /) still work. The add line, when open, owns printable keys; an
    // open edit owns them on the item's own rows.
    if state.focus_state.focus == Focus::Todos {
        return handle_todo_key(key, state);
    }

    // The project TODO section (stacked above the manual panel) owns
    // its keys while focused: navigation, Space/x to flip the file's
    // checkbox, and the shared H hide-completed flag.
    if state.focus_state.focus == Focus::ProjectTodos {
        return handle_project_todo_key(key, state);
    }

    // The `/` input line owns the keyboard while open: printable keys edit
    // the query (including `q`, `?`, and `/`), Up/Down still navigate the
    // filtered list, Esc clears the query and closes, Enter closes but
    // keeps the query applied, and Ctrl-u clears the query in place.
    if state.search.is_active() {
        match key.code {
            KeyCode::Esc => state.cancel_search(),
            KeyCode::Enter => state.finish_search(),
            KeyCode::Backspace => state.search_pop_char(),
            // Navigate the filtered list without leaving the input line.
            // These move the cursor like every other binding, so they
            // queue the shared save with it (audit 2026-11-21 F-5): the
            // row the user is about to Enter on should be the row every
            // other sidebar would show.
            KeyCode::Up => {
                state.move_pane_selection(-1);
                state.global.queue_cursor_save();
            }
            KeyCode::Down => {
                state.move_pane_selection(1);
                state.global.queue_cursor_save();
            }
            KeyCode::Char('n') if ctrl => {
                state.move_pane_selection(1);
                state.global.queue_cursor_save();
            }
            KeyCode::Char('p') if ctrl => {
                state.move_pane_selection(-1);
                state.global.queue_cursor_save();
            }
            KeyCode::Char('u') if ctrl => state.clear_search_query(),
            KeyCode::Char('w') if ctrl => state.search_pop_word(),
            KeyCode::Char(c) if !ctrl => state.search_push_char(c),
            _ => return false,
        }
        return true;
    }

    match key.code {
        KeyCode::Esc => {
            // Esc cancels an applied search; with no query it changes
            // nothing and must not force a render (audit 2026-11-19 A6).
            if state.search.has_query() {
                state.cancel_search();
            } else {
                return false;
            }
        }
        KeyCode::Char('/') => state.open_search(),
        KeyCode::Char('q') => state.quit_requested = true,
        KeyCode::Char('j') | KeyCode::Down => pane_nav_down(state),
        KeyCode::Char('n') if ctrl => pane_nav_down(state),
        KeyCode::Char('k') | KeyCode::Up => pane_nav_up(state),
        KeyCode::Char('p') if ctrl => pane_nav_up(state),
        KeyCode::Char('g') => {
            if state.focus_state.focus == Focus::Panes && state.select_first_row() {
                state.global.queue_cursor_save();
            }
        }
        KeyCode::Char('G') => {
            if state.focus_state.focus == Focus::Panes && state.select_last_row() {
                state.global.queue_cursor_save();
            }
        }
        KeyCode::Char('a') => {
            if state.focus_state.focus == Focus::Panes && state.jump_to_next_attention() {
                state.global.queue_cursor_save();
            }
        }
        KeyCode::Char(']') => {
            if state.focus_state.focus == Focus::Panes && state.jump_to_next_group() {
                state.global.queue_cursor_save();
            }
        }
        KeyCode::Char('[') => {
            if state.focus_state.focus == Focus::Panes && state.jump_to_previous_group() {
                state.global.queue_cursor_save();
            }
        }
        // Ctrl-z is the undo alias above; a fall-through here (no
        // pending undo) must not collapse a group.
        KeyCode::Char('z') if !ctrl => {
            if state.focus_state.focus == Focus::Panes && state.toggle_selected_group_collapse() {
                state.global.queue_cursor_save();
            }
        }
        // `Z` folds or unfolds everything in one key: from a fully
        // expanded list it collapses every group; with anything folded
        // it expands all. The cursor's group is parked on the collapse
        // path so `z` reopens it from the fully-folded list.
        KeyCode::Char('Z') => {
            if state.focus_state.focus == Focus::Panes && state.toggle_all_groups() {
                state.global.queue_cursor_save();
            }
        }
        // Grouping is a shared view setting, like `c` / `w`: write the
        // tmux globals and let every open sidebar reload them. The fresh
        // snapshot is requested from the event loop (see
        // `AppState::snapshot_now`) so this sidebar regroups one loop
        // iteration later instead of on this keypress — the old inline
        // `refresh()` blocked the input thread on `list-panes` *and* the
        // process snapshot's `ps`, the worst single-keystroke stall in
        // the app (audit 2026-11-16 J5). No inline `rebuild_row_targets`
        // either: `repo_groups` still carries the previous mode's
        // grouping (regrouping is the fold's job), so an inline rebuild
        // would only re-anchor the cursor into a list about to be
        // discarded. The one-iteration regroup lag is accepted (audit
        // 2026-11-21 F-9 feedback half). Both shared writes (the mode
        // and the cleared fold set) land in one tmux spawn with one
        // broadcast — the old two-toggle path paid two spawns and two
        // broadcast scans per press (audit B-22).
        KeyCode::Char('s') => {
            state.global.toggle_group_by_and_clear_folds();
            // Names are mode-specific; drop the parked cursor group too
            // so every sidebar starts the new mode fully expanded (the
            // clear is persisted by the combined write above).
            state.collapsed_cursor_group = None;
            // The cursor is a raw index into a list the whole reshape
            // replaces; the fold re-anchors it and the shared option
            // must catch up like under every other cursor-moving path
            // (audit 2026-11-21 F-9). The debounce normally flushes
            // after the regroup fold, persisting the re-anchored index.
            state.global.queue_cursor_save();
            state.snapshot_now = true;
        }
        KeyCode::PageDown => page_scroll(state, 1),
        KeyCode::PageUp => page_scroll(state, -1),
        KeyCode::Char('l') | KeyCode::Right => {
            if state.focus_state.focus == Focus::Panes {
                // "Go into" the agent: Right (and its vim pair `l`)
                // mirrors Enter's jump-to-pane from the agent list.
                state.activate_selected_pane();
            }
        }
        KeyCode::Char('r') => {
            if state.focus_state.focus == Focus::Panes {
                state.toggle_repo_popup();
            }
        }
        KeyCode::Char('n') => {
            if state.focus_state.focus == Focus::Panes {
                state.open_spawn_input_from_selection();
            }
        }
        KeyCode::Char('x') => {
            if state.focus_state.focus == Focus::Panes {
                state.open_remove_confirm();
            }
        }
        // Flag the selected row as an "inbox pin" (orange gutter marker).
        // Popups own their keys before this match, and `f` is only bound
        // under Panes focus, so it never swallows other input.
        KeyCode::Char('f') => {
            if state.focus_state.focus == Focus::Panes {
                state.toggle_selected_flag();
            }
        }
        // Toggles are self-evident in the pane list; `?` explains them.
        // Modifier guard: raw mode delivers Ctrl-C as Char('c') +
        // CONTROL, and the universal interrupt must not flip compact
        // mode (audit 2026-11-19 A3).
        KeyCode::Char('c') if !ctrl => {
            state.toggle_compact_view();
        }
        KeyCode::Char('w') if !ctrl => {
            state.global.toggle_show_windows();
            // Inserting or removing every window row reshapes the list;
            // the rebuild re-anchors the cursor, and the shared option
            // must catch up like under every other cursor-moving path
            // (audit 2026-11-21 F-9).
            state.rebuild_row_targets();
            state.global.queue_cursor_save();
        }
        KeyCode::Char('t') if !ctrl => {
            state.toggle_todo_panel();
        }
        KeyCode::Char('T') => {
            state.toggle_project_todo_panel();
        }
        // Experimental agent overview grid in a fullscreen popup. The
        // spawner is fire-and-forget: a detached tmux client owns the
        // popup's lifetime so the sidebar's event loop never blocks.
        KeyCode::Char('o') => {
            if let Err(e) = crate::cli::spawn_overview_popup_detached() {
                state.set_flash_error(format!("overview: {e}"));
            }
        }
        KeyCode::Char('?') => {
            state.toggle_help_popup();
        }
        KeyCode::Enter if state.focus_state.focus == Focus::Panes => {
            state.activate_selected_pane();
        }
        // Unbound keys (and modifier-only presses) change nothing: they
        // must not schedule a full frame render (audit 2026-11-19 A6).
        _ => return false,
    }
    true
}

/// Keys owned by the manual TODO panel. See [`Focus::Todos`].
///
/// The flow follows Google Tasks: Enter edits the selected task, Enter
/// again (or in the add line) saves and moves on to the next task, Space
/// completes, Esc backs out without creating anything.
fn handle_todo_key(key: KeyEvent, state: &mut AppState) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

    // List mode (docs/hotkey-mnemonics.md scheme C): the transient
    // keyboard-owning state for list operations, entered with `l`. It
    // claims the keyboard like a popup — everything below is handled
    // here, unbound keys are swallowed — and hands off to the name line
    // (`c` / `r`) or the move picker (`m`), which clear the mode on
    // open. Esc leaves; `d` deletes the active list and stays; `e`
    // opens the file itself in $EDITOR and ends the mode.
    if state.todos.list_mode {
        match key.code {
            KeyCode::Esc => state.exit_todo_list_mode(),
            KeyCode::Char('c') if !ctrl => {
                state.exit_todo_list_mode();
                state.begin_todo_add_list();
            }
            KeyCode::Char('r') if !ctrl => {
                state.exit_todo_list_mode();
                state.begin_todo_rename();
            }
            // The picker refuses silently with no visible selection and
            // flashes with a single list; only a successful hand-off
            // clears the mode.
            KeyCode::Char('m') if !ctrl => {
                state.open_todo_move_popup();
                if state.is_todo_move_popup_open() {
                    state.exit_todo_list_mode();
                }
            }
            KeyCode::Char('d') if !ctrl => state.delete_todo_list(),
            // The raw-file escape hatch: the editor takes a window of
            // its own, so the mode ends on the hand-off like `c`/`r`/`m`.
            KeyCode::Char('e') if !ctrl => {
                state.exit_todo_list_mode();
                state.open_todo_file_in_editor();
            }
            // Cycling inside the mode: the mode's j/k/arrows/Tab all
            // walk lists (Ctrl-j/Ctrl-k stay reorder keys outside it).
            KeyCode::Char('j') if !ctrl => {
                state.cycle_todo_list(1);
            }
            KeyCode::Down => {
                state.cycle_todo_list(1);
            }
            KeyCode::Char('k') if !ctrl => {
                state.cycle_todo_list(-1);
            }
            KeyCode::Up => {
                state.cycle_todo_list(-1);
            }
            KeyCode::Tab => {
                state.cycle_todo_list(1);
            }
            KeyCode::BackTab => {
                state.cycle_todo_list(-1);
            }
            _ => return false,
        }
        return true;
    }

    if state.todos.editing.is_some() {
        match key.code {
            KeyCode::Esc => state.todo_escape(),
            // The editor's newline: save and land on a fresh task.
            KeyCode::Enter => state.commit_todo_edit_and_next(),
            KeyCode::Backspace => state.todo_input_pop_char(),
            KeyCode::Delete => state.todo_input_delete_char(),
            // Plain Home/End and their readline equivalents (Ctrl-a/e).
            // The Ctrl aliases must be separate arms: a guard on an
            // or-pattern applies to every alternative, which once left
            // plain Home/End matching nothing.
            KeyCode::Home => state.todo_input_cursor_home(),
            KeyCode::Char('a') if ctrl => state.todo_input_cursor_home(),
            KeyCode::End => state.todo_input_cursor_end(),
            KeyCode::Char('e') if ctrl => state.todo_input_cursor_end(),
            // Word-wise navigation, readline style.
            KeyCode::Left if ctrl => state.todo_input_cursor_word_left(),
            KeyCode::Right if ctrl => state.todo_input_cursor_word_right(),
            KeyCode::Left => state.todo_input_cursor_move(-1),
            KeyCode::Right => state.todo_input_cursor_move(1),
            KeyCode::Char('u') if ctrl => state.todo_input_clear(),
            KeyCode::Char('w') if ctrl => state.todo_input_pop_word(),
            KeyCode::Char(c) if !ctrl => state.todo_input_push_char(c),
            _ => return false,
        }
        return true;
    }

    if state.todos.adding.is_some() {
        match key.code {
            KeyCode::Esc => state.todo_escape(),
            // Commits the task and keeps a fresh line open; an empty
            // buffer ends the streak instead (see `commit_todo_add`).
            KeyCode::Enter => state.commit_todo_add(),
            // Google Tasks' backspace: on the empty new-task line the
            // caret returns to the previous task, insert mode intact.
            KeyCode::Backspace => state.todo_input_backspace(),
            // The same cursor movement the editor gets: plain arrows,
            // Home/End plus their readline aliases, and word-wise
            // Ctrl-Left/Right. Delete removes the char under the
            // cursor. Separate Ctrl arms, same or-pattern trap as the
            // editor match above.
            KeyCode::Home => state.todo_input_cursor_home(),
            KeyCode::Char('a') if ctrl => state.todo_input_cursor_home(),
            KeyCode::End => state.todo_input_cursor_end(),
            KeyCode::Char('e') if ctrl => state.todo_input_cursor_end(),
            KeyCode::Left if ctrl => state.todo_input_cursor_word_left(),
            KeyCode::Right if ctrl => state.todo_input_cursor_word_right(),
            KeyCode::Left => state.todo_input_cursor_move(-1),
            KeyCode::Right => state.todo_input_cursor_move(1),
            KeyCode::Delete => state.todo_input_delete_char(),
            KeyCode::Char('u') if ctrl => state.todo_input_clear(),
            KeyCode::Char('w') if ctrl => state.todo_input_pop_word(),
            KeyCode::Char(c) if !ctrl => state.todo_input_push_char(c),
            _ => return false,
        }
        return true;
    }

    if state.todos.adding_list.is_some() {
        match key.code {
            KeyCode::Esc => state.todo_escape(),
            // Commits the list and opens a fresh add line — a new list
            // is made to fill it. An empty name just closes the line
            // (see `commit_todo_add_list`).
            KeyCode::Enter => state.commit_todo_add_list(),
            // A plain pop: there is no previous task to fall back onto
            // the way the add line's Backspace does — the list does not
            // exist yet.
            KeyCode::Backspace => state.todo_input_pop_char(),
            // Same editing vocabulary as the add line above.
            KeyCode::Home => state.todo_input_cursor_home(),
            KeyCode::Char('a') if ctrl => state.todo_input_cursor_home(),
            KeyCode::End => state.todo_input_cursor_end(),
            KeyCode::Char('e') if ctrl => state.todo_input_cursor_end(),
            KeyCode::Left if ctrl => state.todo_input_cursor_word_left(),
            KeyCode::Right if ctrl => state.todo_input_cursor_word_right(),
            KeyCode::Left => state.todo_input_cursor_move(-1),
            KeyCode::Right => state.todo_input_cursor_move(1),
            KeyCode::Delete => state.todo_input_delete_char(),
            KeyCode::Char('u') if ctrl => state.todo_input_clear(),
            KeyCode::Char('w') if ctrl => state.todo_input_pop_word(),
            KeyCode::Char(c) if !ctrl => state.todo_input_push_char(c),
            _ => return false,
        }
        return true;
    }

    match key.code {
        KeyCode::Esc => state.todo_escape(),
        KeyCode::Char('t') => state.toggle_todo_panel(),
        KeyCode::Char('T') => state.toggle_project_todo_panel(),
        KeyCode::Char('q') => state.quit_requested = true,
        // Google's Return: edit the selected task; with nothing selected
        // it starts a new one. Space is the complete toggle.
        KeyCode::Enter => state.todo_enter(),
        KeyCode::Char(' ') => state.toggle_todo_selected(),
        // Reorder the selected item within the open block. Google maps
        // this to Ctrl-↑/↓; the vim-ish Ctrl-j/Ctrl-k do the same.
        //
        // Ctrl-j is byte 0x0A, which only means Ctrl-j because the TUI
        // runs in raw mode: crossterm maps cooked-mode 0x0A to Enter but
        // raw-mode 0x0A to Char('j') + CONTROL (Enter itself is 0x0D), so
        // reorder can never collide with the Enter edit above.
        KeyCode::Up | KeyCode::Char('k') if ctrl => {
            state.move_todo_selected(-1);
        }
        KeyCode::Down | KeyCode::Char('j') if ctrl => {
            state.move_todo_selected(1);
        }
        KeyCode::Char('j') | KeyCode::Down => {
            state.move_todo_selection(1);
        }
        KeyCode::Char('k') | KeyCode::Up => {
            // Off the top of the manual list: up into the project
            // section stacked above it when open, else onto the last
            // agent — always one continuous list.
            if !state.move_todo_selection(-1)
                && (state.focus_project_from_todos() || state.focus_panes_from_todos())
            {
                state.global.queue_cursor_save();
            }
        }
        KeyCode::PageDown => {
            state.page_todo_selection(1);
        }
        KeyCode::PageUp => {
            state.page_todo_selection(-1);
        }
        KeyCode::Char('e') => state.begin_todo_edit(),
        // F2: the spreadsheet reflex — edit the selected cell's contents.
        // Same guard rails as `e`: a completed item (or an empty list)
        // stays inert, and the editor opens with the cursor at the end.
        KeyCode::F(2) => state.begin_todo_edit(),
        KeyCode::Char('a') => state.begin_todo_add(),
        // List mode (docs/hotkey-mnemonics.md scheme C): one leader
        // into the transient list-operations mode — `c` / `r` / `m` /
        // `d` inside, Esc back. The leader is `l`, free under Todos
        // focus since the direct new-list binding was retired (the
        // agent list's vim-right `l` stays under Panes focus); the
        // direct `R` / `m` bindings are retired with it: a capital
        // stops doubling as a collision escape hatch, and the rare
        // list ops share one named home.
        KeyCode::Char('l') => state.enter_todo_list_mode(),
        // Yank: the selected item's text (checkbox stripped) to the
        // clipboard; a sink taking it lights the row's text in the
        // accent for a beat — no banner, which used to cover the
        // sidebar's last row.
        KeyCode::Char('y') => {
            state.yank_todo_selected();
        }
        // Resume: relaunch a recognized resume command (`claude
        // --resume …`, `codex resume …`, `opencode -s …`) in a new
        // window of this tmux session. Unrecognized items flash and
        // stay untouched — the `↻` glyph marks the rows that act.
        KeyCode::Char('r') => {
            state.resume_todo_selected();
        }
        // Prompt: open the spawn modal seeded with the selected task's
        // text — confirming spawns the agent and types the text into
        // its input box, unsubmitted (Enter there is the user's call).
        KeyCode::Char('p') => {
            state.spawn_todo_selected();
        }
        KeyCode::Char('x') | KeyCode::Char('d') => state.delete_todo_selected(),
        KeyCode::Char('D') => state.clear_completed_todos(),
        KeyCode::Char('H') => state.toggle_todo_hide_completed(),
        // Cycle lists, Google-Tasks style: Tab forward, Shift+Tab back
        // (crossterm normalizes Shift+Tab to BackTab on every backend
        // this ships with). Inert with a single list — the pre-lists
        // panel treated Tab as an unbound key.
        KeyCode::Tab => {
            state.cycle_todo_list(1);
        }
        KeyCode::BackTab => {
            state.cycle_todo_list(-1);
        }
        // `w` is the wrap toggle while a TODO panel owns the keyboard:
        // one-line truncated rows instead of word-wrapped ones. The
        // global show-windows toggle stays on the agent list's `w`.
        KeyCode::Char('w') if !ctrl => state.global.toggle_todo_wrap(),
        // Global keys stay available while the panel has focus. Same
        // Ctrl-C guard as the Panes-focus toggles (audit 2026-11-19 A3).
        KeyCode::Char('c') if !ctrl => state.toggle_compact_view(),
        KeyCode::Char('?') => state.toggle_help_popup(),
        KeyCode::Char('/') => state.open_search(),
        _ => return false,
    }
    true
}

/// Keys owned by the project TODO section. See [`Focus::ProjectTodos`].
///
/// The section is a view onto the project's own checklist file: it
/// navigates and toggles (Space / x / Enter flip the marker in the
/// file) and yanks (`y` copies the selected item), but offers no add,
/// edit, reorder, or delete — the file is the editing surface,
/// elsewhere. `H` flips the same shared
/// hide-completed flag the manual panel uses and `w` flips the same
/// shared text-wrap flag. Global keys it does not claim (q, c, ?, /)
/// still work.
fn handle_project_todo_key(key: KeyEvent, state: &mut AppState) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc => state.project_escape(),
        // `t` backs out to the agent list and leaves the section as it
        // is — the manual panel's toggle key must not close the project
        // section (and persist that closure globally) just because the
        // project section happens to hold focus. Only `T` toggles it.
        KeyCode::Char('t') => state.project_escape(),
        KeyCode::Char('T') => state.toggle_project_todo_panel(),
        KeyCode::Char('q') => state.quit_requested = true,
        KeyCode::Char(' ') | KeyCode::Char('x') | KeyCode::Enter => {
            state.toggle_project_todo_selected();
        }
        KeyCode::Char('j') | KeyCode::Down => {
            // Off the bottom of the project section and into the manual
            // panel below it, as one continuous stack.
            if !state.move_project_todo_selection(1) && state.focus_todo_from_panes() {
                state.global.queue_cursor_save();
            }
        }
        KeyCode::Char('k') | KeyCode::Up => {
            if !state.move_project_todo_selection(-1) && state.focus_panes_from_project() {
                // Off the top of the stack and onto the last agent row.
                state.global.queue_cursor_save();
            }
        }
        KeyCode::PageDown => {
            state.page_project_todo_selection(1);
        }
        KeyCode::PageUp => {
            state.page_project_todo_selection(-1);
        }
        // Yank: the selected item's text (checkbox stripped) to the
        // clipboard, with the same accent row flash the manual panel's
        // `y` gives. Read-only — the file is not touched.
        KeyCode::Char('y') => {
            state.yank_project_todo_selected();
        }
        KeyCode::Char('H') => state.toggle_todo_hide_completed(),
        // Global keys stay available, same Ctrl-C guard as elsewhere
        // (audit 2026-11-19 A3).
        KeyCode::Char('c') if !ctrl => state.toggle_compact_view(),
        // Same wrap toggle as the manual panel — one shared flag, so
        // both TODO views truncate or wrap alike.
        KeyCode::Char('w') if !ctrl => state.global.toggle_todo_wrap(),
        KeyCode::Char('?') => state.toggle_help_popup(),
        KeyCode::Char('/') => state.open_search(),
        _ => return false,
    }
    true
}

fn pane_nav_down(state: &mut AppState) {
    match state.focus_state.focus {
        Focus::Panes => {
            // A fully-folded list has no rows to move through and no
            // bottom to fall off: keep the focus instead of dropping
            // into the TODO panel, where the fold keys go dead.
            if state.layout.pane_row_targets.is_empty() {
                return;
            }
            if state.move_pane_selection(1) {
                state.global.queue_cursor_save();
            } else if state.focus_project_from_panes() {
                // Off the bottom of the agent list and into the
                // project section — the top of the bottom stack.
                state.global.queue_cursor_save();
            } else if state.focus_todo_from_panes() {
                // No project section (hidden, or this project has no
                // checklist): the walk falls into the manual panel.
                state.global.queue_cursor_save();
            }
        }
        Focus::Todos => {}
        Focus::ProjectTodos => {}
    }
}

/// PageUp/PageDown: a viewport-sized jump in whatever has focus. The
/// agent list moves the selection (the render's auto-scroll keeps it in
/// view, so the viewport follows). No-op from the TODO panel, which has
/// its own page arms.
fn page_scroll(state: &mut AppState, direction: isize) {
    if state.focus_state.focus == Focus::Panes && state.page_pane_selection(direction) {
        state.global.queue_cursor_save();
    }
}

fn pane_nav_up(state: &mut AppState) {
    match state.focus_state.focus {
        Focus::Panes => {
            // A fully-folded list has no rows to move through and no
            // top to reach: the selection clamps and stays put.
            if state.layout.pane_row_targets.is_empty() {
                return;
            }
            if state.move_pane_selection(-1) {
                state.global.queue_cursor_save();
            }
        }
        Focus::Todos => {}
        Focus::ProjectTodos => {}
    }
}

fn repo_popup_nav_down(state: &mut AppState) {
    // One past the repo list sits the footer's Help entry (M-03
    // 2026-12-08): j/k reaches it, Enter opens the overlay.
    let count = state.repo_names().len() + 1;
    let current = state.repo_popup_selected();
    if current + 1 < count {
        state.set_repo_popup_selected(current + 1);
    }
}

fn repo_popup_nav_up(state: &mut AppState) {
    let current = state.repo_popup_selected();
    if current > 0 {
        state.set_repo_popup_selected(current - 1);
    }
}

fn todo_move_popup_nav_down(state: &mut AppState) {
    let count = state.todo_move_targets().len();
    let current = state.todo_move_popup_selected();
    if current + 1 < count {
        state.set_todo_move_popup_selected(current + 1);
    }
}

fn todo_move_popup_nav_up(state: &mut AppState) {
    let current = state.todo_move_popup_selected();
    if current > 0 {
        state.set_todo_move_popup_selected(current - 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::group::{PaneGitInfo, RepoGroup};
    use crate::state::{PopupOpResult, PopupState, RowTarget, SpawnField};
    use crate::tmux::{
        AgentType, PANE_FLAGGED, PaneAttention, PaneInfo, PaneStatus, PermissionMode,
        WorktreeMetadata, test_mock,
    };

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl_key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    /// Build an AppState with three navigable pane rows and Panes focus,
    /// which is the precondition the navigation arms operate against.
    fn state_with_three_panes() -> AppState {
        let mut state = AppState::new("%99".into());
        state.layout.pane_row_targets = vec![
            RowTarget {
                pane_id: "%1".into(),
                is_window: false,
                collapsed_group: None,
            },
            RowTarget {
                pane_id: "%2".into(),
                is_window: false,
                collapsed_group: None,
            },
            RowTarget {
                pane_id: "%3".into(),
                is_window: false,
                collapsed_group: None,
            },
        ];
        state.global.selected_pane_row = 0;
        state.focus_state.focus = Focus::Panes;
        state
    }

    fn state_with_repo_popup_open() -> AppState {
        let mut state = AppState::new("%99".into());
        // toggle_repo_popup uses repo_names(), which always includes the
        // "All" sentinel — pad with two named groups so the selection has
        // somewhere to move.
        state.repo_groups = vec![
            RepoGroup {
                name: "repo-a".into(),
                has_focus: false,
                panes: vec![],
            },
            RepoGroup {
                name: "repo-b".into(),
                has_focus: false,
                panes: vec![],
            },
        ];
        state.toggle_repo_popup();
        state.set_repo_popup_selected(0);
        state
    }

    #[test]
    fn ctrl_n_moves_pane_selection_down() {
        let mut state = state_with_three_panes();
        handle_key_event(ctrl_key('n'), &mut state);
        assert_eq!(state.global.selected_pane_row, 1);
        handle_key_event(ctrl_key('n'), &mut state);
        assert_eq!(state.global.selected_pane_row, 2);
    }

    #[test]
    fn ctrl_p_moves_pane_selection_up() {
        let mut state = state_with_three_panes();
        state.global.selected_pane_row = 2;
        handle_key_event(ctrl_key('p'), &mut state);
        assert_eq!(state.global.selected_pane_row, 1);
        handle_key_event(ctrl_key('p'), &mut state);
        assert_eq!(state.global.selected_pane_row, 0);
    }

    #[test]
    fn bare_j_and_k_still_navigate_panes() {
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('j')), &mut state);
        assert_eq!(state.global.selected_pane_row, 1);
        handle_key_event(key(KeyCode::Char('k')), &mut state);
        assert_eq!(state.global.selected_pane_row, 0);
    }

    #[test]
    fn right_arrow_jumps_to_selected_pane_from_panes_focus() {
        // Under `cargo test` tmux IPC is disabled at the choke point, so
        // activate_selected_pane's select-pane/switch-client calls are
        // inert; the observable effect is the focused_pane_id it records.
        let mut state = state_with_three_panes();
        assert_eq!(state.focus_state.focused_pane_id, None);

        handle_key_event(key(KeyCode::Right), &mut state);
        assert_eq!(state.focus_state.focused_pane_id, Some("%1".into()));

        // `l` mirrors Right, matching the j/k ↔ Down/Up pairing.
        handle_key_event(key(KeyCode::Char('l')), &mut state);
        assert_eq!(state.focus_state.focused_pane_id, Some("%1".into()));
    }

    #[test]
    fn bare_n_does_not_move_selection() {
        // The bare `n` arm is wired to the spawn input flow, not navigation.
        // We don't assert the popup opens (that requires repo_groups +
        // git metadata, exercised elsewhere) — only that it does NOT
        // shadow the Ctrl-N navigation arm.
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('n')), &mut state);
        assert_eq!(state.global.selected_pane_row, 0);
    }

    #[test]
    fn bare_p_is_unbound_in_panes_focus() {
        let mut state = state_with_three_panes();
        state.global.selected_pane_row = 1;
        handle_key_event(key(KeyCode::Char('p')), &mut state);
        assert_eq!(state.global.selected_pane_row, 1);
    }

    // ─── agent list ↔ TODO list continuous navigation ───────────────

    fn todo_items(texts: &[&str]) -> Vec<crate::todo::TodoItem> {
        texts
            .iter()
            .map(|text| crate::todo::TodoItem {
                text: (*text).into(),
                done: false,
            })
            .collect()
    }

    fn todo_texts(state: &AppState) -> Vec<&str> {
        state
            .todos
            .items()
            .iter()
            .map(|i| i.text.as_str())
            .collect()
    }

    #[test]
    fn j_at_last_agent_walks_into_the_visible_todo_panel() {
        let mut state = state_with_three_panes();
        state.global.selected_pane_row = 2;
        state.todos.visible = true;
        state.todos.set_items(todo_items(&["a", "b"]));

        handle_key_event(key(KeyCode::Char('j')), &mut state);

        assert_eq!(state.focus_state.focus, Focus::Todos);
        assert_eq!(state.todos.selected, 0, "lands on the first todo");
        assert_eq!(state.global.selected_pane_row, 2);
    }

    #[test]
    fn j_at_last_agent_does_not_open_a_hidden_todo_panel() {
        let mut state = state_with_three_panes();
        state.global.selected_pane_row = 2;

        handle_key_event(key(KeyCode::Char('j')), &mut state);

        assert_eq!(state.focus_state.focus, Focus::Panes);
        assert!(!state.todos.visible, "the walk must not open the panel");
        assert_eq!(state.global.selected_pane_row, 2);
    }

    // ─── project TODO section navigation and toggling ────────────────

    fn project_items(texts: &[&str]) -> Vec<crate::project_todo::ProjectTodoItem> {
        texts
            .iter()
            .enumerate()
            .map(|(line, text)| crate::project_todo::ProjectTodoItem {
                text: (*text).into(),
                done: false,
                line,
                raw: format!("- [ ] {text}"),
            })
            .collect()
    }

    fn state_with_project_section() -> AppState {
        let mut state = state_with_three_panes();
        state.project_todos.visible = true;
        state.global.project_todos_visible = true;
        state.project_todos.path = Some(std::path::PathBuf::from("/repo/todos.txt"));
        state.project_todos.items = project_items(&["p1", "p2", "p3"]);
        state
    }

    #[test]
    fn j_at_last_agent_walks_into_the_project_section_without_the_manual_panel() {
        let mut state = state_with_project_section();
        state.global.selected_pane_row = 2;

        handle_key_event(key(KeyCode::Char('j')), &mut state);

        assert_eq!(state.focus_state.focus, Focus::ProjectTodos);
        assert_eq!(state.project_todos.selected, 0);
    }

    #[test]
    fn j_at_last_agent_walks_into_the_project_section_first_when_both_are_open() {
        // The stack order is agents → project section → manual panel:
        // with both visible, the walk enters the top of the stack.
        let mut state = state_with_project_section();
        state.todos.visible = true;
        state.todos.set_items(todo_items(&["a"]));
        state.global.selected_pane_row = 2;

        handle_key_event(key(KeyCode::Char('j')), &mut state);

        assert_eq!(state.focus_state.focus, Focus::ProjectTodos);
        assert_eq!(state.project_todos.selected, 0);
    }

    #[test]
    fn j_at_bottom_of_project_section_walks_into_the_manual_panel_below() {
        let mut state = state_with_project_section();
        state.todos.visible = true;
        state.todos.set_items(todo_items(&["a", "b"]));
        state.focus_state.focus = Focus::ProjectTodos;
        state.project_todos.selected = 2; // the last item

        handle_key_event(key(KeyCode::Char('j')), &mut state);

        assert_eq!(
            state.focus_state.focus,
            Focus::Todos,
            "the walk continues down into the bottom-pinned panel"
        );
        assert_eq!(
            state.todos.selected, 0,
            "entering from above lands on the first"
        );
    }

    #[test]
    fn j_at_bottom_of_manual_panel_stays_the_bottom_of_the_stack() {
        let mut state = state_with_project_section();
        state.todos.visible = true;
        state.todos.set_items(todo_items(&["a"]));
        state.focus_state.focus = Focus::Todos;
        state.todos.selected = 0;

        handle_key_event(key(KeyCode::Char('j')), &mut state);

        assert_eq!(state.focus_state.focus, Focus::Todos);
    }

    #[test]
    fn k_at_top_of_project_section_walks_up_onto_the_agents() {
        let mut state = state_with_project_section();
        state.todos.visible = true; // even open, it cannot steal this walk
        state.todos.set_items(todo_items(&["a", "b"]));
        state.focus_state.focus = Focus::ProjectTodos;
        state.project_todos.selected = 0;

        handle_key_event(key(KeyCode::Char('k')), &mut state);

        assert_eq!(state.focus_state.focus, Focus::Panes);
        assert_eq!(
            state.global.selected_pane_row, 2,
            "lands on the last agent row"
        );
    }

    #[test]
    fn k_at_top_of_manual_panel_walks_up_into_the_project_section() {
        let mut state = state_with_project_section();
        state.todos.visible = true;
        state.todos.set_items(todo_items(&["a"]));
        state.focus_state.focus = Focus::Todos;
        state.todos.selected = 0;
        state.project_todos.selected = 0;

        handle_key_event(key(KeyCode::Char('k')), &mut state);

        assert_eq!(state.focus_state.focus, Focus::ProjectTodos);
        assert_eq!(
            state.project_todos.selected, 2,
            "entering from below lands on the last project item"
        );
    }

    #[test]
    fn t_in_panes_focus_toggles_the_project_section() {
        let _tmux_down = crate::tmux::test_fail_tmux::install();
        let mut state = state_with_project_section();
        state.project_todos.visible = false;
        state.global.project_todos_visible = false;

        handle_key_event(key(KeyCode::Char('T')), &mut state);
        assert!(state.project_todos.visible);
        assert_eq!(state.focus_state.focus, Focus::ProjectTodos);

        // `t` is the manual panel's key: inside the project section it
        // only hands focus back to the agent list, leaving the section
        // (and the shared visibility flag) alone.
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        assert!(state.project_todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Panes);

        // `T` is the toggle: focused section closes it.
        state.focus_state.focus = Focus::ProjectTodos;
        handle_key_event(key(KeyCode::Char('T')), &mut state);
        assert!(!state.project_todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Panes);
    }

    #[test]
    fn space_in_the_project_section_toggles_the_file_line() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("todos.txt");
        std::fs::write(&file, "- [ ] p1\n- [ ] p2\n").unwrap();

        let mut state = state_with_project_section();
        state.project_todos.path = Some(file.clone());
        state.project_todos.project_dir = Some(tmp.path().to_path_buf());
        state
            .project_todos
            .items
            .clone_from(&crate::project_todo::parse(
                &std::fs::read_to_string(&file).unwrap(),
            ));
        state.focus_state.focus = Focus::ProjectTodos;
        state.project_todos.selected = 1;

        handle_key_event(key(KeyCode::Char(' ')), &mut state);

        assert!(
            std::fs::read_to_string(&file).unwrap().contains("- [x] p2"),
            "the check lands in the project's file"
        );
        // `x` toggles back.
        handle_key_event(key(KeyCode::Char('x')), &mut state);
        assert!(std::fs::read_to_string(&file).unwrap().contains("- [ ] p2"));
    }

    #[test]
    fn project_section_owns_j_k_and_esc_releases() {
        let mut state = state_with_project_section();
        state.focus_state.focus = Focus::ProjectTodos;
        state.project_todos.selected = 0;

        handle_key_event(key(KeyCode::Char('j')), &mut state);
        assert_eq!(state.project_todos.selected, 1);
        assert_eq!(state.focus_state.focus, Focus::ProjectTodos);

        handle_key_event(key(KeyCode::Esc), &mut state);
        assert_eq!(state.focus_state.focus, Focus::Panes);
        assert!(
            state.project_todos.visible,
            "Esc releases focus but keeps the section"
        );
    }

    #[test]
    fn h_in_the_project_section_flips_the_shared_hide_completed_flag() {
        let _tmux_down = crate::tmux::test_fail_tmux::install();
        let mut state = state_with_project_section();
        state.focus_state.focus = Focus::ProjectTodos;

        handle_key_event(key(KeyCode::Char('H')), &mut state);

        assert!(state.global.todo_hide_completed);
    }

    #[test]
    fn w_in_the_todo_panel_flips_the_shared_wrap_flag() {
        let _tmux_down = crate::tmux::test_fail_tmux::install();
        let mut state = state_with_three_panes();
        state.todos.visible = true;
        state.todos.set_items(todo_items(&["a", "b"]));
        state.focus_state.focus = Focus::Todos;
        assert!(state.global.todo_wrap, "wrap is the default");

        handle_key_event(key(KeyCode::Char('w')), &mut state);
        assert!(!state.global.todo_wrap, "w truncates the rows");

        handle_key_event(key(KeyCode::Char('w')), &mut state);
        assert!(state.global.todo_wrap, "w wraps them again");
    }

    #[test]
    fn w_in_the_project_section_flips_the_shared_wrap_flag() {
        let _tmux_down = crate::tmux::test_fail_tmux::install();
        let mut state = state_with_project_section();
        state.focus_state.focus = Focus::ProjectTodos;

        handle_key_event(key(KeyCode::Char('w')), &mut state);

        assert!(!state.global.todo_wrap);
    }

    #[test]
    fn w_from_panes_focus_still_toggles_windows() {
        // The wrap toggle owns `w` only while a TODO panel has focus;
        // from the agent list it keeps the other-windows meaning.
        let mut state = state_with_three_panes();
        assert!(!state.global.show_windows);

        handle_key_event(key(KeyCode::Char('w')), &mut state);

        assert!(state.global.show_windows);
        assert!(state.global.todo_wrap, "wrap untouched");
    }

    #[test]
    fn k_at_top_todo_walks_to_the_last_agent() {
        let mut state = state_with_three_panes();
        state.global.selected_pane_row = 0; // stale position from earlier
        state.todos.visible = true;
        state.todos.set_items(todo_items(&["a", "b"]));
        state.todos.selected = 0;
        state.focus_state.focus = Focus::Todos;

        handle_key_event(key(KeyCode::Char('k')), &mut state);

        assert_eq!(state.focus_state.focus, Focus::Panes);
        assert_eq!(state.global.selected_pane_row, 2, "lands on the last agent");
    }

    #[test]
    fn k_on_a_middle_todo_still_moves_between_todos() {
        let mut state = state_with_three_panes();
        state.todos.visible = true;
        state.todos.set_items(todo_items(&["a", "b"]));
        state.todos.selected = 1;
        state.focus_state.focus = Focus::Todos;

        handle_key_event(key(KeyCode::Char('k')), &mut state);

        assert_eq!(state.focus_state.focus, Focus::Todos);
        assert_eq!(state.todos.selected, 0);
        assert_eq!(state.global.selected_pane_row, 0, "pane row untouched");
    }

    #[test]
    fn agent_todo_walk_round_trip() {
        // Down through the whole agent list into the todos, back up
        // through the todos into the agents, ending where it began.
        let mut state = state_with_three_panes();
        state.todos.visible = true;
        state.todos.set_items(todo_items(&["a", "b"]));

        for _ in 0..4 {
            handle_key_event(key(KeyCode::Char('j')), &mut state);
        }
        assert_eq!(state.focus_state.focus, Focus::Todos);
        assert_eq!(state.todos.selected, 1);

        for _ in 0..5 {
            handle_key_event(key(KeyCode::Char('k')), &mut state);
        }
        assert_eq!(state.focus_state.focus, Focus::Panes, "all the way up");
        for _ in 0..5 {
            handle_key_event(key(KeyCode::Char('j')), &mut state);
        }
        assert_eq!(state.focus_state.focus, Focus::Todos);
        assert_eq!(state.todos.selected, 1);
    }

    #[test]
    fn page_down_moves_selection_by_a_page() {
        let mut state = state_with_three_panes();
        state.scrolls.panes.visible_height = 2;

        handle_key_event(key(KeyCode::PageDown), &mut state);

        assert_eq!(state.global.selected_pane_row, 2);
    }

    #[test]
    fn page_keys_clamp_at_the_list_edges() {
        let mut state = state_with_three_panes();
        state.global.selected_pane_row = 2;
        state.scrolls.panes.visible_height = 10;
        handle_key_event(key(KeyCode::PageDown), &mut state);
        assert_eq!(state.global.selected_pane_row, 2, "clamped to last row");

        state.global.selected_pane_row = 0;
        handle_key_event(key(KeyCode::PageUp), &mut state);
        assert_eq!(state.global.selected_pane_row, 0, "clamped to first row");
    }

    #[test]
    fn page_up_moves_selection_up_by_a_page() {
        let mut state = state_with_three_panes();
        state.global.selected_pane_row = 2;
        state.scrolls.panes.visible_height = 2;

        handle_key_event(key(KeyCode::PageUp), &mut state);

        assert_eq!(state.global.selected_pane_row, 0);
    }

    // ─── group / attention navigation ──────────────────────────────

    fn set_pane_attention(state: &mut AppState, pane_id: &str, attention: PaneAttention) {
        for group in &mut state.repo_groups {
            for (pane, _) in &mut group.panes {
                if pane.pane_id == pane_id {
                    pane.attention = attention;
                }
            }
        }
    }

    #[test]
    fn g_and_shift_g_jump_to_the_list_edges() {
        let mut state = state_with_three_panes();
        state.global.selected_pane_row = 1;

        handle_key_event(key(KeyCode::Char('g')), &mut state);
        assert_eq!(state.global.selected_pane_row, 0);

        handle_key_event(key(KeyCode::Char('G')), &mut state);
        assert_eq!(state.global.selected_pane_row, 2);
    }

    #[test]
    fn brackets_jump_between_group_starts() {
        let mut state = state_with_search_groups();
        assert_eq!(
            state
                .layout
                .group_starts
                .iter()
                .map(|g| (g.name.as_str(), g.row_start))
                .collect::<Vec<_>>(),
            vec![("backend", 0), ("frontend", 2)]
        );

        handle_key_event(key(KeyCode::Char(']')), &mut state);
        assert_eq!(state.global.selected_pane_row, 2);
        // Already on the last group: no wrap.
        handle_key_event(key(KeyCode::Char(']')), &mut state);
        assert_eq!(state.global.selected_pane_row, 2);

        handle_key_event(key(KeyCode::Char('[')), &mut state);
        assert_eq!(state.global.selected_pane_row, 0);
        handle_key_event(key(KeyCode::Char('[')), &mut state);
        assert_eq!(state.global.selected_pane_row, 0);
    }

    #[test]
    fn a_cycles_to_the_next_attention_row() {
        let mut state = state_with_search_groups();
        set_pane_attention(&mut state, "%1", PaneAttention::Done);
        set_pane_attention(&mut state, "%3", PaneAttention::Notification);

        // Starting on %1 (attention), the next flagged row is %3.
        handle_key_event(key(KeyCode::Char('a')), &mut state);
        assert_eq!(state.global.selected_pane_row, 2);

        // Wrap back to %1.
        handle_key_event(key(KeyCode::Char('a')), &mut state);
        assert_eq!(state.global.selected_pane_row, 0);
    }

    #[test]
    fn a_includes_window_rows_with_attention() {
        let mut state = AppState::new("%99".into());
        let mut agent = search_pane("%1", AgentType::Claude, "work", "claude-api");
        agent.path = "/tmp/backend".into();
        state.repo_groups = vec![RepoGroup {
            name: "backend".into(),
            has_focus: false,
            panes: vec![(agent, PaneGitInfo::default())],
        }];
        state.global.show_windows = true;
        state.other_windows.insert(
            "/tmp/backend".into(),
            vec![crate::group::OtherWindow {
                window_id: "@5".into(),
                window_index: 0,
                window_name: "tests".into(),
                window_active: false,
                session_name: "work".into(),
                session_attached: true,
                attention: PaneAttention::Notification,
                pane_id: "%9".into(),
                pane_active: true,
                pane_pid: None,
                command: "cargo".into(),
                command_args: None,
                path: "/tmp/backend".into(),
                git_info: PaneGitInfo::default(),
                status: crate::tmux::classify_window_status("cargo"),
                pane_title: String::new(),
                flagged: false,
            }],
        );
        state.rebuild_row_targets();
        assert_eq!(target_ids(&state), vec!["%1", "%9"]);

        handle_key_event(key(KeyCode::Char('a')), &mut state);
        assert_eq!(state.global.selected_pane_row, 1);
    }

    #[test]
    fn a_is_a_no_op_when_nothing_needs_attention() {
        let mut state = state_with_search_groups();
        handle_key_event(key(KeyCode::Char('a')), &mut state);
        assert_eq!(state.global.selected_pane_row, 0);
    }

    #[test]
    fn z_collapses_the_selected_group_and_shift_z_expands_all() {
        let mut state = state_with_search_groups();
        assert_eq!(target_ids(&state), vec!["%1", "%2", "%3"]);

        handle_key_event(key(KeyCode::Char('z')), &mut state);
        assert_eq!(target_ids(&state), vec!["", "%3"]);
        assert!(state.is_group_collapsed("backend"));
        assert_eq!(state.global.selected_pane_row, 0);
        assert_eq!(
            state.layout.pane_row_targets[0].collapsed_group.as_deref(),
            Some("backend")
        );
        assert_eq!(
            state
                .layout
                .group_starts
                .iter()
                .map(|g| (g.name.as_str(), g.row_start))
                .collect::<Vec<_>>(),
            vec![("backend", 0), ("frontend", 1)]
        );

        handle_key_event(key(KeyCode::Char('Z')), &mut state);
        assert_eq!(target_ids(&state), vec!["%1", "%2", "%3"]);
        assert!(!state.is_group_collapsed("backend"));
        assert_eq!(state.global.selected_pane_row, 0);
    }

    #[test]
    fn z_collapses_in_session_grouping_mode() {
        // The fold state is keyed by group name, and session grouping
        // names groups by tmux session — the same key must fold there.
        let mut state = state_with_search_groups();
        state.global.group_by = crate::state::GroupBy::Session;
        state.rebuild_row_targets();

        handle_key_event(key(KeyCode::Char('z')), &mut state);

        assert!(state.is_group_collapsed("backend"));
        assert_eq!(target_ids(&state), vec!["", "%3"]);
        assert_eq!(
            state.layout.pane_row_targets[0].collapsed_group.as_deref(),
            Some("backend")
        );
    }

    #[test]
    fn j_k_selects_collapsed_group_and_z_expands_to_first_item() {
        let mut state = state_with_search_groups();
        assert_eq!(target_ids(&state), vec!["%1", "%2", "%3"]);

        // Collapse backend; cursor stays on backend's collapsed header.
        handle_key_event(key(KeyCode::Char('z')), &mut state);
        assert!(state.is_group_collapsed("backend"));
        assert_eq!(state.global.selected_pane_row, 0);

        // Move down to frontend's item, then back up to collapsed backend.
        handle_key_event(key(KeyCode::Char('j')), &mut state);
        assert_eq!(state.global.selected_pane_row, 1);
        assert_eq!(state.selected_pane().unwrap().pane_id, "%3");

        handle_key_event(key(KeyCode::Char('k')), &mut state);
        assert_eq!(state.global.selected_pane_row, 0);
        assert_eq!(
            state.layout.pane_row_targets[0].collapsed_group.as_deref(),
            Some("backend")
        );

        // Expanding focuses the first item of the expanded group (%1).
        handle_key_event(key(KeyCode::Char('z')), &mut state);
        assert!(!state.is_group_collapsed("backend"));
        assert_eq!(state.global.selected_pane_row, 0);
        assert_eq!(state.selected_pane().unwrap().pane_id, "%1");
    }

    #[test]
    fn z_reopens_the_parked_group_after_collapsing_everything() {
        // Folding every group leaves each group as a selectable header
        // row so keyboard navigation stays alive and `z` reopens the
        // selected fold directly onto its first item.
        let mut state = state_with_search_groups();

        handle_key_event(key(KeyCode::Char('z')), &mut state);
        assert_eq!(state.global.selected_pane_row, 0);
        handle_key_event(key(KeyCode::Char('j')), &mut state);
        assert_eq!(state.global.selected_pane_row, 1);
        handle_key_event(key(KeyCode::Char('z')), &mut state);
        assert_eq!(target_ids(&state), vec!["", ""]);

        handle_key_event(key(KeyCode::Char('z')), &mut state);
        assert!(
            !state.is_group_collapsed("frontend"),
            "the selected collapsed group reopens"
        );
        assert!(
            state.is_group_collapsed("backend"),
            "the untouched fold stays"
        );
        assert_eq!(target_ids(&state), vec!["", "%3"]);
        assert_eq!(
            state.global.selected_pane_row, 1,
            "the cursor lands on the reopened fold's first row, vim-za style"
        );
        assert_eq!(state.selected_pane().unwrap().pane_id, "%3");
    }

    #[test]
    fn z_toggles_all_groups_and_z_reopens_the_cursor_group() {
        let mut state = state_with_search_groups();
        state.global.selected_pane_row = 2; // %3, the frontend row

        // From a fully expanded list, Z folds everything and leaves the
        // cursor on frontend's collapsed header.
        handle_key_event(key(KeyCode::Char('Z')), &mut state);
        assert_eq!(target_ids(&state), vec!["", ""]);
        assert!(state.is_group_collapsed("backend"));
        assert!(state.is_group_collapsed("frontend"));
        assert_eq!(state.global.selected_pane_row, 1);

        handle_key_event(key(KeyCode::Char('z')), &mut state);
        assert_eq!(
            target_ids(&state),
            vec!["", "%3"],
            "the cursor's group reopens"
        );
        assert!(state.is_group_collapsed("backend"));
        assert_eq!(state.selected_pane().unwrap().pane_id, "%3");

        // One collapsed group flips Z back to expand-all.
        handle_key_event(key(KeyCode::Char('Z')), &mut state);
        assert_eq!(target_ids(&state), vec!["%1", "%2", "%3"]);
    }

    #[test]
    fn j_does_not_fall_into_the_todo_panel_when_every_group_is_folded() {
        // The downward walk ends in the TODO panel only when there is a
        // list to walk; off a fully-folded (empty) list it must keep the
        // focus, or the fold keys go dead one keypress later.
        let mut state = state_with_search_groups();
        state.todos.set_items(vec![crate::todo::TodoItem {
            text: "Buy milk".into(),
            done: false,
        }]);
        state.todos.visible = true;

        handle_key_event(key(KeyCode::Char('Z')), &mut state);
        handle_key_event(key(KeyCode::Char('j')), &mut state);
        assert_eq!(
            state.focus_state.focus,
            Focus::Panes,
            "an empty list has no bottom to fall off"
        );
        handle_key_event(key(KeyCode::Char('k')), &mut state);
        assert_eq!(
            state.focus_state.focus,
            Focus::Panes,
            "nor a top to leave through the filter row"
        );
    }

    #[test]
    fn collapsing_the_last_group_keeps_selection_on_its_header() {
        let mut state = state_with_search_groups();
        state.global.selected_pane_row = 2; // %3, the only frontend row

        handle_key_event(key(KeyCode::Char('z')), &mut state);

        assert_eq!(target_ids(&state), vec!["%1", "%2", ""]);
        assert_eq!(state.global.selected_pane_row, 2);
        assert_eq!(
            state.layout.pane_row_targets[2].collapsed_group.as_deref(),
            Some("frontend")
        );
        assert!(state.selected_pane().is_none());
    }

    #[test]
    fn s_toggles_grouping_mode() {
        let mut state = state_with_search_groups();
        assert_eq!(state.global.group_by, crate::state::GroupBy::Repo);

        handle_key_event(key(KeyCode::Char('s')), &mut state);
        assert_eq!(state.global.group_by, crate::state::GroupBy::Session);

        handle_key_event(key(KeyCode::Char('s')), &mut state);
        assert_eq!(state.global.group_by, crate::state::GroupBy::Repo);
    }

    #[test]
    fn g_and_a_supersede_the_pre_search_cursor() {
        // Audit B-58: g/G/[/]/a and the chyron click moved the
        // selection without superseding the pre-search restore point —
        // a later Esc teleported the cursor back to a row the user had
        // long walked away from.
        let mut state = state_with_search_groups();
        state.search.query = "e".into(); // applied filter, input closed
        state.search.pre_search_row = Some(0);
        state.search.pre_search_pane_id = Some("%1".into());

        handle_key_event(key(KeyCode::Char('G')), &mut state);
        assert_eq!(state.global.selected_pane_row, 2);
        assert_eq!(
            state.search.pre_search_row, None,
            "the jump is the user's newest choice — Esc stays put"
        );

        // Same for the attention cycle.
        state.search.pre_search_row = Some(0);
        state.search.pre_search_pane_id = Some("%1".into());
        set_pane_attention(&mut state, "%3", PaneAttention::Notification);
        state.global.selected_pane_row = 0;
        handle_key_event(key(KeyCode::Char('a')), &mut state);
        assert_eq!(state.global.selected_pane_row, 2);
        assert_eq!(state.search.pre_search_row, None);
    }

    #[test]
    fn q_requests_quit_from_panes_focus() {
        // `q` must tear the TUI down from any non-modal focus: the event
        // loop breaks on `quit_requested`, which closes a popup (via
        // `display-popup -E`) or ends the pane-mode sidebar.
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('q')), &mut state);
        assert!(state.quit_requested);
    }

    #[test]
    fn q_types_into_spawn_input_without_requesting_quit() {
        // The spawn modal owns plain characters — typing `q` into the
        // worktree name field must not tear down the whole sidebar.
        let mut state = state_with_three_panes();
        state.popup = PopupState::SpawnInput {
            input: String::new(),
            target_repo: "repo-a".into(),
            target_repo_root: "/tmp/repo-a".into(),
            target_session: "sess-a".into(),
            kind_idx: 1,
            agent_idx: 0,
            field: SpawnField::Name,
            with_prompt: false,
            anchor_y: None,
            error: None,
            working: None,
            area: None,
        };
        handle_key_event(key(KeyCode::Char('q')), &mut state);
        assert!(!state.quit_requested);
        assert!(state.is_spawn_input_open());
        if let PopupState::SpawnInput { input, .. } = &state.popup {
            assert_eq!(input, "q");
        }
    }

    #[test]
    fn ctrl_chords_do_not_type_into_spawn_input() {
        // Audit B-58: the Char arm had no !ctrl guard, so Ctrl-c /
        // Ctrl-u / Ctrl-w typed their literal characters into NAME.
        let mut state = state_with_three_panes();
        state.popup = PopupState::SpawnInput {
            input: String::new(),
            target_repo: "repo-a".into(),
            target_repo_root: "/tmp/repo-a".into(),
            target_session: "sess-a".into(),
            kind_idx: 1,
            agent_idx: 0,
            field: SpawnField::Name,
            with_prompt: false,
            anchor_y: None,
            error: None,
            working: None,
            area: None,
        };
        for chord in ['c', 'u', 'w'] {
            handle_key_event(ctrl_key(chord), &mut state);
        }
        if let PopupState::SpawnInput { input, .. } = &state.popup {
            assert!(input.is_empty(), "control chords are not text");
        }
        // Plain characters still type.
        handle_key_event(key(KeyCode::Char('x')), &mut state);
        if let PopupState::SpawnInput { input, .. } = &state.popup {
            assert_eq!(input, "x");
        }
    }

    #[test]
    fn esc_dismisses_a_working_spawn_popup() {
        // Audit 2026-11-19 B1: a hung spawn op held the modal for minutes
        // with every key — including Esc — swallowed. Esc must stay live
        // while `working`; the late result is dropped by the sink.
        let mut state = state_with_three_panes();
        state.popup = PopupState::SpawnInput {
            input: "task".into(),
            target_repo: "repo-a".into(),
            target_repo_root: "/tmp/repo-a".into(),
            target_session: "sess-a".into(),
            kind_idx: 1,
            agent_idx: 0,
            field: SpawnField::Name,
            with_prompt: false,
            anchor_y: None,
            error: None,
            working: Some("creating worktree…"),
            area: None,
        };
        handle_key_event(key(KeyCode::Esc), &mut state);
        assert!(!state.is_spawn_input_open());
    }

    #[test]
    fn a_working_spawn_popup_still_swallows_every_other_key() {
        // Dismissal is the only escape: no quit, no edits that the result
        // would clobber, no double-submit.
        let mut state = state_with_three_panes();
        state.popup = PopupState::SpawnInput {
            input: String::new(),
            target_repo: "repo-a".into(),
            target_repo_root: "/tmp/repo-a".into(),
            target_session: "sess-a".into(),
            kind_idx: 1,
            agent_idx: 0,
            field: SpawnField::Name,
            with_prompt: false,
            anchor_y: None,
            error: None,
            working: Some("creating worktree…"),
            area: None,
        };
        handle_key_event(key(KeyCode::Char('q')), &mut state);
        assert!(!state.quit_requested);
        assert!(state.is_spawn_input_open());
        if let PopupState::SpawnInput { input, working, .. } = &state.popup {
            assert!(input.is_empty(), "no edits while working");
            assert!(working.is_some(), "still working");
        }
    }

    #[test]
    fn esc_dismisses_a_working_remove_confirm() {
        let mut state = state_with_three_panes();
        state.popup = PopupState::RemoveConfirm {
            pane_id: "%1".into(),
            label: "repo-a/agent".into(),
            has_worktree: true,
            warning: Vec::new(),
            error: None,
            working: Some("removing worktree…"),
            area: None,
        };
        handle_key_event(key(KeyCode::Esc), &mut state);
        assert!(!state.is_remove_confirm_open());
    }

    #[test]
    fn the_detach_confirm_dialog_answers_to_y_n_and_esc() {
        let confirm_open = || PopupState::ClientDetachConfirm {
            ttys: vec!["/dev/pts/35".into()],
            area: None,
        };

        // `y` confirms: under `cargo test` the tmux IPC gate is closed,
        // so the detach fails and flashes — the dialog still closes.
        let mut state = state_with_three_panes();
        state.popup = confirm_open();
        handle_key_event(key(KeyCode::Char('y')), &mut state);
        assert!(!state.is_client_detach_confirm_open());
        assert!(state.flash.is_some(), "the confirm ran");

        // `n` cancels, and so does Esc.
        let mut state = state_with_three_panes();
        state.popup = confirm_open();
        handle_key_event(key(KeyCode::Char('n')), &mut state);
        assert!(!state.is_client_detach_confirm_open());
        assert!(state.flash.is_none(), "cancel detaches nothing");

        let mut state = state_with_three_panes();
        state.popup = confirm_open();
        handle_key_event(key(KeyCode::Esc), &mut state);
        assert!(!state.is_client_detach_confirm_open());
    }

    #[test]
    fn esc_dismisses_a_working_spawn_popup_and_drops_the_late_result() {
        // The worker's result landing after the Esc-dismissed popup must
        // not re-open anything or strand state.
        let mut state = state_with_three_panes();
        state.popup = PopupState::SpawnInput {
            input: "task".into(),
            target_repo: "repo-a".into(),
            target_repo_root: "/tmp/repo-a".into(),
            target_session: "sess-a".into(),
            kind_idx: 1,
            agent_idx: 0,
            field: SpawnField::Name,
            with_prompt: false,
            anchor_y: None,
            error: None,
            working: Some("creating worktree…"),
            area: None,
        };
        handle_key_event(key(KeyCode::Esc), &mut state);
        state.apply_popup_op_result(PopupOpResult::Spawn {
            op: 1,
            result: Err("boom".into()),
        });
        assert!(!state.is_spawn_input_open());
    }

    #[test]
    fn ctrl_c_does_not_toggle_compact() {
        // Audit 2026-11-19 A3: raw mode delivers Ctrl-C as Char('c') +
        // CONTROL; the universal interrupt must fall through inert
        // instead of flipping compact mode and broadcasting to every
        // other sidebar.
        let mut state = state_with_three_panes();
        let before = state.global.compact;
        handle_key_event(ctrl_key('c'), &mut state);
        assert_eq!(state.global.compact, before);

        // Plain `c` still toggles.
        handle_key_event(key(KeyCode::Char('c')), &mut state);
        assert_ne!(state.global.compact, before);
    }

    #[test]
    fn resize_events_request_a_redraw() {
        // Audit B-32: a resize tears the rendered frame; the old
        // `_ => false` fallthrough left it torn for up to a spinner
        // tick.
        let mut state = state_with_three_panes();
        assert!(handle_event(Event::Resize(80, 24), &mut state));
    }

    #[test]
    fn key_release_events_are_ignored() {
        // Audit B-32: the Kitty keyboard protocol delivers press/release
        // pairs; a release must not act (it doubled keystrokes and
        // un-did toggles).
        let mut state = state_with_three_panes();
        let mut release = key(KeyCode::Char('q'));
        release.kind = KeyEventKind::Release;
        assert!(!handle_event(Event::Key(release), &mut state));
        assert!(!state.quit_requested, "the release must not quit");

        // Presses still act.
        assert!(handle_event(
            Event::Key(key(KeyCode::Char('q'))),
            &mut state
        ));
        assert!(state.quit_requested);
    }

    #[test]
    fn ctrl_w_and_ctrl_t_are_inert() {
        let mut state = state_with_three_panes();
        handle_key_event(ctrl_key('w'), &mut state);
        assert!(!state.global.show_windows);
        handle_key_event(ctrl_key('t'), &mut state);
        assert!(!state.todos.visible);
    }

    #[test]
    fn ctrl_n_navigates_repo_popup_down() {
        let mut state = state_with_repo_popup_open();
        handle_key_event(ctrl_key('n'), &mut state);
        assert_eq!(state.repo_popup_selected(), 1);
        handle_key_event(ctrl_key('n'), &mut state);
        assert_eq!(state.repo_popup_selected(), 2);
        // One past the repo list sits the footer's Help entry (M-03
        // 2026-12-08): the selection reaches it, then stops.
        handle_key_event(ctrl_key('n'), &mut state);
        assert_eq!(state.repo_popup_selected(), 3);
        handle_key_event(ctrl_key('n'), &mut state);
        assert_eq!(state.repo_popup_selected(), 3);
    }

    #[test]
    fn enter_on_the_help_entry_opens_the_help_overlay() {
        // Keyboard parity for the footer row the mouse taps (M-03
        // 2026-12-08): Enter on the Help entry opens the overlay instead
        // of writing a repo filter.
        let mut state = state_with_repo_popup_open();
        state.set_repo_popup_selected(state.repo_names().len());

        handle_key_event(key(KeyCode::Enter), &mut state);

        assert!(state.is_help_open(), "Enter on Help opens the overlay");
        assert!(
            !state.is_repo_popup_open(),
            "the menu does not stay open behind the overlay"
        );
        assert_eq!(
            state.global.repo_filter,
            crate::state::RepoFilter::All,
            "no filter change fired"
        );
    }

    #[test]
    fn ctrl_p_navigates_repo_popup_up() {
        let mut state = state_with_repo_popup_open();
        state.set_repo_popup_selected(2);
        handle_key_event(ctrl_key('p'), &mut state);
        assert_eq!(state.repo_popup_selected(), 1);
        handle_key_event(ctrl_key('p'), &mut state);
        assert_eq!(state.repo_popup_selected(), 0);
        // Below 0 the popup nav helper is a no-op.
        handle_key_event(ctrl_key('p'), &mut state);
        assert_eq!(state.repo_popup_selected(), 0);
    }

    #[test]
    fn c_toggles_compact_without_flash() {
        // `c` is global (any non-modal focus) so the toggle works from the
        // filter bar too, not just Panes focus.
        let mut state = state_with_three_panes();
        assert!(!state.global.compact);

        handle_key_event(key(KeyCode::Char('c')), &mut state);
        assert!(state.global.compact);
        assert!(state.flash.is_none(), "toggles set no feedback flash");

        handle_key_event(key(KeyCode::Char('c')), &mut state);
        assert!(!state.global.compact);
        assert!(state.flash.is_none(), "toggles set no feedback flash");
    }

    #[test]
    fn c_in_popup_mode_toggles_the_local_override() {
        // M-01 2026-12-08: in popup mode `c` flips the popup-local
        // density override instead of the shared @sidebar_compact
        // option (which is server-global and would leak to desktop
        // sidebars).
        let mut state = state_with_three_panes();
        state.popup_mode = true;
        assert!(state.effective_compact(), "popup default is compact");

        handle_key_event(key(KeyCode::Char('c')), &mut state);
        assert!(!state.effective_compact());
        assert!(!state.global.compact, "shared flag untouched");
        assert!(state.flash.is_none(), "toggles set no feedback flash");

        handle_key_event(key(KeyCode::Char('c')), &mut state);
        assert!(state.effective_compact());
        assert!(!state.global.compact, "shared flag still untouched");
    }

    #[test]
    fn w_toggles_show_windows_without_flash() {
        // `w` is global like `c`.
        let mut state = state_with_three_panes();
        assert!(!state.global.show_windows);

        handle_key_event(key(KeyCode::Char('w')), &mut state);
        assert!(state.global.show_windows);
        assert!(state.flash.is_none(), "toggles set no feedback flash");

        handle_key_event(key(KeyCode::Char('w')), &mut state);
        assert!(!state.global.show_windows);
        assert!(state.flash.is_none(), "toggles set no feedback flash");
    }

    #[test]
    fn question_mark_toggles_help_popup() {
        let mut state = state_with_three_panes();
        assert!(!state.is_help_open());

        handle_key_event(key(KeyCode::Char('?')), &mut state);
        assert!(state.is_help_open());
        assert!(!state.quit_requested, "? must not be read as anything else");

        handle_key_event(key(KeyCode::Char('?')), &mut state);
        assert!(!state.is_help_open());
    }

    #[test]
    fn help_popup_owns_keyboard_until_dismissed() {
        // While open the popup swallows every key; only Esc (or another
        // `?`) closes it. `j` scrolls the overlay, not the list beneath.
        let mut state = state_with_three_panes();
        state.toggle_help_popup();

        handle_key_event(key(KeyCode::Char('j')), &mut state);
        assert!(state.is_help_open());
        assert_eq!(state.global.selected_pane_row, 0);
        assert_eq!(state.help_scroll(), 0, "nothing to scroll before a render");

        handle_key_event(key(KeyCode::Char('q')), &mut state);
        assert!(!state.quit_requested, "q must not quit through the popup");

        handle_key_event(key(KeyCode::Esc), &mut state);
        assert!(!state.is_help_open());
    }

    #[test]
    fn help_scroll_keys_reach_the_overlay_state() {
        let mut state = state_with_three_panes();
        state.toggle_help_popup();
        // Simulate the renderer's write-back for a clipped overlay.
        state.set_help_metrics(30, 10);

        handle_key_event(key(KeyCode::Char('j')), &mut state);
        handle_key_event(key(KeyCode::Down), &mut state);
        assert_eq!(state.help_scroll(), 2);

        handle_key_event(key(KeyCode::Char('k')), &mut state);
        assert_eq!(state.help_scroll(), 1);

        handle_key_event(key(KeyCode::PageDown), &mut state);
        assert_eq!(state.help_scroll(), 9, "pages by viewport - 2");

        handle_key_event(key(KeyCode::PageUp), &mut state);
        assert_eq!(state.help_scroll(), 1, "one page back down from the cap");

        handle_key_event(key(KeyCode::Up), &mut state);
        assert_eq!(state.help_scroll(), 0, "clamped at the top");
    }

    #[test]
    fn w_types_into_spawn_input_without_toggling() {
        let mut state = state_with_three_panes();
        state.popup = PopupState::SpawnInput {
            input: String::new(),
            target_repo: "repo-a".into(),
            target_repo_root: "/tmp/repo-a".into(),
            target_session: "sess-a".into(),
            kind_idx: 1,
            agent_idx: 0,
            field: SpawnField::Name,
            with_prompt: false,
            anchor_y: None,
            error: None,
            working: None,
            area: None,
        };
        handle_key_event(key(KeyCode::Char('w')), &mut state);
        assert!(!state.global.show_windows, "popup must swallow the key");
        if let PopupState::SpawnInput { input, .. } = &state.popup {
            assert_eq!(input, "w");
        }
    }

    #[test]
    fn c_inside_remove_confirm_does_not_toggle_compact() {
        // The remove-confirm popup owns `c` ("close window only"); the
        // popup arm runs first, so compact mode must be untouched.
        let mut state = state_with_three_panes();
        state.popup = PopupState::RemoveConfirm {
            pane_id: "%1".into(),
            label: "agent/x".into(),
            has_worktree: true,
            warning: Vec::new(),
            error: None,
            working: None,
            area: None,
        };
        handle_key_event(key(KeyCode::Char('c')), &mut state);
        assert!(!state.global.compact, "popup must swallow the key");
        assert!(state.flash.is_none(), "no toggle feedback expected");
    }

    // ─── t (TODO panel) ──────────────────────────────────────────────

    #[test]
    fn t_opens_the_todo_panel_and_moves_focus() {
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        assert!(state.todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Todos);

        handle_key_event(key(KeyCode::Char('t')), &mut state);
        assert!(!state.todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Panes);
    }

    #[test]
    fn t_from_panes_focus_focuses_a_visible_todo_panel() {
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        assert!(state.todos.visible);

        // Esc hands focus back to the list but leaves the panel open.
        handle_key_event(key(KeyCode::Esc), &mut state);
        assert_eq!(state.focus_state.focus, Focus::Panes);

        // `t` now focuses the panel instead of closing it.
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        assert!(state.todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Todos);

        // A second `t` while focused closes it.
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        assert!(!state.todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Panes);
    }

    fn ctrl_code(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    fn todo_fixture() -> AppState {
        let mut state = state_with_three_panes();
        state.todos.set_items(vec![
            crate::todo::TodoItem {
                text: "a".into(),
                done: false,
            },
            crate::todo::TodoItem {
                text: "b".into(),
                done: false,
            },
        ]);
        state
    }

    #[test]
    fn tab_cycles_todo_lists_and_backtab_cycles_back() {
        let mut state = todo_fixture();
        state.todos.lists.push(crate::todo::TodoList {
            name: "Work".into(),
            named: true,
            items: todo_items(&["w"]),
        });
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        assert_eq!(state.todos.active, 0);

        handle_key_event(key(KeyCode::Tab), &mut state);
        assert_eq!(state.todos.active, 1);
        assert_eq!(state.todos.active_name(), "Work");

        handle_key_event(key(KeyCode::BackTab), &mut state);
        assert_eq!(state.todos.active, 0);
        assert_eq!(state.todos.active_name(), "default");

        // BackTab from the first list wraps to the last.
        handle_key_event(key(KeyCode::BackTab), &mut state);
        assert_eq!(state.todos.active, 1);
    }

    #[test]
    fn list_mode_c_opens_the_new_list_line_and_enter_creates_it() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        assert_eq!(state.focus_state.focus, Focus::Todos);

        handle_key_event(key(KeyCode::Char('l')), &mut state);
        assert!(state.todos.list_mode);
        handle_key_event(key(KeyCode::Char('c')), &mut state);
        assert!(!state.todos.list_mode, "the name line takes the mode");
        assert!(state.todos.adding_list.is_some());
        assert!(state.todos.adding.is_none());

        for c in "Work".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        handle_key_event(key(KeyCode::Enter), &mut state);

        assert!(state.todos.adding_list.is_none(), "the name line closed");
        assert_eq!(state.todos.active_name(), "Work");
        assert_eq!(
            state.todos.adding.as_deref(),
            Some(""),
            "a fresh add line waits for the new list's first task"
        );

        // `c` again while the name line is open types into the buffer
        // instead of restarting it.
        handle_key_event(key(KeyCode::Esc), &mut state);
        handle_key_event(key(KeyCode::Char('l')), &mut state);
        handle_key_event(key(KeyCode::Char('c')), &mut state);
        handle_key_event(key(KeyCode::Char('x')), &mut state);
        assert_eq!(
            state.todos.adding_list.as_ref().map(|i| i.text.as_str()),
            Some("x")
        );
    }

    #[test]
    fn list_mode_r_opens_the_rename_line_prefilled_and_enter_commits() {
        let mut state = todo_fixture();
        state.todos.lists.push(crate::todo::TodoList {
            name: "Work".into(),
            named: true,
            items: Vec::new(),
        });
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Tab), &mut state);
        assert_eq!(state.todos.active_name(), "Work");

        handle_key_event(key(KeyCode::Char('l')), &mut state);
        handle_key_event(key(KeyCode::Char('r')), &mut state);
        let input = state.todos.adding_list.as_ref().expect("the line opened");
        assert!(input.rename, "r opens the rename flavor");
        assert_eq!(input.text, "Work", "prefilled with the current name");
        assert_eq!(state.todos.adding_cursor, 4, "the cursor sits at the end");

        // Erase and type the new name.
        for _ in 0..4 {
            handle_key_event(key(KeyCode::Backspace), &mut state);
        }
        for c in "Life".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        handle_key_event(key(KeyCode::Enter), &mut state);

        assert!(state.todos.adding_list.is_none());
        assert_eq!(state.todos.active_name(), "Life");
        assert!(state.todos.adding.is_none(), "a rename opens no add line");
        assert_eq!(
            state.todos.lists[0].items.len(),
            2,
            "the default list's items are untouched"
        );
    }

    #[test]
    fn rename_persists_and_the_default_group_gains_its_header() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        state.todos.add("a".into());

        state.begin_todo_rename();
        for _ in 0..7 {
            state.todo_input_pop_char();
        }
        for c in "Life".chars() {
            state.todo_input_push_char(c);
        }
        state.commit_todo_add_list();

        let file = std::fs::read_to_string(tmp.path().join("todos.txt")).unwrap();
        assert_eq!(file, "# Life\n[ ] a\n");
        assert_eq!(state.todos.active_name(), "Life", "the view follows");
        assert_eq!(state.todos.active, 0, "the section kept its position");
    }

    #[test]
    fn rename_to_the_same_name_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("todos.txt"), "# Work\n[ ] w\n").unwrap();
        let mut state = AppState::new("%99".into());
        state.todos.attach(Some(tmp.path().to_path_buf()));
        let stamp_before = state.todos.file_stamp;

        state.begin_todo_rename();
        state.commit_todo_add_list();

        assert_eq!(state.todos.active_name(), "Work");
        assert_eq!(
            state.todos.file_stamp, stamp_before,
            "a no-op rename does not touch the file"
        );
    }

    #[test]
    fn list_mode_m_opens_the_move_picker_and_enter_confirms() {
        let mut state = todo_fixture();
        state.todos.lists.push(crate::todo::TodoList {
            name: "Work".into(),
            named: true,
            items: Vec::new(),
        });
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        assert_eq!(state.focus_state.focus, Focus::Todos);

        handle_key_event(key(KeyCode::Char('l')), &mut state);
        handle_key_event(key(KeyCode::Char('m')), &mut state);
        assert!(state.is_todo_move_popup_open());
        assert!(!state.todos.list_mode, "the picker takes the mode");

        // One target: Down is inert, Enter confirms the highlighted row.
        handle_key_event(key(KeyCode::Down), &mut state);
        handle_key_event(key(KeyCode::Enter), &mut state);

        assert!(matches!(state.popup, PopupState::None));
        assert_eq!(state.todos.active_name(), "default", "the view stays put");
        assert_eq!(
            state.todos.items().len(),
            1,
            "only the selected item moved out"
        );
        assert_eq!(state.todos.lists[1].items[0].text, "a");
    }

    #[test]
    fn esc_closes_the_move_picker_without_moving() {
        let mut state = todo_fixture();
        state.todos.lists.push(crate::todo::TodoList {
            name: "Work".into(),
            named: true,
            items: Vec::new(),
        });
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('l')), &mut state);
        handle_key_event(key(KeyCode::Char('m')), &mut state);
        handle_key_event(key(KeyCode::Esc), &mut state);

        assert!(matches!(state.popup, PopupState::None));
        assert_eq!(state.todos.items().len(), 2, "nothing moved");
    }

    #[test]
    fn tab_is_inert_with_a_single_list() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Tab), &mut state);
        handle_key_event(key(KeyCode::BackTab), &mut state);
        assert_eq!(state.todos.active, 0);
    }

    #[test]
    fn tab_does_not_reach_the_agent_list_or_the_spawn_modal() {
        // The spawn modal owns Tab for field movement; the todos panel
        // binding lives strictly under Todos focus with no modal open,
        // so both features can keep their key.
        let mut state = todo_fixture();
        state.todos.lists.push(crate::todo::TodoList {
            name: "Work".into(),
            named: true,
            items: todo_items(&["w"]),
        });
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Tab), &mut state);
        assert_eq!(state.todos.active, 1);
        assert!(!state.popup_mode, "no spawn modal opened");
    }

    #[test]
    fn l_enters_list_mode_and_esc_leaves_it() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        assert!(!state.todos.list_mode);

        handle_key_event(key(KeyCode::Char('l')), &mut state);
        assert!(state.todos.list_mode);

        // Re-entering while the mode is open is a no-op — like every
        // popup opener here, the opener key does not toggle.
        handle_key_event(key(KeyCode::Char('l')), &mut state);
        assert!(state.todos.list_mode);

        handle_key_event(key(KeyCode::Esc), &mut state);
        assert!(!state.todos.list_mode);
        assert_eq!(
            state.focus_state.focus,
            Focus::Todos,
            "Esc leaves the mode, not the panel"
        );
    }

    #[test]
    fn list_mode_swallows_the_panel_keys_it_replaces() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('l')), &mut state);

        // `x` deletes the selected item outside the mode; inside it the
        // key is unbound and swallowed.
        assert!(!handle_key_event(key(KeyCode::Char('x')), &mut state));
        assert_eq!(state.todos.items().len(), 2, "the item survived");
        assert!(state.todos.list_mode, "the swallow leaves the mode");

        // Same for `a` (new task) and `q` (quit).
        assert!(!handle_key_event(key(KeyCode::Char('a')), &mut state));
        assert!(state.todos.adding.is_none());
        assert!(!handle_key_event(key(KeyCode::Char('q')), &mut state));
        assert!(!state.quit_requested);
    }

    #[test]
    fn retired_r_m_keys_do_nothing_outside_the_mode() {
        // The cleanup retires the direct rename/move bindings: `R` and
        // `m` are unbound under Todos focus once list mode owns them.
        // (`l` is the mode's leader — its vim-right mirror of Right
        // stays under Panes focus.)
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        for code in [KeyCode::Char('R'), KeyCode::Char('m')] {
            assert!(
                !handle_key_event(key(code), &mut state),
                "{code:?} is unbound outside list mode"
            );
        }
        assert!(state.todos.adding_list.is_none());
        assert!(!state.is_todo_move_popup_open());
        assert!(!state.todos.list_mode);
    }

    #[test]
    fn list_mode_j_k_and_tab_cycle_lists() {
        let mut state = todo_fixture();
        state.todos.lists.push(crate::todo::TodoList {
            name: "Work".into(),
            named: true,
            items: todo_items(&["w"]),
        });
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('l')), &mut state);

        handle_key_event(key(KeyCode::Char('j')), &mut state);
        assert_eq!(state.todos.active_name(), "Work");
        handle_key_event(key(KeyCode::Char('j')), &mut state);
        assert_eq!(state.todos.active_name(), "default", "j wraps forward");
        handle_key_event(key(KeyCode::Char('k')), &mut state);
        assert_eq!(state.todos.active_name(), "Work", "k wraps backward");
        handle_key_event(key(KeyCode::Tab), &mut state);
        assert_eq!(state.todos.active_name(), "default");
        handle_key_event(key(KeyCode::BackTab), &mut state);
        assert_eq!(state.todos.active_name(), "Work");
    }

    #[test]
    fn list_mode_d_deletes_the_active_list_and_stays() {
        let mut state = todo_fixture();
        state.todos.lists.push(crate::todo::TodoList {
            name: "Work".into(),
            named: true,
            items: todo_items(&["w"]),
        });
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Tab), &mut state);
        assert_eq!(state.todos.active_name(), "Work");

        handle_key_event(key(KeyCode::Char('l')), &mut state);
        handle_key_event(key(KeyCode::Char('d')), &mut state);

        assert_eq!(state.todos.lists.len(), 1, "the section is gone");
        assert_eq!(state.todos.active_name(), "default", "the index clamps");
        assert!(
            state.todos.list_mode,
            "deleting does not hand off — the mode stays"
        );
        let message = state.chyron.current.as_ref().expect("the deletion shows");
        assert_eq!(message.label, "deleted list Work — u to undo");
    }

    #[test]
    fn list_mode_e_opens_the_editor_and_ends_the_mode() {
        // Test builds keep the lists in memory (no backing file), so
        // the launch refuses with a chyron — but the hand-off shape is
        // what matters: the mode ends on `e` either way.
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('l')), &mut state);
        handle_key_event(key(KeyCode::Char('e')), &mut state);

        assert!(!state.todos.list_mode, "the hand-off ends the mode");
        let message = state.chyron.current.as_ref().expect("the refusal shows");
        assert_eq!(message.label, "todo: no list file to open");
    }

    #[test]
    fn list_mode_m_stays_open_when_the_picker_refuses() {
        // A single list leaves nowhere to move: the picker refuses with
        // a chyron instead of opening, so the mode — the only keyboard
        // the user has — stays put.
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('l')), &mut state);
        handle_key_event(key(KeyCode::Char('m')), &mut state);

        assert!(!state.is_todo_move_popup_open());
        assert!(state.todos.list_mode, "a refusal is no hand-off");
        let message = state.chyron.current.as_ref().expect("the refusal shows");
        assert_eq!(message.label, "no other list to move to");
    }

    #[test]
    fn u_does_not_undo_while_list_mode_owns_the_keyboard() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('x')), &mut state);
        assert_eq!(state.todos.items().len(), 1, "the item was deleted");

        handle_key_event(key(KeyCode::Char('l')), &mut state);
        // The mode owns the keyboard: `u` is swallowed, not the undo arm.
        assert!(!handle_key_event(key(KeyCode::Char('u')), &mut state));
        assert_eq!(state.todos.items().len(), 1, "nothing was restored");

        handle_key_event(key(KeyCode::Esc), &mut state);
        assert!(handle_key_event(key(KeyCode::Char('u')), &mut state));
        assert_eq!(state.todos.items().len(), 2, "the undo works again");
    }

    #[test]
    fn l_under_panes_focus_stays_jump_into_pane() {
        // The leader lives strictly under Todos focus; the agent list
        // keeps its vim-right `l` (the mirror of Right).
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('l')), &mut state);
        assert_eq!(
            state.focus_state.focused_pane_id,
            Some("%1".into()),
            "the jump still happens"
        );
        assert!(!state.todos.list_mode);
    }

    #[test]
    fn todo_panel_owns_j_k_and_selection_stays_off_the_agent_list() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        assert_eq!(state.todos.selected, 0);

        handle_key_event(key(KeyCode::Char('j')), &mut state);
        assert_eq!(state.todos.selected, 1);
        assert_eq!(
            state.global.selected_pane_row, 0,
            "j must not move the agent selection while the panel owns focus"
        );

        handle_key_event(key(KeyCode::Char('k')), &mut state);
        assert_eq!(state.todos.selected, 0);
    }

    #[test]
    fn enter_edits_the_selected_todo() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(key(KeyCode::Enter), &mut state);

        assert_eq!(
            state.todos.editing.as_ref().unwrap().index,
            0,
            "Enter opens the selected task for editing, Google Tasks style"
        );
        assert!(!state.todos.items()[0].done);
    }

    #[test]
    fn f2_edits_the_selected_todo() {
        // The spreadsheet reflex: F2 puts the selected cell into edit
        // mode, exactly like `e` / Enter.
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(key(KeyCode::F(2)), &mut state);

        assert_eq!(
            state.todos.editing.as_ref().unwrap().index,
            0,
            "F2 opens the selected task for editing, Excel style"
        );
    }

    #[test]
    fn f2_on_an_empty_todo_list_is_inert() {
        // No items → nothing to edit; the add line must not open (only
        // Enter / `a` start a new task).
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(key(KeyCode::F(2)), &mut state);

        assert!(state.todos.editing.is_none());
        assert!(
            state.todos.adding.is_none(),
            "F2 must not open the add line"
        );
    }

    #[test]
    fn enter_on_an_empty_list_starts_a_new_task() {
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(key(KeyCode::Enter), &mut state);

        assert_eq!(
            state.todos.adding.as_deref(),
            Some(""),
            "nothing to edit, so Enter creates a task instead"
        );
    }

    #[test]
    fn y_with_nothing_selected_is_inert() {
        // No items → the yank returns before touching the clipboard and
        // no row highlight is fabricated. (A populated-list yank would
        // shell out to real tmux, so the success path is covered by the
        // `record_todo_yank` policy tests in state/todo.rs instead.)
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(key(KeyCode::Char('y')), &mut state);

        assert!(
            state.todos.yank_flash.is_none(),
            "no selection, no feedback"
        );
        assert!(!state.quit_requested);
        assert_eq!(state.todos.adding, None, "y must not open the add line");
    }

    #[test]
    fn project_todo_y_with_nothing_selected_is_inert() {
        // Same contract as the manual panel's `y`: with no project
        // checklist items there is nothing to copy, the clipboard is
        // never touched, and no row highlight is fabricated. (A
        // populated-list yank would shell out to real tmux, so the
        // success path is covered by the `record_project_todo_yank`
        // policy tests in state/project_todo.rs instead.)
        //
        // The section focuses only when it renders something; the
        // error row is the zero-item state that still renders, so it
        // carries the fixture into the focused panel.
        let mut state = state_with_three_panes();
        state.project_todos.path = Some(std::path::PathBuf::from("/repo/todo.txt"));
        state.project_todos.error = Some("read failed: boom".into());
        handle_key_event(key(KeyCode::Char('T')), &mut state);
        assert_eq!(state.focus_state.focus, Focus::ProjectTodos);

        handle_key_event(key(KeyCode::Char('y')), &mut state);

        assert!(
            state.project_todos.yank_flash.is_none(),
            "no selection, no feedback"
        );
        assert!(!state.quit_requested);
    }

    #[test]
    fn r_on_an_unrecognized_todo_flashes_not_a_resume_command() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(key(KeyCode::Char('r')), &mut state);

        let message = state.chyron.current.as_ref().expect("the refusal shows");
        assert_eq!(message.label, "not a resume command");
        assert!(state.todos.editing.is_none(), "r must not open the editor");
    }

    #[test]
    fn r_still_opens_the_repo_menu_under_panes_focus() {
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('r')), &mut state);
        assert!(state.is_repo_popup_open());
    }

    #[test]
    fn enter_while_editing_saves_and_starts_the_next_task() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Enter), &mut state); // edit item 0
        handle_key_event(key(KeyCode::Backspace), &mut state);
        handle_key_event(key(KeyCode::Char('z')), &mut state); // types into the buffer

        handle_key_event(key(KeyCode::Enter), &mut state);

        assert_eq!(state.todos.items()[0].text, "z", "the edit saved");
        assert!(state.todos.editing.is_none());
        assert_eq!(
            state.todos.adding.as_deref(),
            Some(""),
            "the newline lands on a fresh task"
        );
    }

    #[test]
    fn escape_while_editing_saves_instead_of_discarding() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Enter), &mut state); // edit item 0
        handle_key_event(key(KeyCode::Backspace), &mut state);
        handle_key_event(key(KeyCode::Char('z')), &mut state); // types into the buffer

        handle_key_event(key(KeyCode::Esc), &mut state);

        assert_eq!(
            state.todos.items()[0].text,
            "z",
            "Esc is vim's insert-mode exit: the edit stays"
        );
        assert!(state.todos.editing.is_none());
        assert!(state.todos.adding.is_none(), "no fresh line opens");
    }

    #[test]
    fn escape_on_the_add_line_saves_the_typed_text() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('a')), &mut state);
        handle_key_event(key(KeyCode::Char('h')), &mut state);
        handle_key_event(key(KeyCode::Char('i')), &mut state);

        handle_key_event(key(KeyCode::Esc), &mut state);

        assert!(state.todos.adding.is_none(), "insert mode closes");
        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "hi"],
            "the buffered text stays"
        );
    }

    #[test]
    fn arrows_navigate_the_add_line() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('a')), &mut state);
        for c in "hello".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        assert_eq!(state.todos.adding_cursor, 5);

        handle_key_event(key(KeyCode::Left), &mut state);
        handle_key_event(key(KeyCode::Left), &mut state);
        assert_eq!(state.todos.adding_cursor, 3);
        handle_key_event(key(KeyCode::Right), &mut state);
        assert_eq!(state.todos.adding_cursor, 4);

        // Home/End and their readline aliases.
        handle_key_event(key(KeyCode::Home), &mut state);
        assert_eq!(state.todos.adding_cursor, 0);
        handle_key_event(key(KeyCode::End), &mut state);
        assert_eq!(state.todos.adding_cursor, 5);
        handle_key_event(ctrl_key('a'), &mut state);
        assert_eq!(state.todos.adding_cursor, 0);
        handle_key_event(ctrl_key('e'), &mut state);
        assert_eq!(state.todos.adding_cursor, 5);
    }

    #[test]
    fn typing_lands_at_the_add_cursor_mid_line() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('a')), &mut state);
        for c in "hello".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        handle_key_event(key(KeyCode::Left), &mut state);
        handle_key_event(key(KeyCode::Left), &mut state);

        handle_key_event(key(KeyCode::Char('X')), &mut state);

        assert_eq!(
            state.todos.adding.as_deref(),
            Some("helXlo"),
            "the char inserts at the caret, not at the tail"
        );
    }

    #[test]
    fn delete_removes_the_char_under_the_add_cursor() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('a')), &mut state);
        for c in "hello".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }

        handle_key_event(key(KeyCode::Home), &mut state);
        handle_key_event(key(KeyCode::Delete), &mut state);

        assert_eq!(state.todos.adding.as_deref(), Some("ello"));
        assert_eq!(state.todos.adding_cursor, 0, "the caret stays put");
    }

    #[test]
    fn backspace_on_the_fresh_streak_line_edits_the_previous_task() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('a')), &mut state);
        handle_key_event(key(KeyCode::Char('h')), &mut state);
        handle_key_event(key(KeyCode::Char('i')), &mut state);
        handle_key_event(key(KeyCode::Enter), &mut state); // commits "hi", fresh line
        assert_eq!(state.todos.adding.as_deref(), Some(""));

        handle_key_event(key(KeyCode::Backspace), &mut state);

        let edit = state.todos.editing.as_ref().unwrap();
        assert_eq!(edit.index, 2, "the previous task reopened");
        assert_eq!(edit.input, "hi");
        assert_eq!(edit.cursor, 2, "the caret sits at the end of the text");
        assert!(
            state.todos.adding.is_none(),
            "insert mode continues on the previous task"
        );
    }

    #[test]
    fn backspacing_through_the_whole_draft_lands_on_the_previous_task() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('a')), &mut state);
        for ch in 'a'..'e' {
            handle_key_event(key(KeyCode::Char(ch)), &mut state);
        }
        // Four pops empty the draft; the next backspace returns the caret.
        for _ in 0..5 {
            handle_key_event(key(KeyCode::Backspace), &mut state);
        }

        assert!(state.todos.adding.is_none(), "the draft line closed");
        let edit = state.todos.editing.as_ref().unwrap();
        assert_eq!(edit.index, 1, "the caret returned to the previous task");
        assert_eq!(edit.input, "b");
        assert_eq!(edit.cursor, 1);
    }

    #[test]
    fn home_and_end_jump_the_edit_cursor_without_ctrl() {
        // Regression: the Home/End arms shared a `if ctrl` guard with
        // their Ctrl-a/e aliases, and the guard applies to the whole
        // or-pattern — plain Home/End matched nothing.
        let mut state = todo_fixture();
        state.todos.lists[0].items[0].text = "alpha beta".into();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Enter), &mut state);
        let cursor = |s: &AppState| s.todos.editing.as_ref().unwrap().cursor;

        handle_key_event(key(KeyCode::Home), &mut state);
        assert_eq!(cursor(&state), 0, "plain Home jumps to the start");

        handle_key_event(key(KeyCode::End), &mut state);
        assert_eq!(cursor(&state), 10, "plain End jumps to the end");
    }

    #[test]
    fn ctrl_arrows_move_the_edit_cursor_by_words() {
        let mut state = todo_fixture();
        state.todos.lists[0].items[0].text = "alpha beta gamma".into();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Enter), &mut state);
        let cursor = |s: &AppState| s.todos.editing.as_ref().unwrap().cursor;

        handle_key_event(ctrl_code(KeyCode::Left), &mut state);
        assert_eq!(cursor(&state), 11, "Ctrl-Left lands on 'gamma'");
        handle_key_event(ctrl_code(KeyCode::Left), &mut state);
        assert_eq!(cursor(&state), 6, "Ctrl-Left lands on 'beta'");
        handle_key_event(ctrl_code(KeyCode::Right), &mut state);
        assert_eq!(cursor(&state), 10, "Ctrl-Right stops after 'beta'");
        handle_key_event(ctrl_code(KeyCode::Right), &mut state);
        assert_eq!(cursor(&state), 16, "Ctrl-Right stops after 'gamma'");
        // Plain arrows still move one char.
        handle_key_event(key(KeyCode::Right), &mut state);
        assert_eq!(cursor(&state), 16);
    }

    #[test]
    fn space_toggles_the_selected_todo() {
        let mut state = todo_fixture();
        state.global.todo_hide_completed = false;
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(key(KeyCode::Char(' ')), &mut state);
        assert!(state.todos.items()[0].done);

        handle_key_event(key(KeyCode::Char(' ')), &mut state);
        assert!(!state.todos.items()[0].done);
    }

    #[test]
    fn ctrl_z_restores_a_deleted_todo_like_u() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('d')), &mut state);
        assert_eq!(state.todos.items().len(), 1);

        handle_key_event(ctrl_key('z'), &mut state);

        assert_eq!(state.todos.items().len(), 2, "Ctrl-z restores the delete");
    }

    #[test]
    fn x_deletes_the_selected_todo() {
        let mut state = state_with_three_panes();
        state.todos.set_items(vec![
            crate::todo::TodoItem {
                text: "a".into(),
                done: false,
            },
            crate::todo::TodoItem {
                text: "b".into(),
                done: false,
            },
        ]);
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(key(KeyCode::Char('x')), &mut state);
        assert_eq!(state.todos.items().len(), 1);
        assert_eq!(state.todos.items()[0].text, "b");
        assert_eq!(state.todos.selected, 0);
    }

    #[test]
    fn shift_d_clears_completed_todos() {
        let mut state = state_with_three_panes();
        state.todos.set_items(vec![
            crate::todo::TodoItem {
                text: "open".into(),
                done: false,
            },
            crate::todo::TodoItem {
                text: "done".into(),
                done: true,
            },
        ]);
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(key(KeyCode::Char('D')), &mut state);
        assert_eq!(state.todos.items().len(), 1);
        assert_eq!(state.todos.items()[0].text, "open");
    }

    #[test]
    fn e_edits_the_selected_todo() {
        let mut state = state_with_three_panes();
        state.todos.set_items(vec![crate::todo::TodoItem {
            text: "old".into(),
            done: false,
        }]);
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(key(KeyCode::Char('e')), &mut state);
        assert_eq!(state.todos.editing.as_ref().unwrap().input, "old");

        handle_key_event(ctrl_key('u'), &mut state);
        for c in "new".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        handle_key_event(key(KeyCode::Enter), &mut state);

        assert_eq!(state.todos.items()[0].text, "new");
        assert!(state.todos.editing.is_none());
        assert_eq!(state.focus_state.focus, Focus::Todos);
    }

    #[test]
    fn q_types_into_the_todo_add_line_without_quitting() {
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('a')), &mut state);
        handle_key_event(key(KeyCode::Char('q')), &mut state);

        assert!(!state.quit_requested, "q must edit the add line, not quit");
        assert_eq!(state.todos.adding.as_deref(), Some("q"));

        handle_key_event(key(KeyCode::Enter), &mut state);
        assert_eq!(state.todos.items().len(), 1);
        assert_eq!(state.todos.items()[0].text, "q");
    }

    #[test]
    fn escape_in_todo_panel_returns_focus_but_keeps_it_visible() {
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Esc), &mut state);

        assert!(state.todos.visible);
        assert_eq!(state.focus_state.focus, Focus::Panes);

        // The panel no longer owns navigation.
        handle_key_event(key(KeyCode::Char('j')), &mut state);
        assert_eq!(state.global.selected_pane_row, 1);
    }

    #[test]
    fn ctrl_arrow_keys_reorder_like_ctrl_j_and_ctrl_k() {
        let mut state = todo_fixture();
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(ctrl_code(KeyCode::Down), &mut state);
        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["b", "a"],
            "Ctrl-Down moves the task down"
        );

        handle_key_event(ctrl_code(KeyCode::Up), &mut state);
        assert_eq!(
            state
                .todos
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"],
            "Ctrl-Up moves it back"
        );
    }

    #[test]
    fn ctrl_j_and_ctrl_k_reorder_the_selected_todo() {
        let mut state = state_with_three_panes();
        state.todos.set_items(todo_items(&["a", "b", "c"]));
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        assert_eq!(state.todos.selected, 0);

        handle_key_event(ctrl_key('j'), &mut state);
        assert_eq!(todo_texts(&state), vec!["b", "a", "c"]);
        assert_eq!(state.todos.selected, 1, "selection follows the moved item");
        assert_eq!(
            state.global.selected_pane_row, 0,
            "the agent selection stays put"
        );

        handle_key_event(ctrl_key('k'), &mut state);
        assert_eq!(todo_texts(&state), vec!["a", "b", "c"]);
        assert_eq!(state.todos.selected, 0);
    }

    #[test]
    fn ctrl_k_at_the_top_of_the_open_block_is_a_no_op() {
        let mut state = state_with_three_panes();
        state.todos.set_items(todo_items(&["a", "b"]));
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(ctrl_key('k'), &mut state);

        assert_eq!(todo_texts(&state), vec!["a", "b"]);
        assert_eq!(state.todos.selected, 0);
        assert_eq!(
            state.focus_state.focus,
            Focus::Todos,
            "reorder must not walk out of the panel"
        );
    }

    #[test]
    fn ctrl_j_never_reorders_the_completed_block() {
        let mut state = state_with_three_panes();
        state.todos.set_items(vec![
            crate::todo::TodoItem {
                text: "a".into(),
                done: false,
            },
            crate::todo::TodoItem {
                text: "b".into(),
                done: true,
            },
            crate::todo::TodoItem {
                text: "c".into(),
                done: false,
            },
            crate::todo::TodoItem {
                text: "d".into(),
                done: true,
            },
        ]);
        state.global.todo_hide_completed = false;
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(ctrl_key('j'), &mut state);
        assert_eq!(todo_texts(&state), vec!["c", "b", "a", "d"]);
        assert_eq!(
            state.todos.selected, 2,
            "a moved to c's slot; the done block stayed put"
        );
        assert!(state.todos.items()[1].done && state.todos.items()[3].done);

        // a is now the last open item: the boundary no-ops instead of
        // pushing it into the done block.
        handle_key_event(ctrl_key('j'), &mut state);
        assert_eq!(todo_texts(&state), vec!["c", "b", "a", "d"]);
        assert_eq!(state.todos.selected, 2);
    }

    #[test]
    fn ctrl_j_with_an_empty_todo_list_is_a_no_op() {
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(ctrl_key('j'), &mut state);

        assert!(state.todos.items().is_empty());
        assert_eq!(state.focus_state.focus, Focus::Todos);
    }

    #[test]
    fn ctrl_j_while_the_add_line_is_open_does_not_reorder() {
        let mut state = state_with_three_panes();
        state.todos.set_items(todo_items(&["a", "b"]));
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('a')), &mut state);

        handle_key_event(ctrl_key('j'), &mut state);

        assert_eq!(todo_texts(&state), vec!["a", "b"], "items untouched");
        assert_eq!(
            state.todos.adding.as_deref(),
            Some(""),
            "the add line stays open and owns the keyboard"
        );
        assert_eq!(state.focus_state.focus, Focus::Todos);
    }

    // ─── u (undo delete / clear-completed) ───────────────────────────

    #[test]
    fn u_restores_a_deleted_todo() {
        let mut state = state_with_three_panes();
        state.todos.set_items(todo_items(&["a", "b", "c"]));
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('j')), &mut state); // select b
        handle_key_event(key(KeyCode::Char('x')), &mut state);

        assert_eq!(todo_texts(&state), vec!["a", "c"]);
        assert!(
            !state.todos.undo_stack.is_empty(),
            "the delete stashes the item"
        );
        assert!(
            state.chyron.current.is_none(),
            "no message — the list is the feedback"
        );

        handle_key_event(key(KeyCode::Char('u')), &mut state);

        assert_eq!(
            todo_texts(&state),
            vec!["a", "b", "c"],
            "the stash is restored in place"
        );
        assert!(state.todos.undo_stack.is_empty());
    }

    #[test]
    fn u_restores_cleared_completed_todos() {
        let mut state = state_with_three_panes();
        state.todos.set_items(vec![
            crate::todo::TodoItem {
                text: "a".into(),
                done: true,
            },
            crate::todo::TodoItem {
                text: "b".into(),
                done: false,
            },
        ]);
        handle_key_event(key(KeyCode::Char('t')), &mut state);

        handle_key_event(key(KeyCode::Char('D')), &mut state);
        assert_eq!(todo_texts(&state), vec!["b"]);

        handle_key_event(key(KeyCode::Char('u')), &mut state);
        assert_eq!(todo_texts(&state), vec!["a", "b"], "file order restored");
        assert!(state.todos.items()[0].done, "the done flag comes back too");
        assert!(state.todos.undo_stack.is_empty());
    }

    #[test]
    fn u_with_no_pending_undo_is_unbound() {
        let mut state = state_with_three_panes();
        handle_key_event(key(KeyCode::Char('u')), &mut state);
        assert_eq!(
            state.global.selected_pane_row, 0,
            "outside the window u changes nothing in the list"
        );

        // Same inside the focused panel.
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('u')), &mut state);
        assert!(state.todos.undo_stack.is_empty());
        assert_eq!(state.focus_state.focus, Focus::Todos, "u claims no focus");
    }

    #[test]
    fn u_while_the_add_line_is_open_types_into_the_buffer() {
        let mut state = state_with_three_panes();
        state.todos.set_items(todo_items(&["a", "b"]));
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('x')), &mut state); // stash pending
        assert!(!state.todos.undo_stack.is_empty());

        handle_key_event(key(KeyCode::Char('a')), &mut state); // open add line
        handle_key_event(key(KeyCode::Char('u')), &mut state);

        assert_eq!(
            state.todos.adding.as_deref(),
            Some("u"),
            "the add line owns the keyboard"
        );
        assert!(!state.todos.undo_stack.is_empty(), "undo did not fire");
        assert_eq!(todo_texts(&state), vec!["b"], "the item stays deleted");
    }

    #[test]
    fn u_while_editing_types_into_the_edit_buffer() {
        let mut state = state_with_three_panes();
        state.todos.set_items(todo_items(&["a", "b"]));
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('x')), &mut state); // stash pending
        handle_key_event(key(KeyCode::Char('e')), &mut state); // edit b

        handle_key_event(key(KeyCode::Char('u')), &mut state);

        assert_eq!(
            state.todos.editing.as_ref().unwrap().input,
            "bu",
            "the edit buffer owns the keyboard"
        );
        assert!(!state.todos.undo_stack.is_empty(), "undo did not fire");
    }

    #[test]
    fn u_from_panes_focus_undoes_a_pending_delete() {
        let mut state = state_with_three_panes();
        state.todos.set_items(todo_items(&["a", "b"]));
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('x')), &mut state);
        assert_eq!(todo_texts(&state), vec!["b"]);

        handle_key_event(key(KeyCode::Esc), &mut state); // back to the list
        assert_eq!(state.focus_state.focus, Focus::Panes);

        handle_key_event(key(KeyCode::Char('u')), &mut state);
        assert_eq!(
            todo_texts(&state),
            vec!["a", "b"],
            "the banner's u works from the agent list too"
        );
        assert!(state.todos.undo_stack.is_empty());
    }

    #[test]
    fn ctrl_u_does_not_fire_undo() {
        let mut state = state_with_three_panes();
        state.todos.set_items(todo_items(&["a", "b"]));
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('x')), &mut state);
        assert!(!state.todos.undo_stack.is_empty());

        handle_key_event(ctrl_key('u'), &mut state);

        assert_eq!(
            todo_texts(&state),
            vec!["b"],
            "only the plain u is the undo key"
        );
        assert!(!state.todos.undo_stack.is_empty());
    }

    #[test]
    fn u_types_into_the_search_query_not_undo() {
        let mut state = state_with_three_panes();
        state.todos.set_items(todo_items(&["a", "b"]));
        handle_key_event(key(KeyCode::Char('t')), &mut state);
        handle_key_event(key(KeyCode::Char('x')), &mut state);
        assert!(!state.todos.undo_stack.is_empty());

        handle_key_event(key(KeyCode::Esc), &mut state);
        handle_key_event(key(KeyCode::Char('/')), &mut state);
        handle_key_event(key(KeyCode::Char('u')), &mut state);

        assert_eq!(state.search.query, "u", "the search line owns u");
        assert!(!state.todos.undo_stack.is_empty(), "undo did not fire");
    }

    // ─── f (flag) ────────────────────────────────────────────────────

    fn test_pane(id: &str) -> PaneInfo {
        PaneInfo {
            pane_id: id.into(),
            pane_active: false,
            status: PaneStatus::Idle,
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

    fn state_with_one_pane() -> AppState {
        let mut state = state_with_three_panes();
        state.repo_groups = vec![RepoGroup {
            name: "repo".into(),
            has_focus: false,
            panes: vec![(test_pane("%1"), PaneGitInfo::default())],
        }];
        state
    }

    #[test]
    fn f_toggles_flag_on_the_selected_agent_pane() {
        let _guard = test_mock::install();
        let mut state = state_with_one_pane();

        handle_key_event(key(KeyCode::Char('f')), &mut state);
        assert!(state.pane_by_id("%1").unwrap().flagged);
        assert_eq!(test_mock::get("%1", PANE_FLAGGED).as_deref(), Some("1"));

        handle_key_event(key(KeyCode::Char('f')), &mut state);
        assert!(!state.pane_by_id("%1").unwrap().flagged);
        assert_eq!(test_mock::get("%1", PANE_FLAGGED).as_deref(), Some("0"));
    }

    #[test]
    fn f_does_not_fire_under_todos_focus() {
        let _guard = test_mock::install();
        let mut state = state_with_one_pane();
        state.focus_state.focus = Focus::Todos;

        handle_key_event(key(KeyCode::Char('f')), &mut state);
        assert!(!state.pane_by_id("%1").unwrap().flagged);
        assert_eq!(test_mock::get("%1", PANE_FLAGGED).as_deref(), Some(""));
    }

    #[test]
    fn f_without_a_row_selection_is_a_no_op() {
        let _guard = test_mock::install();
        let mut state = AppState::new("%99".into());
        state.focus_state.focus = Focus::Panes;
        // No rendered rows: the cursor points at nothing. Must not panic
        // and must not write an option.
        handle_key_event(key(KeyCode::Char('f')), &mut state);
        assert_eq!(test_mock::get("%1", PANE_FLAGGED).as_deref(), Some(""));
    }

    // ─── / (search) ─────────────────────────────────────────────────

    fn search_pane(id: &str, agent: AgentType, tmux_session: &str, session_name: &str) -> PaneInfo {
        PaneInfo {
            agent,
            tmux_session: tmux_session.into(),
            session_name: session_name.into(),
            ..test_pane(id)
        }
    }

    fn state_with_search_groups() -> AppState {
        let mut state = AppState::new("%99".into());
        state.repo_groups = vec![
            RepoGroup {
                name: "backend".into(),
                has_focus: false,
                panes: vec![
                    (
                        search_pane("%1", AgentType::Claude, "work", "claude-api"),
                        PaneGitInfo::default(),
                    ),
                    (
                        search_pane("%2", AgentType::Codex, "work", "codex"),
                        PaneGitInfo::default(),
                    ),
                ],
            },
            RepoGroup {
                name: "frontend".into(),
                has_focus: false,
                panes: vec![(
                    search_pane("%3", AgentType::Claude, "web", "ui"),
                    PaneGitInfo::default(),
                )],
            },
        ];
        state.rebuild_row_targets();
        state
    }

    fn target_ids(state: &AppState) -> Vec<String> {
        state
            .layout
            .pane_row_targets
            .iter()
            .map(|t| t.pane_id.clone())
            .collect()
    }

    #[test]
    fn slash_opens_search_and_typing_filters_case_insensitively() {
        let mut state = state_with_search_groups();
        handle_key_event(key(KeyCode::Char('/')), &mut state);
        assert!(state.search.is_active());

        for c in "CODEX".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        assert_eq!(state.search.query, "CODEX");
        assert_eq!(target_ids(&state), vec!["%2".to_string()]);
    }

    #[test]
    fn q_types_into_search_without_requesting_quit() {
        let mut state = state_with_search_groups();
        handle_key_event(key(KeyCode::Char('/')), &mut state);
        handle_key_event(key(KeyCode::Char('q')), &mut state);
        assert!(!state.quit_requested, "q must edit the query, not quit");
        assert_eq!(state.search.query, "q");
    }

    #[test]
    fn enter_keeps_query_and_esc_clears_it() {
        let mut state = state_with_search_groups();
        handle_key_event(key(KeyCode::Char('/')), &mut state);
        for c in "codex".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        assert_eq!(target_ids(&state), vec!["%2".to_string()]);

        handle_key_event(key(KeyCode::Enter), &mut state);
        assert!(!state.search.is_active());
        assert_eq!(state.search.query, "codex");
        assert_eq!(target_ids(&state), vec!["%2".to_string()]);

        handle_key_event(key(KeyCode::Esc), &mut state);
        assert!(!state.search.is_active());
        assert_eq!(state.search.query, "");
        assert_eq!(target_ids(&state), vec!["%1", "%2", "%3"]);
    }

    #[test]
    fn ctrl_u_clears_query_but_keeps_input_open() {
        let mut state = state_with_search_groups();
        handle_key_event(key(KeyCode::Char('/')), &mut state);
        for c in "codex".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        handle_key_event(ctrl_key('u'), &mut state);
        assert!(state.search.is_active());
        assert_eq!(state.search.query, "");
        assert_eq!(target_ids(&state), vec!["%1", "%2", "%3"]);
    }

    #[test]
    fn backspace_edits_the_query() {
        let mut state = state_with_search_groups();
        handle_key_event(key(KeyCode::Char('/')), &mut state);
        for c in "codexx".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        assert!(target_ids(&state).is_empty());
        handle_key_event(key(KeyCode::Backspace), &mut state);
        assert_eq!(state.search.query, "codex");
        assert_eq!(target_ids(&state), vec!["%2".to_string()]);
    }

    #[test]
    fn ctrl_w_deletes_the_word_before_the_cursor() {
        let mut state = state_with_search_groups();
        handle_key_event(key(KeyCode::Char('/')), &mut state);
        for c in "backend codex".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        assert_eq!(state.search.query, "backend codex");

        handle_key_event(ctrl_key('w'), &mut state);
        assert_eq!(state.search.query, "backend ");
        assert_eq!(target_ids(&state), vec!["%1", "%2"]);

        handle_key_event(ctrl_key('w'), &mut state);
        assert_eq!(state.search.query, "");
        assert_eq!(target_ids(&state), vec!["%1", "%2", "%3"]);
    }

    #[test]
    fn up_down_navigate_results_without_leaving_search() {
        let mut state = state_with_search_groups();
        handle_key_event(key(KeyCode::Char('/')), &mut state);
        for c in "work".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        assert_eq!(target_ids(&state), vec!["%1", "%2"]);
        handle_key_event(key(KeyCode::Down), &mut state);
        assert_eq!(state.global.selected_pane_row, 1);
        assert!(state.search.is_active());
        handle_key_event(key(KeyCode::Up), &mut state);
        assert_eq!(state.global.selected_pane_row, 0);
        assert_eq!(state.search.query, "work");

        // The same navigation works through the Ctrl-n / Ctrl-p pair.
        handle_key_event(ctrl_key('n'), &mut state);
        assert_eq!(state.global.selected_pane_row, 1);
        handle_key_event(ctrl_key('p'), &mut state);
        assert_eq!(state.global.selected_pane_row, 0);
        assert!(state.search.is_active());
        assert_eq!(state.search.query, "work");
    }

    #[test]
    fn search_preserves_selection_when_the_pane_still_matches() {
        let mut state = state_with_search_groups();
        state.global.selected_pane_row = 1; // %2, the codex pane
        handle_key_event(key(KeyCode::Char('/')), &mut state);
        for c in "codex".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        assert_eq!(target_ids(&state), vec!["%2".to_string()]);
        assert_eq!(state.global.selected_pane_row, 0);
        assert_eq!(state.selected_pane().unwrap().pane_id, "%2");
    }

    #[test]
    fn search_selects_first_match_when_the_selection_falls_out() {
        let mut state = state_with_search_groups();
        state.global.selected_pane_row = 0; // %1, the claude pane
        handle_key_event(key(KeyCode::Char('/')), &mut state);
        for c in "codex".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        assert_eq!(target_ids(&state), vec!["%2".to_string()]);
        assert_eq!(state.global.selected_pane_row, 0);
        assert_eq!(state.selected_pane().unwrap().pane_id, "%2");
    }

    #[test]
    fn jumping_to_a_pane_clears_the_search() {
        let mut state = state_with_search_groups();
        handle_key_event(key(KeyCode::Char('/')), &mut state);
        for c in "codex".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        assert_eq!(target_ids(&state), vec!["%2".to_string()]);

        // First Enter closes the input but keeps the query applied.
        handle_key_event(key(KeyCode::Enter), &mut state);
        assert!(!state.search.is_active());
        assert_eq!(state.search.query, "codex");

        // Second Enter jumps to the selected pane and ends the search.
        handle_key_event(key(KeyCode::Enter), &mut state);
        assert_eq!(state.search.query, "");
        assert!(!state.search.is_active());
        assert_eq!(target_ids(&state), vec!["%1", "%2", "%3"]);
    }

    #[test]
    fn group_name_match_keeps_all_rows_in_that_group() {
        let mut state = state_with_search_groups();
        handle_key_event(key(KeyCode::Char('/')), &mut state);
        for c in "backend".chars() {
            handle_key_event(key(KeyCode::Char(c)), &mut state);
        }
        assert_eq!(target_ids(&state), vec!["%1", "%2"]);
    }
}
