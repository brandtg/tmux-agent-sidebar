//! Durable storage for the sidebar's manual TODO lists.
//!
//! The lists live in one plain-text file shared by every sidebar
//! instance (one file per user account, not per window or session).
//! Writes go through an exclusive `flock` and an atomic temp-file
//! rename so concurrent sidebars cannot lose each other's edits and
//! readers never observe a partial write.
//!
//! The file holds one or more named lists, Google-Tasks style: a
//! markdown-style header line (`# Work`) starts a list, and every
//! checkbox line under it belongs to that list. Items before the first
//! header form the implicit default list — a file without headers is
//! byte-for-byte the old single-list format.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::paths;

pub const FILE_NAME: &str = "todos.txt";
const LOCK_NAME: &str = "todos.lock";

/// The label shown for the implicit list of items that sit before the
/// first `#` header (and for a file with no items at all). Rename it
/// by putting a header at the top of the file.
pub const DEFAULT_LIST_NAME: &str = "default";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoItem {
    pub text: String,
    pub done: bool,
}

/// One list: a `# Name` header plus the items under it. The implicit
/// first group (items before any header) has `named: false` and
/// reports [`DEFAULT_LIST_NAME`]; a named group with no items still
/// exists — that is how a hand-written `# Groceries` becomes an empty
/// list to cycle onto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoList {
    pub name: String,
    pub named: bool,
    pub items: Vec<TodoItem>,
}

impl TodoList {
    /// The name the UI shows: the header text, or `default` for the
    /// implicit unnamed group.
    pub fn display_name(&self) -> &str {
        if self.named {
            &self.name
        } else {
            DEFAULT_LIST_NAME
        }
    }
}

/// Resolve the on-disk list path, or `None` when no state directory is
/// available (persistence is disabled and the lists stay in memory).
pub fn todos_path() -> Option<PathBuf> {
    paths::state_dir().map(|dir| dir.join(FILE_NAME))
}

/// Parse the file into its lists, in file order. A header line is a
/// trimmed line of one or more `#` followed by whitespace and a
/// non-empty name; checkbox lines join the list in progress; items
/// before the first header join the implicit default group, which only
/// appears in the output when it has items. Lines without a checkbox
/// or a header are ignored rather than turned into items.
pub fn parse(contents: &str) -> Vec<TodoList> {
    let mut lists: Vec<TodoList> = Vec::new();
    for line in contents.lines() {
        let trimmed = line.trim();
        if let Some(name) = header_name(trimmed) {
            lists.push(TodoList {
                name: name.to_string(),
                named: true,
                items: Vec::new(),
            });
            continue;
        }
        let Some(item) = parse_line(trimmed) else {
            continue;
        };
        if lists.is_empty() {
            lists.push(TodoList {
                name: DEFAULT_LIST_NAME.to_string(),
                named: false,
                items: Vec::new(),
            });
        }
        lists
            .last_mut()
            .expect("a group exists whenever an item parses")
            .items
            .push(item);
    }
    lists
}

/// The list name when `line` is a markdown-style header: one or more
/// `#`, then whitespace, then a non-empty name. `#tag` (no whitespace
/// after the hashes), a bare `#`, and `# ` (empty name) are comments,
/// not headers — matching markdown and the old comment behavior.
fn header_name(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 {
        return None;
    }
    let rest = &line[hashes..];
    let name = rest.trim_start();
    // `trim_start` removed nothing: the hashes run straight into text
    // (`#tag`), which markdown also treats as plain text.
    if name.len() == rest.len() {
        return None;
    }
    let name = name.trim();
    if name.is_empty() { None } else { Some(name) }
}

/// Parse the canonical line format: `[ ] text` for open items and
/// `[✓] text` for done ones. `[x]` / `[X]` are accepted too so a
/// hand-edited file keeps working.
fn parse_line(line: &str) -> Option<TodoItem> {
    let rest = line.strip_prefix('[')?;
    let close = rest.find(']')?;
    let mark = rest[..close].trim();
    let done = match mark {
        "" => false,
        "x" | "X" | "✓" => true,
        _ => return None,
    };
    let text = rest[close + 1..].trim();
    if text.is_empty() {
        return None;
    }
    Some(TodoItem {
        text: text.to_string(),
        done,
    })
}

/// Serialize the lists in file order: each named list gets its
/// `# name` header back (even when empty, so hand-created lists
/// survive), the implicit unnamed group emits bare items so a
/// headerless file stays headerless. Always the canonical `[ ]` /
/// `[✓]` markers.
pub fn serialize(lists: &[TodoList]) -> String {
    let mut out = String::new();
    for list in lists {
        if list.named {
            out.push_str("# ");
            out.push_str(list.name.trim());
            out.push('\n');
        }
        for item in &list.items {
            out.push_str(if item.done { "[✓] " } else { "[ ] " });
            out.push_str(item.text.trim());
            out.push('\n');
        }
    }
    out
}

/// Load the lists for the current user. A missing file means no lists,
/// not an error.
pub fn load() -> io::Result<Vec<TodoList>> {
    match paths::state_dir() {
        Some(dir) => load_in(&dir),
        None => Ok(Vec::new()),
    }
}

/// Stamp of the current list file, used to detect edits made by another
/// sidebar instance.
pub fn stamp() -> Option<(SystemTime, u64)> {
    paths::state_dir().and_then(|dir| stamp_in(&dir))
}

/// Locked read-modify-write against the current user's lists.
pub fn update<F>(f: F) -> io::Result<Vec<TodoList>>
where
    F: FnOnce(&mut Vec<TodoList>),
{
    let Some(dir) = paths::state_dir() else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no state directory available",
        ));
    };
    update_in(&dir, f)
}

pub(crate) fn load_in(dir: &Path) -> io::Result<Vec<TodoList>> {
    let path = dir.join(FILE_NAME);
    match paths::open_read(&path) {
        Ok(mut file) => {
            let mut contents = String::new();
            file.read_to_string(&mut contents)?;
            Ok(parse(&contents))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

pub(crate) fn stamp_in(dir: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(dir.join(FILE_NAME)).ok()?;
    let modified = meta.modified().ok()?;
    Some((modified, meta.len()))
}

pub(crate) fn update_in<F>(dir: &Path, f: F) -> io::Result<Vec<TodoList>>
where
    F: FnOnce(&mut Vec<TodoList>),
{
    create_dir(dir)?;
    let lock = paths::open_read_write_private(&dir.join(LOCK_NAME))?;
    // Best-effort lock: a failed flock degrades to an unlocked write
    // (same policy as the subagent activity lock) instead of failing the
    // user's edit outright.
    let locked = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } == 0;
    let result = (|| {
        let mut lists = load_in(dir)?;
        f(&mut lists);
        write_atomic(dir, &lists)?;
        Ok(lists)
    })();
    if locked {
        unsafe {
            libc::flock(lock.as_raw_fd(), libc::LOCK_UN);
        }
    }
    result
}

fn create_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

fn write_atomic(dir: &Path, lists: &[TodoList]) -> io::Result<()> {
    let path = dir.join(FILE_NAME);
    let tmp = dir.join(format!(".{FILE_NAME}.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        file.write_all(serialize(lists).as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, &path)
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
    fn parse_accepts_canonical_and_hand_edited_markers() {
        let lists = parse(
            "[ ] Buy milk\n\
             [✓] Send the invoice\n\
             [x] lowercase done\n\
             [X] uppercase done\n\
             [  ] padded open\n",
        );
        assert_eq!(
            lists,
            vec![TodoList {
                name: DEFAULT_LIST_NAME.into(),
                named: false,
                items: vec![
                    TodoItem {
                        text: "Buy milk".into(),
                        done: false
                    },
                    TodoItem {
                        text: "Send the invoice".into(),
                        done: true
                    },
                    TodoItem {
                        text: "lowercase done".into(),
                        done: true
                    },
                    TodoItem {
                        text: "uppercase done".into(),
                        done: true
                    },
                    TodoItem {
                        text: "padded open".into(),
                        done: false
                    },
                ],
            }],
        );
    }

    #[test]
    fn parse_ignores_lines_without_a_checkbox_or_header() {
        let lists = parse("#\n[?] unknown\n[]\nnot a todo\n[ ] real\n");
        assert_eq!(
            lists,
            vec![TodoList {
                name: DEFAULT_LIST_NAME.into(),
                named: false,
                items: vec![TodoItem {
                    text: "real".into(),
                    done: false
                }],
            }],
        );
    }

    #[test]
    fn parse_groups_items_under_headers() {
        let lists = parse(
            "[ ] naked\n\
             # Work\n\
             [ ] w1\n\
             [✓] w2\n\
             ## Deep\n\
             [ ] d1\n",
        );
        assert_eq!(
            lists,
            vec![
                TodoList {
                    name: DEFAULT_LIST_NAME.into(),
                    named: false,
                    items: vec![TodoItem {
                        text: "naked".into(),
                        done: false
                    }],
                },
                TodoList {
                    name: "Work".into(),
                    named: true,
                    items: vec![
                        TodoItem {
                            text: "w1".into(),
                            done: false
                        },
                        TodoItem {
                            text: "w2".into(),
                            done: true
                        },
                    ],
                },
                TodoList {
                    name: "Deep".into(),
                    named: true,
                    items: vec![TodoItem {
                        text: "d1".into(),
                        done: false
                    }],
                },
            ],
        );
    }

    #[test]
    fn header_rules_match_markdown_and_old_comments() {
        // `#tag` (no whitespace), a bare `#`, and an empty name are
        // comments; any hash depth with a name is a header; the name is
        // trimmed.
        let lists = parse("#tag\n#\n#  \n# Work\n#   Deep   \n#### Four\n");
        assert_eq!(
            lists,
            vec![
                TodoList {
                    name: "Work".into(),
                    named: true,
                    items: Vec::new(),
                },
                TodoList {
                    name: "Deep".into(),
                    named: true,
                    items: Vec::new(),
                },
                TodoList {
                    name: "Four".into(),
                    named: true,
                    items: Vec::new(),
                },
            ],
        );
    }

    #[test]
    fn parse_of_an_empty_file_has_no_lists() {
        assert_eq!(parse(""), Vec::<TodoList>::new());
        assert_eq!(parse("\n\n"), Vec::<TodoList>::new());
    }

    #[test]
    fn serialize_round_trips_through_parse() {
        let text = "[ ] one\n[✓] two\n# Work\n[ ] three\n# Later\n";
        assert_eq!(serialize(&parse(text)), text);
    }

    #[test]
    fn serialize_keeps_a_headerless_file_headerless() {
        let items = vec![
            TodoItem {
                text: "one".into(),
                done: false,
            },
            TodoItem {
                text: "two".into(),
                done: true,
            },
        ];
        let text = serialize(&[TodoList {
            name: DEFAULT_LIST_NAME.into(),
            named: false,
            items,
        }]);
        assert_eq!(text, "[ ] one\n[✓] two\n");
        assert_eq!(parse(&text)[0].items.len(), 2);
    }

    #[test]
    fn serialize_keeps_empty_named_lists() {
        // A hand-written header with no items under it is a deliberate
        // empty list — the rewrite must not delete it.
        let text = "# Groceries\n";
        assert_eq!(serialize(&parse(text)), text);
    }

    #[test]
    fn display_name_defaults_the_unnamed_group() {
        let unnamed = TodoList {
            name: DEFAULT_LIST_NAME.into(),
            named: false,
            items: Vec::new(),
        };
        assert_eq!(unnamed.display_name(), "default");
        let named = TodoList {
            name: "Work".into(),
            named: true,
            items: Vec::new(),
        };
        assert_eq!(named.display_name(), "Work");
    }

    #[test]
    fn load_missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_in(dir.path()).unwrap(), Vec::<TodoList>::new());
        assert_eq!(stamp_in(dir.path()), None);
    }

    #[test]
    fn update_creates_private_dir_and_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("tmux-agent-sidebar");

        let lists = update_in(&dir, |lists| {
            // A fresh file parses to no lists; the mutator creates the
            // implicit default group itself (mirrors the TUI's
            // ensure-active path).
            lists.push(TodoList {
                name: DEFAULT_LIST_NAME.into(),
                named: false,
                items: vec![TodoItem {
                    text: "first".into(),
                    done: false,
                }],
            });
        })
        .unwrap();
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].items.len(), 1);
        assert_eq!(load_in(&dir).unwrap(), lists);
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(dir.join(FILE_NAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn update_preserves_headers_through_a_mutation() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(FILE_NAME), "[ ] a\n# Work\n[ ] b\n").unwrap();

        update_in(tmp.path(), |lists| {
            if let Some(list) = lists.last_mut() {
                list.items.push(TodoItem {
                    text: "c".into(),
                    done: false,
                });
            }
        })
        .unwrap();

        let contents = fs::read_to_string(tmp.path().join(FILE_NAME)).unwrap();
        assert_eq!(contents, "[ ] a\n# Work\n[ ] b\n[ ] c\n");
    }

    #[test]
    fn load_refuses_a_symlinked_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        fs::write(&target, "[ ] sneaky\n").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(FILE_NAME)).unwrap();

        assert!(load_in(dir.path()).is_err());
    }

    #[test]
    fn concurrent_updates_do_not_lose_items() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        const PER_THREAD: usize = 25;
        std::thread::scope(|scope| {
            for t in 0..2 {
                let dir = &dir;
                scope.spawn(move || {
                    for i in 0..PER_THREAD {
                        update_in(dir, |lists| {
                            if lists.is_empty() {
                                lists.push(TodoList {
                                    name: DEFAULT_LIST_NAME.into(),
                                    named: false,
                                    items: Vec::new(),
                                });
                            }
                            lists[0].items.push(TodoItem {
                                text: format!("t{t}-{i}"),
                                done: false,
                            });
                        })
                        .unwrap();
                    }
                });
            }
        });

        let lists = load_in(&dir).unwrap();
        assert_eq!(lists[0].items.len(), PER_THREAD * 2);
    }

    #[test]
    fn update_toggles_by_index() {
        let dir = tempfile::tempdir().unwrap();
        update_in(dir.path(), |lists| {
            lists.push(TodoList {
                name: DEFAULT_LIST_NAME.into(),
                named: false,
                items: vec![
                    TodoItem {
                        text: "a".into(),
                        done: false,
                    },
                    TodoItem {
                        text: "b".into(),
                        done: false,
                    },
                ],
            });
        })
        .unwrap();

        update_in(dir.path(), |lists| lists[0].items[1].done = true).unwrap();
        let lists = load_in(dir.path()).unwrap();
        assert!(!lists[0].items[0].done);
        assert!(lists[0].items[1].done);
    }
}
