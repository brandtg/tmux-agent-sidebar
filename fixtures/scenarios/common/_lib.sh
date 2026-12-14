# shellcheck shell=bash
# Shared shell library sourced by every scenario.sh.
#
# Provides:
#   setup <session-name>  — prepare tmux server, create session, init vars
#   cleanup               — kill the isolated tmux server, clean tmp files
#   build_layout          — create the agent layout with metadata
#                           (4 panes; HERMES=1 adds a 5th for the hero)
#   paint_stream <pane> <stream-file> [agent]
#                         — cat a .stream file into a pane, keeping a fake
#                           agent process alive afterwards
#   run_fake_agent <pane> <agent> [port]
#                         — respawn a pane with just the fake agent binary
#                           (and optional TCP listener on `port`)
#   start_sidebar         — launch the real sidebar binary in $SIDEBAR_PANE
#   capture_loop <ms> <fps>
#                         — call `capture --frames-out …` for a loop
#   capture_single        — call `capture --frame-out $OUT/<name>.html`
#
# Per-scenario env vars (optional, set before build_layout):
#   FOCUS=PANE_WAITING|PANE_HERMES|PANE_BACKGROUND|PANE_ERROR|MAIN_PANE
#         which agent pane is the "focused" one. Default MAIN_PANE.
#   HERMES=1        — add a fifth agent pane (hermes, running) to the
#                     extras window, between the waiting and background
#                     panes. Only the hero uses it.
#   SCENARIO_CWD    — directory the agent panes live in. Defaults to the
#                     project root; override when capturing from a
#                     worktree so git-derived labels (the main pane's
#                     branch, the repo header's ahead/behind) read the
#                     main checkout instead of the worktree branch.
#   CROP_ROWS=N:M  — vertical crop applied to capture_single output.
#   CROP_COLS=N:M  — horizontal crop applied to capture_single output.
#
# Every function expects to be called from within a scenario.sh so that
# ${BASH_SOURCE[1]} resolves to that scenario's path; `setup` walks up
# three directories to find the project root.

# -- initialisation -------------------------------------------------

# Directory where the sidebar writes per-pane activity logs:
# $XDG_RUNTIME_DIR when set (per-user, 0700), /tmp fallback — must match
# paths::runtime_dir() in src/paths.rs.
activity_dir() {
    printf '%s' "${XDG_RUNTIME_DIR:-/tmp}"
}

setup() {
    local session_name="$1"

    local caller="${BASH_SOURCE[1]-}"
    if [[ -n "$caller" ]]; then
        ROOT="$(cd "$(dirname "$caller")/../../.." && pwd)"
    else
        ROOT="$PWD"
    fi
    SESSION="$session_name"
    BIN="$ROOT/target/release/tmux-agent-sidebar"
    TMUX_CONF="$ROOT/fixtures/scenarios/common/.tmux.conf"

    # CRITICAL: if the scenario is invoked from inside a tmux session,
    # the shell has TMUX set to the *user's* socket. Every tmux command
    # we run — including `kill-server` in cleanup — would then target
    # the user's real server and destroy their work.
    #
    # Unset TMUX (and TMUX_PANE) FIRST, then redirect TMUX_TMPDIR to a
    # per-run directory. Subsequent tmux commands land on
    # $TMUX_TMPDIR/tmux-<uid>/default — an isolated socket that can't
    # reach the user's real server.
    unset TMUX TMUX_PANE

    # Path length matters: macOS Unix sockets cap at ~104 bytes. Keep
    # TMUX_TMPDIR short. `/tmp/tas.` prefix is our cleanup guard sentinel.
    TMUX_DIR="$(mktemp -d /tmp/tas.XXXXXX)"
    export TMUX_TMPDIR="$TMUX_DIR"
    # Redirect the sidebar's XDG dirs into the throwaway directory so
    # seeded activity logs (XDG_RUNTIME_DIR) and TODO lists
    # (XDG_STATE_HOME) never touch the developer's real state. The tmux
    # server — and every pane it spawns, including the sidebar —
    # inherits these, and `activity_dir()` below follows along.
    export XDG_RUNTIME_DIR="$TMUX_DIR/run"
    export XDG_STATE_HOME="$TMUX_DIR/state"
    mkdir -p "$XDG_RUNTIME_DIR" "$XDG_STATE_HOME"

    # Clean slate for activity logs that any prior run may have left.
    rm -f "$(activity_dir)"/tmux-agent-activity_*.log

    # The sidebar's port-scan pass clears @pane_* on any pane whose
    # process tree does not contain a real agent executable. To keep our
    # seeded metadata alive, we symlink the real /bin/sleep under agent
    # names and run those in each agent pane (the kernel derives `comm`
    # from the exec'd path, so the symlink name is what `ps` reports).
    #
    # Symlinks (not copies) because macOS System Integrity Protection
    # SIGKILLs plain copies of system binaries — the ad-hoc linker
    # signature of the copy isn't trusted by the kernel.
    FAKE_BIN_DIR="$TMUX_DIR/bin"
    mkdir -p "$FAKE_BIN_DIR"
    ln -sf /bin/sleep "$FAKE_BIN_DIR/claude"
    ln -sf /bin/sleep "$FAKE_BIN_DIR/codex"
    ln -sf /bin/sleep "$FAKE_BIN_DIR/opencode"
    ln -sf /bin/sleep "$FAKE_BIN_DIR/hermes"
    export FAKE_BIN_DIR
}

cleanup() {
    # Kill via the socket captured in setup (`-S` overrides the ambient
    # `TMUX` variable), and only when that socket provably lives under
    # our own /tmp/tas.* throwaway dir. Both guards must pass: the
    # sentinel proves we ran setup, the prefix check proves the socket
    # is ours — a bare kill here is what destroyed a live server on
    # 2026-12-13.
    if [[ -n "${TMUX_SOCKET:-}" && "${TMUX_SOCKET:-}" == /tmp/tas.*/* ]]; then
        tmux -S "$TMUX_SOCKET" kill-server 2>/dev/null || true
    fi
    rm -rf "${TMUX_DIR:-}"
    # Same sentinel as the kill-server above: only touch the activity dir
    # when we know we own TMUX_TMPDIR, so a bare run without setup() can
    # never delete the live sidebar's logs (activity_dir falls back to
    # /tmp, the same place paths.rs writes them).
    if [[ -n "${TMUX_TMPDIR:-}" && "${TMUX_TMPDIR:-}" == /tmp/tas.* ]]; then
        rm -f "$(activity_dir)"/tmux-agent-activity_*.log
    fi
}

# -- layout ---------------------------------------------------------

# Creates the hero's 4-pane layout across two tmux windows:
#   - Window 0 (captured): sidebar pane (narrow, left) + main agent pane
#     (wide, right).
#   - Window 1 (off-screen): 3 extra agent panes.
# `list-panes -a` enumerates all four agents in the sidebar's list
# without cluttering the captured window.
#
# Exports:
#   WINDOW, SIDEBAR_PANE, MAIN_PANE, MAIN_LOG,
#   PANE_WAITING, PANE_HERMES (HERMES=1), PANE_BACKGROUND,
#   PANE_ERROR, HERMES_LOG (HERMES=1), FOCUSED_PANE, FOCUSED_LOG
build_layout() {
    # Panes live in SCENARIO_CWD (default: the project root) so
    # git-derived labels — the main pane's branch, the repo header's
    # ahead/behind — read the intended checkout. Captures from a
    # worktree point this at the main checkout; see the header comment.
    local run_dir="${SCENARIO_CWD:-$ROOT}"

    # Canvas 140×46 — width ≈ 1220 px, height ≈ 815 px. Fits a 1280×900
    # viewport with room for the mac-window shadow.
    tmux -f "$TMUX_CONF" new-session -d -s "$SESSION" -x 140 -y 46 -c "$run_dir"

    # Capture the scoped server's socket and pin the destructive cleanup
    # to it (`-S` overrides the ambient `TMUX` variable — the defence
    # that matters if this script is ever run with TMUX set after all).
    export TMUX_SOCKET
    TMUX_SOCKET=$(tmux display-message -p '#{socket_path}')
    if [[ -z "$TMUX_SOCKET" || "$TMUX_SOCKET" != "$TMUX_DIR"/* ]]; then
        echo "FATAL: scoped server socket '$TMUX_SOCKET' escaped TMUX_DIR '$TMUX_DIR'" >&2
        return 1
    fi

    # Reset persisted state so every run renders predictably.
    tmux set-option -g @sidebar_filter all

    export WINDOW
    WINDOW=$(tmux display-message -t "$SESSION" -p '#{window_id}')
    export SIDEBAR_PANE
    SIDEBAR_PANE=$(tmux list-panes -t "$WINDOW" -F '#{pane_id}' | head -n 1)
    tmux set-option -t "$SIDEBAR_PANE" -p @pane_role sidebar

    # 33/67 horizontal split at 140 cols: sidebar ~46 cols (just above
    # the ~45-col pane-list rendering minimum), agent pane ~93 cols.
    # `split-window -P -F #{pane_id}` returns the new pane's id directly,
    # saving a second list-panes round-trip.
    export MAIN_PANE
    MAIN_PANE=$(tmux split-window -h -t "$SIDEBAR_PANE" -p 67 -c "$run_dir" -P -F '#{pane_id}')

    # Main pane: Claude on the project's own checkout, investigating a
    # CI flake. Non-worktree branch at the top of the list — we omit
    # `branch=` so the sidebar derives the branch from the pane cwd via
    # git (setting @pane_worktree_branch forces is_worktree=true, which
    # would render the row as `+ main`). Hero capture must therefore
    # point SCENARIO_CWD at a main checkout for the label to read "main".
    _seed_pane "$MAIN_PANE" \
        agent=claude status=running \
        prompt="investigate the nightly CI flake in the fixtures runner" \
        started_s=423
    tmux set-option -t "$MAIN_PANE" -p @pane_subagents \
        "Explore:a1b2c3de,Plan:d4e5f6ab,Bash:deadbeef"

    MAIN_LOG="$(activity_dir)/tmux-agent-activity${MAIN_PANE/\%/_}.log"
    export MAIN_LOG
    : > "$MAIN_LOG" && chmod 600 "$MAIN_LOG"

    # Off-screen window hosting the other agents. Idle panes are
    # intentionally omitted — in real use, an agent going idle means
    # its session ended and clear_dead_agent_metadata removes it from
    # the list. Keeping one in the hero would be misleading.
    #
    # Row order follows window→pane index, so the split order below
    # fixes the sidebar order: waiting codex, [hermes], background
    # opencode, error claude. Each split targets the window's active
    # pane (the newest), stacking the right column: left | top / mid /
    # bottom. HERMES=1 (hero redesign) adds the mid slice.
    local extra_win
    extra_win=$(tmux new-window -d -t "$SESSION" -n extras -c "$run_dir" -P -F '#{window_id}')
    tmux split-window -h -t "$extra_win" -c "$run_dir"
    tmux split-window -v -t "$extra_win" -c "$run_dir"
    if [[ "${HERMES:-0}" == "1" ]]; then
        tmux split-window -v -t "$extra_win" -c "$run_dir"
    fi

    # Portable alternative to `mapfile -t` (bash 3.2 on macOS lacks it).
    extras=()
    while IFS= read -r line; do
        extras+=("$line")
    done < <(tmux list-panes -t "$extra_win" -F '#{pane_id}')

    # Waiting pane — Codex just hit a permission prompt 45 s ago.
    export PANE_WAITING="${extras[0]}"
    _seed_pane "$PANE_WAITING" \
        agent=codex status=waiting attention=notification \
        branch=fix/login-redirect \
        prompt="deep-link query string dropped on redirect" \
        wait_reason=permission_required \
        started_s=45
    run_fake_agent "$PANE_WAITING" codex

    if [[ "${HERMES:-0}" == "1" ]]; then
        # Hermes — the fork's headline addition, mid-work on its typed
        # client migration. The row's activity line rides the
        # wait-reason slot (it renders on any status; orange on a
        # running pane), which is what a post_tool_call hook leaves
        # behind in real use.
        export PANE_HERMES="${extras[1]}"
        _seed_pane "$PANE_HERMES" \
            agent=hermes status=running \
            branch=feat/typed-client \
            prompt="port the remaining REST handlers to the typed client" \
            wait_reason="Edit (src/api/routes.ts, +40 −12)" \
            started_s=137
        run_fake_agent "$PANE_HERMES" hermes

        HERMES_LOG="$(activity_dir)/tmux-agent-activity${PANE_HERMES/\%/_}.log"
        export HERMES_LOG
        : > "$HERMES_LOG" && chmod 600 "$HERMES_LOG"

        export PANE_BACKGROUND="${extras[2]}"
        export PANE_ERROR="${extras[3]}"
    else
        export PANE_BACKGROUND="${extras[1]}"
        export PANE_ERROR="${extras[2]}"
    fi

    # Background — OpenCode has a long-running dev server (12 m 45 s)
    # listening on :3456. Shows the `◎` icon, the port label next to
    # the branch, and the surfaced bg command in the row body.
    _seed_pane "$PANE_BACKGROUND" \
        agent=opencode status=background \
        branch=refactor/api-layer \
        prompt="boot the dev server while I review the router split" \
        bg_cmd="npm run dev" \
        started_s=764
    run_fake_agent "$PANE_BACKGROUND" opencode 3456 "npm run dev"

    # Error pane — cause surfaced via @pane_wait_reason (matches the hook
    # convention in src/cli/hook/handlers.rs). No port: the API call was
    # rejected before the agent could bind anything. _seed_pane skips
    # @pane_started_at on error so the elapsed counter stays empty; the
    # failure reason matters, not how old the error is.
    _seed_pane "$PANE_ERROR" \
        agent=claude status=error \
        branch=feat/dashboard-charts \
        prompt="add Recharts integration to the metrics panel" \
        wait_reason="anthropic api: rate limit reached"
    run_fake_agent "$PANE_ERROR" claude

    # Quiet the setup-notices badge so the merged menu button rests at
    # `—` in every capture (see the helper's comment).
    seed_quiet_notices

    # Default focus = MAIN_PANE. Scenarios override via FOCUS.
    # `${!var}` indirection under `set -u` fails hard if FOCUS points at
    # an unset variable, so collect the known pane names through a case
    # rather than trusting the caller's FOCUS string unconditionally.
    local focus_pane="$MAIN_PANE"
    case "${FOCUS:-MAIN_PANE}" in
        SIDEBAR_PANE)    focus_pane="$SIDEBAR_PANE" ;;
        MAIN_PANE)       focus_pane="$MAIN_PANE" ;;
        PANE_WAITING)    focus_pane="$PANE_WAITING" ;;
        PANE_HERMES)     focus_pane="$PANE_HERMES" ;;
        PANE_BACKGROUND) focus_pane="$PANE_BACKGROUND" ;;
        PANE_ERROR)      focus_pane="$PANE_ERROR" ;;
        *) echo "build_layout: unknown FOCUS=${FOCUS}" >&2; return 1 ;;
    esac

    # has_focus requires BOTH window_active=1 AND pane_active=1. If the
    # focused pane lives in the extras window, activate that window
    # first; the captured window is pinned separately via the capture
    # functions' --window flag. MAIN_PANE lives in $WINDOW, the three
    # extras live in $extra_win — no need to query tmux for the mapping.
    local focus_window="$WINDOW"
    case "$focus_pane" in
        "$MAIN_PANE"|"$SIDEBAR_PANE") focus_window="$WINDOW" ;;
        *) focus_window="$extra_win" ;;
    esac
    tmux select-window -t "$focus_window"
    tmux select-pane -t "$focus_pane"

    export FOCUSED_PANE="$focus_pane"
    FOCUSED_LOG="$(activity_dir)/tmux-agent-activity${focus_pane/\%/_}.log"
    export FOCUSED_LOG
    : > "$FOCUSED_LOG" && chmod 600 "$FOCUSED_LOG"
}

# _seed_pane <pane_id> key=value ...
# Supported keys: agent, status, attention, branch,
#                 prompt, wait_reason, bg_cmd,
#                 started_s (seconds ago; default 420)
_seed_pane() {
    local p="$1"
    shift

    local agent="" status="" attention="" branch="" prompt="" wait_reason="" bg_cmd="" started_s=420
    local kv
    for kv in "$@"; do
        case "$kv" in
            agent=*)       agent="${kv#agent=}" ;;
            status=*)      status="${kv#status=}" ;;
            attention=*)   attention="${kv#attention=}" ;;
            branch=*)      branch="${kv#branch=}" ;;
            prompt=*)      prompt="${kv#prompt=}" ;;
            wait_reason=*) wait_reason="${kv#wait_reason=}" ;;
            bg_cmd=*)      bg_cmd="${kv#bg_cmd=}" ;;
            started_s=*)   started_s="${kv#started_s=}" ;;
            *) echo "_seed_pane: unknown kv: $kv" >&2; return 1 ;;
        esac
    done

    tmux set-option -t "$p" -p @pane_agent           "$agent"
    tmux set-option -t "$p" -p @pane_status          "$status"
    tmux set-option -t "$p" -p @pane_worktree_branch "$branch"
    # @pane_worktree_name deliberately left unset. branch_label() in
    # src/ui/text.rs renders "+ <branch>" when the worktree name is
    # empty and "+ <name>: <branch>" when it's set.
    tmux set-option -t "$p" -p @pane_prompt          "$prompt"
    tmux set-option -t "$p" -p @pane_prompt_source   user
    if [[ "$status" != "error" ]]; then
        tmux set-option -t "$p" -p @pane_started_at "$(($(date +%s) - started_s))"
    fi
    if [[ -n "$attention" ]]; then
        tmux set-option -t "$p" -p @pane_attention "$attention"
    fi
    if [[ -n "$wait_reason" ]]; then
        tmux set-option -t "$p" -p @pane_wait_reason "$wait_reason"
    fi
    if [[ -n "$bg_cmd" ]]; then
        tmux set-option -t "$p" -p @pane_bg_cmd "$bg_cmd"
    fi
}

# -- stream painting ------------------------------------------------

# Paint a pane with a .stream file, then replace its process with the
# fake agent so the sidebar's liveness check stays satisfied. `tmux
# respawn-pane -k` swaps the process directly rather than through the
# shell's command prompt — more reliable than `send-keys "exec …"`
# when the default shell hasn't reached its prompt yet. Escape
# sequences in the stream use literal `\e`; an awk pass converts them
# to real ESC bytes before `cat` emits them. Output carries no
# trailing newline, so a stream sized to the pane height fills the
# last row exactly instead of scrolling the top line off (a `print`
# would append ORS and push a full-height stream up by one).
paint_stream() {
    local pane="$1" stream="$2" agent="${3:-claude}"
    local painted
    painted="$TMUX_DIR/$(basename "$stream").painted"
    awk '{ gsub(/\\e/, "\033"); if (NR > 1) printf "\n"; printf "%s", $0 }' \
        < "$stream" > "$painted"
    tmux respawn-pane -k -t "$pane" \
        "sh -c 'cat \"$painted\"; exec \"$FAKE_BIN_DIR/$agent\" 999999'"
}

# Respawn a pane with just the fake agent binary. Optional 3rd arg is
# a TCP port; when set, the pane runs both the fake agent and a minimal
# Python http.server in the background under a shared sh parent, so
# the port-scan pass reports the listening port next to this pane's
# branch label. Optional 4th arg `bg_cmd` spawns a sidecar `sleep` with
# `argv[0]` set to `bg_cmd` so the sidebar's ps-based bg-shell sweep
# sees a live process matching the seeded `@pane_bg_cmd`.
run_fake_agent() {
    local pane="$1" agent="$2" port="${3:-}" bg_cmd="${4:-}"
    local prelude=""
    if [[ -n "$port" ]]; then
        prelude+="python3 -m http.server $port >/dev/null 2>&1 & "
    fi
    if [[ -n "$bg_cmd" ]]; then
        # `exec -a NAME prog args` (bash builtin; macOS /bin/sh IS bash)
        # lets us launch /bin/sleep with an argv that ps reports as the
        # desired command string. The subshell `( … ) &` backgrounds it
        # without disturbing the trailing `exec` that replaces the
        # wrapper with the fake agent.
        prelude+="( exec -a \"$bg_cmd\" /bin/sleep 999999 ) & "
    fi
    if [[ -n "$prelude" ]]; then
        # Background the listener / sidecar, then `exec` replaces the
        # wrapping shell with the agent binary so tmux reports
        # pane_current_command=$agent. The Codex/OpenCode stale-shell
        # filter in parse_pane_fields drops panes whose current command
        # is a shell, so a lingering `sh -c … & wait` wrapper would hide
        # the pane from the sidebar entirely.
        tmux respawn-pane -k -t "$pane" \
            "bash -c '$prelude exec $FAKE_BIN_DIR/$agent 999999'"
    else
        tmux respawn-pane -k -t "$pane" "$FAKE_BIN_DIR/$agent 999999"
    fi
}

# Seed the sidebar's HOME with a throwaway Claude plugin install whose
# cached files are byte-exact copies of the embedded tracked files
# (hook.sh + hooks/hooks.json). Without it, the sidebar probes the
# build machine's real ~/.claude, whose installed plugin version is
# usually behind the checkout — and the merged menu button then rests
# at `ⓘ` (an update nag) instead of the quiet `—` the captures want.
# The registry mirrors Claude Code's installed_plugins.json layout;
# start_sidebar prefixes HOME onto the sidebar's launch line only, so
# the agent panes keep the server's environment.
seed_quiet_notices() {
    local home="$TMUX_DIR/home"
    local cache="$home/.claude/plugins/tmux-agent-sidebar"
    mkdir -p "$home/.claude/plugins" "$cache/hooks"
    cat > "$home/.claude/plugins/installed_plugins.json" <<JSON
{"plugins":{"tmux-agent-sidebar@brandtg":[{"installPath":"$cache"}]}}
JSON
    cp "$ROOT/hook.sh" "$cache/hook.sh"
    cp "$ROOT/hooks/hooks.json" "$cache/hooks/hooks.json"

    # The missing-hooks probe evaluates claude and codex even when the
    # plugin is installed (only claude is filtered out). Generate the
    # codex snippet with the running binary — its own `setup` resolves
    # hook.sh the same walk-up way the sidebar does, so the seeded
    # config's hook paths match what the sidebar expects byte for byte.
    mkdir -p "$home/.codex"
    "$BIN" setup codex > "$home/.codex/hooks.json"

    export HERO_HOME="$home"
}

# -- sidebar + capture ---------------------------------------------

# Start the real sidebar binary in $SIDEBAR_PANE and wait for the
# first frame. 2 s is enough for the port-scan cycle to identify
# every agent and for the TUI to paint its first full frame.
start_sidebar() {
    # seed_quiet_notices may have pointed the sidebar's HOME at a
    # throwaway home; prefix it onto the launch line so only the
    # sidebar sees it (the agent panes keep the server's environment).
    if [[ -n "${HERO_HOME:-}" ]]; then
        tmux send-keys -t "$SIDEBAR_PANE" "HOME=$HERO_HOME $BIN" Enter
    else
        tmux send-keys -t "$SIDEBAR_PANE" "$BIN" Enter
    fi
    sleep 2.0
}

# Run a frame-sequence capture (for loops). `default_ms` / `default_fps`
# are used when the caller didn't pass their own via $EXTRA_ARGS.
capture_loop() {
    local default_ms="$1" default_fps="$2"
    local args=("${EXTRA_ARGS[@]}")
    if [[ ${#args[@]} -eq 0 ]]; then
        args=(--duration-ms "$default_ms" --fps "$default_fps")
    fi
    "$BIN" capture \
        --session "$SESSION" \
        --window "$WINDOW" \
        --frames-out "$OUT" \
        "${args[@]}"
}

# Single-frame capture. Output goes to $OUT/<SESSION>.html. Scenarios
# can set CROP_ROWS=N:M and/or CROP_COLS=N:M (END exclusive) to trim
# the rendered grid before it becomes HTML — e.g. just the Activity
# tab, just a popup, etc.
capture_single() {
    local crop_args=()
    if [[ -n "${CROP_ROWS:-}" ]]; then
        crop_args+=(--crop-rows "$CROP_ROWS")
    fi
    if [[ -n "${CROP_COLS:-}" ]]; then
        crop_args+=(--crop-cols "$CROP_COLS")
    fi

    if [[ ${#EXTRA_ARGS[@]} -ne 0 ]]; then
        # Caller override: treat as a frames-sequence capture instead.
        "$BIN" capture \
            --session "$SESSION" \
            --window "$WINDOW" \
            --frames-out "$OUT" \
            ${crop_args[@]+"${crop_args[@]}"} \
            "${EXTRA_ARGS[@]}"
    else
        "$BIN" capture \
            --session "$SESSION" \
            --window "$WINDOW" \
            --frame-out "$OUT/$SESSION.html" \
            ${crop_args[@]+"${crop_args[@]}"}
    fi
}

