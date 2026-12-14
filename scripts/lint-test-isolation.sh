#!/usr/bin/env bash
# Ban naked tmux kill commands in the test layer.
#
# Every tmux kill-* in tests/ and fixtures/ must be socket-scoped: the
# invocation must carry `-S` or `-L`, or route through the shared
# fixture's socket-explicit helper (`server.tmux(...)` / `self.tmux(...)`).
# Ambient-env scoping ("TMUX is unset by now") has destroyed a live
# server twice — 2026-11-18 and 2026-12-13 — because the invoking
# shell's TMUX leaks into the test process and `std::env` mutation is
# racy under parallel test threads.
#
# src/ is deliberately out of scope: the sidebar's own runtime paths
# (auto-close, teardown) kill panes on the user's server by design.
# The src-side #[cfg(test)] tmux tests follow the same socket-explicit
# pattern (see window_zoom_lifecycle_on_a_scoped_server) but rely on
# review + the `env -u TMUX` make wrapper rather than this lint.
#
# Wired into `make lint-shell` (and therefore `make ci`): a naked kill
# fails the build.

set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

violations=0
check() {
    local file="$1" line="$2"
    # Strip shell (#) and Rust (//) comments before matching.
    local code="$line"
    code="${code%%#*}"
    code="${code%%//*}"
    # Match kill-* as a command word: not preceded by a hyphen or letter,
    # so compound identifiers (the `after-kill-pane` hook name,
    # `auto-close`'s docs) never match.
    if [[ "$code" =~ (^|[^-a-zA-Z])kill-(server|session|window|pane) ]]; then
        # Only flag command-shaped lines, not prose: `tmux kill-*`
        # adjacency in shell, or a Rust argv array literal
        # (`.args(["kill-server"])` spans lines away from its
        # `Command::new("tmux")`).
        if [[ "$code" == *'tmux kill'* || "$code" == *'["kill'* || "$code" == *'[&"kill'* ]]; then
            # Socket-scoped invocations pass; so do calls routed through
            # the shared fixture's socket-explicit helper.
            if [[ "$code" != *" -S "* && "$code" != *" -L "* \
                && "$code" != *'"-S"'* && "$code" != *'"-L"'* \
                && "$code" != *"\"-S\""* && "$code" != *"\"-L\""* \
                && "$code" != *".tmux("* ]]; then
                echo "NAKED TMUX KILL in $file:" >&2
                echo "    $line" >&2
                violations=$((violations + 1))
            fi
        fi
    fi
}

while IFS= read -r -d '' file; do
    # shellcheck disable=SC2094  # read-only here; the warning is spurious
    while IFS= read -r line; do
        check "$file" "$line"
    done < "$file"
done < <(find tests fixtures -type f \( -name '*.rs' -o -name '*.sh' \) -print0 2>/dev/null)

if (( violations > 0 )); then
    echo "$violations naked tmux kill command(s) found — scope them with" >&2
    echo "-S <socket> / -L <name>, or route through tests/support/scoped_server.rs" >&2
    exit 1
fi
echo "no naked tmux kills (tests/fixtures)"
