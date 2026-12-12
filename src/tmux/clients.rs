//! tmux client enumeration: the `list-clients` snapshot behind the
//! sidebar's connection management (the header's mobile-client warning
//! and the menu's Connections section).
//!
//! tmux exposes no "mobile" flag, so the classification reuses the
//! repo's existing phone heuristic: a client narrower than
//! `@sidebar_popup_max_width` is the same width test the popup-vs-split
//! and auto-hide decisions already apply (`should_use_popup_for_client`,
//! `should_hide_for_narrow_client`). A zero width (control-mode clients
//! without a terminal, unparseable values) never classifies as mobile,
//! and a zero configured threshold disables the classification entirely
//! — same semantics as the popup threshold itself.

use super::commands::run_tmux;
use super::types::ClientInfo;

// Field indices in `tmux list-clients -F` output. Keep in lock-step with
// the `client_format()` field list.
mod client_line_field {
    pub const TTY: usize = 0;
    pub const WIDTH: usize = 1;
    pub const HEIGHT: usize = 2;
    pub const SESSION: usize = 3;
    pub const TERMNAME: usize = 4;
    pub const CONTROL_MODE: usize = 5;
    /// Minimum number of fields a valid `client_format()` line must contain.
    pub const MIN_FIELDS: usize = 6;
}

/// Build the tmux `list-clients -F` format used by
/// [`fetch_client_listing`]. Every field is quoted with `#{q:...}` so
/// embedded pipes in session names survive the split.
fn client_format() -> String {
    [
        q("client_tty"),
        q("client_width"),
        q("client_height"),
        q("client_session"),
        q("client_termname"),
        q("client_control_mode"),
    ]
    .join("|")
}

fn q(field: &str) -> String {
    format!("#{{q:{field}}}")
}

/// The raw `list-clients` listing, unparsed. Same contract as
/// [`super::query::fetch_pane_listing`]: `None` when the spawn failed —
/// a failed call is not evidence that no clients are attached, and the
/// caller keeps its last-known-good listing.
pub(crate) fn fetch_client_listing() -> Option<String> {
    let format = client_format();
    run_tmux(&["list-clients", "-F", &format])
}

/// Parse raw `list-clients` output into client records. Malformed lines
/// (too few fields) are skipped; unparseable numbers degrade to 0, which
/// never classifies as mobile.
pub(crate) fn parse_client_listing(raw: &str) -> Vec<ClientInfo> {
    raw.lines()
        .filter_map(|line| {
            let parts = super::query::split_tmux_fields(line, '|');
            if parts.len() < client_line_field::MIN_FIELDS {
                return None;
            }
            Some(ClientInfo {
                tty: parts[client_line_field::TTY].to_string(),
                width: parts[client_line_field::WIDTH].trim().parse().unwrap_or(0),
                height: parts[client_line_field::HEIGHT].trim().parse().unwrap_or(0),
                session: parts[client_line_field::SESSION].to_string(),
                termname: parts[client_line_field::TERMNAME].to_string(),
                control_mode: parts[client_line_field::CONTROL_MODE].trim() == "1",
            })
        })
        .collect()
}

/// Whether a client counts as a mobile (phone-style) client: attached
/// with a terminal narrower than the popup threshold. Control-mode
/// clients (automations, no human viewport) never count, and neither do
/// zero-width clients — a client tmux could not measure is not evidence
/// of a phone. A zero threshold disables the classification, mirroring
/// `@sidebar_popup_max_width 0` disabling popup mode.
pub(crate) fn is_mobile_client(client: &ClientInfo, popup_max_width: u32) -> bool {
    popup_max_width > 0
        && !client.control_mode
        && client.width > 0
        && client.width < popup_max_width
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(width: u32, control: bool) -> ClientInfo {
        ClientInfo {
            tty: "/dev/pts/1".into(),
            width,
            height: 40,
            session: "work".into(),
            termname: "xterm-256color".into(),
            control_mode: control,
        }
    }

    #[test]
    fn parses_a_full_listing() {
        let raw = "/dev/pts/35|60|20|t1|xterm-256color|0\n/dev/pts/1|318|89|WE-1913|foot-extra|0\n";
        let clients = parse_client_listing(raw);
        assert_eq!(clients.len(), 2);
        assert_eq!(clients[0].tty, "/dev/pts/35");
        assert_eq!(clients[0].width, 60);
        assert_eq!(clients[0].height, 20);
        assert_eq!(clients[0].session, "t1");
        assert!(!clients[0].control_mode);
        assert_eq!(clients[1].width, 318);
        assert_eq!(clients[1].termname, "foot-extra");
    }

    #[test]
    fn keeps_escaped_pipes_in_session_names() {
        // tmux `#{q:...}` escaping doubles the delimiter's backslash
        // form; `split_tmux_fields` resolves it, so a session name
        // carrying a pipe stays one field.
        let raw = "/dev/pts/1|60|20|odd\\|name|xterm|0\n";
        let clients = parse_client_listing(raw);
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].session, "odd|name");
    }

    #[test]
    fn skips_malformed_and_unmeasured_lines() {
        let raw = "/dev/pts/1|60|20|t1|xterm|0\nshort|line\n/dev/pts/2|x|y|||0\n";
        let clients = parse_client_listing(raw);
        assert_eq!(clients.len(), 2);
        // Unparseable width degrades to 0 — never mobile (see below).
        assert_eq!(clients[1].width, 0);
        assert!(clients[1].session.is_empty());
    }

    #[test]
    fn empty_listing_parses_empty() {
        assert!(parse_client_listing("").is_empty());
    }

    #[test]
    fn narrow_clients_are_mobile() {
        assert!(is_mobile_client(&client(60, false), 100));
        assert!(is_mobile_client(&client(99, false), 100));
    }

    #[test]
    fn wide_and_threshold_clients_are_not_mobile() {
        assert!(!is_mobile_client(&client(100, false), 100));
        assert!(!is_mobile_client(&client(318, false), 100));
    }

    #[test]
    fn zero_width_and_control_clients_are_not_mobile() {
        // A client tmux could not measure (control mode, query race) is
        // not evidence of a phone.
        assert!(!is_mobile_client(&client(0, false), 100));
        assert!(!is_mobile_client(&client(60, true), 100));
    }

    #[test]
    fn zero_threshold_disables_classification() {
        assert!(!is_mobile_client(&client(60, false), 0));
    }
}
