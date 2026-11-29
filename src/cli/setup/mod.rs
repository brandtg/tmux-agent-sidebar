//! `setup` subcommand — prints required hooks and ready-to-paste config
//! snippets for Claude Code and Codex as JSON on stdout. Pure generator:
//! reads only the adapter `HOOK_REGISTRATIONS` tables, never the user's
//! config files.

use std::path::PathBuf;

use crate::adapter::HookRegistration;
use crate::adapter::antigravity::AntigravityAdapter;
use crate::adapter::claude::ClaudeAdapter;
use crate::adapter::codex::CodexAdapter;
use crate::adapter::hermes::HermesAdapter;
use crate::tmux::ANTIGRAVITY_AGENT;

#[allow(dead_code)]
const _CLAUDE_TABLE_REACHABLE: &[HookRegistration] = ClaudeAdapter::HOOK_REGISTRATIONS;
#[allow(dead_code)]
const _CODEX_TABLE_REACHABLE: &[HookRegistration] = CodexAdapter::HOOK_REGISTRATIONS;
#[allow(dead_code)]
const _HERMES_TABLE_REACHABLE: &[HookRegistration] = HermesAdapter::HOOK_REGISTRATIONS;
#[allow(dead_code)]
const _ANTIGRAVITY_TABLE_REACHABLE: &[HookRegistration] = AntigravityAdapter::HOOK_REGISTRATIONS;

/// POSIX-quote a string for safe use as a single shell argument.
///
/// Fast path: when the string consists only of characters that bash does
/// not interpret specially, it is returned as-is. This matters for the
/// common case (`/Users/alice/.../hook.sh`) because aggressive quoting
/// would suppress tilde expansion on the fallback path
/// `~/.tmux/plugins/tmux-agent-sidebar/hook.sh` and break the emitted
/// hook commands. This mirrors Python's `shlex.quote` behaviour.
///
/// Slow path: wrap the value in single quotes and escape any internal
/// single quotes as `'\''`. Safe for paths containing spaces, `$`, `;`,
/// backticks, and other shell metacharacters.
pub(crate) fn shell_quote(s: &str) -> String {
    fn is_safe(c: char) -> bool {
        c.is_ascii_alphanumeric()
            || matches!(c, '/' | '-' | '_' | '.' | '~' | '+' | '=' | ',' | '@' | ':')
    }
    if !s.is_empty() && s.chars().all(is_safe) {
        return s.to_string();
    }

    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Build the `bash <hook_script> <agent> <event>` command string with
/// proper POSIX quoting so arbitrary installation paths are safe.
fn format_hook_command(hook_script: &str, agent: &str, event: &str) -> String {
    format!("bash {} {} {}", shell_quote(hook_script), agent, event)
}

/// Build the ready-to-paste `{ "hooks": { ... } }` JSON block for a single
/// agent. Returns `None` for unknown agent names.
///
/// Reads **only** from the adapter's `HOOK_REGISTRATIONS` table and
/// `AgentEventKind::external_name()` — no hook identity is duplicated here.
/// When `HookRegistration.matcher` is `None`, the snippet uses the empty
/// string `""` (matching Claude/Codex's "any tool" convention).
///
/// Antigravity is the exception: its `hooks.json` has no `"hooks"` wrapper
/// (top-level keys are hook names), so [`build_antigravity_snippet`]
/// returns the file root directly.
pub(crate) fn build_agent_snippet(agent: &str, hook_script: &str) -> Option<serde_json::Value> {
    let agent = crate::event::canonical_agent_name(agent).unwrap_or(agent);
    let table: &[HookRegistration] = match agent {
        "claude" => ClaudeAdapter::HOOK_REGISTRATIONS,
        "codex" => CodexAdapter::HOOK_REGISTRATIONS,
        "hermes" => HermesAdapter::HOOK_REGISTRATIONS,
        ANTIGRAVITY_AGENT => return Some(build_antigravity_snippet(hook_script)),
        _ => return None,
    };

    let mut hooks = serde_json::Map::new();
    for reg in table {
        let matcher = reg.matcher.unwrap_or("");
        let command = format_hook_command(hook_script, agent, reg.cli_event_name());
        let entry = serde_json::json!({
            "matcher": matcher,
            "hooks": [
                { "type": "command", "command": command }
            ],
        });
        let arr = hooks
            .entry(reg.trigger.to_string())
            .or_insert_with(|| serde_json::Value::Array(Vec::new()))
            .as_array_mut()
            .expect("trigger entry must be an array");
        arr.push(entry);
    }

    Some(serde_json::json!({ "hooks": serde_json::Value::Object(hooks) }))
}

/// Top-level hook name under which the sidebar's registrations live in
/// Antigravity's `hooks.json` (that file's keys are hook names, not a
/// `hooks` object).
pub(crate) const ANTIGRAVITY_HOOK_NAME: &str = "tmux-agent-sidebar";

/// Whether an Antigravity trigger uses the `{matcher, hooks: [...]}`
/// wrapper. Per the upstream docs, `PreToolUse`/`PostToolUse` entries are
/// matcher groups while `SessionStart`/`PreInvocation`/`PostInvocation`/
/// `Stop` are plain handler lists.
fn is_antigravity_matcher_trigger(trigger: &str) -> bool {
    matches!(trigger, "PreToolUse" | "PostToolUse")
}

/// Build the ready-to-paste Antigravity `hooks.json` content.
///
/// Unlike Claude/Codex, Antigravity's `hooks.json` maps **hook names** to
/// their event configurations — there is no `"hooks"` wrapper — and
/// non-tool events take a plain handler list instead of matcher groups
/// (see `is_antigravity_matcher_trigger`). Generated from the same
/// `HOOK_REGISTRATIONS` table as every other agent.
pub(crate) fn build_antigravity_snippet(hook_script: &str) -> serde_json::Value {
    let mut events = serde_json::Map::new();
    for reg in AntigravityAdapter::HOOK_REGISTRATIONS {
        let command = format_hook_command(hook_script, ANTIGRAVITY_AGENT, reg.cli_event_name());
        let entry = if is_antigravity_matcher_trigger(reg.trigger) {
            serde_json::json!([
                {
                    "matcher": reg.matcher.unwrap_or(""),
                    "hooks": [ { "type": "command", "command": command } ],
                }
            ])
        } else {
            serde_json::json!([ { "type": "command", "command": command } ])
        };
        events.insert(reg.trigger.to_string(), entry);
    }

    serde_json::json!({ ANTIGRAVITY_HOOK_NAME: serde_json::Value::Object(events) })
}

/// Quote a string as a YAML double-quoted scalar so shell quoting inside the
/// hook command survives the paste into `config.yaml`.
fn yaml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Build the ready-to-paste `hooks:` YAML block for Hermes' `config.yaml`.
///
/// Hermes shell hooks are declared per upstream event name (`pre_llm_call`,
/// `post_tool_call`, …) and receive the sidebar event as part of the command
/// arguments, so the block is generated from the same `HOOK_REGISTRATIONS`
/// table as the JSON snippets. `matcher` is omitted — Hermes only applies
/// matchers to pre/post tool events and the sidebar wants every tool.
///
/// The emitted command strings must be mirrored verbatim into
/// `~/.hermes/shell-hooks-allowlist.json` (consent is keyed on the exact
/// command) — see the hermes setup docs.
pub(crate) fn build_hermes_yaml_snippet(hook_script: &str) -> String {
    let mut out = String::from("hooks:\n");
    for reg in HermesAdapter::HOOK_REGISTRATIONS {
        let command = format_hook_command(hook_script, "hermes", reg.cli_event_name());
        out.push_str(&format!(
            "  {}:\n    - command: {}\n",
            reg.trigger,
            yaml_quote(&command)
        ));
    }
    out
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct HookSpec {
    trigger: String,
    matcher: String,
    command: String,
}

#[allow(dead_code)]
fn normalize_matcher(value: Option<&serde_json::Value>) -> String {
    value.and_then(|v| v.as_str()).unwrap_or("").to_string()
}

#[allow(dead_code)]
fn collect_hook_specs(config: &serde_json::Value) -> Vec<HookSpec> {
    let Some(hooks) = config.get("hooks").and_then(serde_json::Value::as_object) else {
        return Vec::new();
    };

    let mut specs = Vec::new();
    for (trigger, entries) in hooks {
        let Some(entries) = entries.as_array() else {
            continue;
        };
        for entry in entries {
            let matcher = normalize_matcher(entry.get("matcher"));
            let Some(actions) = entry.get("hooks").and_then(serde_json::Value::as_array) else {
                continue;
            };
            for action in actions {
                if action.get("type").and_then(serde_json::Value::as_str) != Some("command") {
                    continue;
                }
                let command = action
                    .get("command")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_string();
                specs.push(HookSpec {
                    trigger: trigger.clone(),
                    matcher: matcher.clone(),
                    command,
                });
            }
        }
    }

    specs
}

#[allow(dead_code)]
fn collect_antigravity_hook_specs(config: &serde_json::Value) -> Vec<HookSpec> {
    let Some(root) = config.as_object() else {
        return Vec::new();
    };
    let mut specs = Vec::new();
    for (_hook_name, hook_cfg) in root {
        let Some(events) = hook_cfg.as_object() else {
            continue;
        };
        if events.get("enabled").and_then(serde_json::Value::as_bool) == Some(false) {
            continue;
        }
        for (trigger, entries) in events {
            let Some(entries) = entries.as_array() else {
                continue;
            };
            if is_antigravity_matcher_trigger(trigger) {
                for entry in entries {
                    let matcher = normalize_matcher(entry.get("matcher"));
                    let Some(actions) = entry.get("hooks").and_then(serde_json::Value::as_array)
                    else {
                        continue;
                    };
                    for action in actions {
                        let is_command = action
                            .get("type")
                            .and_then(serde_json::Value::as_str)
                            .is_none_or(|t| t == "command");
                        if !is_command {
                            continue;
                        }
                        let command = action
                            .get("command")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        specs.push(HookSpec {
                            trigger: trigger.clone(),
                            matcher: matcher.clone(),
                            command,
                        });
                    }
                }
            } else {
                for action in entries {
                    let is_command = action
                        .get("type")
                        .and_then(serde_json::Value::as_str)
                        .is_none_or(|t| t == "command");
                    if !is_command {
                        continue;
                    }
                    let command = action
                        .get("command")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    specs.push(HookSpec {
                        trigger: trigger.clone(),
                        matcher: String::new(),
                        command,
                    });
                }
            }
        }
    }
    specs
}

#[allow(dead_code)]
fn collect_hook_specs_for_agent(agent: &str, config: &serde_json::Value) -> Vec<HookSpec> {
    let canonical = crate::event::canonical_agent_name(agent).unwrap_or(agent);
    if canonical == ANTIGRAVITY_AGENT {
        collect_antigravity_hook_specs(config)
    } else {
        collect_hook_specs(config)
    }
}

/// Return the trigger names that are required by `agent` but missing from
/// `current_config`.
///
/// Comparison uses `trigger`, `matcher`, and the canonicalized hook command.
/// The command path is resolved through `std::fs::canonicalize` so a
/// symlinked plugin directory (`~/.tmux/plugins/tmux-agent-sidebar/hook.sh`
/// → `~/Programming/tmux-agent-sidebar/hook.sh`) still compares equal, while
/// configs pointing at a stale or renamed checkout canonicalize to a
/// different real path (or fail to canonicalize at all) and are flagged as
/// missing.
#[allow(dead_code)]
pub(crate) fn missing_hooks(
    agent: &str,
    current_config: &serde_json::Value,
    hook_script: &str,
) -> Vec<String> {
    let Some(expected) = build_agent_snippet(agent, hook_script) else {
        return Vec::new();
    };

    let expected = collect_hook_specs_for_agent(agent, &expected);
    let actual: std::collections::HashSet<HookSpec> =
        collect_hook_specs_for_agent(agent, current_config)
            .into_iter()
            .map(normalize_hook_spec)
            .collect();

    let mut missing = Vec::new();
    let mut seen_triggers = std::collections::BTreeSet::new();
    for spec in expected {
        let key = normalize_hook_spec(spec.clone());
        if actual.contains(&key) || !seen_triggers.insert(spec.trigger.clone()) {
            continue;
        }
        missing.push(spec.trigger);
    }
    missing
}

/// Normalize a hook spec so path drift that still points at the same file
/// (e.g. via a plugin-dir symlink) compares equal, while a broken or stale
/// path stays distinct.
fn normalize_hook_spec(mut spec: HookSpec) -> HookSpec {
    spec.command = normalize_hook_command(&spec.command);
    spec
}

/// Canonicalize the script path inside a `bash <path> <args...>` command.
/// Paths that fail to canonicalize (missing file, unresolved `~`) are
/// returned with tilde expansion only, so a stale config does not collapse
/// onto the expected command by accident.
///
/// `format_hook_command` POSIX-quotes paths that contain spaces or other
/// shell metacharacters (e.g. `bash '/path with spaces/hook.sh' …`), so
/// the parser must understand single-quoted scripts — splitting on raw
/// spaces would treat `'/path` as the script and break canonicalization
/// for exactly the installs that need quoting.
fn normalize_hook_command(cmd: &str) -> String {
    let Some((head, rest)) = cmd.split_once(' ') else {
        return cmd.to_string();
    };
    let rest = rest.trim_start_matches(' ');

    let (script, tail) = if let Some(after) = rest.strip_prefix('\'') {
        // POSIX single-quoted: the next `'` ends the script. We do not
        // try to honour the `'\''` escape sequence — paths containing a
        // literal single quote are vanishingly rare and not worth the
        // complexity here.
        match after.find('\'') {
            Some(end) => (
                after[..end].to_string(),
                after[end + 1..].trim_start_matches(' ').to_string(),
            ),
            None => return cmd.to_string(),
        }
    } else if let Some(after) = rest.strip_prefix('"') {
        match after.find('"') {
            Some(end) => (
                after[..end].to_string(),
                after[end + 1..].trim_start_matches(' ').to_string(),
            ),
            None => return cmd.to_string(),
        }
    } else {
        match rest.split_once(' ') {
            Some((s, t)) => (s.to_string(), t.to_string()),
            None => (rest.to_string(), String::new()),
        }
    };

    let expanded = expand_home_tilde(&script);
    let resolved = std::fs::canonicalize(&expanded)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or(expanded);
    // Re-quote with the same rules `format_hook_command` uses so the
    // expected and actual specs compare equal byte-for-byte.
    let quoted = shell_quote(&resolved);
    if tail.is_empty() {
        format!("{} {}", head, quoted)
    } else {
        format!("{} {} {}", head, quoted, tail)
    }
}

/// Minimal `~/`-to-`$HOME` expansion so we can normalize config commands
/// without pulling in a shellexpand dep.
fn expand_home_tilde(path: &str) -> String {
    let Some(rest) = path.strip_prefix("~/") else {
        return path.to_string();
    };
    let Some(home) = std::env::var_os("HOME") else {
        return path.to_string();
    };
    let mut p = std::path::PathBuf::from(home);
    p.push(rest);
    p.to_string_lossy().into_owned()
}

#[allow(dead_code)]
pub(crate) fn has_missing_hooks(
    agent: &str,
    current_config: &serde_json::Value,
    hook_script: &str,
) -> bool {
    !missing_hooks(agent, current_config, hook_script).is_empty()
}

/// Build the full setup output: version, resolved hook script path,
/// and a per-agent object containing `config_path`, the normalized
/// `hooks[]` array, and the ready-to-paste `snippet`.
///
/// Pure function. `hook_script` is passed in so tests can pin it.
pub(crate) fn build_setup_output(hook_script: &str) -> serde_json::Value {
    let claude = build_agent_entry(
        "claude",
        "~/.claude/settings.json",
        ClaudeAdapter::HOOK_REGISTRATIONS,
        hook_script,
    );
    let codex = build_agent_entry(
        "codex",
        "~/.codex/hooks.json",
        CodexAdapter::HOOK_REGISTRATIONS,
        hook_script,
    );
    // Hermes config is YAML, not JSON, so its entry additionally carries the
    // ready-to-paste `hooks:` block under `yaml_snippet`.
    let hermes = serde_json::json!({
        "config_path": "~/.hermes/config.yaml",
        "hooks": HermesAdapter::HOOK_REGISTRATIONS.iter().map(|reg| {
            serde_json::json!({
                "trigger": reg.trigger,
                "matcher": serde_json::Value::Null,
                "event": reg.cli_event_name(),
                "command": format_hook_command(hook_script, "hermes", reg.cli_event_name()),
            })
        }).collect::<Vec<_>>(),
        "snippet": build_agent_snippet("hermes", hook_script)
            .expect("hermes must be handled by build_agent_snippet"),
        "yaml_snippet": build_hermes_yaml_snippet(hook_script),
    });
    // Antigravity's snippet is the hooks.json root (hook-name keys, no
    // `hooks` wrapper), so its entry is built directly instead of through
    // `build_agent_entry`.
    let antigravity = serde_json::json!({
        "config_path": "~/.gemini/config/hooks.json",
        "hook_name": ANTIGRAVITY_HOOK_NAME,
        "hooks": AntigravityAdapter::HOOK_REGISTRATIONS.iter().map(|reg| {
            serde_json::json!({
                "trigger": reg.trigger,
                "matcher": serde_json::Value::Null,
                "event": reg.cli_event_name(),
                "command": format_hook_command(hook_script, ANTIGRAVITY_AGENT, reg.cli_event_name()),
            })
        }).collect::<Vec<_>>(),
        "snippet": build_antigravity_snippet(hook_script),
    });

    serde_json::json!({
        "version": crate::VERSION,
        "hook_script": hook_script,
        "agents": {
            "claude": claude,
            "codex": codex,
            "hermes": hermes,
            "antigravity": antigravity,
        },
    })
}

fn build_agent_entry(
    agent: &str,
    config_path: &str,
    table: &[HookRegistration],
    hook_script: &str,
) -> serde_json::Value {
    let hooks: Vec<serde_json::Value> = table
        .iter()
        .map(|reg| {
            let command = format_hook_command(hook_script, agent, reg.cli_event_name());
            serde_json::json!({
                "trigger": reg.trigger,
                "matcher": match reg.matcher {
                    Some(m) => serde_json::Value::String(m.to_string()),
                    None => serde_json::Value::Null,
                },
                "event": reg.cli_event_name(),
                "command": command,
            })
        })
        .collect();

    let snippet = build_agent_snippet(agent, hook_script)
        .expect("agent name hardcoded above, must match build_agent_snippet");

    serde_json::json!({
        "config_path": config_path,
        "hooks": hooks,
        "snippet": snippet,
    })
}

/// Result of attempting to locate `hook.sh` relative to the running binary.
/// The `detected` flag is `false` when the resolver could not find an
/// actual file on disk and had to return the README fallback — callers
/// should warn the user in that case because the emitted commands will be
/// wrong for non-default installs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedHookScript {
    pub path: String,
    pub detected: bool,
}

const FALLBACK_HOOK_SCRIPT: &str = "~/.tmux/plugins/tmux-agent-sidebar/hook.sh";

/// Resolve the absolute path of `hook.sh` to embed in the generated
/// commands. Strategy:
///
/// 1. `std::env::current_exe()` → get the running binary path.
/// 2. Walk up at most 3 directories from its parent, checking for a
///    sibling `hook.sh` at each level. Matches the two layouts the
///    project already supports:
///      - `<plugin>/bin/tmux-agent-sidebar` → `<plugin>/hook.sh`
///      - `<plugin>/target/release/tmux-agent-sidebar` → `<plugin>/hook.sh`
/// 3. Fallback: the literal string `~/.tmux/plugins/tmux-agent-sidebar/hook.sh`
///    (tilde intentionally not expanded, matches README).
///
/// When step 1 or 2 succeeds, `detected = true`. When step 3 kicks in,
/// `detected = false` and `cmd_setup` surfaces a stderr warning. Never
/// panics.
pub(crate) fn resolve_hook_script() -> ResolvedHookScript {
    walk_up_from_exe(3, |dir| {
        let candidate = dir.join("hook.sh");
        candidate
            .is_file()
            .then(|| candidate.to_string_lossy().into_owned())
    })
    .map(|path| ResolvedHookScript {
        path,
        detected: true,
    })
    .unwrap_or_else(|| ResolvedHookScript {
        path: FALLBACK_HOOK_SCRIPT.to_string(),
        detected: false,
    })
}

/// Walk up from the running binary (`current_exe()`) and invoke `probe`
/// at each ancestor directory, stopping at the first non-`None` result
/// or after `max_depth` steps. Returns `None` when the executable path
/// cannot be resolved (e.g. exotic platforms) — callers must be prepared
/// to fall back gracefully. Used by `resolve_hook_script` and by
/// `notices::plugin_root_from_exe` so the upward-walk loop lives in one
/// place.
pub(crate) fn walk_up_from_exe<F, T>(max_depth: usize, mut probe: F) -> Option<T>
where
    F: FnMut(&std::path::Path) -> Option<T>,
{
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent()?.to_path_buf();
    for _ in 0..=max_depth {
        if let Some(value) = probe(&dir) {
            return Some(value);
        }
        dir = dir.parent()?.to_path_buf();
    }
    None
}

/// Return the default config path for `agent` under the current user's home.
#[allow(dead_code)]
pub(crate) fn config_path_for_agent(agent: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let home = PathBuf::from(home);
    let agent = crate::event::canonical_agent_name(agent).unwrap_or(agent);
    match agent {
        "claude" => Some(home.join(".claude/settings.json")),
        "codex" => Some(home.join(".codex/hooks.json")),
        "hermes" => Some(home.join(".hermes/config.yaml")),
        "antigravity" => {
            // The plugin entry script auto-installs a bundled hooks.json
            // (generated into the cache dir, symlinked under
            // `~/.gemini/config/plugins/tmux-agent-sidebar`) and agy only
            // fires hooks from that bundle — the manual
            // `~/.gemini/config/hooks.json` the user may never have
            // touched is irrelevant once the bundle exists (audit B-25).
            // Prefer the bundle so the missing-hooks check inspects what
            // actually runs.
            let bundle = home.join(".gemini/config/plugins/tmux-agent-sidebar/hooks.json");
            if bundle.is_file() {
                Some(bundle)
            } else {
                Some(home.join(".gemini/config/hooks.json"))
            }
        }
        _ => None,
    }
}

/// Split a trimmed YAML mapping line into `(key, raw_value)` on the first `:`
/// that terminates the line or is followed by ASCII whitespace.
#[allow(dead_code)]
fn parse_yaml_mapping_key(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b':' && (idx + 1 == bytes.len() || bytes[idx + 1].is_ascii_whitespace()) {
            let key = line[..idx].trim();
            if key.is_empty() {
                return None;
            }
            let val = line[idx + 1..].trim();
            return Some((key, val));
        }
    }
    None
}

/// Strip a YAML list item prefix (`-` alone or `- <rest>`).
#[allow(dead_code)]
fn strip_yaml_list_marker(trimmed: &str) -> Option<&str> {
    if trimmed == "-" {
        Some("")
    } else {
        trimmed.strip_prefix("- ").map(str::trim_start)
    }
}

/// Parse a YAML scalar (double-quoted, single-quoted, or unquoted with
/// optional `#` inline comment) into its string value.
#[allow(dead_code)]
fn parse_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => break,
                },
                '"' => break,
                other => out.push(other),
            }
        }
        return out;
    }
    if let Some(rest) = s.strip_prefix('\'') {
        let mut out = String::new();
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    out.push('\'');
                } else {
                    break;
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if s.starts_with('#') {
        return String::new();
    }
    // Strip an inline YAML comment (`#` preceded by whitespace).
    let mut prev_ws = false;
    for (idx, c) in s.char_indices() {
        if c == '#' && prev_ws {
            return s[..idx].trim_end().to_string();
        }
        prev_ws = c.is_whitespace();
    }
    s.to_string()
}

#[allow(dead_code)]
fn apply_hermes_item_field(
    key: &str,
    raw_val: &str,
    command: &mut Option<String>,
    matcher: &mut String,
) {
    match parse_yaml_scalar(key).as_str() {
        "command" => *command = Some(parse_yaml_scalar(raw_val)),
        "matcher" => *matcher = parse_yaml_scalar(raw_val),
        _ => {}
    }
}

/// Parse the `hooks:` block from Hermes' YAML config (`~/.hermes/config.yaml`)
/// into the JSON shape [`collect_hook_specs`] expects so [`missing_hooks`] can
/// inspect real Hermes configs without pulling in a YAML dependency.
///
/// Handles the YAML subset Hermes configs use: a top-level `hooks:` mapping,
/// trigger keys at arbitrary indentation, single-line and multi-line list
/// entries (`- command: ...`, optional `matcher: ...`), double-quoted (with
/// `\"` / `\\` escapes), single-quoted (with `''` escapes), and unquoted
/// scalars, plus full-line and inline `#` comments. Returns `Value::Null` when
/// no `hooks:` block is present.
#[allow(dead_code)]
pub(crate) fn parse_hermes_yaml_config(yaml: &str) -> serde_json::Value {
    let mut in_hooks = false;
    let mut trigger_indent: Option<usize> = None;
    let mut current_trigger: Option<String> = None;
    let mut current_command: Option<String> = None;
    let mut current_matcher = String::new();
    let mut hooks = serde_json::Map::new();

    let flush_item = |hooks: &mut serde_json::Map<String, serde_json::Value>,
                      trigger: &Option<String>,
                      command: &mut Option<String>,
                      matcher: &mut String| {
        let Some(cmd) = command.take() else {
            matcher.clear();
            return;
        };
        let Some(trig) = trigger.as_ref() else {
            matcher.clear();
            return;
        };
        let entry = serde_json::json!({
            "matcher": std::mem::take(matcher),
            "hooks": [
                { "type": "command", "command": cmd }
            ],
        });
        hooks
            .entry(trig.clone())
            .or_insert_with(|| serde_json::Value::Array(Vec::new()))
            .as_array_mut()
            .expect("trigger entry must be an array")
            .push(entry);
    };

    for raw_line in yaml.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();

        if !in_hooks {
            if indent == 0
                && let Some((key, val)) = parse_yaml_mapping_key(trimmed)
                && parse_yaml_scalar(key) == "hooks"
                && parse_yaml_scalar(val).is_empty()
            {
                in_hooks = true;
            }
            continue;
        }

        // Left the top-level `hooks:` block.
        if indent == 0 {
            flush_item(
                &mut hooks,
                &current_trigger,
                &mut current_command,
                &mut current_matcher,
            );
            break;
        }

        let t_indent = *trigger_indent.get_or_insert(indent);
        // A list item under the active trigger (`- ...` is legal at either the
        // trigger's own indent or deeper in YAML).
        if let Some(after_dash) = strip_yaml_list_marker(trimmed) {
            if current_trigger.is_some() {
                flush_item(
                    &mut hooks,
                    &current_trigger,
                    &mut current_command,
                    &mut current_matcher,
                );
                if let Some((key, val)) = parse_yaml_mapping_key(after_dash) {
                    apply_hermes_item_field(key, val, &mut current_command, &mut current_matcher);
                }
            }
            continue;
        }

        // Trigger header at `t_indent`.
        if indent == t_indent {
            flush_item(
                &mut hooks,
                &current_trigger,
                &mut current_command,
                &mut current_matcher,
            );
            current_trigger = parse_yaml_mapping_key(trimmed)
                .map(|(key, _)| parse_yaml_scalar(key))
                .filter(|k| !k.is_empty());
            continue;
        }

        // Continuation field inside the current list item (e.g. `command:` or
        // `matcher:` on a subsequent line after `-`).
        if indent > t_indent
            && current_trigger.is_some()
            && let Some((key, val)) = parse_yaml_mapping_key(trimmed)
        {
            apply_hermes_item_field(key, val, &mut current_command, &mut current_matcher);
        }
    }

    flush_item(
        &mut hooks,
        &current_trigger,
        &mut current_command,
        &mut current_matcher,
    );

    if !in_hooks {
        return serde_json::Value::Null;
    }
    serde_json::json!({ "hooks": serde_json::Value::Object(hooks) })
}

/// Load the current config for `agent`.
///
/// Missing files, unreadable files, or invalid configs all map to `Value::Null`
/// so callers can still use `missing_hooks()` and surface the full expected
/// hook set. Hermes stores its config as YAML (`~/.hermes/config.yaml`), so it
/// routes through [`parse_hermes_yaml_config`] instead of `serde_json`.
#[allow(dead_code)]
pub(crate) fn load_current_config(agent: &str) -> serde_json::Value {
    let Some(path) = config_path_for_agent(agent) else {
        return serde_json::Value::Null;
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return serde_json::Value::Null;
    };
    let canonical = crate::event::canonical_agent_name(agent).unwrap_or(agent);
    if canonical == crate::tmux::HERMES_AGENT {
        parse_hermes_yaml_config(&text)
    } else {
        serde_json::from_str(&text).unwrap_or(serde_json::Value::Null)
    }
}

/// Pure dispatch core. Returns the exit code and the JSON to print
/// (or `None` if nothing should be printed, e.g. on error). Splitting
/// this out keeps `cmd_setup` a thin I/O wrapper.
fn run_setup(args: &[String], hook_script: &str) -> (i32, Option<serde_json::Value>) {
    match args.len() {
        0 => (0, Some(build_setup_output(hook_script))),
        1 => match build_agent_snippet(&args[0], hook_script) {
            Some(snippet) => (0, Some(snippet)),
            None => {
                eprintln!(
                    "error: unknown agent '{}' (expected 'claude', 'codex', 'hermes', or 'antigravity')",
                    args[0]
                );
                (2, None)
            }
        },
        _ => {
            eprintln!("usage: tmux-agent-sidebar setup [claude|codex|hermes|antigravity]");
            (2, None)
        }
    }
}

pub(crate) fn cmd_setup(args: &[String]) -> i32 {
    let resolved = resolve_hook_script();
    if !resolved.detected {
        eprintln!(
            "warning: could not locate hook.sh relative to the running \
             binary; using fallback path {:?}. If your installation lives \
             elsewhere, hand-edit the 'command' values before pasting.",
            resolved.path
        );
    }
    // Hermes config is YAML, so the paste-ready artifact is the `hooks:`
    // block itself rather than the JSON representation used by the
    // JSON-config agents (claude settings.json, codex hooks.json).
    if args.len() == 1 && args[0] == "hermes" {
        if build_agent_snippet("hermes", &resolved.path).is_none() {
            eprintln!("error: hermes setup unavailable");
            return 2;
        }
        print!("{}", build_hermes_yaml_snippet(&resolved.path));
        eprint!(
            "\n# Consent: hermes prompts once per (event, command) pair on first use.\n\
             # For non-interactive setup, mirror each command string verbatim into\n\
             # ~/.hermes/shell-hooks-allowlist.json ({{\"approvals\": [{{\"event\": ..., \"command\": ...}}]}})\n\
             # or set hooks_auto_accept: true in ~/.hermes/config.yaml.\n"
        );
        return 0;
    }
    let (code, json) = run_setup(args, &resolved.path);
    if let Some(v) = json {
        match serde_json::to_string_pretty(&v) {
            Ok(s) => println!("{}", s),
            Err(e) => {
                eprintln!("error: failed to serialize setup output: {}", e);
                return 1;
            }
        }
    }
    // Antigravity's snippet is a whole-file shape (hook-name keys) rather
    // than a mergeable `hooks` object, and agy parses hook stdout as the
    // response — print the paste instructions after the JSON (matching
    // Hermes, L-agy-1).
    if code == 0
        && args.len() == 1
        && crate::event::canonical_agent_name(&args[0]) == Some(ANTIGRAVITY_AGENT)
    {
        eprint!(
            "\n# Paste the object above into ~/.gemini/config/hooks.json (merge with\n\
             # existing hook-name keys if the file is not empty), or into\n\
             # <workspace>/.agents/hooks.json for a workspace-local install.\n\
             # Antigravity reloads hooks on workspace change; restart a running\n\
             # session to pick up a global edit.\n"
        );
    }
    code
}

#[cfg(test)]
mod tests;
