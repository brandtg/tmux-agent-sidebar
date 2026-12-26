// Regression tests for the OpenCode bridge's session gating.
//
// OpenCode runs every `task` subagent in a child session whose bus events
// and prompt hook reach this plugin. The bridge must forward only the main
// session's lifecycle to the pane hooks, or a child's idle stops the
// elapsed clock mid-turn, a child's prompt restarts it, and a child's tool
// results re-arm a cleared clock after the turn's stop (a timer that never
// stops).
//
// Run: node --test .opencode/plugins/tmux-agent-sidebar.test.mjs
//
// The plugin resolves hook.sh by walking up from its own directory, so the
// harness copies it into a temp tree with a fake hook.sh that records every
// forwarded event instead of invoking the real binary. Each test gets a
// fresh temp tree, and therefore a fresh module instance with clean
// session-gating state.
//
// Since the bridge now resolves the target pane itself (OpenCode 2 runs
// plugins in a shared daemon whose TMUX_PANE cannot be trusted), the harness
// also shadows `tmux` on PATH with a script that prints a canned
// `list-panes -a` snapshot. Set `TMUX_RECORD_ENV=1` in a test to make the
// fake hook.sh additionally record the TMUX_PANE it was spawned with.
//
// The plugin is driven through its OpenCode 2 surface: a fake plugin
// context capturing the `prompt` / `execute.after` hooks and an event
// subscription backed by a FIFO queue, mirroring
// `ctx.session.hook`, `ctx.tool.hook`, and `ctx.event.subscribe`.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { fileURLToPath, pathToFileURL } from "node:url";

const PLUGIN_SRC = fileURLToPath(new URL("./tmux-agent-sidebar.js", import.meta.url));

async function loadPlugin({
  panes = "",
  titles = {},
  sessions = {},
  failFirstLookups = 0,
  hangLookupsFor = [],
  slowHookMarker = false,
} = {}) {
  const root = mkdtempSync(join(tmpdir(), "oc-bridge-test-"));
  const deep = join(root, "a", "b", "plugins");
  mkdirSync(deep, { recursive: true });
  writeFileSync(join(deep, "tmux-agent-sidebar.js"), readFileSync(PLUGIN_SRC, "utf8"), { mode: 0o755 });
  // With slowHookMarker, hook.sh stalls for 4s whenever the marker file
  // exists — long enough for the spawn timeout to kill it (3s), which is
  // what M-bridge-3 tests: a killed spawn must never write its late line.
  writeFileSync(
    join(root, "hook.sh"),
    `#!/usr/bin/env bash
payload=$(cat)
if [ "\${TMUX_RECORD_ENV-}" = "1" ]; then
  printf '%s %s env=%s bind=%s\\n' "$2" "$payload" "\${TMUX_PANE-unset}" "\${TMUX_AGENT_SIDEBAR_BIND_SESSION-unset}" >> ${JSON.stringify(join(root, "events.log"))}
else
  printf '%s %s\\n' "$2" "$payload" >> ${JSON.stringify(join(root, "events.log"))}
fi
`,
    { mode: 0o755 },
  );
  if (slowHookMarker) {
    const marker = join(root, "slow-marker");
    writeFileSync(
      join(root, "hook.sh"),
      `#!/usr/bin/env bash
payload=$(cat)
if [ -f ${JSON.stringify(marker)} ]; then sleep 4; fi
if [ "\${TMUX_RECORD_ENV-}" = "1" ]; then
  printf '%s %s env=%s bind=%s\\n' "$2" "$payload" "\${TMUX_PANE-unset}" "\${TMUX_AGENT_SIDEBAR_BIND_SESSION-unset}" >> ${JSON.stringify(join(root, "events.log"))}
else
  printf '%s %s\\n' "$2" "$payload" >> ${JSON.stringify(join(root, "events.log"))}
fi
`,
      { mode: 0o755 },
    );
  }
  // Shadow tmux with a script printing the canned pane snapshot, so the
  // bridge's pane resolution is exercised without a real tmux server. The
  // snapshot lives in a file so a test can land a binding write
  // mid-scenario (setPanes) — the bridge re-reads it on its next resolve.
  const bindir = join(root, "bin");
  mkdirSync(bindir, { recursive: true });
  const panesFile = join(bindir, "panes.txt");
  writeFileSync(panesFile, panes);
  writeFileSync(
    join(bindir, "tmux"),
    `#!/usr/bin/env sh\ncat ${JSON.stringify(panesFile)}\n`,
    { mode: 0o755 },
  );
  const savedPath = process.env.PATH;
  process.env.PATH = `${bindir}:${savedPath ?? ""}`;
  let remainingLookupFails = failFirstLookups;
  const hangLookups = new Set(hangLookupsFor);

  const mod = import(pathToFileURL(join(deep, "tmux-agent-sidebar.js")));
  // Setups' cleanups (collected by init) abort the bus subscriptions; a
  // shared-module test can init several instances, and every one of them
  // must be torn down or its poll timer keeps the event loop alive.
  const cleanups = [];
  let subscribeOptions = null;
  return {
    slowMarker: join(root, "slow-marker"),
    subscribeOptions: () => subscribeOptions,
    async init(directory, projectID, sessionDirectory) {
      const { default: definition } = await mod;

      // Fake plugin context: capture registered hooks, queue bus events.
      const promptHooks = [];
      const idleHooks = [];
      const toolHooks = [];
      const queue = [];
      const ctx = {
        location: projectID
          ? { directory, project: { id: projectID } }
          : { directory },
        session: {
          hook: async (name, cb) => {
            if (name === "prompt") promptHooks.push(cb);
            if (name === "experimental.idle") idleHooks.push(cb);
          },
          // Server lookup for sessions this instance never saw created:
          // the test harness resolves them to `sessionDirectory` (or 404s)
          // and `titles[sessionID]` when a test needs a known title.
          // `failFirstLookups` makes the first N lookups throw, simulating
          // a transient RPC failure right after a daemon restart;
          // `hangLookupsFor` makes lookups for the listed sessions never
          // resolve, simulating a hung RPC (M-bridge-1).
          get: async ({ sessionID }) => {
            if (hangLookups.has(sessionID)) {
              return new Promise(() => {});
            }
            if (remainingLookupFails > 0) {
              remainingLookupFails -= 1;
              throw new Error("transient lookup failure");
            }
            // Per-session override map: a test can pin a session's project /
            // directory (a foreign session) or null (a real 404) regardless
            // of the instance-wide defaults.
            if (Object.prototype.hasOwnProperty.call(sessions, sessionID)) {
              const override = sessions[sessionID];
              if (override === null) throw new Error("not found");
              return {
                id: sessionID,
                projectID: override.projectID ?? projectID ?? "",
                location: { directory: override.directory ?? sessionDirectory },
                title: override.title ?? titles[sessionID] ?? "",
                parentID: override.parentID ?? "",
                agent: override.agent ?? "",
              };
            }
            if (!sessionDirectory) throw new Error("not found");
            return {
              id: sessionID,
              projectID: projectID ?? "",
              location: { directory: sessionDirectory },
              title: titles[sessionID] ?? "",
            };
          },
        },
        tool: {
          hook: async (name, cb) => {
            if (name === "execute.after") toolHooks.push(cb);
          },
        },
        event: {
          subscribe(options = {}) {
            subscribeOptions = options;
            const signal = options.signal;
            let alive = true;
            signal?.addEventListener("abort", () => {
              alive = false;
            });
            return {
              [Symbol.asyncIterator]() {
                return {
                  next: async () => {
                    while (alive) {
                      if (queue.length > 0) {
                        return { value: queue.shift(), done: false };
                      }
                      await new Promise((resolve) => setTimeout(resolve, 5));
                    }
                    return { value: undefined, done: true };
                  },
                };
              },
            };
          },
        },
      };

      cleanups.push(await definition.setup(ctx));

      if (promptHooks.length !== 1 || toolHooks.length !== 1 || idleHooks.length !== 1) {
        throw new Error("plugin did not register the prompt/execute.after/experimental.idle hooks");
      }

      const pause = () => new Promise((resolve) => setTimeout(resolve, 120));
      // The hook spawns are fire-and-forget and their bash processes
      // append to the log in completion order. Serialize the driver with
      // a pause per invocation so the log reflects program order.
      return {
        async prompt(event) {
          await promptHooks[0](event);
          await pause();
        },
        async idle(event) {
          await idleHooks[0](event);
          await pause();
        },
        async tool(event) {
          await toolHooks[0](event);
          await pause();
        },
        async event(event) {
          queue.push(event);
          await pause();
        },
        // Enqueue without the per-event pause (bulk setup, e.g. cache-cap
        // tests); settle() afterwards.
        raw(events) {
          for (const event of events) queue.push(event);
        },
      };
    },
    events() {
      try {
        return readFileSync(join(root, "events.log"), "utf8").trim().split("\n").filter(Boolean);
      } catch {
        return [];
      }
    },
    setPanes(next) {
      writeFileSync(panesFile, next);
    },
    dispose() {
      for (const cleanup of cleanups) {
        Promise.resolve(cleanup).then((fn) => fn?.());
      }
      process.env.PATH = savedPath;
      rmSync(root, { recursive: true, force: true });
    },
  };
}

// Drain the plugin's fire-and-forget spawns: wait until the log stops
// growing or the deadline passes.
async function settle(h, ms = 2000) {
  const start = Date.now();
  let last = -1;
  while (Date.now() - start < ms) {
    const count = h.events().length;
    if (count === last && count > 0) return;
    last = count;
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
}

const MAIN = "ses_main";
const CHILD = "ses_child";

test("subagent lifecycle never touches the main session's run state", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");

    // Main session established at launch, then a user turn starts.
    await plugin.event({ type: "session.created", data: { sessionID: MAIN, title: "Main" } });
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "fix the bug" } });
    // Subagent spins up: its own session + prompt + status + tools.
    await plugin.event({ type: "session.created", data: { sessionID: CHILD, parentID: MAIN, title: "explore" } });
    await plugin.prompt({ sessionID: CHILD, prompt: { text: "subagent prompt" } });
    await plugin.event({ type: "session.status", data: { sessionID: CHILD, status: { type: "busy" } } });
    await plugin.tool({ sessionID: CHILD, tool: "read", input: {}, status: "completed", result: { output: "o", metadata: null } });
    await plugin.event({ type: "session.idle", data: { sessionID: CHILD } });
    // Parent loop continues and finishes the turn.
    await plugin.event({ type: "session.status", data: { sessionID: MAIN, status: { type: "busy" } } });
    await plugin.event({ type: "session.idle", data: { sessionID: MAIN } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: MAIN, title: "Main" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "fix the bug" }),
      // The child's prompt, busy, and idle are all dropped; its mid-turn
      // tool result is kept (that is what the subagent is doing) and rides
      // under the parent's session id so it cannot rebind the pane.
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "read", tool_input: {}, tool_response: { output: "o", metadata: null } }),
      // Exactly one stop fires — for the main session.
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("turn-scoped busy events do not re-submit an empty prompt", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "session.status", data: { sessionID: MAIN, status: { type: "busy" } } });
    await plugin.event({ type: "session.status", data: { sessionID: MAIN, status: { type: "retry" }, next: 5 } });
    await plugin.event({ type: "session.status", data: { sessionID: MAIN, status: { type: "busy" } } });
    await plugin.event({ type: "session.idle", data: { sessionID: MAIN } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("busy without a prompt still stamps the clock (retry recovery)", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.event({ type: "session.status", data: { sessionID: MAIN, status: { type: "busy" } } });
    await plugin.event({ type: "session.idle", data: { sessionID: MAIN } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("background subagent events between turns are dropped", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "session.created", data: { sessionID: CHILD, parentID: MAIN, title: "bg" } });
    await plugin.event({ type: "session.idle", data: { sessionID: MAIN } });
    // Everything below happens after the main turn's stop.
    await plugin.event({ type: "session.status", data: { sessionID: CHILD, status: { type: "busy" } } });
    await plugin.prompt({ sessionID: CHILD, prompt: { text: "bg prompt" } });
    await plugin.tool({ sessionID: CHILD, tool: "bash", input: {}, status: "completed", result: { output: "o", metadata: null } });
    await plugin.event({ type: "session.idle", data: { sessionID: CHILD } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("a prompt after the turn ends re-adopts a switched-to session", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "first" } });
    await plugin.event({ type: "session.idle", data: { sessionID: MAIN } });
    // User switches to another session (no session.created observed).
    await plugin.prompt({ sessionID: "ses_other", prompt: { text: "second" } });
    await plugin.event({ type: "session.idle", data: { sessionID: "ses_other" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "first" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: "ses_other", prompt: "second" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: "ses_other", last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("subagent permission asks pass mid-turn but not between turns", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.event({ type: "session.created", data: { sessionID: MAIN, title: "Main" } });
    // The task tool creates the child session (with parentID) before its
    // events flow, so the bridge knows the parentage when the ask arrives.
    await plugin.event({ type: "session.created", data: { sessionID: CHILD, parentID: MAIN, title: "subagent" } });
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "permission.asked", data: { sessionID: CHILD, id: "per_1" } });
    await plugin.event({ type: "session.idle", data: { sessionID: MAIN } });
    await plugin.event({ type: "permission.asked", data: { sessionID: CHILD, id: "per_2" } });
    await plugin.event({ type: "permission.asked", data: { sessionID: MAIN, id: "per_3" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: MAIN, title: "Main" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      // The child's ask keeps its wait_reason but carries the parent's
      // session id — a child-id payload would rebind @pane_session_id to
      // the child and wipe the pane's title on every flip.
      "notification " + JSON.stringify({ cwd: "/repo", session_id: MAIN, wait_reason: "permission" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
      "notification " + JSON.stringify({ cwd: "/repo", session_id: MAIN, wait_reason: "permission" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("question asks map to a waiting notification like permissions", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.event({ type: "session.created", data: { sessionID: MAIN, title: "Main" } });
    await plugin.event({ type: "session.created", data: { sessionID: CHILD, parentID: MAIN, title: "subagent" } });
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    // Mid-turn child question passes (the whole turn is blocked).
    await plugin.event({ type: "question.asked", data: { sessionID: CHILD, id: "que_1" } });
    await plugin.event({ type: "session.idle", data: { sessionID: MAIN } });
    // Between turns a child question is dropped, a main question passes.
    await plugin.event({ type: "question.asked", data: { sessionID: CHILD, id: "que_2" } });
    await plugin.event({ type: "question.asked", data: { sessionID: MAIN, id: "que_3" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: MAIN, title: "Main" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      // Same parent-id routing as permission asks.
      "notification " + JSON.stringify({ cwd: "/repo", session_id: MAIN, wait_reason: "question" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
      "notification " + JSON.stringify({ cwd: "/repo", session_id: MAIN, wait_reason: "question" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("permission and question replies resume the pane", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "permission.replied", data: { sessionID: MAIN, requestID: "per_1", reply: "once" } });
    await plugin.event({ type: "question.replied", data: { sessionID: MAIN, requestID: "que_1", answers: [] } });
    await plugin.event({ type: "question.rejected", data: { sessionID: MAIN, requestID: "que_2" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      // Each reply re-submits an empty prompt: the synthetic resume that
      // clears the sticky wait and flips the pane back to running.
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

// 2.1.x removed the dedicated question events: the `question` tool now
// asks via `form.created` (request nested under `data.form`, metadata.kind
// "question") and clears via `form.replied` / `form.cancelled`. Without the
// form mapping the pane stayed `running` (solid/flashing green) for as
// long as the agent waited on the answer — the ask was invisible.
test("2.1.x form asks map to waiting notifications like the question tool", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.event({ type: "session.created", data: { sessionID: MAIN, title: "Main" } });
    await plugin.event({ type: "session.created", data: { sessionID: CHILD, parentID: MAIN, title: "subagent" } });
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    // Mid-turn child question form passes (the whole turn is blocked).
    await plugin.event({
      type: "form.created",
      data: {
        form: {
          id: "frm_1",
          sessionID: CHILD,
          title: "Questions",
          metadata: { kind: "question", tool: { messageID: "msg_1", id: "call_1" } },
          fields: [],
        },
      },
    });
    await plugin.event({ type: "session.idle", data: { sessionID: MAIN } });
    // Between turns a child form is dropped, a main form passes.
    await plugin.event({
      type: "form.created",
      data: { form: { id: "frm_2", sessionID: CHILD, title: "Questions", metadata: { kind: "question" }, fields: [] } },
    });
    await plugin.event({
      type: "form.created",
      data: { form: { id: "frm_3", sessionID: MAIN, title: "Questions", metadata: { kind: "question" }, fields: [] } },
    });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: MAIN, title: "Main" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      // Same parent-id routing as permission asks.
      "notification " + JSON.stringify({ cwd: "/repo", session_id: MAIN, wait_reason: "question" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
      "notification " + JSON.stringify({ cwd: "/repo", session_id: MAIN, wait_reason: "question" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("non-question forms flag an elicitation dialog and never bind the global owner", async () => {
  const h = await loadPlugin({ panes: "%2\topencode\t/repo\t\n" });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    // MCP elicitations are owned by the non-session "global" sentinel:
    // mid-turn they still flag the pane (the turn is blocked on the
    // answer) but must never record "global" as the pane's session
    // binding (bind=0), or every later real-session event would have to
    // heal the pane's identity.
    await plugin.event({
      type: "form.created",
      data: { form: { id: "frm_1", sessionID: "global", title: "Authorize", metadata: { kind: "mcp" }, fields: [] } },
    });
    // A real-session non-question form (provider auth) binds normally.
    await plugin.event({
      type: "form.created",
      data: { form: { id: "frm_2", sessionID: MAIN, title: "Connect", metadata: { kind: "provider" }, fields: [] } },
    });
    // The "global" form's reply is likewise unbind-flagged.
    await plugin.event({ type: "form.replied", data: { sessionID: "global", id: "frm_1", answer: { authorization: "ok" } } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }) + " env=%2 bind=unset",
      "notification " + JSON.stringify({ cwd: "/repo", session_id: "global", wait_reason: "elicitation_dialog" }) + " env=%2 bind=0",
      "notification " + JSON.stringify({ cwd: "/repo", session_id: MAIN, wait_reason: "elicitation_dialog" }) + " env=%2 bind=unset",
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: "global", prompt: "" }) + " env=%2 bind=0",
    ]);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

test("form replies and cancellations resume the pane", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "form.replied", data: { sessionID: MAIN, id: "frm_1", answer: { q0: ["once"] } } });
    await plugin.event({ type: "form.cancelled", data: { sessionID: MAIN, id: "frm_2" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      // Each reply re-submits an empty prompt: the synthetic resume that
      // clears the sticky wait and flips the pane back to running.
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("session.execution.failed ends the turn and re-arms gating for the next one", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "session.execution.failed", data: { sessionID: MAIN, error: { type: "provider", message: "boom" } } });
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "again" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "stop-failure " + JSON.stringify({ cwd: "/repo", session_id: MAIN, error: "boom" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "again" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("renames arrive via session.updated and child renames never take over the row", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.event({ type: "session.created", data: { sessionID: MAIN, title: "Main" } });
    await plugin.event({ type: "session.updated", data: { sessionID: CHILD, info: { title: "child" } } });
    await plugin.event({ type: "session.updated", data: { sessionID: MAIN, info: { title: "Renamed" } } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: MAIN, title: "Main" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: MAIN, title: "Renamed" }),
    ]);
  } finally {
    h.dispose();
  }
});

// Regression: opencode 2.0.32 changed the title contract — `session.updated`
// no longer fires at all; titles arrive as `session.renamed` with a flat
// `data: { sessionID, title }`. The bridge must forward the flat title
// (not `data.info?.title`) and drop a subagent session's rename.
test("renames arrive via session.renamed (2.0.32) and child renames never take over the row", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.event({ type: "session.created", data: { sessionID: MAIN, title: "Main" } });
    await plugin.event({ type: "session.renamed", data: { sessionID: CHILD, title: "child" } });
    await plugin.event({ type: "session.renamed", data: { sessionID: MAIN, title: "Renamed" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: MAIN, title: "Main" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: MAIN, title: "Renamed" }),
    ]);
  } finally {
    h.dispose();
  }
});

// Regression: OpenCode 2.0.x ends turns with session.execution.* — it never
// publishes session.idle / session.status, so the v1-era mapping left the
// pane running (solid status dot) forever after the agent finished.
test("a turn that ends with session.execution.succeeded stops the pane", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "fix the bug" } });
    await plugin.event({ type: "session.execution.started", data: { sessionID: MAIN } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: MAIN } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "fix the bug" }),
      // started re-submits an empty prompt: idempotent running signal that
      // stamps a missing clock without restarting the prompt's own one.
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("an interrupted turn stops the pane", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "session.execution.interrupted", data: { sessionID: MAIN, reason: "user" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("execution.started without a prompt still stamps the running state", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.event({ type: "session.execution.started", data: { sessionID: MAIN } });
    await plugin.event({ type: "session.execution.failed", data: { sessionID: MAIN, error: { type: "provider", message: "boom" } } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "" }),
      "stop-failure " + JSON.stringify({ cwd: "/repo", session_id: MAIN, error: "boom" }),
    ]);
  } finally {
    h.dispose();
  }
});

// The event bus is server-global: sessions from other projects must not
// claim the pane's identity or rename it. Adoption and forwarding gate on
// the projectID learned from session.created.
test("a foreign project's session.created is ignored entirely", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo", "proj_mine");
    // Real 2.0.x bus shape: the session record nests under `info`.
    await plugin.event({
      type: "session.created",
      data: { sessionID: "ses_foreign", info: { projectID: "proj_other", directory: "/other", title: "Other project" } },
    });
    await plugin.event({ type: "session.execution.started", data: { sessionID: "ses_foreign" } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: "ses_foreign" } });
    // Our own session still works normally.
    await plugin.event({
      type: "session.created",
      data: { sessionID: MAIN, info: { projectID: "proj_mine", directory: "/repo", title: "Main" } },
    });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: MAIN, title: "Main" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("a known foreign session cannot adopt the main slot via the prompt hook", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo", "proj_mine");
    await plugin.event({
      type: "session.created",
      data: { sessionID: "ses_foreign", info: { projectID: "proj_other", directory: "/other", title: "Other project" } },
    });
    await plugin.prompt({ sessionID: "ses_foreign", prompt: { text: "foreign turn" } });
    // The main session is only adopted once a belonging prompt arrives.
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "mine" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "mine" }),
    ]);
  } finally {
    h.dispose();
  }
});

// Regression: 2.0.x nests the session record under `data.info`. Reading
// `data.projectID` flat left every session's project unknown, so the gate
// default-allowed and the newest created session stole `mainSession` in
// every instance — the real session's lifecycle events (session-start /
// user-prompt-submit / stop) were then dropped and its pane never left
// "Waiting for prompt…", while tool activity kept flowing.
test("a foreign session.created nested under info cannot steal the main slot", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo", "proj_mine");
    // Foreign project's session created first, ours second (newest on the
    // bus must not win the slot).
    await plugin.event({
      type: "session.created",
      data: { sessionID: "ses_foreign", info: { projectID: "proj_other", directory: "/other", title: "Foreign" } },
    });
    await plugin.event({
      type: "session.created",
      data: { sessionID: MAIN, info: { projectID: "proj_mine", directory: "/repo", title: "Main" } },
    });
    await plugin.prompt({ sessionID: "ses_foreign", prompt: { text: "foreign turn" } });
    await plugin.tool({ sessionID: "ses_foreign", tool: "read", input: {}, status: "completed", result: { output: "o", metadata: null } });
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "mine" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: MAIN, title: "Main" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "mine" }),
    ]);
  } finally {
    h.dispose();
  }
});

// Shared-daemon flavor: the instance has no project identity, only a
// directory. A foreign session carrying its projectID must be dropped
// entirely (it used to be adopted and misroute events into panes of the
// wrong project), while a project-less record can still be attributed by
// directory.
test("a projectless instance gates nested creations by directory", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.event({
      type: "session.created",
      data: { sessionID: "ses_foreign", info: { projectID: "proj_other", directory: "/other", title: "Foreign" } },
    });
    await plugin.prompt({ sessionID: "ses_foreign", prompt: { text: "foreign turn" } });
    await plugin.tool({ sessionID: "ses_foreign", tool: "read", input: {}, status: "completed", result: { output: "o", metadata: null } });
    // No projectID on the record: the directory gate attributes it.
    await plugin.event({
      type: "session.created",
      data: { sessionID: MAIN, info: { directory: "/repo", title: "Main" } },
    });
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "mine" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: MAIN, title: "Main" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "mine" }),
    ]);
  } finally {
    h.dispose();
  }
});

// Older shapes carried the attribution flat on `data`; the hedge must
// keep gating on it.
test("a flat-shape foreign session.created is still gated", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo", "proj_mine");
    await plugin.event({
      type: "session.created",
      data: { sessionID: "ses_foreign", projectID: "proj_other", title: "Other project" },
    });
    await plugin.prompt({ sessionID: "ses_foreign", prompt: { text: "foreign turn" } });
    await settle(h);

    assert.deepEqual(h.events(), []);
  } finally {
    h.dispose();
  }
});

// Sessions that predate the plugin load (service restart mid-session) are
// never seen in session.created; the bridge attributes them with a one-time
// session.get lookup instead of trusting every unknown sessionID.
test("an unknown session is attributed via a server lookup before adoption", async () => {
  const h = await loadPlugin();
  try {
    // Lookups resolve to a directory outside the instance's project tree.
    const plugin = await h.init("/repo", undefined, "/elsewhere");
    await plugin.prompt({ sessionID: "ses_foreign", prompt: { text: "foreign turn" } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: "ses_foreign" } });
    await settle(h);

    assert.deepEqual(h.events(), []);
  } finally {
    h.dispose();
  }
});

test("an unknown session resolving inside the instance directory is adopted", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo/sub", undefined, "/repo/sub");
    await plugin.prompt({ sessionID: "ses_recovered", prompt: { text: "after restart" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo/sub", session_id: "ses_recovered", prompt: "after restart" }),
    ]);
  } finally {
    h.dispose();
  }
});

// A thrown lookup (service restarting, transient RPC failure) used to be
// cached as a permanent miss — and since belongsToInstance keeps the
// pre-gating behavior for unknown sessions, one transient failure
// default-allowed that session for its whole life. A failed lookup must
// retry on the next event so attribution eventually lands: the first
// event rides the pre-gating pass (nothing is cached), the second is
// finally attributed and dropped.
test("a transient lookup failure is retried, not cached as a miss", async () => {
  const h = await loadPlugin({ failFirstLookups: 1 });
  try {
    const plugin = await h.init("/repo", undefined, "/elsewhere");
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: "ses_foreign" } });
    await settle(h);
    const afterFirst = h.events();

    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: "ses_foreign" } });
    await settle(h);

    assert.deepEqual(h.events(), afterFirst, "the attributed foreign session must be dropped");
  } finally {
    h.dispose();
  }
});

test("failed tool results log the call with a null response", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.tool({ sessionID: MAIN, tool: "bash", input: {}, status: "error", error: { message: "nope" } });
    await plugin.event({ type: "session.idle", data: { sessionID: MAIN } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      // A failed tool is still activity; only the response is absent.
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "bash", tool_input: {}, tool_response: null }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

// The daemon's inherited TMUX_PANE must never win over a pane the bridge
// resolved from the pane table itself.
const STALE_PANES = "%1\tbash\t/repo\t\n%2\topencode\t/elsewhere\t\n";

test("a valid inherited TMUX_PANE is kept when no opencode pane matches better", async () => {
  const h = await loadPlugin({ panes: STALE_PANES });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    process.env.TMUX_PANE = "%1";
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await settle(h);

    // %2 is an opencode pane but in the wrong directory; %1 is not an
    // opencode pane at all, so nothing is injected and the inherited
    // environment passes through untouched (this is what keeps plain
    // in-pane setups working — and no binding can be recorded on a shell).
    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }) +
        " env=%1 bind=unset",
    ]);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    delete process.env.TMUX_PANE;
    h.dispose();
  }
});

test("pane resolution injects the matching pane's id into the hook env", async () => {
  const h = await loadPlugin({ panes: "%9\tbash\t/repo\t\n%2\topencode\t/repo\t\n" });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    process.env.TMUX_PANE = "%9";
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await settle(h);

    assert.match(h.events()[0], / env=%2 bind=unset$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    delete process.env.TMUX_PANE;
    h.dispose();
  }
});

test("pane resolution matches opencode panes in ancestor directories", async () => {
  const h = await loadPlugin({ panes: "%7\topencode\t/repo\t\n" });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    // Session running in a subdirectory (or worktree) of the launched
    // project; the /repo pane is the nearest match.
    const plugin = await h.init("/repo/sub");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await settle(h);

    assert.match(h.events()[0], / env=%7 bind=unset$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

test("pane resolution uses the session binding to disambiguate same-directory panes", async () => {
  const h = await loadPlugin({
    panes: "%2\topencode\t/repo\t\n%4\topencode\t/repo\tses_main\n",
  });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await settle(h);

    // Both panes match /repo; @pane_session_id=ses_main pins %4.
    assert.match(h.events()[0], / env=%4 bind=unset$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

test("a valid inherited TMUX_PANE is kept when no pane matches", async () => {
  const h = await loadPlugin({ panes: "" });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    process.env.TMUX_PANE = "%5";
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await settle(h);

    // No panes at all: the inherited value cannot be validated, so it is
    // left untouched (in-pane setups keep working).
    assert.match(h.events()[0], / env=%5 bind=unset$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    delete process.env.TMUX_PANE;
    h.dispose();
  }
});

// Regression: with a plain first-match tie-break, two same-directory
// sessions both resolved to the first pane in list-panes order. The second
// session never received an event (so it could never acquire a binding of
// its own) and the first pane carried the wrong session's prompt and clock.
test("a second same-directory session claims the unbound pane instead of stealing a bound one", async () => {
  const h = await loadPlugin({
    panes: "%2\topencode\t/repo\tses_a\n%4\topencode\t/repo\t\n",
  });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: "ses_b", prompt: { text: "go" } });
    await settle(h);

    // %2 is bound to ses_a; the unbound %4 must take session B's events.
    assert.match(h.events()[0], / env=%4 bind=unset$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

// Regression: a single main-session slot made concurrent sessions in one
// project steal it from each other — the newest session.created or the
// mid-turn prompt won, and the loser's turns were dropped entirely (its
// pane never went green, and its prompt text landed on the wrong row).
test("concurrent main sessions route their turns independently", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.event({ type: "session.created", data: { sessionID: "ses_a", info: { directory: "/repo", title: "A" } } });
    await plugin.event({ type: "session.created", data: { sessionID: "ses_b", info: { directory: "/repo", title: "B" } } });
    await plugin.prompt({ sessionID: "ses_a", prompt: { text: "turn a" } });
    // B prompts while A's turn is still active — must not be dropped.
    await plugin.prompt({ sessionID: "ses_b", prompt: { text: "turn b" } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: "ses_a" } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: "ses_b" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: "ses_a", source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: "ses_a", title: "A" }),
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: "ses_b", source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: "ses_b", title: "B" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: "ses_a", prompt: "turn a" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: "ses_b", prompt: "turn b" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: "ses_a", last_message: "" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: "ses_b", last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

// The opencode TUI stamps the active session's title into the pane title
// ("OC | <title>"). When no binding exists yet, that per-pane ground truth
// routes the session even if every candidate is bound to something else —
// and it proves a binding stale when the bound session's title no longer
// matches what the pane's TUI displays (restarted or switched TUI; nothing
// else ever clears @pane_session_id).
test("a pane title pins the session's pane when no binding exists", async () => {
  const h = await loadPlugin({
    panes:
      "%2\topencode\t/repo\tses_old\t\tOC | Old work\n" +
      "%4\topencode\t/repo\tses_other\t\tOC | Converter fixes\n",
  });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    const plugin = await h.init("/repo");
    await plugin.event({
      type: "session.created",
      data: { sessionID: "ses_new", info: { directory: "/repo", title: "Converter fixes" } },
    });
    await plugin.prompt({ sessionID: "ses_new", prompt: { text: "go" } });
    await settle(h);

    const routed = h.events().filter((line) => line.startsWith("user-prompt-submit"));
    assert.equal(routed.length, 1);
    // %4's TUI is hosting ses_new (title match); the guess would have been
    // %2 and would have arrived flagged bind=0.
    assert.match(routed[0], / env=%4 bind=unset$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

test("a truncated pane title prefix-matches the full session title", async () => {
  const h = await loadPlugin({
    panes:
      "%2\topencode\t/repo\tses_a\t\tOC | Fix opencode session status swap in T…\n" +
      "%4\topencode\t/repo\tses_b\t\tOC | Unrelated work\n",
    titles: { ses_new: "Fix opencode session status swap in Tmux sidebar" },
  });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    const plugin = await h.init("/repo", undefined, "/repo");
    await plugin.prompt({ sessionID: "ses_new", prompt: { text: "go" } });
    await settle(h);

    assert.match(h.events()[0], / env=%2 bind=unset$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

// Regression: opencode has no session-end event, so a pane whose TUI was
// restarted or switched sessions keeps the dead session's binding forever.
// With every candidate bound, the old tie-break collapsed all new sessions
// onto the first pane and starved the rest. The stale binding is now
// reclaimable because the pane's current title no longer matches the bound
// session's title — while a live binding (title still matching) is never
// stolen.
test("a stale binding is reclaimed instead of collapsing onto the first pane", async () => {
  const h = await loadPlugin({
    panes:
      "%2\topencode\t/repo\tses_dead\t\tOC | Fresh start\n" +
      "%4\topencode\t/repo\tses_live\t\tOC | Live work\n",
    titles: { ses_dead: "Dead work", ses_live: "Live work" },
  });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    const plugin = await h.init("/repo", undefined, "/repo");
    await plugin.prompt({ sessionID: "ses_new", prompt: { text: "go" } });
    await settle(h);

    // %2 is bound to the dead ses_dead ("Dead work" ≠ its TUI's "Fresh
    // start"); %4's binding is still live and must not be touched.
    assert.match(h.events()[0], / env=%2 bind=unset$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

// A binding can survive a TUI restart or session switch while naming a
// session that is still live — the pane's own title is what proves it no
// longer hosts that session. When a title-matched pane exists, it wins
// over the contradicting binding, exactly like the reclaim path does for
// dead bindings.
test("a binding contradicted by the pane title loses to the title match", async () => {
  const h = await loadPlugin({
    panes:
      "%2\topencode\t/repo\tses_convert\t\tOC | Expand Clocks tab columns to full width\n" +
      "%4\topencode\t/repo\tses_live\t\tOC | Convert tab errors and style issues\n",
    titles: {
      ses_convert: "Convert tab errors and style issues",
      ses_live: "Live work",
    },
  });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    const plugin = await h.init("/repo", undefined, "/repo");
    await plugin.prompt({ sessionID: "ses_convert", prompt: { text: "go" } });
    await settle(h);

    // %2 is bound to ses_convert, but its TUI shows the Clocks session's
    // title; %4's title names ses_convert. The binding was left behind by
    // a restart/switch (or by the pre-title-match bridge) and must lose.
    assert.match(h.events()[0], / env=%4 bind=unset$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

// When nothing better matches — every candidate bound and no title
// evidence — the first match is a guess that must not record a binding on
// a pane that may belong to another live session.
test("a last-resort guess routes the event but flags the binding as uncommitted", async () => {
  const h = await loadPlugin({
    panes:
      "%2\topencode\t/repo\tses_a\t\n" +
      "%4\topencode\t/repo\tses_b\t\n",
  });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: "ses_new", prompt: { text: "go" } });
    await settle(h);

    assert.match(h.events()[0], / env=%2 bind=0$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

// Audit #1: two auto-titled sessions in one directory share long prefixes.
// %2 is bound to ses_a and its TUI displays ses_a's title — a prefix of
// ses_b's longer title. That stamp is explained by %2's own binding, so it
// is not evidence for ses_b: the old ≥8-char prefix match routed ses_b to
// %2 and re-pointed its binding (the reported "two agents writing to each
// other's title" wig).
test("a stamp explained by the pane's own binding is not title evidence for another session", async () => {
  const h = await loadPlugin({
    panes:
      "%2\topencode\t/repo\tses_a\t\tOC | Refactor the auth flow\n" +
      "%4\topencode\t/repo\t\n",
    titles: { ses_a: "Refactor the auth flow", ses_b: "Refactor the auth flow in the API" },
  });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    const plugin = await h.init("/repo", undefined, "/repo");
    await plugin.prompt({ sessionID: "ses_b", prompt: { text: "go" } });
    await settle(h);

    // %2's stamp belongs to ses_a; ses_b free-claims the unbound %4.
    assert.match(h.events()[0], / env=%4 bind=unset$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

// Audit #1: ses_b is already bound to %4 and %4's own stamp confirms it,
// while %2's stamp (ses_a's title, a prefix of ses_b's) loose-matches.
// The titled-versus-bound conflict must not re-point ses_b's binding.
test("a prefix-hit title cannot re-point a binding the bound pane's own stamp confirms", async () => {
  const h = await loadPlugin({
    panes:
      "%2\topencode\t/repo\tses_a\t\tOC | Refactor the auth flow\n" +
      "%4\topencode\t/repo\tses_b\t\tOC | Refactor the auth flow in the API\n",
    titles: { ses_a: "Refactor the auth flow", ses_b: "Refactor the auth flow in the API" },
  });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    const plugin = await h.init("/repo", undefined, "/repo");
    await plugin.prompt({ sessionID: "ses_b", prompt: { text: "go" } });
    await settle(h);

    // %4's TUI displays ses_b's title: the binding is ground truth and
    // %2's prefix hit must not win it.
    assert.match(h.events()[0], / env=%4 bind=unset$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

// Audit #2: the daemon's inherited TMUX_PANE is a guess. When it does
// point at a live opencode pane the event may ride it — but never
// committed, or the CLI records a binding on a pane that may belong to
// another session (the permanent-misroute case the bind flag defuses).
test("an inherited TMUX_PANE pointing at an opencode pane is routed uncommitted", async () => {
  const h = await loadPlugin({ panes: "%3\topencode\t/elsewhere\t\n" });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    process.env.TMUX_PANE = "%3";
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await settle(h);

    // %3 is an opencode pane but in the wrong directory and unbound: the
    // inherited pane is the last resort — routed, flagged bind=0.
    assert.match(h.events()[0], / env=%3 bind=0$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    delete process.env.TMUX_PANE;
    h.dispose();
  }
});

// Audit #3: the 2s pane cache can serve a resolution captured before
// another session's binding write landed, double-claiming one pane. A
// committed resolution therefore invalidates cached resolutions pointing
// at the same pane.
test("a committed resolution invalidates cached resolutions of the same pane", async () => {
  const h = await loadPlugin({
    panes: "%2\topencode\t/repo\t\n%4\topencode\t/repo\t\n",
  });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    const plugin = await h.init("/repo");
    // B resolves first and free-claims %2 (cached).
    await plugin.prompt({ sessionID: "ses_b", prompt: { text: "b1" } });
    // A resolves next, free-claims %2 too, and its hook writes the
    // binding — landed in the pane table here.
    await plugin.prompt({ sessionID: "ses_a", prompt: { text: "a1" } });
    h.setPanes("%2\topencode\t/repo\tses_a\t\n%4\topencode\t/repo\t\n");
    // B's next event must re-resolve instead of riding the pre-write
    // cache entry into re-claiming %2.
    await plugin.prompt({ sessionID: "ses_b", prompt: { text: "b2" } });
    await settle(h);

    assert.match(h.events()[0], / env=%2 bind=unset$/);
    assert.match(h.events()[1], / env=%2 bind=unset$/);
    assert.match(h.events()[2], / env=%4 bind=unset$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

// The reclaim probe must keep accepting truncated stamps: a live binding
// whose pane title is the bound session's title truncated at terminal
// width is NOT stale. Over-tightening the match would let any new session
// steal a live pane whose stamp happens to be truncated.
test("a truncated stamp still proves a binding live (no false reclaim)", async () => {
  const h = await loadPlugin({
    panes:
      "%2\topencode\t/repo\tses_other\t\tOC | Something else entirely\n" +
      "%4\topencode\t/repo\tses_live\t\tOC | Fix opencode session status swap in T…\n",
    titles: {
      ses_other: "Something else entirely",
      ses_live: "Fix opencode session status swap in Tmux sidebar",
    },
  });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    const plugin = await h.init("/repo", undefined, "/repo");
    await plugin.prompt({ sessionID: "ses_new", prompt: { text: "go" } });
    await settle(h);

    // Neither binding is stale (%4's truncated stamp still matches its
    // bound session's full title), so the last resort is the uncommitted
    // first match — not a reclaim of %4.
    assert.match(h.events()[0], / env=%2 bind=0$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

// Turn scoping is per parent: with two mains, a child's tool result is
// kept while its own parent's turn runs — not while ANY turn runs.
test("a child's tool activity is gated on its own parent's turn", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.event({ type: "session.created", data: { sessionID: "ses_a", info: { directory: "/repo", title: "A" } } });
    await plugin.event({ type: "session.created", data: { sessionID: "ses_b", info: { directory: "/repo", title: "B" } } });
    await plugin.event({ type: "session.created", data: { sessionID: "ses_child_a", parentID: "ses_a", title: "ca" } });
    await plugin.event({ type: "session.created", data: { sessionID: "ses_child_b", parentID: "ses_b", title: "cb" } });
    await plugin.prompt({ sessionID: "ses_b", prompt: { text: "turn b" } });
    await plugin.tool({ sessionID: "ses_child_a", tool: "read", input: {}, status: "completed", result: { output: "o", metadata: null } });
    await plugin.tool({ sessionID: "ses_child_b", tool: "read", input: {}, status: "completed", result: { output: "o", metadata: null } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: "ses_a", source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: "ses_a", title: "A" }),
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: "ses_b", source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: "ses_b", title: "B" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: "ses_b", prompt: "turn b" }),
      // Kept (child_b's parent's turn is active) and routed under the
      // parent's id; child_a's result is dropped (its parent is idle).
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: "ses_b", tool_name: "read", tool_input: {}, tool_response: { output: "o", metadata: null } }),
    ]);
  } finally {
    h.dispose();
  }
});

// Regression: a project spans every worktree of the repo, so sibling-
// worktree TUIs all share one projectID and the project check alone passed
// every sibling session's events. Each instance then forwarded the foreign
// session with its own cwd, and resolution's single path match committed
// the foreign session's identity onto that instance's pane — the newest
// session took over every opencode row's title, binding, and run clock.
// Ownership is per directory: a session living in a sibling worktree must
// not be forwarded at all (its own instance owns it).
test("a sibling-worktree session sharing the project is never forwarded", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo/.worktrees/a", "proj_repo");
    // Same project, sibling directory: created, prompting, and turn
    // lifecycle must all be dropped.
    await plugin.event({
      type: "session.created",
      data: { sessionID: "ses_sibling", info: { projectID: "proj_repo", directory: "/repo/.worktrees/b", title: "Sibling" } },
    });
    await plugin.prompt({ sessionID: "ses_sibling", prompt: { text: "sibling turn" } });
    await plugin.event({ type: "session.execution.started", data: { sessionID: "ses_sibling" } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: "ses_sibling" } });
    // A session in THIS instance's directory still forwards normally.
    await plugin.event({
      type: "session.created",
      data: { sessionID: MAIN, info: { projectID: "proj_repo", directory: "/repo/.worktrees/a", title: "Mine" } },
    });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo/.worktrees/a", session_id: MAIN, source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo/.worktrees/a", session_id: MAIN, title: "Mine" }),
    ]);
  } finally {
    h.dispose();
  }
});

// Regression (observed live 2026-12-12): the daemon gives every
// opencode-running directory its own plugin instance, and the bus is
// server-global — the parent (launch-dir) instance sees every nested
// worktree session's events too. It adopted them and forwarded with its
// own cwd, and resolution's last-resort guess landed the nested session's
// busy/started events on one of the parent's panes: a finished session's
// row kept ticking along with the foreign session's clock (the two rows
// even shared the same run-clock stamp). The parent instance must drop
// such sessions entirely once the nested directory has its own opencode
// pane — that directory's instance forwards them with the correct cwd.
test("a nested-worktree session with its own pane is never forwarded by the parent instance", async () => {
  const h = await loadPlugin({
    panes:
      "%2\topencode\t/repo\tses_mine\t\tOC | My work\n" +
      "%4\topencode\t/repo/.opencode/worktrees/wt\tses_nested\t\tOC | Nested work\n",
  });
  try {
    const plugin = await h.init("/repo", "proj_repo");
    // The nested session arrives on the global bus: its directory is
    // under this instance's directory, but the worktree runs its own
    // opencode pane — that directory's own instance hosts it.
    await plugin.event({
      type: "session.created",
      data: {
        sessionID: "ses_nested",
        info: { projectID: "proj_repo", directory: "/repo/.opencode/worktrees/wt", title: "Nested work" },
      },
    });
    await plugin.prompt({ sessionID: "ses_nested", prompt: { text: "nested turn" } });
    await plugin.event({ type: "session.status", data: { sessionID: "ses_nested", status: { type: "busy" } } });
    await plugin.event({ type: "session.execution.started", data: { sessionID: "ses_nested" } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: "ses_nested" } });
    // A session in THIS instance's directory still forwards normally.
    await plugin.event({
      type: "session.created",
      data: { sessionID: MAIN, info: { projectID: "proj_repo", directory: "/repo", title: "Mine" } },
    });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: MAIN, title: "Mine" }),
    ]);
  } finally {
    h.dispose();
  }
});

// The drop must not depend on the hosting instance's binding commit: at
// session creation the two instances' hook chains race, and the nested
// pane may not be bound yet. Pane paths are static from pane creation,
// so the ownership check fires regardless of binding timing.
test("a nested session is dropped before any binding lands on its pane", async () => {
  const h = await loadPlugin({
    panes: "%2\topencode\t/repo\tses_mine\n%4\topencode\t/repo/.opencode/worktrees/wt\n",
  });
  try {
    const plugin = await h.init("/repo", "proj_repo");
    await plugin.event({
      type: "session.created",
      data: {
        sessionID: "ses_nested",
        info: { projectID: "proj_repo", directory: "/repo/.opencode/worktrees/wt", title: "Nested work" },
      },
    });
    await plugin.event({ type: "session.execution.started", data: { sessionID: "ses_nested" } });
    await settle(h, 500);

    assert.deepEqual(h.events(), []);
  } finally {
    h.dispose();
  }
});

// A nested session resumed into one of this instance's own panes keeps
// flowing: the binding on that pane is this instance's proof it hosts the
// session (the original worktree pane may be gone or belong to another
// session), so the ownership drop must not strand it.
test("a nested session bound to this instance's pane still routes to it", async () => {
  const h = await loadPlugin({
    panes: "%2\topencode\t/repo\tses_resumed\n%4\topencode\t/repo/.opencode/worktrees/wt\n",
  });
  try {
    const plugin = await h.init("/repo", "proj_repo");
    await plugin.event({
      type: "session.created",
      data: {
        sessionID: "ses_resumed",
        info: { projectID: "proj_repo", directory: "/repo/.opencode/worktrees/wt", title: "Resumed" },
      },
    });
    await plugin.prompt({ sessionID: "ses_resumed", prompt: { text: "resumed turn" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: "ses_resumed", source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: "ses_resumed", title: "Resumed" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: "ses_resumed", prompt: "resumed turn" }),
    ]);
  } finally {
    h.dispose();
  }
});

// The subdirectory clause's original hedge: a nested session whose
// directory has no opencode pane of its own (headless run, opencode-
// managed worktree) has no competing instance — the parent instance
// keeps forwarding it to its own panes.
test("a nested session with no pane of its own still forwards", async () => {
  const h = await loadPlugin({ panes: "%2\topencode\t/repo\n" });
  try {
    const plugin = await h.init("/repo", "proj_repo");
    await plugin.event({
      type: "session.created",
      data: { sessionID: "ses_nested", info: { projectID: "proj_repo", directory: "/repo/sub", title: "Nested" } },
    });
    await plugin.prompt({ sessionID: "ses_nested", prompt: { text: "go" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: "ses_nested", source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: "ses_nested", title: "Nested" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: "ses_nested", prompt: "go" }),
    ]);
  } finally {
    h.dispose();
  }
});

// Defense in depth for the same takeover: if a foreign session's event
// ever reaches resolution (a stale cache, an unattributable directory),
// the single path match must not COMMIT the binding when the pane's own
// title stamp proves it is still hosting its bound session — recording it
// would re-point the pane onto the foreign session and permanently
// misroute the session that actually lives here.
test("a foreign event onto a single path match is routed uncommitted when the pane's stamp proves its own binding", async () => {
  const h = await loadPlugin({
    panes: "%2\topencode\t/repo/.worktrees/a\tses_live\t\tOC | Live session title\n",
    titles: { ses_live: "Live session title", ses_foreign: "Foreign work" },
  });
  try {
    process.env.TMUX_RECORD_ENV = "1";
    const plugin = await h.init("/repo/.worktrees/a", undefined, "/repo/.worktrees/a");
    await plugin.prompt({ sessionID: "ses_foreign", prompt: { text: "go" } });
    await settle(h);

    // Routed (the event has to land somewhere) but flagged bind=0 so the
    // CLI never records ses_foreign's binding on ses_live's pane.
    assert.match(h.events()[0], / env=%2 bind=0$/);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

// ─── H-bridge-1: background subagents keep the pane lit ─────────────────

// The reported bug: a background subagent keeps working after the main
// turn's model work is done, but the pane flipped idle at the main stop
// and stayed there — the child's events were all gated out. Now the
// child's execution.started tracks its turn, the main stop is held while
// it runs, its tool results keep flowing, and the last child's terminal
// event is what finally stops the pane.
test("a background subagent keeps the pane running until it drains (H-bridge-1)", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.event({ type: "session.created", data: { sessionID: MAIN, title: "Main" } });
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "run agents" } });
    // Background subagent spins up while the main turn runs.
    await plugin.event({ type: "session.created", data: { sessionID: CHILD, parentID: MAIN, title: "bg" } });
    await plugin.event({ type: "session.execution.started", data: { sessionID: CHILD } });
    // The main turn's model work finishes while the child still runs.
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: MAIN } });
    // The child keeps tooling; its results must keep flowing after the
    // main turn is over.
    await plugin.tool({ sessionID: CHILD, tool: "read", input: {}, status: "completed", result: { output: "o", metadata: null } });
    // The child drains: only now does the pane stop.
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: CHILD } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "session-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, source: "startup" }),
      "session-title " + JSON.stringify({ cwd: "/repo", session_id: MAIN, title: "Main" }),
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "run agents" }),
      // The child's start lights the pane (activity forward, routed under
      // the root main so it resolves against the pane's own binding) and
      // adds its tree row.
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "Agent", tool_input: {}, tool_response: null }),
      "subagent-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "child", child_session_id: CHILD }),
      // NO stop after the main's succeeded — held while the child runs.
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "read", tool_input: {}, tool_response: { output: "o", metadata: null } }),
      "subagent-stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "child", child_session_id: CHILD, last_message: "" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("two background subagents stop the pane only after the last one drains", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "session.created", data: { sessionID: "ses_c1", parentID: MAIN, title: "c1" } });
    await plugin.event({ type: "session.created", data: { sessionID: "ses_c2", parentID: MAIN, title: "c2" } });
    await plugin.event({ type: "session.execution.started", data: { sessionID: "ses_c1" } });
    await plugin.event({ type: "session.execution.started", data: { sessionID: "ses_c2" } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: MAIN } });
    // First child drains: a sibling is still running, no stop yet.
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: "ses_c1" } });
    await plugin.tool({ sessionID: "ses_c2", tool: "bash", input: {}, status: "completed", result: { output: "o", metadata: null } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: "ses_c2" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "Agent", tool_input: {}, tool_response: null }),
      "subagent-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "c1", child_session_id: "ses_c1" }),
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "Agent", tool_input: {}, tool_response: null }),
      "subagent-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "c2", child_session_id: "ses_c2" }),
      "subagent-stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "c1", child_session_id: "ses_c1", last_message: "" }),
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "bash", tool_input: {}, tool_response: { output: "o", metadata: null } }),
      "subagent-stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "c2", child_session_id: "ses_c2", last_message: "" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("a mid-turn child finishing never stops the pane under a running main turn", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "session.created", data: { sessionID: CHILD, parentID: MAIN, title: "sync" } });
    await plugin.event({ type: "session.execution.started", data: { sessionID: CHILD } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: CHILD } });
    // The main turn keeps going and finishes normally.
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: MAIN } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "Agent", tool_input: {}, tool_response: null }),
      "subagent-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "child", child_session_id: CHILD }),
      "subagent-stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "child", child_session_id: CHILD, last_message: "" }),
      // Exactly one stop, from the main turn's own terminal event.
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("a child starting after the main stop flips the pane back via an activity forward", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: MAIN } });
    // A background task's child only starts now (its started event raced
    // the main's terminal and lost): the pane already went idle, so the
    // start must light it again — and the drain must stop it.
    await plugin.event({ type: "session.created", data: { sessionID: CHILD, parentID: MAIN, title: "late" } });
    await plugin.event({ type: "session.execution.started", data: { sessionID: CHILD } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: CHILD } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "Agent", tool_input: {}, tool_response: null }),
      "subagent-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "child", child_session_id: CHILD }),
      "subagent-stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "child", child_session_id: CHILD, last_message: "" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("a failed child releases the turn and drains the pane with a plain stop", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "session.created", data: { sessionID: CHILD, parentID: MAIN, title: "boom" } });
    await plugin.event({ type: "session.execution.started", data: { sessionID: CHILD } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: MAIN } });
    await plugin.event({ type: "session.execution.failed", data: { sessionID: CHILD, error: { type: "provider", message: "boom" } } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "Agent", tool_input: {}, tool_response: null }),
      "subagent-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "child", child_session_id: CHILD }),
      "subagent-stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "child", child_session_id: CHILD, last_message: "" }),
      // The child's failure is the child's — the drain lands a plain stop,
      // not the turn-level stop-failure.
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("a shutdown interrupt always stops the pane even with children tracked", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "session.created", data: { sessionID: CHILD, parentID: MAIN, title: "bg" } });
    await plugin.event({ type: "session.execution.started", data: { sessionID: CHILD } });
    // Daemon shutdown kills the children too — no drain stop would ever
    // come, so the interrupt's stop must not be held.
    await plugin.event({ type: "session.execution.interrupted", data: { sessionID: MAIN, reason: "shutdown" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "Agent", tool_input: {}, tool_response: null }),
      "subagent-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "child", child_session_id: CHILD }),
      // Daemon shutdown kills the child too: drain its tree row before the
      // stop so the pane cannot defer onto a dead subagent.
      "subagent-stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "subagent", agent_id: "child", child_session_id: CHILD, last_message: "" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

// The experimental.idle hook (opencode 2.2.1+) carries the authoritative
// background list: a child whose started event was missed is recorded from
// it, the held stop survives until the list drains, and a later idle fire
// with an empty list releases the stop even when the child's terminal
// event was lost.
test("the experimental.idle background list holds and releases the stop", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    // No session.created for the child (its created event was missed); the
    // idle hook's background entry is what teaches the bridge the lineage.
    await plugin.idle({
      sessionID: MAIN,
      background: [{ kind: "subagent", sessionID: MAIN, childSessionID: CHILD, agent: "explore", description: "dig" }],
    });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: MAIN } });
    // The child's tool results flow while it runs.
    await plugin.tool({ sessionID: CHILD, tool: "read", input: {}, status: "completed", result: { output: "o", metadata: null } });
    // The child's terminal event is lost; the idle hook re-fires drained.
    await plugin.idle({ sessionID: MAIN, background: [] });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      // The idle hook's background entry teaches the bridge the child and
      // emits its tree row with the agent name it carries.
      "subagent-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "explore", agent_id: "child", child_session_id: CHILD }),
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "read", tool_input: {}, tool_response: { output: "o", metadata: null } }),
      "subagent-stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "explore", agent_id: "child", child_session_id: CHILD, last_message: "" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("a non-subagent background list never holds the stop", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    // A main-owned background shell keeps the daemon's list non-empty, but
    // only subagent entries hold the pane (an abandoned dev server would
    // otherwise glow forever).
    await plugin.idle({
      sessionID: MAIN,
      background: [{ kind: "shell", sessionID: MAIN, shellID: "sh_1", command: "npm run dev" }],
    });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: MAIN } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("the event pump subscribes with the handled-types filter", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await settle(h);
    const types = h.subscribeOptions()?.types;
    assert.ok(Array.isArray(types), "subscribe must receive a types filter");
    for (const expected of [
      "session.created",
      "session.renamed",
      "session.status",
      "session.idle",
      "session.execution.started",
      "session.execution.succeeded",
      "session.execution.failed",
      "session.execution.interrupted",
      "permission.asked",
      "permission.replied",
      "form.created",
      "form.replied",
      "form.cancelled",
    ]) {
      assert.ok(types.includes(expected), `types filter must include ${expected}`);
    }
  } finally {
    h.dispose();
  }
});

// ─── M-bridge-1 / M-bridge-3: chain robustness ──────────────────────────

// A wedged hook spawn used to hold its link for 3s and then silently keep
// running — its late tmux writes raced the next link's writes. The spawn
// is now killed at the timeout (its late line must never land) and the
// chain moves on immediately.
test("a wedged hook spawn is killed and cannot wedge the chain", { timeout: 20000 }, async () => {
  const h = await loadPlugin({ slowHookMarker: true });
  try {
    const plugin = await h.init("/repo");
    writeFileSync(h.slowMarker, "1");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    rmSync(h.slowMarker);
    // The next link must not wait for the killed one beyond its timeout.
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: MAIN } });
    await settle(h, 10000);

    const events = h.events();
    assert.equal(
      events.filter((line) => line.startsWith("user-prompt-submit")).length,
      0,
      "the killed spawn must never write its (late) line",
    );
    assert.ok(
      events.some((line) => line.startsWith("stop ")),
      "the chain must keep flowing after the killed spawn",
    );
  } finally {
    h.dispose();
  }
});

// A hung `ctx.session.get` (wedged daemon RPC) used to wedge the pump and
// the hook chain forever. Lookups are now bounded; the flow continues.
test("a hung session lookup times out and the pump keeps flowing", { timeout: 20000 }, async () => {
  const h = await loadPlugin({ hangLookupsFor: ["ses_lost_child"] });
  try {
    const plugin = await h.init("/repo");
    await plugin.event({ type: "session.created", data: { sessionID: MAIN, title: "Main" } });
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    // An unknown child's started event triggers a lookup that hangs —
    // bounded — then the pump continues with the next event.
    await plugin.event({ type: "session.execution.started", data: { sessionID: "ses_lost_child" } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: MAIN } });
    // The hung lookup holds the pump for its bound; wait past it for the
    // stop that proves the flow recovered.
    const start = Date.now();
    while (Date.now() - start < 9000) {
      if (h.events().some((line) => line.startsWith("stop "))) break;
      await new Promise((resolve) => setTimeout(resolve, 100));
    }

    assert.ok(
      h.events().some((line) => line.startsWith("stop ")),
      "the chain must keep flowing after a hung lookup",
    );
  } finally {
    h.dispose();
  }
});

// ─── L-bridge-1 / L-bridge-2: bounded caches and turn state ─────────────

// The bus is server-global: every session ever created on the daemon
// reaches the instance. The per-session caches must cap themselves without
// disturbing a live turn.
test("session caches cap themselves and live turns survive pruning", { timeout: 20000 }, async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo", "proj_mine");
    const foreign = [];
    for (let i = 0; i < 600; i += 1) {
      foreign.push({
        type: "session.created",
        data: { sessionID: `ses_foreign_${i}`, info: { projectID: "proj_other", directory: `/other/${i}`, title: `F${i}` } },
      });
    }
    plugin.raw(foreign);
    // Live turn interleaved with the bulk (protected from pruning).
    await plugin.event({ type: "session.created", data: { sessionID: MAIN, info: { projectID: "proj_mine", directory: "/repo", title: "Main" } } });
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "mine" } });
    await settle(h, 10000);

    const events = h.events();
    assert.ok(events.some((line) => line.includes(`"session_id":"${MAIN}"`)), "the live session must keep working");
    assert.ok(events.every((line) => !line.includes("ses_foreign_")), "foreign sessions must never forward");
    // The cap held: foreign creations beyond the cap were evicted (not
    // observable directly), but the instance still functions — and a
    // foreign prompt after the prune is still gated by its project.
    await plugin.event({ type: "session.created", data: { sessionID: "ses_foreign_late", info: { projectID: "proj_other", directory: "/other/late", title: "Late" } } });
    await plugin.prompt({ sessionID: "ses_foreign_late", prompt: { text: "late" } });
    await settle(h);
    assert.deepEqual(
      h.events().filter((line) => line.includes("ses_foreign_late")),
      [],
    );
  } finally {
    h.dispose();
  }
});

// A terminal event lost entirely (stream hiccup, plugin reload) leaves the
// turn active forever. The staleness bound drops the entry; when the pane
// still shows running, the stop is forwarded so the elapsed timer finally
// lands. A waiting pane is left alone (a pending permission is live state).
test("a stale turn entry is dropped and a still-running pane is stopped (L-bridge-2)", { timeout: 20000 }, async () => {
  process.env.TMUX_AGENT_SIDEBAR_TURN_STALE_MS = "50";
  const h = await loadPlugin({ panes: "%2\topencode\t/repo\tses_main\trunning\n" });
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    // No terminal event ever arrives. Any later bus event runs the sweep,
    // which expires the turn and repairs the running pane.
    await new Promise((resolve) => setTimeout(resolve, 300));
    await plugin.event({ type: "permission.asked", data: { sessionID: "ses_unrelated", id: "per_x" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, last_message: "" }),
    ]);
  } finally {
    delete process.env.TMUX_AGENT_SIDEBAR_TURN_STALE_MS;
    h.dispose();
  }
});

test("a stale turn on a waiting pane is dropped without clobbering the prompt", { timeout: 20000 }, async () => {
  process.env.TMUX_AGENT_SIDEBAR_TURN_STALE_MS = "50";
  const h = await loadPlugin({ panes: "%2\topencode\t/repo\tses_main\twaiting\n" });
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "permission.asked", data: { sessionID: MAIN, id: "per_1" } });
    await new Promise((resolve) => setTimeout(resolve, 300));
    // The ask's own event runs the sweep; the pane shows waiting, so the
    // stale turn is dropped but no stop may fire over the live prompt.
    await plugin.event({ type: "permission.asked", data: { sessionID: "ses_unrelated", id: "per_x" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "notification " + JSON.stringify({ cwd: "/repo", session_id: MAIN, wait_reason: "permission" }),
    ]);
  } finally {
    delete process.env.TMUX_AGENT_SIDEBAR_TURN_STALE_MS;
    h.dispose();
  }
});

// ── B-11: per-instance link callbacks ─────────────────────────────────────
//
// The shared daemon loads the bridge module once and calls setup(ctx) once
// per project. The title resolver and parent router used to live in
// module-level slots, so the newest setup() overwrote every earlier
// instance's view. Both tests below init a second project whose
// ctx.session.get always throws — exactly what a disposed or foreign
// instance's callbacks would do — and then drive the FIRST instance; its
// routing must still work through its own callbacks.

test("a later project's setup does not hijack the first instance's title lookups (B-11)", { timeout: 20000 }, async () => {
  process.env.TMUX_RECORD_ENV = "1";
  const h = await loadPlugin({
    // Two opencode panes in /repoA: %1 is unbound but its TUI title stamps
    // ses_a's title; %2 carries an earlier binding for ses_a and no title.
    // Title evidence must win over the contradicting binding → %1.
    panes: [
      "%1\topencode\t/repoA\t\tidle\tOC | Alpha task",
      "%2\topencode\t/repoA\tses_a\trunning\t",
    ].join("\n"),
    titles: { ses_a: "Alpha task" },
  });
  try {
    const pluginA = await h.init("/repoA", "projA", "/repoA");
    // A warm-up event for a different session (different resolution key),
    // so the target resolution below is uncached.
    await pluginA.event({ type: "session.created", data: { sessionID: "ses_warm" } });
    // Project B's setup overwrites the module slots; its ctx.session.get
    // always throws ("not found"), so a hijacked resolver returns "".
    await h.init("/repoB", "projB");
    await pluginA.prompt({ sessionID: "ses_a", prompt: { text: "go" } });
    await settle(h);

    const prompts = h.events().filter((line) => line.startsWith("user-prompt-submit"));
    assert.equal(prompts.length, 1);
    assert.ok(prompts[0].includes('"session_id":"ses_a"'), prompts[0]);
    // With A's own resolver the title stamp on %1 wins; hijacked, the
    // lookup returns "" and the pre-existing binding on %2 wins instead.
    assert.ok(prompts[0].includes("env=%1"), prompts[0]);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

test("a later project's setup does not hijack the first instance's parent routing (B-11)", { timeout: 20000 }, async () => {
  const h = await loadPlugin({
    panes: "%1\topencode\t/repoA\t\tidle\t",
  });
  try {
    const pluginA = await h.init("/repoA", "projA", "/repoA");
    await pluginA.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await pluginA.event({
      type: "session.created",
      data: { sessionID: CHILD, info: { projectID: "projA", directory: "/repoA", parentID: MAIN, title: "sub" } },
    });
    // Project B's setup: its parent map is empty and its ctx.session.get
    // always throws, so a hijacked router passes the child id through
    // unchanged.
    await h.init("/repoB", "projB");
    // A child's tool result must ride under the parent's identity (A's
    // parent map), never the child's own id.
    await pluginA.tool({ sessionID: CHILD, tool: "read", input: {}, status: "completed", result: { output: "o", metadata: null } });
    await settle(h);

    const activity = h.events().filter((line) => line.startsWith("activity-log"));
    assert.deepEqual(activity, [
      "activity-log " + JSON.stringify({ cwd: "/repoA", session_id: MAIN, tool_name: "read", tool_input: {}, tool_response: { output: "o", metadata: null } }),
    ]);
  } finally {
    h.dispose();
  }
});

// ── B-24: rename gating, form-reply unwrapping, root-main routing ─────────

test("a foreign project's rename is gated even while no main session is known (B-24)", { timeout: 20000 }, async () => {
  const h = await loadPlugin({
    panes: "%1\topencode\t/repoA\t\tidle\t",
    // ses_f belongs to another project; the instance-wide lookup never
    // sees it created.
    sessions: { ses_f: { projectID: "projF", directory: "/elsewhere" } },
  });
  try {
    const plugin = await h.init("/repoA", "projA", "/repoA");
    // While mainSessions is empty everything used to pass isMainSession —
    // including a foreign project's rename, which forwarded with this
    // instance's cwd and stamped an unbound pane.
    await plugin.event({ type: "session.renamed", data: { sessionID: "ses_f", title: "Foreign" } });
    // A rename of a session this instance hosts still forwards.
    await plugin.event({
      type: "session.created",
      data: { sessionID: MAIN, info: { projectID: "projA", directory: "/repoA", title: "Main" } },
    });
    await plugin.event({ type: "session.renamed", data: { sessionID: MAIN, title: "Renamed" } });
    await settle(h);

    assert.deepEqual(
      h.events().filter((line) => line.startsWith("session-title")),
      [
        "session-title " + JSON.stringify({ cwd: "/repoA", session_id: MAIN, title: "Main" }),
        "session-title " + JSON.stringify({ cwd: "/repoA", session_id: MAIN, title: "Renamed" }),
      ],
    );
  } finally {
    h.dispose();
  }
});

test("form replies unwrap the form owner and unbind empty/global owners (B-24)", { timeout: 20000 }, async () => {
  process.env.TMUX_RECORD_ENV = "1";
  const h = await loadPlugin({
    panes: "%1\topencode\t/repoA\t\tidle\t",
  });
  try {
    const plugin = await h.init("/repoA", "projA", "/repoA");
    // 2.1.x: the elicitation form is owned by the non-session "global"
    // sentinel, nested under data.form. The reply must clear the wait but
    // never record "global" as the pane's binding (bind=0).
    await plugin.event({ type: "form.replied", data: { form: { sessionID: "global" } } });
    // Legacy flat permission reply with a real session: no unbind flag.
    await plugin.event({ type: "permission.replied", data: { sessionID: "ses_plain" } });
    // 2.1.x form reply with no owner at all: "" is equally unbindable.
    await plugin.event({ type: "form.cancelled", data: { form: {} } });
    await settle(h);

    const replies = h.events().filter((line) => line.startsWith("user-prompt-submit"));
    assert.equal(replies.length, 3);
    assert.ok(replies[0].includes('"session_id":"global"') && replies[0].includes("bind=0"), replies[0]);
    assert.ok(replies[1].includes('"session_id":"ses_plain"') && replies[1].includes("bind=unset"), replies[1]);
    assert.ok(replies[2].includes('"session_id":""') && replies[2].includes("bind=0"), replies[2]);
  } finally {
    delete process.env.TMUX_RECORD_ENV;
    h.dispose();
  }
});

// The sidebar's subagent tree is driven by SubagentStart/SubagentStop.
// OpenCode has no upstream subagent hook, so the bridge derives the pair
// from a child session's turns: start when the child turn starts, stop
// when it drains, with the session's `agent` name as the display type and
// the shared `ses_` id prefix stripped so the tree tag is distinct.
test("a child turn emits subagent tree start/stop with the session agent", async () => {
  const h = await loadPlugin();
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({
      type: "session.created",
      data: { sessionID: "ses_abc123", info: { parentID: MAIN, agent: "explore", title: "sub" } },
    });
    await plugin.event({ type: "session.execution.started", data: { sessionID: "ses_abc123" } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: "ses_abc123" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "Agent", tool_input: {}, tool_response: null }),
      "subagent-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "explore", agent_id: "abc123", child_session_id: "ses_abc123" }),
      "subagent-stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "explore", agent_id: "abc123", child_session_id: "ses_abc123", last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("a missed session.created resolves the child's agent via the server lookup", async () => {
  const h = await loadPlugin({
    sessions: { ses_def456: { parentID: MAIN, agent: "build", directory: "/repo" } },
  });
  try {
    const plugin = await h.init("/repo");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({ type: "session.execution.started", data: { sessionID: "ses_def456" } });
    await plugin.event({ type: "session.execution.succeeded", data: { sessionID: "ses_def456" } });
    await settle(h);

    assert.deepEqual(h.events(), [
      "user-prompt-submit " + JSON.stringify({ cwd: "/repo", session_id: MAIN, prompt: "go" }),
      "activity-log " + JSON.stringify({ cwd: "/repo", session_id: MAIN, tool_name: "Agent", tool_input: {}, tool_response: null }),
      "subagent-start " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "build", agent_id: "def456", child_session_id: "ses_def456" }),
      "subagent-stop " + JSON.stringify({ cwd: "/repo", session_id: MAIN, agent_type: "build", agent_id: "def456", child_session_id: "ses_def456", last_message: "" }),
    ]);
  } finally {
    h.dispose();
  }
});

test("a grandchild subagent routes all the way up to the root main (B-24)", { timeout: 20000 }, async () => {
  const h = await loadPlugin({
    panes: "%1\topencode\t/repoA\t\tidle\t",
  });
  const GRAND = "ses_grand";
  try {
    const plugin = await h.init("/repoA", "projA", "/repoA");
    await plugin.prompt({ sessionID: MAIN, prompt: { text: "go" } });
    await plugin.event({
      type: "session.created",
      data: { sessionID: CHILD, info: { projectID: "projA", directory: "/repoA", parentID: MAIN, title: "sub" } },
    });
    await plugin.event({
      type: "session.created",
      data: { sessionID: GRAND, info: { projectID: "projA", directory: "/repoA", parentID: CHILD, title: "nested" } },
    });
    // The grandchild's tool result used to route one hop up — to CHILD,
    // another child session — rebinding the pane under a non-main id and
    // wiping its title. It must ride under the root main instead.
    await plugin.tool({ sessionID: GRAND, tool: "read", input: {}, status: "completed", result: { output: "o", metadata: null } });
    await settle(h);

    const activity = h.events().filter((line) => line.startsWith("activity-log"));
    assert.deepEqual(activity, [
      "activity-log " + JSON.stringify({ cwd: "/repoA", session_id: MAIN, tool_name: "read", tool_input: {}, tool_response: { output: "o", metadata: null } }),
    ]);
  } finally {
    h.dispose();
  }
});
