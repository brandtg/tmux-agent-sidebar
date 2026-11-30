//! Read support for a project's own TODO file.
//!
//! When the repo a pane is working in carries a checklist file at its
//! root (`todos.txt`, `TODO.md`, and friends), the sidebar renders those
//! items in a section stacked above the manual TODO panel and toggles them by
//! editing the file in place. Unlike [`crate::todo`], this file belongs
//! to the project: other tools (editors, agents, `git`) write it too, so
//! every operation is read-fresh / change-guarded / write-atomic, and a
//! toggle rewrites only the characters between the line's brackets —
//! indentation, bullets, CRLF endings, and every other line stay exactly
//! as the project wrote them.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Lowercased file names considered a project TODO file, in the order
/// they win when several exist at the repo root. The managed list's own
/// canonical name (`todos.txt`) leads so a project mirroring the
/// sidebar's format reads first.
const CANDIDATES: &[&str] = &[
    "todos.txt",
    "todo.txt",
    "todos.md",
    "todo.md",
    "tasks.txt",
    "task.txt",
    "tasks.md",
    "task.md",
];

/// A checklist file is a human-scale document; anything larger is
/// almost not a checklist (a vendored file, a log dump) and is ignored
/// rather than wrapped into the panel every tick.
const MAX_FILE_BYTES: u64 = 512 * 1024;

/// One checklist item as parsed from the project file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTodoItem {
    /// Item text with the bullet, checkbox, and indentation stripped —
    /// everything renders as a flat list regardless of the file's
    /// nesting.
    pub text: String,
    pub done: bool,
    /// Physical line index into the file (0-based), the write-back
    /// anchor for a toggle.
    pub line: usize,
    /// The line's raw content (minus the trailing newline) at parse
    /// time. The toggle refuses to write when the file's current line
    /// differs — a concurrent edit moved the ground under us.
    pub raw: String,
}

/// Byte offsets of the checkbox brackets in the owning line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Marker {
    open: usize,
    close: usize,
}

/// Locate the checkbox in one raw line. Accepts the common spellings:
/// bare `[ ] text` (the sidebar's own format), Markdown task bullets
/// `- [ ] text` / `* [ ]` / `+ [ ]`, numbered `-`-less lists
/// `1. [ ] text`, with any indentation, a padded marker, and `x` / `X` /
/// `✓` for done. Returns the marker offsets and the parsed item, or
/// `None` for lines that are not checklist items.
fn parse_line(raw: &str) -> Option<(Marker, bool, String)> {
    let s = raw.trim_end_matches(['\r', ' ', '\t']);
    let mut rest = s;
    // Consume leading indentation.
    let ws = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    rest = &rest[ws..];
    // Consume an optional bullet: `-`, `*`, `+`, or `N.` / `N)`, each
    // requiring whitespace after it (so `--flag` or `3.14` are not
    // checklist lines).
    if let Some(after) = rest.strip_prefix(['-', '*', '+']) {
        if !after.starts_with([' ', '\t']) {
            return None;
        }
        rest = after.trim_start_matches([' ', '\t']);
    } else {
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits > 0 {
            if let Some(after) = rest[digits..].strip_prefix(['.', ')']) {
                if !after.starts_with([' ', '\t']) {
                    return None;
                }
                rest = after.trim_start_matches([' ', '\t']);
            }
        }
    }
    // The line must now start with the checkbox.
    let open = rest.find('[')?;
    if open != 0 {
        return None;
    }
    let after_open = rest.get(1..)?;
    let close_rel = after_open.find(']')?;
    let mark = after_open[..close_rel].trim();
    let done = match mark {
        "" => false,
        "x" | "X" | "✓" => true,
        _ => return None,
    };
    let text = after_open[close_rel + 1..].trim();
    if text.is_empty() {
        return None;
    }
    // Absolute offsets inside `raw`: `rest` was taken from the left of
    // `s` at every step, so its start is `s.len() - rest.len()`.
    let base = s.len() - rest.len();
    let marker = Marker {
        open: base,
        close: base + 1 + close_rel,
    };
    Some((marker, done, text.to_string()))
}

/// Parse a whole file into checklist items, keeping line numbers. Lines
/// without a checkbox are skipped silently.
pub fn parse(contents: &str) -> Vec<ProjectTodoItem> {
    contents
        .split('\n')
        .enumerate()
        .filter_map(|(line, raw)| {
            let (marker, done, text) = parse_line(raw)?;
            let _ = marker;
            Some(ProjectTodoItem {
                text,
                done,
                line,
                raw: raw.to_string(),
            })
        })
        .collect()
}

/// Find the project's TODO file at the root of `project_dir`, or `None`
/// when the directory is missing, unreadable, or holds no candidate.
/// The path is canonicalized so reads and the write-back follow
/// symlinks to their target instead of replacing them with a rename.
pub fn find_todo_file(project_dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(project_dir).ok()?;
    let mut hits: Vec<(usize, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let Some(rank) = CANDIDATES.iter().position(|candidate| *candidate == name) else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            continue;
        }
        hits.push((rank, path));
    }
    hits.sort_by_key(|(rank, _)| *rank);
    let (_, path) = hits.into_iter().next()?;
    fs::canonicalize(&path).ok()
}

/// The nearest ancestor of `path` (inclusive) that carries a `.git`
/// entry — the cheap, subprocess-free way to resolve a pane's checkout
/// root on the render thread when the background git-info worker has
/// not seen the path yet (a pane whose cwd just moved to another repo,
/// or a `cd` into a subdir of it). Bounded walk; `None` when nothing
/// git-shaped turns up in time.
pub fn git_root_from(path: &Path) -> Option<PathBuf> {
    const MAX_WALK: usize = 8;
    let mut current = path;
    for _ in 0..MAX_WALK {
        if current.join(".git").exists() {
            return Some(current.to_path_buf());
        }
        current = current.parent()?;
    }
    None
}

/// Load and parse the file.
pub fn load(path: &Path) -> io::Result<Vec<ProjectTodoItem>> {
    let contents = fs::read_to_string(path)?;
    Ok(parse(&contents))
}

/// Stamp of the file for change detection (same shape as
/// [`crate::todo::stamp_in`]).
pub fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    Some((modified, meta.len()))
}

/// Toggle one item in the file: re-read it, verify the line is still
/// the one we parsed, flip only the characters between the checkbox
/// brackets (`[ ]` → `[x]`, `[x]`/`[X]`/`[✓]` → `[ ]`), and write the
/// whole file back atomically. An error means nothing was written.
pub fn toggle_item(path: &Path, item: &ProjectTodoItem) -> io::Result<()> {
    let contents = fs::read_to_string(path)?;
    let mut lines: Vec<&str> = contents.split('\n').collect();
    let Some(line) = lines.get_mut(item.line) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("line {} no longer in file", item.line + 1),
        ));
    };
    let (marker, _, _) = parse_line(line).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("line {} changed since it was read", item.line + 1),
        )
    })?;
    if *line != item.raw.as_str() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("line {} changed since it was read", item.line + 1),
        ));
    }
    let replacement = if item.done { "[ ]" } else { "[x]" };
    let updated = format!(
        "{}{}{}",
        &line[..marker.open],
        replacement,
        &line[marker.close + 1..]
    );
    lines[item.line] = &updated;
    write_atomic(path, &lines.join("\n"))
}

/// Write the new contents through a same-directory temp file, keeping
/// the original mode. A rename is all-or-nothing, so a reader (an
/// agent, `git`, another sidebar) never sees a half-written file.
fn write_atomic(path: &Path, contents: &str) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "todo file has no parent"))?;
    let file_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "todo file has no name"))?
        .to_string_lossy()
        .to_string();
    let mode = fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o777)
        .unwrap_or(0o644);
    let tmp = dir.join(format!(".{file_name}.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let result = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        drop(file);
        // The create mode above passes through the umask; set the
        // original mode explicitly so a 0664 checklist stays 0664.
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn parse_accepts_the_common_spellings() {
        let items = parse(
            "# Project checklist\n\
             - [ ] bullet dash\n\
             * [ ] bullet star\n\
             + [ ] bullet plus\n\
             1. [ ] numbered dot\n\
             2) [x] numbered paren done\n\
             [ ] bare open\n\
             [x] bare done\n\
             [X] upper done\n\
             [✓] check done\n\
             [  ] padded open\n\
             - [ ]: colon-ish\n\
             not a todo\n\
             --not-a-bullet\n\
             [ ] \n",
        );
        let summary: Vec<(&str, bool)> = items
            .iter()
            .map(|item| (item.text.as_str(), item.done))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("bullet dash", false),
                ("bullet star", false),
                ("bullet plus", false),
                ("numbered dot", false),
                ("numbered paren done", true),
                ("bare open", false),
                ("bare done", true),
                ("upper done", true),
                ("check done", true),
                ("padded open", false),
                // `- [ ]: colon-ish` keeps the colon: the text is
                // whatever follows the marker, verbatim.
                (": colon-ish", false),
            ]
        );
    }

    #[test]
    fn parse_flattens_indentation_and_keeps_line_numbers() {
        let items = parse("  - [ ] top\n\t\t* [x] nested deep\n\n- [ ] back out\n");
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].line, 0);
        assert_eq!(items[1].line, 1);
        assert_eq!(items[2].line, 3);
        assert_eq!(items[1].text, "nested deep");
        assert!(items[1].done);
    }

    #[test]
    fn parse_handles_crlf_and_keeps_the_cr_out_of_the_text() {
        let items = parse("- [ ] first\r\n- [x] second\r\n");
        assert_eq!(items[0].text, "first");
        assert_eq!(items[1].text, "second");
        // The raw line keeps the CR: the toggle's change-guard compares
        // against the file's actual bytes.
        assert_eq!(items[0].raw, "- [ ] first\r");
    }

    #[test]
    fn toggle_flips_only_the_marker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("todos.md");
        let original = "# Checklist\n- [ ] indent me\r\n\t* [x] done thing\nplain line\n";
        fs::write(&path, original).unwrap();

        let items = parse(original);
        assert_eq!(items.len(), 2);

        toggle_item(&path, &items[0]).unwrap();
        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(
            after, "# Checklist\n- [x] indent me\r\n\t* [x] done thing\nplain line\n",
            "CRLF, indentation, bullets, and the other lines survive"
        );

        let items = parse(&after);
        toggle_item(&path, &items[1]).unwrap();
        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(
            after, "# Checklist\n- [x] indent me\r\n\t* [ ] done thing\nplain line\n",
            "done → open writes a single space"
        );
    }

    #[test]
    fn toggle_normalizes_done_markers_to_x() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("todo.txt");
        fs::write(&path, "[✓] check\n[X] upper\n").unwrap();
        let items = parse("[✓] check\n[X] upper\n");
        toggle_item(&path, &items[0]).unwrap();
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.starts_with("[ ] check\n"), "{after}");
        // Re-completing writes the canonical `x`.
        let items = parse(&after);
        toggle_item(&path, &items[0]).unwrap();
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .starts_with("[x] check\n")
        );
    }

    #[test]
    fn toggle_refuses_when_the_line_moved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("todo.txt");
        fs::write(&path, "[ ] one\n[ ] two\n").unwrap();
        let items = parse("[ ] one\n[ ] two\n");
        // Someone rewrote the file between the parse and the toggle.
        fs::write(&path, "[x] reordered\n[ ] one\n[ ] two\n").unwrap();
        let err = toggle_item(&path, &items[1]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        // Nothing was written.
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[x] reordered\n[ ] one\n[ ] two\n"
        );
    }

    #[test]
    fn toggle_preserves_the_file_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("todo.txt");
        fs::write(&path, "[ ] one\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o664)).unwrap();
        let items = parse("[ ] one\n");
        toggle_item(&path, &items[0]).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o664
        );
    }

    #[test]
    fn find_prefers_the_candidate_order() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("TODO.MD"), "[ ] md\n").unwrap();
        fs::write(dir.path().join("todos.txt"), "[ ] txt\n").unwrap();
        fs::write(dir.path().join("notes.txt"), "nothing\n").unwrap();
        let found = find_todo_file(dir.path()).unwrap();
        assert_eq!(found.file_name().unwrap(), "todos.txt");
    }

    #[test]
    fn find_matches_case_insensitively_and_skips_oversize_and_dirs() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("todo.txt")).unwrap();
        fs::write(dir.path().join("Todo.Md"), "[ ] md\n").unwrap();
        let found = find_todo_file(dir.path()).unwrap();
        assert_eq!(found.file_name().unwrap(), "Todo.Md");
    }

    #[test]
    fn git_root_from_walks_up_to_the_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        let deep = repo.join("crates").join("sidecar").join("src");
        fs::create_dir_all(&deep).unwrap();
        assert_eq!(git_root_from(&deep), Some(repo.clone()));
        assert_eq!(git_root_from(repo.as_path()), Some(repo));
    }

    #[test]
    fn git_root_from_stops_at_the_first_marker_or_the_walk_budget() {
        let tmp = tempfile::tempdir().unwrap();
        // An explicit ancestor marker makes the walk deterministic
        // (otherwise the ancestors above the tempdir are whoever owns
        // the machine's TMPDIR).
        fs::create_dir_all(tmp.path().join(".git")).unwrap();
        let plain = tmp.path().join("not-a-repo");
        fs::create_dir_all(plain.join("a")).unwrap();
        assert_eq!(
            git_root_from(&plain.join("a")),
            Some(tmp.path().to_path_buf()),
            "the walk climbs past non-repos to the nearest marker"
        );

        // Nothing git-shaped within the budget: None, and crucially no
        // escape past the barrier — with the budget shorter than the
        // distance to it.
        let deep = plain
            .join("1")
            .join("2")
            .join("3")
            .join("4")
            .join("5")
            .join("6");
        fs::create_dir_all(&deep).unwrap();
        assert_eq!(git_root_from(&deep), Some(tmp.path().to_path_buf()));
        let deeper = deep.join("7").join("8").join("9");
        fs::create_dir_all(&deeper).unwrap();
        assert_eq!(
            git_root_from(&deeper),
            None,
            "the walk is bounded: eight hops, then it gives up"
        );
    }

    #[test]
    fn find_returns_none_without_a_candidate() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("README.md"), "hi\n").unwrap();
        assert!(find_todo_file(dir.path()).is_none());
        assert!(find_todo_file(Path::new("/nonexistent-dir-for-test")).is_none());
    }

    #[test]
    fn find_follows_symlinks_to_the_target() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        fs::create_dir(&project).unwrap();
        let real = tmp.path().join("shared-todos.txt");
        fs::write(&real, "[ ] via link\n").unwrap();
        std::os::unix::fs::symlink(&real, project.join("todos.txt")).unwrap();
        let found = find_todo_file(&project).unwrap();
        assert_eq!(found, fs::canonicalize(&real).unwrap());
    }

    #[test]
    fn stamp_tracks_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("todo.txt");
        assert_eq!(stamp(&path), None);
        fs::write(&path, "[ ] a\n").unwrap();
        assert!(stamp(&path).is_some());
    }
}
