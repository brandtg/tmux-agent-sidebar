//! `todo` subcommand — append to and manage the shared TODO list from
//! scripts, slash commands, and agents.
//!
//! The list is the same plain `todos.txt` the TUI panel edits (one file
//! per user account, not per pane), so anything that can exec the binary
//! can hand work to every open sidebar — no IPC, no daemon. Open sidebars
//! re-parse the file within one refresh tick via the stamp poll.
//!
//! Exit codes follow the house pattern (`spawn`): bad usage exits 2, a
//! runtime failure exits 1 with a stderr line, success exits 0. Indexing
//! is positional against the file *at the time of the call*; concurrent
//! edits between a `list` and a `done` can shift numbers — acceptable for
//! a hand-scale list.

use std::path::Path;

use crate::todo::{TodoItem, TodoList};

const USAGE: &str = "\
usage: tmux-agent-sidebar todo add [--list <name>] <text...>  append one open item
       tmux-agent-sidebar todo list                           print the list (1-based)
       tmux-agent-sidebar todo done <n>                       mark item n done
       tmux-agent-sidebar todo open <n>                       mark item n open
       tmux-agent-sidebar todo rm <n>                         delete item n";

/// Resolve the user's state directory and dispatch. No `TMUX_PANE`
/// requirement: the list is per-user, not per-pane.
pub fn cmd_todo(args: &[String]) -> i32 {
    let Some(dir) = crate::paths::state_dir() else {
        eprintln!("error: no state directory available");
        return 1;
    };
    cmd_todo_in(&dir, args)
}

/// Testable core: operates on an explicit state directory so tests never
/// touch the real `~/.local/state`.
pub(crate) fn cmd_todo_in(dir: &Path, args: &[String]) -> i32 {
    let Some(sub) = args.first().map(String::as_str) else {
        eprintln!("{USAGE}");
        return 2;
    };
    match sub {
        "add" => cmd_add(dir, &args[1..]),
        "list" => cmd_list(dir),
        "done" | "open" | "rm" => cmd_mutate(dir, sub, &args[1..]),
        _ => {
            eprintln!("error: unknown todo subcommand {sub:?}\n{USAGE}");
            2
        }
    }
}

/// Join the args with spaces (so both quoted and bare multi-word calls
/// work), trim, and push one open item. An optional leading `--list
/// <name>` / `-l <name>` / `--list=<name>` targets a named list
/// (creating `# <name>` if it does not exist yet). Silent on success.
fn cmd_add(dir: &Path, args: &[String]) -> i32 {
    let mut target_list: Option<String> = None;
    let mut rest = args;
    if let Some(first) = rest.first().map(String::as_str) {
        if first == "--list" || first == "-l" {
            let Some(name) = rest.get(1) else {
                eprintln!("error: {first} requires a list name\n{USAGE}");
                return 2;
            };
            let trimmed = name
                .replace("\r\n", "\n")
                .replace(['\r', '\n'], " ")
                .trim()
                .to_string();
            if trimmed.is_empty() {
                eprintln!("error: list name is empty\n{USAGE}");
                return 2;
            }
            target_list = Some(trimmed);
            rest = &rest[2..];
        } else if let Some(name) = first.strip_prefix("--list=") {
            let trimmed = name
                .replace("\r\n", "\n")
                .replace(['\r', '\n'], " ")
                .trim()
                .to_string();
            if trimmed.is_empty() {
                eprintln!("error: list name is empty\n{USAGE}");
                return 2;
            }
            target_list = Some(trimmed);
            rest = &rest[1..];
        }
    }
    if rest.first().map(String::as_str) == Some("--") {
        rest = &rest[1..];
    }

    // The file is line-delimited: an embedded `\n`/`\r` would silently
    // split one item into two (or swallow the tail) once re-parsed. The
    // CLI folds them into spaces — a `\r\n` pair into one space — the
    // TUI's add line cannot receive a raw newline, so only this path
    // needs the guard (audit B-56).
    let text = rest
        .join(" ")
        .replace("\r\n", "\n")
        .replace(['\r', '\n'], " ")
        .trim()
        .to_string();
    if text.is_empty() {
        eprintln!("error: todo text is empty\n{USAGE}");
        return 2;
    }
    match crate::todo::update_in(dir, |lists| match target_list {
        Some(name) => {
            if let Some(list) = lists.iter_mut().find(|l| l.display_name() == name) {
                list.items.push(TodoItem { text, done: false });
            } else {
                lists.push(TodoList {
                    name,
                    named: true,
                    items: vec![TodoItem { text, done: false }],
                });
            }
        }
        None => {
            // Append to the end of the file: the last list in order, or
            // the implicit default group when the file is empty.
            if lists.is_empty() {
                lists.push(TodoList {
                    name: crate::todo::DEFAULT_LIST_NAME.into(),
                    named: false,
                    items: Vec::new(),
                });
            }
            lists
                .last_mut()
                .expect("a list exists")
                .items
                .push(TodoItem { text, done: false });
        }
    }) {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// Print the file's structure: `# name` header lines between items,
/// numbered 1-based in file order — the same numbering `done` / `open`
/// / `rm` accept (the n-th checkbox line in the file).
fn cmd_list(dir: &Path) -> i32 {
    match crate::todo::load_in(dir) {
        Ok(lists) => {
            print!("{}", render_list(&lists));
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn render_list(lists: &[TodoList]) -> String {
    let mut out = String::new();
    let mut n = 0;
    for list in lists {
        if list.named {
            out.push_str(&format!("# {}\n", list.name));
        }
        for item in &list.items {
            n += 1;
            let mark = if item.done { "✓" } else { " " };
            out.push_str(&format!("{}. [{mark}] {}\n", n, item.text));
        }
    }
    out
}

/// Apply an index-based mutation under the todo lock. A malformed index
/// is a usage error (exit 2); a well-formed index past the end of the
/// list is a runtime failure (exit 1) detected while holding the lock so
/// the check races with concurrent writers, not the reader.
fn cmd_mutate(dir: &Path, sub: &str, args: &[String]) -> i32 {
    let [arg] = args else {
        eprintln!("error: todo {sub} needs exactly one item number\n{USAGE}");
        return 2;
    };
    let Ok(n) = arg.parse::<usize>() else {
        eprintln!("error: todo {sub} needs a 1-based item number, got {arg:?}\n{USAGE}");
        return 2;
    };

    // `update_in`'s closure cannot fail, so an out-of-range index is
    // reported through this captured flag instead. Skipping the edit
    // leaves the items unchanged; the rewrite of identical content is
    // harmless (the stamp poll re-parses and renders the same list).
    let mut failure = None;
    let result = crate::todo::update_in(dir, |lists| {
        // Indexing is global across the file's lists: item n is the
        // n-th checkbox line, matching `todo list` output.
        let mut seen = 0usize;
        let mut target = None;
        for (li, list) in lists.iter_mut().enumerate() {
            if n >= 1 && n <= seen + list.items.len() {
                target = Some((li, n - seen - 1));
                break;
            }
            seen += list.items.len();
        }
        let Some((li, idx)) = target else {
            let total: usize = lists.iter().map(|l| l.items.len()).sum();
            let plural = if total == 1 { "" } else { "s" };
            failure = Some(format!(
                "no todo item {n} (the file has {} item{plural})",
                total
            ));
            return;
        };
        let item = &mut lists[li].items[idx];
        match sub {
            "done" => item.done = true,
            "open" => item.done = false,
            _ => {
                lists[li].items.remove(idx);
            }
        }
    });
    match result {
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
        Ok(_) => match failure {
            Some(msg) => {
                eprintln!("error: {msg}");
                1
            }
            None => 0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn add_pushes_one_open_item_and_is_silent_on_success() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            cmd_todo_in(dir.path(), &args(&["add", "fix the login bug"])),
            0
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("todos.txt")).unwrap(),
            "[ ] fix the login bug\n"
        );
    }

    #[test]
    fn add_joins_bare_words_and_trims_ends() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            cmd_todo_in(dir.path(), &args(&["add", "ship", "the", "release"])),
            0
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("todos.txt")).unwrap(),
            "[ ] ship the release\n"
        );
        // Interior spacing is preserved; only the ends are trimmed (same
        // normalization as the TUI's add path).
        assert_eq!(
            cmd_todo_in(dir.path(), &args(&["add", "  padded  words  "])),
            0
        );
        assert!(
            crate::todo::load_in(dir.path())
                .unwrap()
                .iter()
                .flat_map(|l| l.items.iter())
                .any(|i| i.text == "padded  words")
        );
    }

    #[test]
    fn add_without_text_is_a_usage_error() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(cmd_todo_in(dir.path(), &args(&["add"])), 2);
        assert_eq!(cmd_todo_in(dir.path(), &args(&["add", "   "])), 2);
    }

    #[test]
    fn add_normalizes_embedded_newlines_to_spaces() {
        // Audit B-56: `todos.txt` is line-delimited, so an embedded
        // `\n`/`\r` in the joined text would inject a second item (or
        // swallow the file's tail on re-parse). The CLI folds them into
        // spaces and the item stays one line.
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            cmd_todo_in(
                dir.path(),
                &args(&["add", "line one\nline two\r\nline three"])
            ),
            0
        );
        let lists = crate::todo::load_in(dir.path()).unwrap();
        assert_eq!(lists.len(), 1, "one list");
        assert_eq!(lists[0].items.len(), 1, "one item, not three");
        assert_eq!(lists[0].items[0].text, "line one line two line three");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("todos.txt")).unwrap(),
            "[ ] line one line two line three\n"
        );
    }

    #[test]
    fn unknown_or_missing_subcommand_is_a_usage_error() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(cmd_todo_in(dir.path(), &args(&[])), 2);
        assert_eq!(cmd_todo_in(dir.path(), &args(&["frobnicate"])), 2);
    }

    #[test]
    fn list_numbers_items_one_based_across_lists() {
        let lists = vec![
            TodoList {
                name: crate::todo::DEFAULT_LIST_NAME.into(),
                named: false,
                items: vec![
                    TodoItem {
                        text: "first".into(),
                        done: false,
                    },
                    TodoItem {
                        text: "second".into(),
                        done: true,
                    },
                ],
            },
            TodoList {
                name: "Work".into(),
                named: true,
                items: vec![TodoItem {
                    text: "third".into(),
                    done: false,
                }],
            },
        ];
        assert_eq!(
            render_list(&lists),
            "1. [ ] first\n2. [✓] second\n# Work\n3. [ ] third\n"
        );
    }

    #[test]
    fn list_of_nothing_prints_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(cmd_todo_in(dir.path(), &args(&["list"])), 0);
        assert_eq!(render_list(&[]), "");
    }

    #[test]
    fn done_open_and_rm_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(cmd_todo_in(dir.path(), &args(&["add", "a"])), 0);
        assert_eq!(cmd_todo_in(dir.path(), &args(&["add", "b"])), 0);

        assert_eq!(cmd_todo_in(dir.path(), &args(&["done", "1"])), 0);
        assert_eq!(
            crate::todo::load_in(dir.path()).unwrap(),
            vec![TodoList {
                name: crate::todo::DEFAULT_LIST_NAME.into(),
                named: false,
                items: vec![
                    TodoItem {
                        text: "a".into(),
                        done: true,
                    },
                    TodoItem {
                        text: "b".into(),
                        done: false,
                    },
                ],
            }],
        );

        assert_eq!(cmd_todo_in(dir.path(), &args(&["open", "1"])), 0);
        assert_eq!(
            crate::todo::load_in(dir.path()).unwrap(),
            vec![TodoList {
                name: crate::todo::DEFAULT_LIST_NAME.into(),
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
            }],
        );

        assert_eq!(cmd_todo_in(dir.path(), &args(&["rm", "1"])), 0);
        assert_eq!(
            crate::todo::load_in(dir.path()).unwrap(),
            vec![TodoList {
                name: crate::todo::DEFAULT_LIST_NAME.into(),
                named: false,
                items: vec![TodoItem {
                    text: "b".into(),
                    done: false,
                },],
            }],
        );
    }

    #[test]
    fn add_appends_to_the_last_list_and_keeps_headers() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("todos.txt"), "# Work\n[ ] w\n").unwrap();
        assert_eq!(cmd_todo_in(dir.path(), &args(&["add", "later"])), 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("todos.txt")).unwrap(),
            "# Work\n[ ] w\n[ ] later\n"
        );
    }

    #[test]
    fn add_with_list_targets_existing_list_or_creates_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("todos.txt"),
            "# Work\n[ ] w1\n# Home\n[ ] h1\n",
        )
        .unwrap();

        assert_eq!(
            cmd_todo_in(dir.path(), &args(&["add", "--list", "Work", "w2"])),
            0
        );
        assert_eq!(
            cmd_todo_in(dir.path(), &args(&["add", "-l", "Home", "h2"])),
            0
        );
        assert_eq!(
            cmd_todo_in(dir.path(), &args(&["add", "--list=Errands", "milk"])),
            0
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("todos.txt")).unwrap(),
            "# Work\n[ ] w1\n[ ] w2\n# Home\n[ ] h1\n[ ] h2\n# Errands\n[ ] milk\n"
        );
    }

    #[test]
    fn add_with_list_rejects_missing_or_empty_name() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(cmd_todo_in(dir.path(), &args(&["add", "--list"])), 2);
        assert_eq!(
            cmd_todo_in(dir.path(), &args(&["add", "--list", "  ", "item"])),
            2
        );
        assert_eq!(
            cmd_todo_in(dir.path(), &args(&["add", "--list=", "item"])),
            2
        );
        assert_eq!(
            cmd_todo_in(dir.path(), &args(&["add", "--list", "Work"])),
            2
        );
    }

    #[test]
    fn mutation_indexes_across_lists() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("todos.txt"),
            "[ ] a\n# Work\n[ ] w1\n[ ] w2\n",
        )
        .unwrap();

        // Global numbering: item 3 is the second Work item.
        assert_eq!(cmd_todo_in(dir.path(), &args(&["done", "3"])), 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("todos.txt")).unwrap(),
            "[ ] a\n# Work\n[ ] w1\n[✓] w2\n"
        );

        // Removing item 2 leaves the numbering contiguous.
        assert_eq!(cmd_todo_in(dir.path(), &args(&["rm", "2"])), 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("todos.txt")).unwrap(),
            "[ ] a\n# Work\n[✓] w2\n"
        );

        // Out of range reports the whole-file count.
        assert_eq!(cmd_todo_in(dir.path(), &args(&["done", "9"])), 1);
    }

    #[test]
    fn mutation_rejects_bad_indexes() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(cmd_todo_in(dir.path(), &args(&["add", "a"])), 0);

        // Malformed: usage error.
        assert_eq!(cmd_todo_in(dir.path(), &args(&["done"])), 2);
        assert_eq!(cmd_todo_in(dir.path(), &args(&["done", "1", "2"])), 2);
        assert_eq!(cmd_todo_in(dir.path(), &args(&["rm", "x"])), 2);
        // Well-formed but out of range: runtime failure.
        assert_eq!(cmd_todo_in(dir.path(), &args(&["open", "0"])), 1);
        assert_eq!(cmd_todo_in(dir.path(), &args(&["done", "2"])), 1);
        // The list survived all of it unchanged.
        assert_eq!(
            crate::todo::load_in(dir.path()).unwrap(),
            vec![TodoList {
                name: crate::todo::DEFAULT_LIST_NAME.into(),
                named: false,
                items: vec![TodoItem {
                    text: "a".into(),
                    done: false,
                },],
            }],
        );
    }
}
