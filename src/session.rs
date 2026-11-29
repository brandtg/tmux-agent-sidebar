use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use crate::subprocess;

/// Deadline for the `sqlite3` probe against Hermes' session store — same bound
/// as the git subprocesses, so a wedged read cannot stall the polling thread.
const HERMES_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

/// Cap on the Hermes titles fetched per scan. Recency-ordered, so this only
/// bites on DBs holding more sessions than could plausibly be open in panes.
const HERMES_TITLE_LIMIT: usize = 2000;

/// Busy timeout handed to `sqlite3` via `-cmd ".timeout 1000"` (audit B-29):
/// a live WAL database is occasionally locked by a writer, and the default
/// 0 ms timeout turned every contention blip into a probe failure.
const SQLITE_BUSY_TIMEOUT_MS: u32 = 1000;

/// Scan the agents' session stores for `session_id → title` labels.
///
/// Four sources share one map because the key spaces never collide: Claude
/// Code ids are UUIDs (`~/.claude/sessions/*.json`), Hermes ids are
/// `YYYYMMDD_HHMMSS_hex` (the `sessions` table of `~/.hermes/state.db`),
/// Antigravity ids are UUIDs (the `conversation_summaries` table of
/// `~/.gemini/antigravity-cli/conversation_summaries.db`), and OpenCode ids
/// are `ses_…` (the `session_v2` table of
/// `~/.local/share/opencode/opencode.db`) — and those are the same ids the
/// agents put in their hook payloads, so the map keys match
/// `@pane_session_id` on the pane.
/// Session names from every agent's store, plus the ids whose name the
/// agent derived itself rather than the user setting one.
#[derive(Debug, Clone, Default)]
pub struct ScannedNames {
    pub names: HashMap<String, String>,
    pub derived: HashSet<String>,
}

pub fn scan_session_names() -> ScannedNames {
    let mut cache = SessionStoreCache::new();
    cache.scan()
}

/// Long-lived per-store scan cache for the polling thread (audit B-29).
///
/// The SQLite probes (`hermes`, `antigravity`, `opencode`) can fail
/// transiently — the `sqlite3` CLI returns `SQLITE_BUSY` when the agent
/// process holds a write lock, or the spawn times out under load. A
/// stateless scan turned every blip into an empty result, and the TUI
/// merged that empty result over the cached titles — wiping every
/// Hermes/Antigravity/OpenCode label in the sidebar for the following
/// seconds. The cache keeps the last successful titles per store and the
/// scan re-serves them whenever that store's probe fails; the next
/// successful probe replaces the whole set (so genuinely deleted titles
/// still go away).
pub struct SessionStoreCache {
    hermes: Option<HashMap<String, String>>,
    antigravity: Option<(HashMap<String, String>, HashSet<String>)>,
    opencode: Option<HashMap<String, String>>,
}

impl SessionStoreCache {
    pub fn new() -> Self {
        Self {
            hermes: None,
            antigravity: None,
            opencode: None,
        }
    }

    /// Scan every store, retaining the last successful result per store on
    /// a transient probe failure.
    pub fn scan(&mut self) -> ScannedNames {
        let hermes = scan_hermes_session_titles();
        let antigravity = scan_antigravity_session_titles();
        let opencode = scan_opencode_session_titles();
        self.merge(hermes, antigravity, opencode)
    }

    /// Merge probe results into the per-store cache and produce the scan
    /// output. Split from [`Self::scan`] so tests can drive failed probes
    /// (`None`) without touching the real stores.
    fn merge(
        &mut self,
        hermes: Option<HashMap<String, String>>,
        antigravity: Option<(HashMap<String, String>, HashSet<String>)>,
        opencode: Option<HashMap<String, String>>,
    ) -> ScannedNames {
        if let Some(titles) = hermes {
            self.hermes = Some(titles);
        }
        if let Some((titles, agy_derived)) = antigravity {
            self.antigravity = Some((titles, agy_derived));
        }
        if let Some(titles) = opencode {
            self.opencode = Some(titles);
        }
        let (mut map, mut derived) = scan_claude_session_names();
        if let Some(titles) = &self.hermes {
            for (session_id, name) in titles {
                map.insert(session_id.clone(), name.clone());
            }
        }
        if let Some((titles, agy_derived)) = &self.antigravity {
            for (session_id, name) in titles {
                map.insert(session_id.clone(), name.clone());
            }
            derived.extend(agy_derived.iter().cloned());
        }
        if let Some(titles) = &self.opencode {
            for (session_id, name) in titles {
                map.insert(session_id.clone(), name.clone());
            }
        }
        ScannedNames {
            names: map,
            derived,
        }
    }
}

impl Default for SessionStoreCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Return the path to Claude Code's sessions directory.
fn sessions_dir() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let dir = PathBuf::from(home).join(".claude").join("sessions");
    if dir.is_dir() { Some(dir) } else { None }
}

fn scan_claude_session_names() -> (HashMap<String, String>, HashSet<String>) {
    let Some(dir) = sessions_dir() else {
        return (HashMap::new(), HashSet::new());
    };
    scan_claude_session_names_in(&dir)
}

/// The directory-taking seam for [`scan_claude_session_names`], so tests
/// can drive the mtime ordering without touching `$HOME`.
fn scan_claude_session_names_in(
    dir: &std::path::Path,
) -> (HashMap<String, String>, HashSet<String>) {
    let mut map = HashMap::new();
    let mut derived = HashSet::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (map, derived);
    };
    // Sort by mtime ascending (audit B-29): `read_dir` order is arbitrary,
    // so a dead session's stale JSON could overwrite a live `/rename`
    // title depending on inode order. Ascending mtime puts the most
    // recently written file last, so its `insert` wins.
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
        .filter_map(|path| {
            let mtime = std::fs::metadata(&path).ok()?.modified().ok()?;
            Some((mtime, path))
        })
        .collect();
    files.sort_by_key(|(mtime, _)| *mtime);
    for (_, path) in files {
        if let Some((session_id, name, is_derived)) = parse_session_file(&path) {
            if is_derived {
                derived.insert(session_id.clone());
            } else {
                // Ascending mtime means the last write wins for the map —
                // keep the same rule for `derived`, so a newer user-set
                // `/rename` un-marks an id a dead stale file had marked
                // derived (L-agy-2's worktree-title preference would
                // otherwise mask a user label).
                derived.remove(&session_id);
            }
            map.insert(session_id, name);
        }
    }
    (map, derived)
}

/// Return the path to Hermes' session store, when present.
fn hermes_state_db() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let db = PathBuf::from(home).join(".hermes").join("state.db");
    if db.is_file() { Some(db) } else { None }
}

/// Read `(id, title)` pairs from Hermes' SQLite session store via the
/// `sqlite3` CLI in JSON mode. Hermes auto-titles sessions off the opening
/// message after the first turn (no hook event carries the title), so a
/// background read of the store is the only way to pick titles up.
///
/// Returns `None` only when the probe itself failed (missing `sqlite3`
/// binary, timeout, or a nonzero exit — `SQLITE_BUSY` under writer
/// contention): the caller then keeps the last successful titles instead
/// of wiping them (audit B-29). A missing store is not a failure — the
/// agent is uninstalled or its state was deleted, which is the store's
/// real answer — so it returns a successful empty scan and the caller's
/// cache clears instead of retaining ghost titles. A successful query
/// that parses to an empty/degraded map returns `Some` for the same
/// reason. `-readonly` keeps the probe from taking write locks on the
/// live WAL database, and `.timeout 1000` rides out brief writer locks.
fn scan_hermes_session_titles() -> Option<HashMap<String, String>> {
    let Some(db) = hermes_state_db() else {
        // Store genuinely gone (uninstalled / state deleted): report a
        // successful empty scan so the cache clears rather than
        // retaining the deleted titles until process exit.
        return Some(HashMap::new());
    };
    let mut command = Command::new("sqlite3");
    command
        .arg("-json")
        .arg("-readonly")
        .arg("-cmd")
        .arg(format!(".timeout {SQLITE_BUSY_TIMEOUT_MS}"))
        .arg(&db)
        .arg(format!(
            "SELECT id, title FROM sessions WHERE title IS NOT NULL \
                 ORDER BY started_at DESC LIMIT {HERMES_TITLE_LIMIT}"
        ));
    let Ok(output) = subprocess::run_with_timeout(&mut command, HERMES_QUERY_TIMEOUT) else {
        return None;
    };
    if !output.status.success() {
        return None;
    }
    Some(parse_hermes_titles(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// Parse `sqlite3 -json` output (`[{"id": "...", "title": "..."}, ...]`).
/// Shared with [`scan_opencode_session_titles`], whose `session_v2` rows
/// carry the same `id`/`title` shape.
/// Empty results print as nothing at all; malformed output, a non-array
/// payload, and rows missing either field all degrade to "skip" rather than
/// erroring, so a schema change upstream can never break the scan.
fn parse_hermes_titles(json: &str) -> HashMap<String, String> {
    let Ok(rows) = serde_json::from_str::<serde_json::Value>(json.trim()) else {
        return HashMap::new();
    };
    let Some(rows) = rows.as_array() else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    for row in rows {
        let (Some(id), Some(raw_title)) = (
            row.get("id").and_then(|v| v.as_str()).map(str::trim),
            row.get("title").and_then(|v| v.as_str()),
        ) else {
            continue;
        };
        let title = normalize_single_line(raw_title);
        if id.is_empty() || title.is_empty() {
            continue;
        }
        map.insert(id.to_string(), title);
    }
    map
}

/// Return the path to Antigravity's conversation-summaries store, when present.
fn antigravity_summaries_db() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let db = PathBuf::from(home)
        .join(".gemini")
        .join("antigravity-cli")
        .join("conversation_summaries.db");
    if db.is_file() { Some(db) } else { None }
}

/// Read `(conversation_id, title)` pairs from Antigravity's SQLite
/// conversation-summaries store via the `sqlite3` CLI in JSON mode.
///
/// Antigravity auto-titles conversations after the first turn (no hook event
/// carries a title), so a background read of the store is the only way to
/// pick titles up. The `title` column holds a user-set `/title` label and is
/// usually empty; the auto-generated title lives in `preview`, so it is used
/// as the fallback — matching what the Antigravity UI itself shows.
///
/// `None` on probe failure (missing binary, timeout, nonzero exit —
/// `SQLITE_BUSY` under writer contention): the caller keeps the last
/// successful titles (audit B-29). A missing store is not a failure —
/// it returns a successful empty scan so the caller's cache clears
/// instead of retaining ghost titles. `-readonly` keeps the probe from
/// taking write locks on the live WAL database, and `.timeout 1000`
/// rides out brief writer locks.
fn scan_antigravity_session_titles() -> Option<(HashMap<String, String>, HashSet<String>)> {
    let Some(db) = antigravity_summaries_db() else {
        // Store genuinely gone (uninstalled / state deleted): report a
        // successful empty scan so the cache clears rather than
        // retaining the deleted titles until process exit.
        return Some((HashMap::new(), HashSet::new()));
    };
    let mut command = Command::new("sqlite3");
    command
        .arg("-json")
        .arg("-readonly")
        .arg("-cmd")
        .arg(format!(".timeout {SQLITE_BUSY_TIMEOUT_MS}"))
        .arg(&db)
        .arg(format!(
            "SELECT conversation_id, title, preview FROM conversation_summaries \
                  ORDER BY last_modified_time DESC LIMIT {HERMES_TITLE_LIMIT}"
        ));
    let Ok(output) = subprocess::run_with_timeout(&mut command, HERMES_QUERY_TIMEOUT) else {
        return None;
    };
    if !output.status.success() {
        return None;
    }
    Some(parse_antigravity_titles(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// Collapse internal newlines and whitespace runs into single spaces so a
/// multi-line preview cannot corrupt single-line sidebar row rendering.
fn normalize_single_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse `sqlite3 -json` output
/// (`[{"conversation_id": "...", "title": "...", "preview": "..."}, ...]`).
/// Same degradation rules as [`parse_hermes_titles`]: a row with no usable
/// name is skipped, never an error. `title` wins over `preview` because a
/// user-set `/title` label should not be masked by the auto-title. Rows
/// that fall back to `preview` are recorded in the returned `derived` set
/// so `@sidebar_worktree_titles` prefers worktree names over auto-generated
/// previews (L-agy-2).
fn parse_antigravity_titles(json: &str) -> (HashMap<String, String>, HashSet<String>) {
    let Ok(rows) = serde_json::from_str::<serde_json::Value>(json.trim()) else {
        return (HashMap::new(), HashSet::new());
    };
    let Some(rows) = rows.as_array() else {
        return (HashMap::new(), HashSet::new());
    };
    let mut map = HashMap::new();
    let mut derived = HashSet::new();
    for row in rows {
        let Some(id) = row
            .get("conversation_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
        else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        let title = normalize_single_line(row.get("title").and_then(|v| v.as_str()).unwrap_or(""));
        let preview =
            normalize_single_line(row.get("preview").and_then(|v| v.as_str()).unwrap_or(""));
        let (name, is_derived) = if title.is_empty() {
            (preview, true)
        } else {
            (title, false)
        };
        if name.is_empty() {
            continue;
        }
        if is_derived {
            derived.insert(id.to_string());
        }
        map.insert(id.to_string(), name);
    }
    (map, derived)
}

/// Return the path to OpenCode's session store, when present.
/// `$XDG_DATA_HOME` is honored when set (audit B-29) — OpenCode's data
/// root follows the XDG base-directory spec, so a redirected data home
/// left the probe pointed at a store that does not exist.
fn opencode_session_db() -> Option<PathBuf> {
    let db = opencode_db_path(
        std::env::var("XDG_DATA_HOME").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    )?;
    if db.is_file() { Some(db) } else { None }
}

/// The path-taking seam for [`opencode_session_db`]: `$XDG_DATA_HOME` wins
/// when set (and non-empty), otherwise `$HOME/.local/share`.
fn opencode_db_path(xdg_data_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    let base = match xdg_data_home.filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(home?).join(".local").join("share"),
    };
    Some(base.join("opencode").join("opencode.db"))
}

/// Read `(id, title)` pairs from OpenCode's SQLite session store via the
/// `sqlite3` CLI in JSON mode.
///
/// OpenCode auto-titles sessions after the first turn and delivers the
/// rename through the plugin bridge, but the write can be lost — a session
/// switch rebinds the pane and clears `@pane_session_title`, and the
/// auto-title `session.renamed` never fires again. The store read is the
/// self-healing path: every tick re-applies the stored title to any pane
/// whose `@pane_session_id` matches.
///
/// v2.1.x keeps sessions in `session_v2`; the legacy `session` table is no
/// longer written and holds only pre-upgrade rows, so it is ignored. A
/// missing store is not a failure — it returns a successful empty scan so
/// the caller's cache clears instead of retaining ghost titles; a missing
/// `session_v2` table in an existing store (older/never-migrated versions)
/// just errors the probe into a `None` (retained cache). `-readonly` keeps
/// the probe from taking write locks on the live WAL database, and
/// `.timeout 1000` rides out brief writer locks (audit B-29).
fn scan_opencode_session_titles() -> Option<HashMap<String, String>> {
    let Some(db) = opencode_session_db() else {
        // Store genuinely gone (uninstalled / data dir deleted): report
        // a successful empty scan so the cache clears rather than
        // retaining the deleted titles until process exit.
        return Some(HashMap::new());
    };
    let mut command = Command::new("sqlite3");
    command
        .arg("-json")
        .arg("-readonly")
        .arg("-cmd")
        .arg(format!(".timeout {SQLITE_BUSY_TIMEOUT_MS}"))
        .arg(&db)
        .arg(format!(
            "SELECT id, title FROM session_v2 WHERE title IS NOT NULL \
                  ORDER BY time_updated DESC LIMIT {HERMES_TITLE_LIMIT}"
        ));
    let Ok(output) = subprocess::run_with_timeout(&mut command, HERMES_QUERY_TIMEOUT) else {
        return None;
    };
    if !output.status.success() {
        return None;
    }
    Some(parse_hermes_titles(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// Parse a single session JSON file, returning `(sessionId, name)` if both exist.
/// `(session id, name, whether Claude derived the name itself)`.
fn parse_session_file(path: &std::path::Path) -> Option<(String, String, bool)> {
    let content = std::fs::read_to_string(path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&content).ok()?;
    let session_id = val.get("sessionId")?.as_str()?.trim();
    let name = normalize_single_line(val.get("name")?.as_str()?);
    if session_id.is_empty() || name.is_empty() {
        return None;
    }
    let derived = val.get("nameSource").and_then(|v| v.as_str()) == Some("derived");
    Some((session_id.to_string(), name, derived))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parse_antigravity_titles_reads_rows() {
        // Real row shape from conversation_summaries.db: the auto-title is
        // in `preview` and `title` is the (usually empty) /title column.
        let (map, derived) = parse_antigravity_titles(
            r#"[{"conversation_id":"b1d69df5-58e7","title":"","preview":"Migrating Inference To Uv"},
                {"conversation_id":"39d1b6d7-7983","title":"","preview":"Creating Makefile\nFor Inference"},
                {"conversation_id":"6b5ea64f-27f8","title":"Renamed by /title","preview":"Auto Title"}]"#,
        );
        assert_eq!(map.len(), 3);
        assert_eq!(map["b1d69df5-58e7"], "Migrating Inference To Uv");
        // L-agy-2: embedded newlines in preview collapse to single spaces.
        assert_eq!(map["39d1b6d7-7983"], "Creating Makefile For Inference");
        // A user-set title wins over the auto-generated preview.
        assert_eq!(map["6b5ea64f-27f8"], "Renamed by /title");
        // Preview fallbacks are marked derived; explicit /title labels are not.
        assert!(derived.contains("b1d69df5-58e7"));
        assert!(derived.contains("39d1b6d7-7983"));
        assert!(!derived.contains("6b5ea64f-27f8"));
    }

    #[test]
    fn parse_antigravity_titles_empty_output_is_empty_map() {
        assert!(parse_antigravity_titles("").0.is_empty());
        assert!(parse_antigravity_titles("[]").0.is_empty());
    }

    #[test]
    fn parse_antigravity_titles_malformed_output_is_empty_map() {
        assert!(parse_antigravity_titles("not json").0.is_empty());
        assert!(parse_antigravity_titles("{\"id\":\"x\"}").0.is_empty());
    }

    #[test]
    fn parse_antigravity_titles_skips_unnamed_and_incomplete_rows() {
        let (map, derived) = parse_antigravity_titles(
            r#"[{"conversation_id":"a","title":"","preview":""},
                {"conversation_id":"","title":"empty id"},
                {"preview":"no id"},
                {"conversation_id":"b","title":"  spaced  ","preview":""}]"#,
        );
        assert_eq!(map.len(), 1);
        assert_eq!(map["b"], "spaced");
        assert!(derived.is_empty());
    }

    #[test]
    fn parse_session_file_with_name() {
        let dir = std::env::temp_dir().join("session_test_with_name");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("12345.json");
        fs::write(
            &path,
            r#"{"pid":12345,"sessionId":"abc-def","name":"my-session","cwd":"/tmp"}"#,
        )
        .unwrap();

        let result = parse_session_file(&path);
        assert_eq!(result, Some(("abc-def".into(), "my-session".into(), false)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_session_file_flags_derived_name() {
        let dir = std::env::temp_dir().join("session_test_derived_name");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("12345.json");
        fs::write(
            &path,
            r#"{"pid":12345,"sessionId":"abc-def","name":"repo-b6","nameSource":"derived"}"#,
        )
        .unwrap();
        assert_eq!(
            parse_session_file(&path),
            Some(("abc-def".into(), "repo-b6".into(), true))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_session_file_without_name() {
        let dir = std::env::temp_dir().join("session_test_no_name");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("12345.json");
        fs::write(&path, r#"{"pid":12345,"sessionId":"abc-def","cwd":"/tmp"}"#).unwrap();

        assert!(parse_session_file(&path).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_session_file_empty_name() {
        let dir = std::env::temp_dir().join("session_test_empty_name");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("12345.json");
        fs::write(
            &path,
            r#"{"pid":12345,"sessionId":"abc-def","name":"","cwd":"/tmp"}"#,
        )
        .unwrap();

        assert!(parse_session_file(&path).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_session_file_whitespace_only_name() {
        let dir = std::env::temp_dir().join("session_test_whitespace_name");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("12345.json");
        fs::write(
            &path,
            r#"{"pid":12345,"sessionId":"abc-def","name":"   ","cwd":"/tmp"}"#,
        )
        .unwrap();

        assert!(parse_session_file(&path).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_session_file_malformed_json() {
        let dir = std::env::temp_dir().join("session_test_malformed");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("12345.json");
        fs::write(&path, "not json at all").unwrap();

        assert!(parse_session_file(&path).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_session_file_nonexistent() {
        let path = std::env::temp_dir().join("session_test_nonexistent/99999.json");
        assert!(parse_session_file(&path).is_none());
    }

    #[test]
    fn parse_hermes_titles_reads_rows() {
        let map = parse_hermes_titles(
            r#"[{"id":"20261016_120317_dc6c9a","title":"Fix the login flow"},
                {"id":"20261015_195041_6b2d8f","title":"Sync config"}]"#,
        );
        assert_eq!(map.len(), 2);
        assert_eq!(map["20261016_120317_dc6c9a"], "Fix the login flow");
        assert_eq!(map["20261015_195041_6b2d8f"], "Sync config");
    }

    #[test]
    fn parse_hermes_titles_empty_output_is_empty_map() {
        // `sqlite3 -json` prints nothing at all for an empty result set.
        assert!(parse_hermes_titles("").is_empty());
        assert!(parse_hermes_titles("[]").is_empty());
    }

    #[test]
    fn parse_hermes_titles_malformed_output_is_empty_map() {
        assert!(parse_hermes_titles("not json").is_empty());
        // A schema change upstream must degrade, not panic.
        assert!(parse_hermes_titles("{\"id\":\"x\"}").is_empty());
    }

    #[test]
    fn parse_hermes_titles_skips_incomplete_rows() {
        let map = parse_hermes_titles(
            r#"[{"id":"a"},
                {"id":"","title":"empty id"},
                {"id":"  ","title":"blank id"},
                {"title":"no id"},
                {"id":"b","title":"  padded  "},
                {"id":"c","title":""}]"#,
        );
        assert_eq!(map.len(), 1);
        assert_eq!(map["b"], "padded");
    }

    #[test]
    fn parse_hermes_titles_collapses_embedded_newlines() {
        let map = parse_hermes_titles(r#"[{"id":"h1","title":"Fix\n  the\tlogin\r\nflow"}]"#);
        assert_eq!(map["h1"], "Fix the login flow");
    }

    #[test]
    fn parse_session_file_collapses_embedded_newlines() {
        let dir = std::env::temp_dir().join("session_test_multiline_name");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("12345.json");
        fs::write(
            &path,
            r#"{"pid":12345,"sessionId":"abc-multiline","name":"Line one\n  line\ttwo","cwd":"/tmp"}"#,
        )
        .unwrap();

        let parsed = parse_session_file(&path);
        assert_eq!(
            parsed,
            Some(("abc-multiline".into(), "Line one line two".into(), false))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_store_cache_retains_titles_on_failed_probe() {
        // Audit B-29: a transient `SQLITE_BUSY`/timeout failure returns
        // `None` per store, and the scan must re-serve the store's last
        // successful titles instead of shipping an empty map that wipes
        // every label in the sidebar.
        let mut cache = SessionStoreCache::new();
        let scanned = cache.merge(
            Some(HashMap::from([("h1".into(), "Hermes title".into())])),
            Some((
                HashMap::from([("a1".into(), "Agy title".into())]),
                HashSet::from(["a1".into()]),
            )),
            Some(HashMap::from([("ses_1".into(), "OC title".into())])),
        );
        assert_eq!(
            scanned.names.get("h1").map(String::as_str),
            Some("Hermes title")
        );
        assert_eq!(
            scanned.names.get("a1").map(String::as_str),
            Some("Agy title")
        );
        assert_eq!(
            scanned.names.get("ses_1").map(String::as_str),
            Some("OC title")
        );
        assert!(scanned.derived.contains("a1"));

        // Every store probe fails: all three titles survive.
        let scanned = cache.merge(None, None, None);
        assert_eq!(
            scanned.names.get("h1").map(String::as_str),
            Some("Hermes title")
        );
        assert_eq!(
            scanned.names.get("a1").map(String::as_str),
            Some("Agy title")
        );
        assert_eq!(
            scanned.names.get("ses_1").map(String::as_str),
            Some("OC title")
        );
        assert!(scanned.derived.contains("a1"));

        // A successful probe replaces the retained set (deleted titles go).
        let scanned = cache.merge(
            Some(HashMap::from([("h2".into(), "Fresh Hermes".into())])),
            None,
            None,
        );
        assert_eq!(
            scanned.names.get("h2").map(String::as_str),
            Some("Fresh Hermes")
        );
        assert!(
            !scanned.names.contains_key("h1"),
            "a successful probe replaces the whole store set"
        );
        assert_eq!(
            scanned.names.get("a1").map(String::as_str),
            Some("Agy title")
        );
        assert_eq!(
            scanned.names.get("ses_1").map(String::as_str),
            Some("OC title")
        );
    }

    #[test]
    fn claude_session_scan_prefers_the_most_recently_written_file() {
        // Audit B-29: `read_dir` order is arbitrary, so a dead session's
        // stale JSON could overwrite a live `/rename` title. Ascending
        // mtime order must make the newest file win for a shared id.
        let dir = tempfile::tempdir().unwrap();
        let old_path = dir.path().join("1.json");
        let new_path = dir.path().join("2.json");
        fs::write(
            &old_path,
            r#"{"sessionId":"same-id","name":"stale derived name","nameSource":"derived"}"#,
        )
        .unwrap();
        fs::write(
            &new_path,
            r#"{"sessionId":"same-id","name":"renamed live"}"#,
        )
        .unwrap();
        // Distinct mtimes: old file in the past, new file now.
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        fs::OpenOptions::new()
            .append(true)
            .open(&old_path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(past))
            .unwrap();

        let (map, derived) = scan_claude_session_names_in(dir.path());
        assert_eq!(map.get("same-id").map(String::as_str), Some("renamed live"));
        assert!(
            !derived.contains("same-id"),
            "the live file's user-set name must not be marked derived"
        );
    }

    #[test]
    fn opencode_db_path_honors_xdg_data_home() {
        // Audit B-29: a redirected XDG data home must be respected.
        assert_eq!(
            opencode_db_path(Some("/xdg/data"), Some("/home/u")),
            Some(PathBuf::from("/xdg/data/opencode/opencode.db"))
        );
        // Empty XDG falls back to the HOME layout.
        assert_eq!(
            opencode_db_path(Some(""), Some("/home/u")),
            Some(PathBuf::from("/home/u/.local/share/opencode/opencode.db"))
        );
        // No XDG and no HOME: no path.
        assert_eq!(opencode_db_path(None, None), None);
    }
}
