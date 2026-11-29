use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::time::Duration;

use crate::subprocess;
use crate::time::now_epoch_secs;
use crate::tmux;

pub(crate) const DESKTOP_NOTIFICATION_COOLDOWN_SECS: u64 = 120;
const DESKTOP_NOTIFICATION_TIMEOUT: Duration = Duration::from_secs(3);
const DESKTOP_NOTIFICATION_PROBE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesktopNotificationKind {
    TaskCompleted,
    TaskFailed,
    PermissionRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesktopNotificationEvent {
    Stop,
    Notification,
    TaskCompleted,
    StopFailure,
    PermissionDenied,
}

impl DesktopNotificationEvent {
    pub const ALL: [Self; 5] = [
        Self::Stop,
        Self::Notification,
        Self::TaskCompleted,
        Self::StopFailure,
        Self::PermissionDenied,
    ];

    pub const DEFAULT: [Self; 4] = [
        Self::Stop,
        Self::Notification,
        Self::StopFailure,
        Self::PermissionDenied,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Notification => "notification",
            Self::TaskCompleted => "task_completed",
            Self::StopFailure => "stop_failure",
            Self::PermissionDenied => "permission_denied",
        }
    }

    fn from_token(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "stop" => Some(Self::Stop),
            "notification" => Some(Self::Notification),
            "task_completed" => Some(Self::TaskCompleted),
            "stop_failure" => Some(Self::StopFailure),
            "permission_denied" => Some(Self::PermissionDenied),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopNotificationSettings {
    pub enabled: bool,
    pub events: HashSet<DesktopNotificationEvent>,
}

impl Default for DesktopNotificationSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            events: DesktopNotificationEvent::DEFAULT.iter().copied().collect(),
        }
    }
}

impl DesktopNotificationSettings {
    pub fn from_tmux_options(opts: &HashMap<String, String>) -> Self {
        Self::from_tmux_options_with_probe(opts, notification_backend_available)
    }

    /// The backend probe is a process spawn (`notify-send --version` /
    /// `osascript -e "return 0"`) paid on every notification-gated hook
    /// event; keep it behind the enabled gate so `@sidebar_notifications
    /// off` costs one `tmux show -g` and nothing else.
    fn from_tmux_options_with_probe(
        opts: &HashMap<String, String>,
        probe: impl FnOnce() -> bool,
    ) -> Self {
        let events = opts
            .get(tmux::SIDEBAR_NOTIFICATIONS_EVENTS)
            .map_or_else(|| Self::default().events, |raw| parse_events(raw));
        if !read_bool(opts, tmux::SIDEBAR_NOTIFICATIONS).unwrap_or(true) {
            return Self {
                enabled: false,
                events,
            };
        }
        Self {
            enabled: probe(),
            events,
        }
    }

    #[cfg(test)]
    fn from_tmux_options_with_backend(
        opts: &HashMap<String, String>,
        backend_available: bool,
    ) -> Self {
        Self::from_tmux_options_with_probe(opts, || backend_available)
    }

    pub fn from_tmux() -> Self {
        Self::from_tmux_options(&tmux::get_all_global_options())
    }

    pub fn event_enabled(&self, event: DesktopNotificationEvent) -> bool {
        self.events.contains(&event)
    }
}

fn parse_events(raw: &str) -> HashSet<DesktopNotificationEvent> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return HashSet::new();
    }
    if trimmed.eq_ignore_ascii_case("all") {
        return DesktopNotificationEvent::ALL.iter().copied().collect();
    }
    trimmed
        .split(',')
        .filter_map(DesktopNotificationEvent::from_token)
        .collect()
}

pub fn format_title(repo: Option<&str>, branch: Option<&str>, agent: &str) -> String {
    let repo = repo.map(str::trim).filter(|s| !s.is_empty());
    let branch = branch.map(str::trim).filter(|s| !s.is_empty());
    match (repo, branch) {
        (Some(repo), Some(branch)) => format!("{repo} ({branch}) / {agent}"),
        (Some(repo), None) => format!("{repo} / {agent}"),
        _ => agent.to_string(),
    }
}

pub fn run_scoped_fingerprint(started_at: Option<u64>, fingerprint: &str) -> String {
    match started_at {
        Some(started_at) => format!("{started_at}:{fingerprint}"),
        None => fingerprint.to_string(),
    }
}

/// Returns true if a notification of `kind` has already fired for the
/// current `run_id` on this pane. Use to dedupe events that share a kind
/// but use distinct fingerprints (e.g. `Stop` vs explicit `TaskCompleted`
/// in the same run).
pub fn has_run_scoped_stamp(
    pane_id: &str,
    kind: DesktopNotificationKind,
    run_id: Option<u64>,
) -> bool {
    let Some(run_id) = run_id else { return false };
    if pane_id.is_empty() {
        return false;
    }
    let raw = tmux::get_pane_option_value(pane_id, stamp_option_key(kind));
    stamp_matches_run(&raw, Some(run_id))
}

/// Whether a pre-read stamp value belongs to `run_id`. The batched-read
/// half of [`has_run_scoped_stamp`]: `on_stop` reads the run id and the
/// TaskCompleted stamp in one `get_pane_options` call instead of two
/// spawns (audit 2026-11-25 L-hook-2).
pub(crate) fn stamp_matches_run(raw: &str, run_id: Option<u64>) -> bool {
    let Some(run_id) = run_id else { return false };
    let Some(stamp) = parse_stamp(raw) else {
        return false;
    };
    stamp.fingerprint.starts_with(&format!("{run_id}:"))
}

pub fn notify_if_allowed(
    settings: &DesktopNotificationSettings,
    pane_id: &str,
    kind: DesktopNotificationKind,
    event: DesktopNotificationEvent,
    fingerprint: &str,
    title: &str,
    body: &str,
) -> bool {
    if !settings.enabled || pane_id.is_empty() || !settings.event_enabled(event) {
        return false;
    }

    // The stamp check → send → stamp-write sequence is a read-modify-
    // write across independent hook processes: two concurrent identical
    // events used to both pass the cooldown check and double-notify.
    // Hold the pane's per-pane flock across the whole sequence so the
    // second event sees the first's stamp (fail-open like every lock
    // user here — an unlocked duplicate is only the pre-fix race).
    crate::paths::with_pane_lock("notify", pane_id, || {
        let key = stamp_option_key(kind);
        let normalized_fingerprint = normalize_fingerprint(fingerprint);
        let now = now_epoch_secs();
        let current = tmux::get_pane_option_value(pane_id, key);
        if let Some(stamp) = parse_stamp(&current)
            && stamp.fingerprint == normalized_fingerprint
            && now.saturating_sub(stamp.timestamp) < DESKTOP_NOTIFICATION_COOLDOWN_SECS
        {
            return false;
        }

        match send_desktop_notification(title, body) {
            Ok(()) => {
                tmux::set_pane_option(pane_id, key, &encode_stamp(now, &normalized_fingerprint));
                true
            }
            Err(err) => {
                eprintln!("desktop notification failed: {err}");
                false
            }
        }
    })
}

fn read_bool(opts: &HashMap<String, String>, key: &str) -> Option<bool> {
    let raw = opts.get(key)?.trim().to_ascii_lowercase();
    match raw.as_str() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

struct NotificationStamp {
    timestamp: u64,
    fingerprint: String,
}

pub(crate) fn stamp_option_key(kind: DesktopNotificationKind) -> &'static str {
    match kind {
        DesktopNotificationKind::TaskCompleted => tmux::PANE_OS_NOTIFY_TASK_COMPLETED,
        DesktopNotificationKind::TaskFailed => tmux::PANE_OS_NOTIFY_TASK_FAILED,
        DesktopNotificationKind::PermissionRequired => tmux::PANE_OS_NOTIFY_PERMISSION_REQUIRED,
    }
}

/// The TaskCompleted stamp's option key, for callers that batch-read it
/// alongside other pane options (the Stop path's dedupe check — audit
/// 2026-11-25 L-hook-2).
pub(crate) fn task_completed_stamp_key() -> &'static str {
    tmux::PANE_OS_NOTIFY_TASK_COMPLETED
}

fn encode_stamp(timestamp: u64, fingerprint: &str) -> String {
    // Use `:` (not `|`) because `tmux::set_pane_option` strips `|` via
    // `sanitize_option_value` and `get_pane_options` splits fields on `|`.
    // `timestamp` is pure ASCII digits, so `split_once(':')` is unambiguous
    // even when `fingerprint` itself contains colons.
    format!("{}:{}", timestamp, fingerprint)
}

fn parse_stamp(raw: &str) -> Option<NotificationStamp> {
    // `:` is the current separator (encode_stamp); `|` is the legacy one,
    // kept for stamps written by a pre-upgrade binary. The `|` fallback
    // must only run when the `:` split did not yield a parseable
    // timestamp: legacy run-scoped stamps are `{ts}|{run_id}:{task…}` —
    // their fingerprint already contains a colon, so a bare
    // `split_once(':')` succeeds with a non-numeric `ts` and would
    // discard the stamp before the legacy path could run.
    let (ts, fingerprint) = raw
        .split_once(':')
        .filter(|(ts, _)| ts.parse::<u64>().is_ok())
        .or_else(|| raw.split_once('|'))?;
    Some(NotificationStamp {
        timestamp: ts.parse().ok()?,
        fingerprint: fingerprint.to_string(),
    })
}

fn normalize_fingerprint(value: &str) -> String {
    value.replace(['|', '\n', '\r'], " ")
}

fn send_desktop_notification(title: &str, body: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "display notification \"{}\" with title \"{}\"",
            escape_applescript(body),
            escape_applescript(title)
        );
        let mut command = Command::new("osascript");
        command.args(["-e", &script]);
        run_notification_command(&mut command, "osascript", DESKTOP_NOTIFICATION_TIMEOUT)
    }

    #[cfg(target_os = "linux")]
    {
        let mut command = Command::new("notify-send");
        command.args([
            "--app-name=tmux-agent-sidebar",
            "--urgency=normal",
            "--",
            title,
            body,
        ]);
        run_notification_command(&mut command, "notify-send", DESKTOP_NOTIFICATION_TIMEOUT)
    }

    #[cfg(target_os = "windows")]
    {
        let _ = (title, body);
        Err("desktop notifications are not supported on Windows yet".into())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (title, body);
        Err("desktop notifications are not supported on this platform".into())
    }
}

fn notification_backend_available() -> bool {
    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("osascript");
        command.args(["-e", "return 0"]);
        run_notification_command(
            &mut command,
            "osascript",
            DESKTOP_NOTIFICATION_PROBE_TIMEOUT,
        )
        .is_ok()
    }

    #[cfg(target_os = "linux")]
    {
        let mut command = Command::new("notify-send");
        command.arg("--version");
        run_notification_command(
            &mut command,
            "notify-send",
            DESKTOP_NOTIFICATION_PROBE_TIMEOUT,
        )
        .is_ok()
    }

    #[cfg(target_os = "windows")]
    {
        false
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        false
    }
}

#[cfg(target_os = "macos")]
fn escape_applescript(value: &str) -> String {
    value
        .replace(['\n', '\r'], " ")
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

fn run_notification_command(
    command: &mut Command,
    command_name: &str,
    timeout: Duration,
) -> Result<(), String> {
    let output = subprocess::run_with_timeout(command, timeout)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{command_name} exited with status {}",
            output.status
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_parse_bool_and_numbers() {
        let mut opts = HashMap::new();
        opts.insert(tmux::SIDEBAR_NOTIFICATIONS.into(), "on".into());

        let settings = DesktopNotificationSettings::from_tmux_options_with_backend(&opts, true);
        assert!(settings.enabled);
    }

    #[test]
    fn settings_default_when_invalid() {
        let mut opts = HashMap::new();
        opts.insert(tmux::SIDEBAR_NOTIFICATIONS.into(), "maybe".into());

        let settings = DesktopNotificationSettings::from_tmux_options_with_backend(&opts, true);
        assert!(settings.enabled);
    }

    #[test]
    fn settings_disable_when_off() {
        let mut opts = HashMap::new();
        opts.insert(tmux::SIDEBAR_NOTIFICATIONS.into(), "off".into());

        let settings = DesktopNotificationSettings::from_tmux_options_with_backend(&opts, true);
        assert!(!settings.enabled);
    }

    #[test]
    fn settings_disable_when_backend_missing() {
        let opts = HashMap::new();
        let settings = DesktopNotificationSettings::from_tmux_options_with_backend(&opts, false);
        assert!(!settings.enabled);
    }

    #[test]
    fn backend_probe_is_skipped_when_notifications_are_off() {
        // The probe spawns a process; an explicit off switch must not pay
        // for it (audit 2026-11-16 #5).
        let mut opts = HashMap::new();
        opts.insert(tmux::SIDEBAR_NOTIFICATIONS.into(), "off".into());
        let settings = DesktopNotificationSettings::from_tmux_options_with_probe(&opts, || {
            panic!("backend probe must not run when notifications are off");
        });
        assert!(!settings.enabled);
    }

    #[test]
    fn backend_probe_gates_the_default_on_state() {
        // Unset `@sidebar_notifications` defaults to on, so the probe runs
        // and its verdict decides `enabled`.
        let opts = HashMap::new();
        let settings = DesktopNotificationSettings::from_tmux_options_with_probe(&opts, || false);
        assert!(!settings.enabled);
        let settings = DesktopNotificationSettings::from_tmux_options_with_probe(&opts, || true);
        assert!(settings.enabled);
    }

    #[test]
    fn format_title_variants() {
        assert_eq!(
            format_title(Some("repo"), Some("feat/xyz"), "claude"),
            "repo (feat/xyz) / claude"
        );
        assert_eq!(format_title(Some("repo"), None, "claude"), "repo / claude");
        assert_eq!(
            format_title(Some("repo"), Some(""), "claude"),
            "repo / claude"
        );
        assert_eq!(format_title(None, Some("feat"), "claude"), "claude");
        assert_eq!(format_title(None, None, "claude"), "claude");
    }

    #[test]
    fn stamp_round_trip() {
        let stamp = encode_stamp(123, "foo bar");
        let parsed = parse_stamp(&stamp).unwrap();
        assert_eq!(parsed.timestamp, 123);
        assert_eq!(parsed.fingerprint, "foo bar");
    }

    #[test]
    fn parse_stamp_pipe_fallback_covers_legacy_run_scoped_stamps() {
        // Pre-`:`-separator stamps are `{ts}|{run_id}:{task…}` — the
        // fingerprint itself contains a colon, so the `:` split succeeds
        // with a non-numeric timestamp and the `|` fallback must win.
        let parsed = parse_stamp("1700000042|1700000000000:task:summary").unwrap();
        assert_eq!(parsed.timestamp, 1_700_000_042);
        assert_eq!(parsed.fingerprint, "1700000000000:task:summary");
    }

    #[test]
    fn fingerprint_is_normalized() {
        assert_eq!(
            normalize_fingerprint("foo|bar\nbaz\rqux"),
            "foo bar baz qux"
        );
    }

    #[test]
    fn events_default_to_default_set_when_unset() {
        let opts = HashMap::new();
        let settings = DesktopNotificationSettings::from_tmux_options_with_backend(&opts, true);
        for event in DesktopNotificationEvent::DEFAULT {
            assert!(settings.event_enabled(event), "expected {event:?} enabled");
        }
        assert!(
            !settings.event_enabled(DesktopNotificationEvent::TaskCompleted),
            "task_completed should be opt-in"
        );
    }

    #[test]
    fn events_parse_explicit_subset() {
        let mut opts = HashMap::new();
        opts.insert(
            tmux::SIDEBAR_NOTIFICATIONS_EVENTS.into(),
            "stop, permission_denied".into(),
        );
        let settings = DesktopNotificationSettings::from_tmux_options_with_backend(&opts, true);
        assert!(settings.event_enabled(DesktopNotificationEvent::Stop));
        assert!(settings.event_enabled(DesktopNotificationEvent::PermissionDenied));
        assert!(!settings.event_enabled(DesktopNotificationEvent::Notification));
        assert!(!settings.event_enabled(DesktopNotificationEvent::TaskCompleted));
        assert!(!settings.event_enabled(DesktopNotificationEvent::StopFailure));
    }

    #[test]
    fn events_all_keyword_enables_every_event() {
        let mut opts = HashMap::new();
        opts.insert(tmux::SIDEBAR_NOTIFICATIONS_EVENTS.into(), "all".into());
        let settings = DesktopNotificationSettings::from_tmux_options_with_backend(&opts, true);
        for event in DesktopNotificationEvent::ALL {
            assert!(settings.event_enabled(event));
        }
    }

    #[test]
    fn events_empty_value_disables_every_event() {
        let mut opts = HashMap::new();
        opts.insert(tmux::SIDEBAR_NOTIFICATIONS_EVENTS.into(), "".into());
        let settings = DesktopNotificationSettings::from_tmux_options_with_backend(&opts, true);
        for event in DesktopNotificationEvent::ALL {
            assert!(!settings.event_enabled(event));
        }
    }

    #[test]
    fn events_unknown_tokens_are_ignored() {
        let mut opts = HashMap::new();
        opts.insert(
            tmux::SIDEBAR_NOTIFICATIONS_EVENTS.into(),
            "stop,bogus, task_completed".into(),
        );
        let settings = DesktopNotificationSettings::from_tmux_options_with_backend(&opts, true);
        assert!(settings.event_enabled(DesktopNotificationEvent::Stop));
        assert!(settings.event_enabled(DesktopNotificationEvent::TaskCompleted));
        assert!(!settings.event_enabled(DesktopNotificationEvent::Notification));
    }

    #[test]
    fn has_run_scoped_stamp_returns_false_without_stamp() {
        let _guard = tmux::test_mock::install();
        let pane = "%PANE_NO_STAMP";
        assert!(!has_run_scoped_stamp(
            pane,
            DesktopNotificationKind::TaskCompleted,
            Some(1_700_000_000_000),
        ));
    }

    #[test]
    fn has_run_scoped_stamp_matches_current_run() {
        let _guard = tmux::test_mock::install();
        let pane = "%PANE_CURRENT_RUN";
        let run_id = 1_700_000_000_000_u64;
        let stamp = encode_stamp(42, &format!("{run_id}:task-xyz"));
        tmux::test_mock::set(
            pane,
            stamp_option_key(DesktopNotificationKind::TaskCompleted),
            &stamp,
        );
        assert!(has_run_scoped_stamp(
            pane,
            DesktopNotificationKind::TaskCompleted,
            Some(run_id),
        ));
    }

    #[test]
    fn has_run_scoped_stamp_rejects_stale_run() {
        let _guard = tmux::test_mock::install();
        let pane = "%PANE_STALE_RUN";
        let old_run = 1_600_000_000_000_u64;
        let new_run = 1_700_000_000_000_u64;
        let stamp = encode_stamp(42, &format!("{old_run}:task-xyz"));
        tmux::test_mock::set(
            pane,
            stamp_option_key(DesktopNotificationKind::TaskCompleted),
            &stamp,
        );
        assert!(!has_run_scoped_stamp(
            pane,
            DesktopNotificationKind::TaskCompleted,
            Some(new_run),
        ));
    }

    #[test]
    fn has_run_scoped_stamp_requires_run_id() {
        let _guard = tmux::test_mock::install();
        let pane = "%PANE_NO_RUN_ID";
        let stamp = encode_stamp(42, "1700000000000:task-xyz");
        tmux::test_mock::set(
            pane,
            stamp_option_key(DesktopNotificationKind::TaskCompleted),
            &stamp,
        );
        assert!(!has_run_scoped_stamp(
            pane,
            DesktopNotificationKind::TaskCompleted,
            None,
        ));
    }

    #[test]
    fn notification_stamp_survives_set_pane_option_and_batched_read() {
        let _guard = tmux::test_mock::install();
        let pane = "%PANE_STAMP_ROUNDTRIP";
        let run_id = 1_700_000_000_000_u64;
        let fingerprint = normalize_fingerprint(&format!("{run_id}:task:summary"));
        let stamp = encode_stamp(1_700_000_042, &fingerprint);
        let key = stamp_option_key(DesktopNotificationKind::TaskCompleted);
        tmux::set_pane_option(pane, key, &stamp);

        let stored = tmux::get_pane_option_value(pane, key);
        let parsed = parse_stamp(&stored).expect("stamp must survive tmux option sanitization");
        assert_eq!(parsed.timestamp, 1_700_000_042);
        assert_eq!(parsed.fingerprint, fingerprint);
        assert!(has_run_scoped_stamp(
            pane,
            DesktopNotificationKind::TaskCompleted,
            Some(run_id),
        ));

        let batched =
            tmux::get_pane_options(pane, &[tmux::PANE_STATUS, key]).expect("batched read succeeds");
        assert!(stamp_matches_run(&batched[1], Some(run_id)));
    }
}
