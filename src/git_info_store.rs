//! Cross-process git-info store: a runtime-dir file that lets every
//! sidebar instance reuse the git probes another instance already ran.
//!
//! Every sidebar instance resolves git info for the same whole-server
//! pane set (see `docs/followup-shared-polling-2026-12-12.md`), so N
//! instances probe the same paths N times per TTL cycle. The store
//! dedups that work without coordination: each instance writes the
//! entries it resolves into a shared file and reads the other instances'
//! entries before probing — a fresh entry from any process suppresses a
//! local probe.
//!
//! The contract is idempotent/eventually consistent, not strict: writes
//! are atomic (temp + rename), entries carry their resolution timestamp,
//! and a reader trusts any entry younger than its TTL. Two instances
//! racing on the same path resolve the same data (idempotent), and a
//! lost whole-file update only re-stamps an entry older — it re-probes
//! on the next cycle (eventually consistent). The worst case is today's
//! duplicate probe; the expected case is ~1 probe per path per cycle
//! machine-wide.
//!
//! Format: TSV, one entry per line — path, resolved_at (epoch seconds),
//! then the persisted [`PaneGitInfo`] fields (empty field = `None`).
//! Malformed lines and unrepresentable paths (a tab or newline in a path
//! cannot round-trip) are skipped: the store is a probe-suppression
//! optimization, never required state — a corrupt file loads empty,
//! like every fail-open file user here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::group::PaneGitInfo;

/// Runtime-dir file name, shared by every sidebar instance on the
/// machine.
const FILE_NAME: &str = "tmux-agent-git-info.tsv";

/// Entries older than this are dropped at flush time, bounding the file
/// even as pane paths churn (a weights dir comes and goes). An hour is
/// far beyond any refresh interval — it only catches long-dead paths.
const MAX_AGE_SECS: u64 = 3600;

/// One stored entry: the resolved info plus the epoch second it was
/// resolved at. The clock is the wall clock, not `Instant` — stamps are
/// compared across processes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StoredEntry {
    pub info: PaneGitInfo,
    pub resolved_at: u64,
}

/// The shared store view owned by one git-info resolver worker. The
/// worker reloads it at the start of every pass (so it sees the other
/// instances' writes), consults it via [`Self::fresh_entry`] before
/// probing, records probed entries via [`Self::put`], and writes the
/// merged result back via [`Self::flush`].
#[derive(Debug)]
pub(crate) struct GitInfoStore {
    path: PathBuf,
    entries: HashMap<String, StoredEntry>,
    dirty: bool,
    normal_ttl: Duration,
    negative_ttl: Duration,
}

impl GitInfoStore {
    pub(crate) fn new(path: PathBuf, normal_ttl: Duration, negative_ttl: Duration) -> Self {
        Self {
            path,
            entries: HashMap::new(),
            dirty: false,
            normal_ttl,
            negative_ttl,
        }
    }

    /// The default runtime-dir file every instance on the machine shares.
    pub(crate) fn default_path() -> PathBuf {
        crate::paths::runtime_dir().join(FILE_NAME)
    }

    /// Replace the in-memory view with the on-disk contents. A missing or
    /// unreadable file loads empty; malformed lines are skipped.
    pub(crate) fn reload(&mut self) {
        self.entries = read_entries(&self.path);
    }

    /// A fresh entry for `path`, or `None` when missing or stale. Entries
    /// with no git info at all (non-repos, failed probes) live on the
    /// stretched negative TTL — the same rule the worker's local cache
    /// applies.
    pub(crate) fn fresh_entry(&self, path: &str, now: u64) -> Option<PaneGitInfo> {
        let entry = self.entries.get(path)?;
        let ttl = if entry.info.has_git_info() {
            self.normal_ttl
        } else {
            self.negative_ttl
        };
        let age = now.saturating_sub(entry.resolved_at);
        (age < ttl.as_secs()).then(|| entry.info.clone())
    }

    /// Record a resolved entry; the next [`Self::flush`] writes it.
    /// Negative results are recorded too — their stamp is what lets the
    /// other instances apply the stretched TTL.
    pub(crate) fn put(&mut self, path: &str, info: &PaneGitInfo, now: u64) {
        self.entries.insert(
            path.to_string(),
            StoredEntry {
                info: info.clone(),
                resolved_at: now,
            },
        );
        self.dirty = true;
    }

    /// Whether a [`Self::put`] is pending.
    pub(crate) fn dirty(&self) -> bool {
        self.dirty
    }

    /// Write the view to disk: merge onto a fresh read of the file (a
    /// newer stamp on disk wins — another instance may have probed after
    /// this one's reload), prune over-age entries, atomic temp + rename.
    /// A failed write is logged and leaves the store dirty for a retry;
    /// the store is an optimization, never fatal.
    pub(crate) fn flush(&mut self, now: u64) {
        let mut merged = read_entries(&self.path);
        for (path, entry) in &self.entries {
            let dominated = merged
                .get(path)
                .is_some_and(|disk| disk.resolved_at > entry.resolved_at);
            if !dominated {
                merged.insert(path.clone(), entry.clone());
            }
        }
        merged.retain(|_, entry| now.saturating_sub(entry.resolved_at) <= MAX_AGE_SECS);
        match write_entries(&self.path, &merged) {
            Ok(()) => {
                self.entries = merged;
                self.dirty = false;
            }
            Err(err) => {
                crate::debug::log(&format!(
                    "git-info store: flush to {} failed: {err}",
                    self.path.display()
                ));
            }
        }
    }
}

/// TSV encode: one entry per line, paths sorted so a flush is
/// deterministic. Paths carrying a tab or newline are skipped — they
/// cannot round-trip through the format, and dropping the probe
/// suppression for one exotic path beats corrupting every other line.
fn serialize(entries: &HashMap<String, StoredEntry>) -> String {
    let mut paths: Vec<&String> = entries.keys().collect();
    paths.sort();
    let mut out = String::new();
    for path in paths {
        if path.contains('\t') || path.contains('\n') {
            continue;
        }
        let StoredEntry { info, resolved_at } = &entries[path];
        let field = |o: &Option<String>| o.as_deref().unwrap_or("").to_string();
        let (ahead, behind) = match info.ahead_behind {
            Some((a, b)) => (a.to_string(), b.to_string()),
            None => (String::new(), String::new()),
        };
        out.push_str(&format!(
            "{path}\t{resolved_at}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            field(&info.repo_root),
            field(&info.branch),
            u8::from(info.is_worktree),
            field(&info.worktree_root),
            info.dirty_count,
            ahead,
            behind,
        ));
    }
    out
}

/// TSV decode. A line with the wrong shape (wrong field count, unparseable
/// number, bad flag) is skipped; `worktree_name` is not persisted (the
/// resolver never populates it — the hook override is per-pane runtime
/// state that rides in tmux options).
fn parse_entry(line: &str) -> Option<(String, StoredEntry)> {
    let mut f = line.split('\t');
    let path = f.next()?;
    if path.is_empty() {
        return None;
    }
    let resolved_at = f.next()?.parse().ok()?;
    let repo_root = opt_str(f.next()?);
    let branch = opt_str(f.next()?);
    let is_worktree = match f.next()? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    let worktree_root = opt_str(f.next()?);
    let dirty_count = f.next()?.parse().ok()?;
    let ahead = f.next()?;
    let behind = f.next()?;
    let ahead_behind = if ahead.is_empty() && behind.is_empty() {
        None
    } else {
        Some((ahead.parse().ok()?, behind.parse().ok()?))
    };
    Some((
        path.to_string(),
        StoredEntry {
            info: PaneGitInfo {
                repo_root,
                branch,
                is_worktree,
                worktree_name: None,
                worktree_root,
                dirty_count,
                ahead_behind,
            },
            resolved_at,
        },
    ))
}

fn opt_str(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// Read the store file into a map. Missing file, unreadable file, or
/// garbage content all degrade to fewer entries (fail-open — the store
/// only suppresses probes).
fn read_entries(path: &Path) -> HashMap<String, StoredEntry> {
    let mut out = HashMap::new();
    let Ok(file) = crate::paths::open_read(path) else {
        return out;
    };
    use std::io::BufRead;
    // map_while, not flatten: a read error mid-file stops the scan (the
    // entries read so far stay) instead of spinning on repeated Errs.
    for line in std::io::BufReader::new(file).lines().map_while(Result::ok) {
        if let Some((p, entry)) = parse_entry(&line) {
            out.insert(p, entry);
        }
    }
    out
}

/// Atomic write, mirroring `todo.rs`: a private temp file (O_NOFOLLOW,
/// 0600, sync'd) renamed over the store, so concurrent readers see either
/// the old or the new file, never a partial one. The temp name carries
/// the pid so two instances never collide on it.
fn write_entries(path: &Path, entries: &HashMap<String, StoredEntry>) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = path.parent().unwrap_or(Path::new("."));
    let tmp = dir.join(format!(".{FILE_NAME}.tmp.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let result = (|| {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        file.write_all(serialize(entries).as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const NORMAL: Duration = Duration::from_secs(10);
    const NEGATIVE: Duration = Duration::from_secs(60);

    fn store_in(dir: &Path) -> GitInfoStore {
        GitInfoStore::new(dir.join(FILE_NAME), NORMAL, NEGATIVE)
    }

    fn repo_info() -> PaneGitInfo {
        PaneGitInfo {
            repo_root: Some("/repo".into()),
            branch: Some("main".into()),
            dirty_count: 2,
            ahead_behind: Some((1, 3)),
            ..Default::default()
        }
    }

    #[test]
    fn entries_round_trip_through_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let now = 1000;
        let mut a = store_in(tmp.path());
        a.put("/repo", &repo_info(), now);
        a.put("/nonrepo", &PaneGitInfo::default(), now);
        let wt = PaneGitInfo {
            repo_root: Some("/main".into()),
            is_worktree: true,
            worktree_root: Some("/wt".into()),
            ..Default::default()
        };
        a.put("/wt", &wt, now);
        assert!(a.dirty());
        a.flush(now);
        assert!(!a.dirty());

        let mut b = store_in(tmp.path());
        b.reload();
        assert_eq!(b.fresh_entry("/repo", now), Some(repo_info()));
        assert_eq!(b.fresh_entry("/nonrepo", now), Some(PaneGitInfo::default()));
        assert_eq!(b.fresh_entry("/wt", now), Some(wt));
        assert_eq!(b.fresh_entry("/missing", now), None);
    }

    #[test]
    fn freshness_applies_the_ttl_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = store_in(tmp.path());
        let now = 1000;
        s.put("/repo", &repo_info(), now);
        s.put("/nonrepo", &PaneGitInfo::default(), now);
        // A repo entry is fresh within the normal TTL, stale past it.
        assert!(s.fresh_entry("/repo", now + 9).is_some());
        assert!(s.fresh_entry("/repo", now + 10).is_none());
        // A negative entry lives on the stretched TTL.
        assert!(s.fresh_entry("/nonrepo", now + 59).is_some());
        assert!(s.fresh_entry("/nonrepo", now + 60).is_none());
    }

    #[test]
    fn flush_merges_with_the_newer_stamp_winning() {
        let tmp = tempfile::tempdir().unwrap();
        // Instance a resolves at 1000 and flushes.
        let mut a = store_in(tmp.path());
        a.put("/repo", &repo_info(), 1000);
        a.flush(1000);
        // Instance b probes the same path later (newer stamp).
        let newer = PaneGitInfo {
            repo_root: Some("/repo".into()),
            branch: Some("other".into()),
            ..Default::default()
        };
        let mut b = store_in(tmp.path());
        b.put("/repo", &newer, 1050);
        b.flush(1050);
        // a's stale view flushes: b's newer entry must survive.
        a.flush(1060);
        let mut c = store_in(tmp.path());
        c.reload();
        assert_eq!(
            c.fresh_entry("/repo", 1055),
            Some(newer),
            "a newer disk entry must not be clobbered by a stale view"
        );
        // And a newer view wins over an older disk entry.
        a.put("/repo", &repo_info(), 2000);
        a.flush(2000);
        let mut d = store_in(tmp.path());
        d.reload();
        assert_eq!(d.fresh_entry("/repo", 2000), Some(repo_info()));
    }

    #[test]
    fn over_age_entries_are_pruned_at_flush() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = store_in(tmp.path());
        s.put("/old", &repo_info(), 0);
        s.put("/fresh", &repo_info(), 3600);
        s.flush(3601);
        let mut r = store_in(tmp.path());
        r.reload();
        assert!(
            r.fresh_entry("/old", 3601).is_none(),
            "an hour-old entry is dropped"
        );
        assert!(r.fresh_entry("/fresh", 3601).is_some());
    }

    #[test]
    fn corrupt_files_load_empty_and_malformed_lines_skip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(FILE_NAME);
        std::fs::write(&path, "not a git info file at all\n\x00\x01\n").unwrap();
        let mut s = store_in(tmp.path());
        s.reload();
        assert!(
            s.fresh_entry("/anything", 1000).is_none(),
            "a garbage file loads empty, never fatal"
        );

        // A valid line beside malformed ones survives the parse.
        let mut a = store_in(tmp.path());
        a.put("/repo", &repo_info(), 1000);
        a.flush(1000);
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(b"\t\tbroken\nrandom garbage\n").unwrap();
        drop(f);
        let mut b = store_in(tmp.path());
        b.reload();
        assert_eq!(
            b.fresh_entry("/repo", 1000),
            Some(repo_info()),
            "the valid line survives beside garbage"
        );
    }

    #[test]
    fn paths_that_cannot_round_trip_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = store_in(tmp.path());
        s.put("/tab\tpath", &repo_info(), 1000);
        s.put("/repo", &repo_info(), 1000);
        s.flush(1000);
        let mut r = store_in(tmp.path());
        r.reload();
        assert!(
            r.fresh_entry("/tab\tpath", 1000).is_none(),
            "an unrepresentable path is dropped, not written as a broken line"
        );
        assert!(r.fresh_entry("/repo", 1000).is_some());
    }
}
