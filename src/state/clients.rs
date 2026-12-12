//! Client-connection state: the attached-client listing, the mobile
//! (phone-width) classification it feeds, and the detach actions.
//!
//! The listing arrives with every session snapshot (the snapshot worker
//! runs one `list-clients` per tick); a failed fetch keeps the
//! last-known-good listing. The mobile threshold is the shared
//! `@sidebar_popup_max_width` option, so the classification can never
//! disagree with the popup-vs-split and auto-hide decisions.

use crate::tmux;

use super::{AppState, PopupState};

impl AppState {
    // ─── Listing ─────────────────────────────────────────────────────

    /// Apply one tick's raw `list-clients` listing. `None` means the
    /// fetch failed: hold the last-known-good listing (a failed call is
    /// not evidence that no clients are attached) and retry next tick —
    /// the same contract `apply_session_refresh` gives `list-panes`.
    pub fn apply_client_listing(&mut self, raw: Option<&str>) {
        let Some(raw) = raw else { return };
        self.clients = tmux::parse_client_listing(raw);
    }

    /// The attached clients that count as mobile under the current
    /// threshold (see [`tmux::is_mobile_client`]).
    pub fn mobile_clients(&self) -> Vec<&tmux::ClientInfo> {
        self.clients
            .iter()
            .filter(|client| tmux::is_mobile_client(client, self.global.popup_max_width))
            .collect()
    }

    /// Whether the header warning glyph shows: a mobile client is
    /// attached and this sidebar is not itself the popup on a phone. In
    /// popup mode the sidebar's own client is the narrow one, so the
    /// warning would be self-referential — and its one-click detach
    /// would disconnect the user's own popup.
    pub fn shows_client_warning(&self) -> bool {
        !self.popup_mode && !self.mobile_clients().is_empty()
    }

    /// The warning glyph's click column: the left column of the warning
    /// pair (glyph + trailing space), or `None` while the glyph does not
    /// show. The routing treats the whole pair as the hit zone — clicks
    /// from this column up to (not including) the menu button open the
    /// detach confirmation dialog. Mirrors
    /// [`FrameLayout::menu_button_col`](super::FrameLayout::menu_button_col)
    /// — both are stamped per frame by the renderer.
    pub fn warning_button_col(&self) -> Option<u16> {
        if self.shows_client_warning() {
            self.layout
                .menu_button_col
                .map(|menu_button_col| menu_button_col.saturating_sub(2))
        } else {
            None
        }
    }

    // ─── Detach actions ──────────────────────────────────────────────

    /// The Connections section's detach action at a screen point: `None`
    /// when no target covers the point; `Some(None)` for the section's
    /// detach-all-mobile row; `Some(Some(tty))` for one client's row.
    /// Matched before the repo rows so a click on a `[detach]` label
    /// never selects a repo.
    pub fn connection_action_at(&self, row: u16, col: u16) -> Option<Option<String>> {
        self.layout
            .connection_targets
            .iter()
            .find(|target| target.contains(row, col))
            .map(|target| target.tty.clone())
    }

    /// Detach every mobile client — the Connections section's
    /// detach-all-mobile row. Same contract as the confirm dialog's
    /// confirm action, but asked of the live listing instead of a pin:
    /// the section row is labeled and lives inside the menu the user
    /// opened to manage clients, so it stays one click.
    pub fn detach_mobile_clients(&mut self) {
        let ttys: Vec<String> = self
            .mobile_clients()
            .iter()
            .map(|client| client.tty.clone())
            .collect();
        self.detach_clients(ttys);
    }

    /// The header warning's click action: open the detach confirmation
    /// dialog instead of detaching outright. The glyph alone does not
    /// say what a click would do — a stray tap used to drop every
    /// mobile client with no question asked. The dialog pins the mobile
    /// clients the question is about; the detach itself only runs on
    /// confirm (see [`Self::confirm_client_detach`]).
    pub fn open_client_detach_confirm(&mut self) {
        let ttys: Vec<String> = self
            .mobile_clients()
            .iter()
            .map(|client| client.tty.clone())
            .collect();
        if ttys.is_empty() {
            // Stale frame (the glyph is gone): nothing to ask about.
            return;
        }
        // The dialog claims the keyboard; close a live `/` input line
        // under it first (audit 2026-11-25 M-inp-2), same contract as
        // the other modal openers.
        self.finish_search();
        self.popup = PopupState::ClientDetachConfirm { ttys, area: None };
    }

    pub fn is_client_detach_confirm_open(&self) -> bool {
        matches!(self.popup, PopupState::ClientDetachConfirm { .. })
    }

    pub fn client_detach_confirm_popup_area(&self) -> Option<ratatui::layout::Rect> {
        match &self.popup {
            PopupState::ClientDetachConfirm { area, .. } => *area,
            _ => None,
        }
    }

    pub fn close_client_detach_confirm(&mut self) {
        if self.is_client_detach_confirm_open() {
            self.popup = PopupState::None;
        }
    }

    /// The confirm dialog's confirm action: detach exactly the clients
    /// the question was about, then close. The ttys were pinned when
    /// the dialog opened — a client that joined or left while it sat
    /// open never changes what the user confirmed.
    pub fn confirm_client_detach(&mut self) {
        let PopupState::ClientDetachConfirm { ttys, .. } = &self.popup else {
            return;
        };
        let ttys = ttys.clone();
        self.popup = PopupState::None;
        self.detach_clients(ttys);
    }

    /// Detach the given clients by tty, drop the successful ones from
    /// the local listing so the warning clears on the next frame rather
    /// than one snapshot later, and report the outcome in the flash
    /// banner.
    fn detach_clients(&mut self, ttys: Vec<String>) {
        if ttys.is_empty() {
            // Stale frame (the glyph is gone): nothing to do.
            return;
        }
        let mut failed: Option<String> = None;
        let mut detached = 0usize;
        for tty in &ttys {
            match tmux::run_tmux_capture(&["detach-client", "-t", tty]) {
                Ok(_) => {
                    self.clients.retain(|client| client.tty != *tty);
                    detached += 1;
                }
                Err(err) if failed.is_none() => failed = Some(err),
                Err(_) => {}
            }
        }
        match failed {
            None => self.set_flash(format!(
                "Detached {} mobile client{}",
                detached,
                if detached == 1 { "" } else { "s" }
            )),
            Some(err) if detached == 0 => {
                self.set_flash_error(format!("Failed to detach mobile clients: {err}"));
            }
            Some(err) => self.set_flash_error(format!(
                "Detached {detached} of {} mobile clients; last failure: {err}",
                ttys.len()
            )),
        }
    }

    /// Detach one client by tty — the Connections section's per-row
    /// action. Same local-removal and flash contract as
    /// [`Self::detach_mobile_clients`].
    pub fn detach_client(&mut self, tty: &str) {
        match tmux::run_tmux_capture(&["detach-client", "-t", tty]) {
            Ok(_) => {
                self.clients.retain(|client| client.tty != tty);
                self.set_flash(format!("Detached client {tty}"));
            }
            Err(err) => self.set_flash_error(format!("Failed to detach {tty}: {err}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmux::test_fail_tmux;

    fn state_with_clients(clients: &[(&str, u32)]) -> AppState {
        let mut state = AppState::new("%0".to_string());
        state.clients = clients
            .iter()
            .map(|(tty, width)| tmux::ClientInfo {
                tty: tty.to_string(),
                width: *width,
                height: 40,
                session: "work".to_string(),
                termname: "xterm-256color".to_string(),
                control_mode: false,
            })
            .collect();
        state
    }

    #[test]
    fn failed_listing_keeps_the_last_known_good() {
        let mut state = state_with_clients(&[("/dev/pts/1", 318)]);
        state.apply_client_listing(None);
        assert_eq!(state.clients.len(), 1);
        state.apply_client_listing(Some("/dev/pts/2|60|20|work|xterm|0\n"));
        assert_eq!(state.clients.len(), 1);
        assert_eq!(state.clients[0].tty, "/dev/pts/2");
    }

    #[test]
    fn mobile_classification_follows_the_threshold() {
        let mut state = state_with_clients(&[("/dev/pts/1", 318), ("/dev/pts/2", 60)]);
        let ttys: Vec<&str> = state
            .mobile_clients()
            .iter()
            .map(|c| c.tty.as_str())
            .collect();
        assert_eq!(ttys, vec!["/dev/pts/2"]);
        // A zero threshold disables the classification (popup-mode off).
        state.global.popup_max_width = 0;
        assert!(state.mobile_clients().is_empty());
        assert!(!state.shows_client_warning());
    }

    #[test]
    fn popup_mode_never_shows_the_warning() {
        // The popup sidebar's own client is the narrow one; warning on
        // itself would be noise, and detaching would drop the popup.
        let mut state = state_with_clients(&[("/dev/pts/1", 60)]);
        assert!(state.shows_client_warning());
        state.popup_mode = true;
        assert!(!state.shows_client_warning());
        assert_eq!(state.mobile_clients().len(), 1);
    }

    #[test]
    fn warning_column_sits_left_of_the_menu_button() {
        let mut state = state_with_clients(&[("/dev/pts/1", 60)]);
        state.layout.menu_button_col = Some(20);
        // The warning pair is two columns wide (glyph + space), so its
        // hit zone starts two columns left of the button.
        assert_eq!(state.warning_button_col(), Some(18));
        // No mobile clients: no glyph, no column.
        let mut state = state_with_clients(&[("/dev/pts/1", 318)]);
        state.layout.menu_button_col = Some(20);
        assert_eq!(state.warning_button_col(), None);
    }

    #[test]
    fn detach_without_mobile_clients_is_a_no_op() {
        let mut state = state_with_clients(&[("/dev/pts/1", 318)]);
        state.detach_mobile_clients();
        assert!(state.flash.is_none());
        assert_eq!(state.clients.len(), 1);
    }

    #[test]
    fn the_warning_click_opens_a_confirm_pinned_to_the_mobile_clients() {
        let mut state = state_with_clients(&[("/dev/pts/1", 318), ("/dev/pts/2", 60)]);
        state.open_client_detach_confirm();
        match &state.popup {
            PopupState::ClientDetachConfirm { ttys, .. } => {
                // Only the mobile clients are pinned — the wide one is
                // not what the warning is about.
                assert_eq!(ttys, &vec!["/dev/pts/2".to_string()]);
            }
            _ => panic!("expected the detach confirm dialog"),
        }
        // Nothing detaches until confirmed.
        assert!(state.flash.is_none());
        assert_eq!(state.clients.len(), 2);
    }

    #[test]
    fn opening_the_confirm_without_mobile_clients_is_a_no_op() {
        // Stale frame (the glyph is gone): no dialog, nothing asked.
        let mut state = state_with_clients(&[("/dev/pts/1", 318)]);
        state.open_client_detach_confirm();
        assert!(!state.is_client_detach_confirm_open());
    }

    #[test]
    fn confirming_detaches_the_pinned_clients_and_closes() {
        // Under `cargo test` the tmux IPC gate is closed, so every
        // detach fails — the error path is what a unit test can pin.
        let _fail = test_fail_tmux::install();
        let mut state = state_with_clients(&[("/dev/pts/1", 60)]);
        state.open_client_detach_confirm();
        state.confirm_client_detach();
        assert!(!state.is_client_detach_confirm_open());
        let flash = state.flash.as_ref().expect("error flash");
        assert!(flash.text.starts_with("Failed to detach mobile clients"));
        // A failed detach keeps the client listed: the next snapshot is
        // the truth, not the failed call.
        assert_eq!(state.clients.len(), 1);
    }

    #[test]
    fn confirming_detaches_exactly_the_pinned_clients() {
        // The ttys were pinned at open: a client that left (or joined)
        // while the dialog sat open never changes what gets detached.
        let _fail = test_fail_tmux::install();
        let mut state = state_with_clients(&[("/dev/pts/1", 60)]);
        state.open_client_detach_confirm();
        state.clients.clear();
        state.confirm_client_detach();
        assert!(!state.is_client_detach_confirm_open());
        assert!(state.flash.is_some(), "the pinned detach still ran");
    }

    #[test]
    fn detach_reports_failures_in_the_flash_banner() {
        // Under `cargo test` the tmux IPC gate is closed, so every
        // detach fails — the error path is what a unit test can pin.
        let _fail = test_fail_tmux::install();
        let mut state = state_with_clients(&[("/dev/pts/1", 60)]);
        state.detach_mobile_clients();
        let flash = state.flash.as_ref().expect("error flash");
        assert!(flash.text.starts_with("Failed to detach mobile clients"));
        // A failed detach keeps the client listed: the next snapshot is
        // the truth, not the failed call.
        assert_eq!(state.clients.len(), 1);
    }

    #[test]
    fn single_detach_reports_failures_too() {
        let _fail = test_fail_tmux::install();
        let mut state = state_with_clients(&[("/dev/pts/1", 60)]);
        state.detach_client("/dev/pts/1");
        let flash = state.flash.as_ref().expect("error flash");
        assert!(flash.text.starts_with("Failed to detach /dev/pts/1"));
        assert_eq!(state.clients.len(), 1);
    }
}
