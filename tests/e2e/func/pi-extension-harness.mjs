#!/usr/bin/env node

import assert from "node:assert/strict";
import { appendFileSync, existsSync, readFileSync, realpathSync } from "node:fs";
import { chmod, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import * as nodeModule from "node:module";
import { tmpdir } from "node:os";
import { delimiter, dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { randomUUID } from "node:crypto";
import { spawn } from "node:child_process";
import { createServer } from "node:net";

const here = dirname(fileURLToPath(import.meta.url));
const extensionPath = resolve(here, "../../../dist/pi-extension.ts");
const ASK_USER_BLOCKED_EVENT = "rpiv:ask-user:blocked";
const BG_REQUEST = "pi-background-tasks:request:v1";
const BG_RESPONSE = "pi-background-tasks:response:v1";
const BG_TERMINAL = "pi-background-tasks:terminal:v1";
const tempDir = await mkdtemp(join(tmpdir(), "scribe-pi-extension-"));
const helperPath = join(tempDir, "fake-helper.mjs");

const helperSource = `#!/usr/bin/env node
import { appendFileSync } from "node:fs";
const chunks = [];
for await (const chunk of process.stdin) chunks.push(chunk);
const record = {
  phase: "start",
  argv: process.argv.slice(2),
  stdin: Buffer.concat(chunks).toString("utf8"),
  time: Date.now(),
  pid: process.pid,
};
appendFileSync(process.env.FAKE_HELPER_LOG, JSON.stringify(record) + "\\n");
const sleepMs = Number(process.env.FAKE_HELPER_SLEEP_MS || 0);
if (sleepMs > 0) await new Promise((resolve) => setTimeout(resolve, sleepMs));
appendFileSync(process.env.FAKE_HELPER_LOG, JSON.stringify({
  phase: "end",
  time: Date.now(),
  pid: process.pid,
}) + "\\n");
`;

await writeFile(helperPath, helperSource);
await chmod(helperPath, 0o755);

const originalEnv = {
  SCRIBE_HOOK_HELPER: process.env.SCRIBE_HOOK_HELPER,
  SCRIBE_HOOK_SOCK: process.env.SCRIBE_HOOK_SOCK,
  SCRIBE_SESSION_ID: process.env.SCRIBE_SESSION_ID,
  PI_SUBAGENT_CHILD: process.env.PI_SUBAGENT_CHILD,
  PI_CLIPBOARD_OSC52: process.env.PI_CLIPBOARD_OSC52,
  FAKE_HELPER_LOG: process.env.FAKE_HELPER_LOG,
  FAKE_HELPER_SLEEP_MS: process.env.FAKE_HELPER_SLEEP_MS,
};

// The extension imports pi-tui by package name, which resolves only inside Pi.
// While `piTuiUrl` is set the name resolves to that file instead, so the
// mirror test can hand the extension the installed package.
let piTuiUrl;
nodeModule.registerHooks?.({
  resolve(specifier, context, nextResolve) {
    if (piTuiUrl && specifier === "@earendil-works/pi-tui") {
      return { url: piTuiUrl, shortCircuit: true };
    }
    return nextResolve(specifier, context);
  },
});

let importCounter = 0;
const { default: extensionFactory } = await import(
  `${pathToFileURL(extensionPath).href}?harness=${importCounter++}`
);

class FakeEventBus {
  handlers = new Map();

  on(name, handler) {
    const handlers = this.handlers.get(name) ?? new Set();
    handlers.add(handler);
    this.handlers.set(name, handlers);
    return () => handlers.delete(handler);
  }

  emit(name, payload) {
    for (const handler of this.handlers.get(name) ?? []) handler(payload);
  }
}

class FakeExtensionAPI {
  handlers = new Map();
  tools = new Map();
  markdownTransformers = [];
  events = new FakeEventBus();

  registerMarkdownTransformer(transformer) {
    this.markdownTransformers.push(transformer);
  }

  on(name, handler) {
    const handlers = this.handlers.get(name) ?? [];
    handlers.push(handler);
    this.handlers.set(name, handlers);
  }

  registerTool(tool) {
    assert.ok(!this.tools.has(tool.name), `duplicate tool registration: ${tool.name}`);
    this.tools.set(tool.name, tool);
  }

  handler(name) {
    const handlers = this.handlers.get(name) ?? [];
    assert.equal(handlers.length, 1, `expected one ${name} handler`);
    return handlers[0];
  }

  count(name) {
    return (this.handlers.get(name) ?? []).length;
  }
}

function makeContext(percent = null) {
  return {
    getContextUsage() {
      return percent === undefined ? undefined : { tokens: 1, contextWindow: 2, percent };
    },
  };
}

function setHarnessEnv(logPath, sleepMs = 0, helper = helperPath) {
  process.env.SCRIBE_HOOK_HELPER = helper;
  process.env.SCRIBE_HOOK_SOCK = join(tempDir, "scribe.sock");
  process.env.SCRIBE_SESSION_ID = randomUUID();
  delete process.env.PI_SUBAGENT_CHILD;
  process.env.FAKE_HELPER_LOG = logPath;
  process.env.FAKE_HELPER_SLEEP_MS = String(sleepMs);
}

function restoreEnv() {
  for (const [name, value] of Object.entries(originalEnv)) {
    if (value === undefined) delete process.env[name];
    else process.env[name] = value;
  }
}

async function records(logPath) {
  let text;
  try {
    text = await readFile(logPath, "utf8");
  } catch (error) {
    if (error?.code === "ENOENT") return [];
    throw error;
  }
  return text.trim() ? text.trim().split("\n").map((line) => JSON.parse(line)) : [];
}

async function starts(logPath) {
  return (await records(logPath)).filter((record) => record.phase === "start");
}

async function waitFor(test, message, timeoutMs = 5000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const value = await test();
    if (value) return value;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  assert.fail(message);
}

function parsedCalls(entries) {
  return entries.map((entry) => ({
    event: entry.argv[1]?.replace("--event=", ""),
    payload: JSON.parse(entry.stdin),
  }));
}

function assertFixedArgv(entries) {
  const allowed = new Set([
    "state_changed",
    "session_stopped",
    "state_cleared",
    "prompt_received",
    "task_label_changed",
    "task_label_cleared",
    "context_changed",
    "issue_focused",
  ]);
  for (const entry of entries) {
    assert.equal(entry.argv.length, 3, "helper argv must contain fixed selectors only");
    assert.equal(entry.argv[0], "--provider=pi");
    assert.match(entry.argv[1], /^--event=[a-z_]+$/);
    assert.ok(allowed.has(entry.argv[1].slice("--event=".length)));
    assert.equal(entry.argv[2], "--payload-stdin");
    assert.doesNotThrow(() => JSON.parse(entry.stdin));
  }
}

// The real helper, when one has been built: `SCRIBE_REAL_HOOK_HELPER`, or
// the workspace's own debug or release binary.
function realHelperPath() {
  const candidates = [
    process.env.SCRIBE_REAL_HOOK_HELPER,
    resolve(here, "../../../target/debug/scribe-hook-helper"),
    resolve(here, "../../../target/release/scribe-hook-helper"),
  ];
  return candidates.find((candidate) => candidate && existsSync(candidate));
}

// The fake helper records what the extension sends; only the real one decides
// what the server gets. It exits 0 and prints nothing whether or not it
// accepted an invocation, so acceptance is observed where the server would
// see it: a frame arriving on the hook socket. Every distinct invocation the
// tests above recorded is replayed, which pins the extension's event tokens,
// state strings and required payload keys against the helper that ships.
async function assertRealHelperAccepts(entries) {
  const real = realHelperPath();
  if (!real) {
    assert.notEqual(
      process.env.SCRIBE_REQUIRE_REAL_HOOK_HELPER,
      "1",
      "no scribe-hook-helper binary found; build it or set SCRIBE_REAL_HOOK_HELPER",
    );
    console.log("pi-extension harness: scribe-hook-helper is not built; acceptance replay skipped");
    return;
  }

  const socketPath = join(tempDir, "real.sock");
  let frames = 0;
  const server = createServer((socket) => {
    socket.on("error", () => {});
    // Closing is the acknowledgement the helper waits for.
    socket.once("data", () => {
      frames += 1;
      socket.destroy();
    });
  });
  await new Promise((resolvePromise, reject) => {
    server.once("error", reject);
    server.listen(socketPath, resolvePromise);
  });

  const distinct = new Map();
  for (const entry of entries) distinct.set(JSON.stringify([entry.argv, entry.stdin]), entry);
  try {
    for (const entry of distinct.values()) {
      let accepted = false;
      // The helper gives itself 100 ms to deliver; a loaded machine can eat
      // that once, so a miss is retried before it counts as a rejection.
      for (let attempt = 0; attempt < 3 && !accepted; attempt += 1) {
        const before = frames;
        await new Promise((resolvePromise) => {
          const child = spawn(real, entry.argv, {
            stdio: ["pipe", "ignore", "ignore"],
            env: { SCRIBE_HOOK_SOCK: socketPath, SCRIBE_SESSION_ID: randomUUID() },
          });
          child.once("error", resolvePromise);
          child.once("close", resolvePromise);
          child.stdin.on("error", () => {});
          child.stdin.end(entry.stdin);
        });
        await new Promise((resolvePromise) => setTimeout(resolvePromise, 20));
        accepted = frames > before;
      }
      assert.ok(
        accepted,
        `scribe-hook-helper dropped \`${entry.argv.join(" ")}\` with payload ${entry.stdin}`,
      );
    }
  } finally {
    await new Promise((resolvePromise) => server.close(resolvePromise));
  }
  console.log(`pi-extension harness: real helper accepted ${distinct.size} distinct invocations`);
}

function assertNoPermissionPrompt(entries) {
  for (const { payload } of parsedCalls(entries)) {
    assert.notEqual(payload.state, "permission_prompt");
  }
}

async function shutdown(api, reason = "quit") {
  if (api.count("session_shutdown") === 0) return;
  await api.handler("session_shutdown")({ type: "session_shutdown", reason }, makeContext());
}

// @lat: [[test#Test Harness#Pi Extension Harness#Startup and duplicate guard]]
async function testStartupAndDuplicateGuard() {
  const logPath = join(tempDir, "startup.jsonl");
  setHarnessEnv(logPath);
  const first = new FakeExtensionAPI();
  const duplicate = new FakeExtensionAPI();
  delete process.env.PI_CLIPBOARD_OSC52;
  extensionFactory(first);
  assert.equal(process.env.PI_CLIPBOARD_OSC52, "1", "a Scribe pane must opt Pi into OSC 52 copies");
  extensionFactory(duplicate);
  assert.equal(duplicate.handlers.size, 0, "duplicate load must not register handlers");

  first.handler("session_start")({ type: "session_start", reason: "startup" }, makeContext());
  const entries = await waitFor(async () => {
    const value = await starts(logPath);
    return value.length >= 2 ? value : null;
  }, "startup events did not arrive");
  assert.deepEqual(parsedCalls(entries.slice(0, 2)), [
    { event: "task_label_cleared", payload: {} },
    { event: "state_changed", payload: { state: "idle_prompt" } },
  ]);
  await shutdown(first);
  return starts(logPath);
}

// @lat: [[test#Test Harness#Pi Extension Harness#Session file for cold restart]]
async function testSessionFileRidesStateEdges() {
  const logPath = join(tempDir, "session-file.jsonl");
  setHarnessEnv(logPath);
  const api = new FakeExtensionAPI();
  extensionFactory(api);
  const sessionStart = api.handler("session_start");
  const withFile = (file) => ({ ...makeContext(), sessionManager: { getSessionFile: () => file } });
  const sessionFile = join(tempDir, "sessions", "session.jsonl");

  sessionStart({ type: "session_start", reason: "startup" }, withFile(sessionFile));
  api.handler("agent_settled")({ type: "agent_settled" }, makeContext());
  // A path Scribe would truncate or strip names another file, and an ephemeral
  // session has none: each must start a session that reports no file at all.
  const unusable = ["sessions/relative.jsonl", `/${"a".repeat(256)}`, "/tmp/a\nb.jsonl", undefined];
  for (const file of unusable) {
    sessionStart({ type: "session_start", reason: "new" }, withFile(file));
  }

  const expected = 3 + 2 * unusable.length;
  await waitFor(async () => (await starts(logPath)).length >= expected, "session file events missing");
  assert.deepEqual(parsedCalls(await starts(logPath)), [
    { event: "task_label_cleared", payload: {} },
    { event: "state_changed", payload: { state: "idle_prompt", conversation_id: sessionFile } },
    { event: "session_stopped", payload: { last_message: "", conversation_id: sessionFile } },
    ...unusable.flatMap(() => [
      { event: "task_label_cleared", payload: {} },
      { event: "state_changed", payload: { state: "idle_prompt" } },
    ]),
  ]);
  await shutdown(api);
  return starts(logPath);
}

// @lat: [[test#Test Harness#Pi Extension Harness#Input sources and order]]
async function testInputSourcesAndOrder() {
  const logPath = join(tempDir, "input.jsonl");
  setHarnessEnv(logPath);
  const api = new FakeExtensionAPI();
  extensionFactory(api);
  const input = api.handler("input");
  const ctx = makeContext();

  const prompt = "\n /reload\n Build the thing; safely\u0001";
  assert.deepEqual(
    input({ type: "input", text: prompt, source: "interactive" }, ctx),
    { action: "continue" },
  );
  await waitFor(async () => (await starts(logPath)).length >= 3, "interactive events missing");
  assert.deepEqual(parsedCalls((await starts(logPath)).slice(0, 3)), [
    { event: "state_changed", payload: { state: "processing" } },
    { event: "prompt_received", payload: { text: prompt } },
    { event: "task_label_changed", payload: { label: "Build the thing, safely" } },
  ]);

  input({ type: "input", text: "RPC request", source: "rpc" }, ctx);
  await waitFor(async () => (await starts(logPath)).length >= 6, "RPC events missing");
  assert.deepEqual(parsedCalls((await starts(logPath)).slice(3, 6)), [
    { event: "state_changed", payload: { state: "processing" } },
    { event: "prompt_received", payload: { text: "RPC request" } },
    { event: "task_label_changed", payload: { label: "RPC request" } },
  ]);

  const before = (await starts(logPath)).length;
  input({ type: "input", text: "machine turn", source: "extension" }, ctx);
  await new Promise((resolve) => setTimeout(resolve, 30));
  assert.equal((await starts(logPath)).length, before, "extension input must be ignored");
  await shutdown(api);
  return starts(logPath);
}

// @lat: [[test#Test Harness#Pi Extension Harness#Shared questionnaire wait]]
async function testSharedQuestionnaireWait() {
  const logPath = join(tempDir, "questionnaire.jsonl");
  setHarnessEnv(logPath);
  const api = new FakeExtensionAPI();
  extensionFactory(api);
  const stateCalls = async () =>
    parsedCalls(await starts(logPath))
      .filter(({ event }) => event === "state_changed")
      .map(({ payload }) => payload.state);

  api.handler("input")({ type: "input", text: "Wait for a choice", source: "interactive" }, makeContext());
  await waitFor(async () => (await stateCalls()).length >= 1, "initial Processing state missing");
  assert.deepEqual(await stateCalls(), ["processing"]);

  // Opening blocks Pi inside the still-running tool.
  api.events.emit(ASK_USER_BLOCKED_EVENT, { active: true });
  await waitFor(async () => (await stateCalls()).length >= 2, "questionnaire open state missing");
  assert.deepEqual(await stateCalls(), ["processing", "waiting_for_input"]);

  // Answering unblocks it; reopening then cancelling does the same.
  api.events.emit(ASK_USER_BLOCKED_EVENT, { active: false });
  await waitFor(async () => (await stateCalls()).length >= 3, "questionnaire answer state missing");
  assert.deepEqual(await stateCalls(), ["processing", "waiting_for_input", "processing"]);

  api.events.emit(ASK_USER_BLOCKED_EVENT, { active: true });
  api.events.emit(ASK_USER_BLOCKED_EVENT, { active: false });
  await waitFor(async () => (await stateCalls()).length >= 5, "questionnaire cancel state missing");
  assert.deepEqual(await stateCalls(), [
    "processing",
    "waiting_for_input",
    "processing",
    "waiting_for_input",
    "processing",
  ]);

  for (const payload of [undefined, null, {}, { active: "true" }, { active: 1 }]) {
    api.events.emit(ASK_USER_BLOCKED_EVENT, payload);
  }
  await new Promise((resolve) => setTimeout(resolve, 30));
  assert.deepEqual(await stateCalls(), [
    "processing",
    "waiting_for_input",
    "processing",
    "waiting_for_input",
    "processing",
  ]);

  await shutdown(api);
  return starts(logPath);
}

// @lat: [[test#Test Harness#Pi Extension Harness#Retry and settle behavior]]
async function testRetryAndSettleBehavior() {
  const logPath = join(tempDir, "settle.jsonl");
  setHarnessEnv(logPath);
  const api = new FakeExtensionAPI();
  extensionFactory(api);
  const input = api.handler("input");
  const agentStart = api.handler("agent_start");
  const messageEnd = api.handler("message_end");
  const settled = api.handler("agent_settled");

  input({ type: "input", text: "Normal task", source: "interactive" }, makeContext());
  agentStart({ type: "agent_start" }, makeContext());
  agentStart({ type: "agent_start" }, makeContext());
  messageEnd({
    type: "message_end",
    message: {
      role: "assistant",
      content: [{ type: "thinking", thinking: "hidden" }, { type: "text", text: "Done." }],
      stopReason: "stop",
    },
  }, makeContext());
  settled({ type: "agent_settled" }, makeContext(49.6));
  await waitFor(async () => (await starts(logPath)).length >= 6, "normal settle events missing");
  assert.deepEqual(parsedCalls((await starts(logPath)).slice(0, 6)), [
    { event: "state_changed", payload: { state: "processing" } },
    { event: "prompt_received", payload: { text: "Normal task" } },
    { event: "task_label_changed", payload: { label: "Normal task" } },
    { event: "state_changed", payload: { state: "processing" } },
    { event: "session_stopped", payload: { last_message: "Done." } },
    { event: "context_changed", payload: { fill_percent: 50 } },
  ]);

  input({ type: "input", text: "Question task", source: "rpc" }, makeContext());
  agentStart({ type: "agent_start" }, makeContext());
  messageEnd({
    type: "message_end",
    message: { role: "assistant", content: [{ type: "text", text: "Which option should I use?" }], stopReason: "stop" },
  }, makeContext());
  settled({ type: "agent_settled" }, makeContext(100.6));
  await waitFor(async () => (await starts(logPath)).length >= 11, "question settle events missing");
  assert.deepEqual(parsedCalls((await starts(logPath)).slice(9, 11)), [
    { event: "session_stopped", payload: { last_message: "Which option should I use?" } },
    { event: "context_changed", payload: { fill_percent: 100 } },
  ]);

  input({ type: "input", text: "Error task", source: "interactive" }, makeContext());
  agentStart({ type: "agent_start" }, makeContext());
  messageEnd({
    type: "message_end",
    message: { role: "assistant", content: [], stopReason: "error", errorMessage: "provider failed" },
  }, makeContext());
  settled({ type: "agent_settled" }, makeContext(-4.8));
  await waitFor(async () => (await starts(logPath)).length >= 16, "error settle events missing");
  assert.deepEqual(parsedCalls((await starts(logPath)).slice(14, 16)), [
    { event: "state_changed", payload: { state: "error" } },
    { event: "context_changed", payload: { fill_percent: 0 } },
  ]);

  await shutdown(api);
  return starts(logPath);
}

// @lat: [[test#Test Harness#Pi Extension Harness#Background subagent activity]]
async function testBackgroundSubagentActivity() {
  const logPath = join(tempDir, "subagents.jsonl");
  setHarnessEnv(logPath);
  const api = new FakeExtensionAPI();
  const ctx = makeContext(10);
  const requests = [];
  let totalActive = 2;
  let holdReplies = false;
  const reply = (request, fleet = { version: 1, totalActive }) => {
    api.events.emit(`subagents:rpc:v1:reply:${request.requestId}`, {
      version: 1, requestId: request.requestId, success: true, data: { fleet },
    });
  };
  api.events.on("subagents:rpc:v1:request", (request) => {
    assert.equal(request.version, 1);
    assert.equal(request.method, "status", "liveness must never launch or control work");
    requests.push(request);
    if (!holdReplies) queueMicrotask(() => reply(request));
  });
  extensionFactory(api);
  const states = async () => parsedCalls(await starts(logPath))
    .filter(({ event }) => event === "state_changed" || event === "session_stopped");
  const processing = { event: "state_changed", payload: { state: "processing" } };
  const waiting = { event: "state_changed", payload: { state: "waiting_for_input" } };
  const stopped = { event: "session_stopped", payload: { last_message: "Research running." } };
  const expectState = async (expected) => {
    await waitFor(async () =>
      JSON.stringify((await states()).at(-1)) === JSON.stringify(expected),
    `expected subagent state ${JSON.stringify(expected)}`);
  };
  const refresh = async (event = "subagent:async-complete") => {
    api.events.emit(event, {});
    await new Promise((resolve) => setTimeout(resolve, 150));
  };

  api.handler("input")({ type: "input", text: "Research this", source: "interactive" }, ctx);
  api.handler("agent_start")({ type: "agent_start" }, ctx);
  await refresh("subagent:async-started");
  api.handler("message_end")({
    type: "message_end",
    message: { role: "assistant", content: [{ type: "text", text: "Research running." }], stopReason: "stop" },
  }, ctx);
  api.handler("agent_settled")({ type: "agent_settled" }, ctx);
  await waitFor(async () => parsedCalls(await starts(logPath))
    .some(({ event }) => event === "context_changed"), "settled context missing");
  assert.deepEqual((await states()).at(-1), processing,
    "settled parent must stay processing while background subagents run");
  assert.ok(!(await states()).some(({ event }) => event === "session_stopped"));

  // Counts come from the owner, not duplicate or foreign event payloads.
  totalActive = 1;
  await refresh();
  await expectState(processing);
  const beforeBurst = requests.length;
  for (let index = 0; index < 100; index += 1) api.events.emit("subagent:child-status", {});
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.equal(requests.length, beforeBurst + 1, "coalesce one synchronous event burst");
  const beforeIdle = requests.length;
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.equal(requests.length, beforeIdle, "active work must not start a polling timer");

  api.events.emit(ASK_USER_BLOCKED_EVENT, { active: true });
  await expectState(waiting);
  totalActive = 0;
  await refresh();
  await expectState(waiting);
  totalActive = 1;
  await refresh("subagent:async-started");
  await expectState(waiting);
  api.events.emit(ASK_USER_BLOCKED_EVENT, { active: false });
  await expectState(processing);
  totalActive = 0;
  await refresh();
  await expectState(stopped);

  // An empty snapshot must not stop a parent that has resumed processing.
  totalActive = 1;
  await refresh("subagent:async-started");
  await expectState(processing);
  api.handler("agent_start")({ type: "agent_start" }, ctx);
  totalActive = 0;
  await refresh();
  await expectState(processing);
  api.handler("agent_settled")({ type: "agent_settled" }, ctx);
  await expectState(stopped);

  // Restore already-running work through ready, without a new launch event.
  totalActive = 1;
  await refresh("subagents:rpc:v1:ready");
  await expectState(processing);
  holdReplies = true;
  await refresh();
  const staleRequest = requests.at(-1);
  await refresh();
  reply(requests.at(-1), { version: 1, totalActive: 0 });
  await expectState(stopped);
  reply(staleRequest, { version: 1, totalActive: 1 });
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.deepEqual((await states()).at(-1), stopped, "late replies cannot revive old work");

  for (const fleet of [null, {}, { version: 2, totalActive: 1 },
    ...["1", -1, 0.5, NaN, Infinity].map((totalActive) => ({ version: 1, totalActive }))]) {
    await refresh();
    reply(requests.at(-1), fleet);
  }
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.deepEqual((await states()).at(-1), stopped, "malformed snapshots must not change state");

  holdReplies = false;
  totalActive = 1;
  await refresh("subagent:async-started");
  api.handler("message_end")({
    type: "message_end", message: { role: "assistant", content: [], stopReason: "error" },
  }, ctx);
  api.handler("agent_settled")({ type: "agent_settled" }, ctx);
  await refresh();
  assert.deepEqual((await states()).at(-1), processing);
  totalActive = 0;
  await refresh();
  await expectState({ event: "state_changed", payload: { state: "error" } });

  holdReplies = true;
  await refresh();
  const pendingRequest = requests.at(-1);
  await shutdown(api, "reload");
  const beforeShutdown = (await starts(logPath)).length;
  reply(pendingRequest, { version: 1, totalActive: 1 });
  await refresh("subagent:async-started");
  assert.equal((await starts(logPath)).length, beforeShutdown, "shutdown must remove liveness listeners");
  for (const [name, handlers] of api.events.handlers) {
    if (name !== "subagents:rpc:v1:request") assert.equal(handlers.size, 0, `leaked ${name} listener`);
  }

  const reloaded = new FakeExtensionAPI();
  reloaded.events.on("subagents:rpc:v1:request", (request) => {
    reloaded.events.emit(`subagents:rpc:v1:reply:${request.requestId}`, {
      version: 1, requestId: request.requestId, success: true,
      data: { fleet: { version: 1, totalActive: 1 } },
    });
  });
  extensionFactory(reloaded);
  reloaded.handler("session_start")({ type: "session_start", reason: "reload" }, ctx);
  await expectState(processing);
  await shutdown(reloaded);
  return starts(logPath);
}

// @lat: [[test#Test Harness#Pi Extension Harness#Background task wait]]
async function testBackgroundTaskWait() {
  const logPath = join(tempDir, "background-tasks.jsonl");
  setHarnessEnv(logPath);
  const api = new FakeExtensionAPI();
  const ctx = makeContext(10);
  let tasks = [];
  let held;
  const respond = (request, frame) => api.events.emit(BG_RESPONSE, {
    schema_version: "pi-background-tasks.extension-response.v1",
    request_id: request.request_id,
    operation: "status",
    ...frame,
  });
  api.events.on(BG_REQUEST, (request) => {
    assert.equal(request.schema_version, "pi-background-tasks.extension-request.v1");
    assert.equal(request.operation, "status", "liveness must never launch or control tasks");
    assert.deepEqual(request.payload, {});
    if (held !== undefined) {
      held.push(request);
      return;
    }
    const result = { tasks: tasks.map((task) => ({ ...task })) };
    queueMicrotask(() => respond(request, { ok: true, result }));
  });
  extensionFactory(api);
  const pause = (ms = 60) => new Promise((resolve) => setTimeout(resolve, ms));
  const states = async () => parsedCalls(await starts(logPath))
    .filter(({ event }) => event === "state_changed" || event === "session_stopped");
  const expectState = async (expected, message) => {
    await waitFor(async () => JSON.stringify((await states()).at(-1)) === JSON.stringify(expected), message);
  };
  const task = (id, status, triggerOnCompletion = true) =>
    ({ id, status, notifyOnCompletion: true, triggerOnCompletion });
  const finished = (snapshot) => ({
    schema_version: "pi-background-tasks.extension-terminal.v1",
    task: snapshot,
  });
  const reply = (text) => api.handler("message_end")({
    type: "message_end",
    message: { role: "assistant", content: [{ type: "text", text }], stopReason: "stop" },
  }, ctx);
  const processing = { event: "state_changed", payload: { state: "processing" } };
  const waiting = { event: "state_changed", payload: { state: "waiting_for_background" } };
  const input = { event: "state_changed", payload: { state: "waiting_for_input" } };
  const classified = () => states().then((all) => all.some(({ event }) => event === "session_stopped"));

  // The run launches a suite that will wake it beside a server that will not;
  // the pending wake-up wins.
  api.handler("input")({ type: "input", text: "Run the suite", source: "interactive" }, ctx);
  api.handler("agent_start")({ type: "agent_start" }, ctx);
  tasks = [task("suite", "running"), task("server", "running", false)];
  api.handler("turn_end")({ type: "turn_end" }, ctx);
  await pause();
  reply("Waiting for the suite.");
  api.handler("agent_settled")({ type: "agent_settled" }, ctx);
  await expectState(waiting, "a settled agent must wait on the task that will wake it");
  assert.ok(!(await classified()), "a waiting agent must not reach the stop classifier");

  // Completion keeps the wait until the wake-up turn starts: no settled flash.
  tasks = [task("suite", "completed"), task("server", "running", false)];
  api.events.emit(BG_TERMINAL, finished(task("suite", "completed")));
  await pause(150);
  assert.deepEqual((await states()).at(-1), waiting, "completion must not flash the settled state");
  api.handler("agent_start")({ type: "agent_start" }, ctx);
  await expectState(processing, "the wake-up turn must report processing");
  reply("Suite passed.");
  api.handler("turn_end")({ type: "turn_end" }, ctx);
  await pause();
  // Nothing will wake the agent while the server runs, so its settle waits on
  // the user; a repeated frame for the delivered task cannot revive the
  // background wait.
  api.events.emit(BG_TERMINAL, finished(task("suite", "completed")));
  api.handler("agent_settled")({ type: "agent_settled" }, ctx);
  await expectState(input, "a task that will not wake the agent must leave it waiting on the user");
  assert.ok(!(await classified()), "a waiting agent must not reach the stop classifier");

  // Once the server stops, the retained reply reaches the stop classifier.
  tasks = [task("suite", "completed"), task("server", "killed", false)];
  api.events.emit(BG_TERMINAL, finished(task("server", "killed", false)));
  await expectState({ event: "session_stopped", payload: { last_message: "Suite passed." } },
    "the settle must reach the classifier once no task runs");

  // A task finishing mid-run is consumed by the next turn and cannot hold the settle.
  api.handler("input")({ type: "input", text: "Lint too", source: "interactive" }, ctx);
  api.handler("agent_start")({ type: "agent_start" }, ctx);
  tasks = [task("lint", "running")];
  api.handler("turn_end")({ type: "turn_end" }, ctx);
  await pause();
  tasks = [task("lint", "completed")];
  api.events.emit(BG_TERMINAL, finished(task("lint", "completed")));
  await pause();
  reply("Lint passed.");
  api.handler("turn_end")({ type: "turn_end" }, ctx);
  api.handler("agent_settled")({ type: "agent_settled" }, ctx);
  await expectState({ event: "session_stopped", payload: { last_message: "Lint passed." } },
    "a mid-run completion must not hold the settle");

  // While a settle's request is pending, a reply to someone else's request and
  // then a failed reply to its own both change nothing.
  held = [];
  const before = (await states()).length;
  reply("Done.");
  api.handler("agent_settled")({ type: "agent_settled" }, ctx);
  await expectState({ event: "session_stopped", payload: { last_message: "Done." } },
    "the settle must report before its snapshot arrives");
  assert.equal(held.length, 1, "the settle must request one snapshot");
  respond({ request_id: randomUUID() }, { ok: true, result: { tasks: [task("x", "running")] } });
  respond(held[0], { ok: false, error: "unavailable before session_start" });
  await pause(150);
  assert.ok(!(await states()).slice(before).some(({ payload }) =>
    ["waiting_for_background", "waiting_for_input"].includes(payload.state)),
    "foreign or failed replies must not start a wait");

  await shutdown(api);
  return starts(logPath);
}

// @lat: [[test#Test Harness#Pi Extension Harness#Mid-run context and compaction]]
async function testMidRunContextAndCompaction() {
  const logPath = join(tempDir, "context.jsonl");
  setHarnessEnv(logPath);
  const api = new FakeExtensionAPI();
  extensionFactory(api);
  const turnEnd = api.handler("turn_end");
  const contexts = async () => parsedCalls(await starts(logPath))
    .filter(({ event }) => event === "context_changed").map(({ payload }) => payload.fill_percent);

  api.handler("input")({ type: "input", text: "Long task", source: "interactive" }, makeContext());
  api.handler("agent_start")({ type: "agent_start" }, makeContext());
  // Turns inside one run report as they happen; unchanged readings are not repeated.
  turnEnd({ type: "turn_end" }, makeContext(96.8));
  turnEnd({ type: "turn_end" }, makeContext(97.2));
  // Auto-compaction: Pi reports null until the next assistant response.
  turnEnd({ type: "turn_end" }, makeContext(null));
  turnEnd({ type: "turn_end" }, makeContext(11.5));
  api.handler("agent_settled")({ type: "agent_settled" }, makeContext(11.5));
  await waitFor(async () => (await starts(logPath)).some((e) => e.argv[1] === "--event=session_stopped"),
    "settle missing");
  await new Promise((resolve) => setTimeout(resolve, 30));
  assert.deepEqual(await contexts(), [97, 12], "context must track turns and drop after compaction");

  await shutdown(api);
  return starts(logPath);
}

// @lat: [[test#Test Harness#Pi Extension Harness#Malformed messages and no polling]]
async function testMalformedMessagesAndNoPolling() {
  const logPath = join(tempDir, "malformed.jsonl");
  setHarnessEnv(logPath);
  const realSetInterval = globalThis.setInterval;
  let intervalCalls = 0;
  globalThis.setInterval = (...args) => {
    intervalCalls += 1;
    return realSetInterval(...args);
  };
  try {
    const api = new FakeExtensionAPI();
    extensionFactory(api);
    const messageEnd = api.handler("message_end");
    assert.doesNotThrow(() => messageEnd({ type: "message_end", message: null }, makeContext()));
    assert.doesNotThrow(() => messageEnd({
      type: "message_end",
      message: { role: "assistant", content: [null, 4, { type: "text", text: 5 }], stopReason: "stop" },
    }, makeContext()));
    await new Promise((resolve) => setTimeout(resolve, 30));
    assert.equal((await starts(logPath)).length, 0, "message capture must not emit directly");
    api.handler("agent_settled")({ type: "agent_settled" }, makeContext(null));
    await waitFor(async () => (await starts(logPath)).length >= 1, "malformed settle did not remain live");
    assert.deepEqual(parsedCalls((await starts(logPath)).slice(0, 1)), [
      { event: "session_stopped", payload: { last_message: "" } },
    ]);
    assert.equal(intervalCalls, 0, "extension must not poll");
    assert.equal(api.count("tool_call"), 1, "tool calls feed issue focus only");
    await shutdown(api);
    return starts(logPath);
  } finally {
    globalThis.setInterval = realSetInterval;
  }
}

// @lat: [[test#Test Harness#Pi Extension Harness#Issue focus from a claim]]
async function testIssueFocusedFromBdClaim() {
  const logPath = join(tempDir, "issue-focused.jsonl");
  setHarnessEnv(logPath);
  const api = new FakeExtensionAPI();
  extensionFactory(api);
  const toolCall = api.handler("tool_call");

  const call = (input, toolName = "bash") =>
    toolCall({ type: "tool_call", toolCallId: "t1", toolName, input }, makeContext());

  // Observation must never block the tool or rewrite its arguments.
  const input = { command: "bd update scribe-lpi2.13 --claim" };
  assert.equal(call(input), undefined, "tool_call must not block or defer");
  assert.deepEqual(input, { command: "bd update scribe-lpi2.13 --claim" });
  await waitFor(async () => (await starts(logPath)).length >= 1, "claim did not emit");
  assert.deepEqual(parsedCalls(await starts(logPath)), [
    { event: "issue_focused", payload: { issue_id: "scribe-lpi2.13" } },
  ]);

  // Forms that must still resolve the id.
  call({ command: "cd /repo && BD_NO_DAEMON=1 /usr/local/bin/bd update scribe-lpi2.9 --claim" });
  call({ command: "bd --actor codex-implement-ready-run-20260818T085731.REeEi4 update bd-42 --claim" });
  await waitFor(async () => (await starts(logPath)).length >= 3, "chained/global-flag claims missing");
  assert.deepEqual(parsedCalls((await starts(logPath)).slice(1, 3)), [
    { event: "issue_focused", payload: { issue_id: "scribe-lpi2.9" } },
    { event: "issue_focused", payload: { issue_id: "bd-42" } },
  ]);

  // Nothing below is a claim, so none may emit.
  const before = (await starts(logPath)).length;
  for (const command of [
    "bd update scribe-lpi2.13",
    "bd list --all",
    "git commit -m 'bd update scribe-lpi2.13 --claim'",
    "echo --claim",
    "bdx update scribe-lpi2.13 --claim",
    "",
  ]) {
    call({ command });
  }
  call({ command: 123 });
  call({}, "bash");
  call({ command: "bd update scribe-lpi2.13 --claim" }, "read");
  await new Promise((resolve) => setTimeout(resolve, 60));
  assert.equal((await starts(logPath)).length, before, "non-claim commands must not emit");

  await shutdown(api);
  return starts(logPath);
}

// @lat: [[test#Test Harness#Pi Extension Harness#Callbacks do not await the helper]]
async function testCallbacksDoNotAwaitHelper() {
  const logPath = join(tempDir, "responsive.jsonl");
  setHarnessEnv(logPath, 500);
  const api = new FakeExtensionAPI();
  extensionFactory(api);
  const started = performance.now();
  const result = api.handler("agent_start")({ type: "agent_start" }, makeContext());
  const elapsed = performance.now() - started;
  assert.equal(result, undefined, "normal callbacks must not return helper promises");
  assert.ok(elapsed < 25, `callback blocked for ${elapsed.toFixed(1)} ms`);
  await waitFor(async () => (await starts(logPath)).length >= 1, "slow helper was not launched");
  await shutdown(api);
  return starts(logPath);
}

// @lat: [[test#Test Harness#Pi Extension Harness#Serial queue cap]]
async function testSerialQueueCap() {
  const logPath = join(tempDir, "queue.jsonl");
  setHarnessEnv(logPath, 10);
  const api = new FakeExtensionAPI();
  extensionFactory(api);
  const agentStart = api.handler("agent_start");
  for (let index = 0; index < 100; index += 1) {
    agentStart({ type: "agent_start" }, makeContext());
  }
  await waitFor(async () => {
    const value = await records(logPath);
    return value.filter((record) => record.phase === "end").length >= 32 ? value : null;
  }, "bounded queue did not drain");
  const log = await records(logPath);
  const processingStarts = log.filter((record) => record.phase === "start");
  assert.equal(processingStarts.length, 32, "queue must cap total outstanding events at 32");
  for (let index = 0; index < log.length; index += 2) {
    assert.equal(log[index]?.phase, "start", "serial helper must start before it ends");
    assert.equal(log[index + 1]?.phase, "end", "next helper must wait for prior close");
    assert.equal(log[index]?.pid, log[index + 1]?.pid);
  }
  await shutdown(api);
  return starts(logPath);
}

// @lat: [[test#Test Harness#Pi Extension Harness#Generation-cancelled shutdown and reload]]
async function testGenerationCancelledShutdownAndReload() {
  const logPath = join(tempDir, "shutdown.jsonl");
  setHarnessEnv(logPath, 60);
  const api = new FakeExtensionAPI();
  extensionFactory(api);
  const agentStart = api.handler("agent_start");
  for (let index = 0; index < 40; index += 1) {
    agentStart({ type: "agent_start" }, makeContext());
  }
  await waitFor(async () => (await starts(logPath)).length >= 1, "active helper did not start");
  const started = performance.now();
  await shutdown(api, "reload");
  const elapsed = performance.now() - started;
  assert.ok(elapsed < 250, `shutdown exceeded 250 ms: ${elapsed.toFixed(1)} ms`);
  await new Promise((resolve) => setTimeout(resolve, 150));
  let entries = await starts(logPath);
  assert.deepEqual(parsedCalls(entries), [
    { event: "state_changed", payload: { state: "processing" } },
    { event: "state_cleared", payload: {} },
  ]);

  process.env.FAKE_HELPER_SLEEP_MS = "0";
  const reloaded = new FakeExtensionAPI();
  extensionFactory(reloaded);
  reloaded.handler("session_start")({ type: "session_start", reason: "reload" }, makeContext());
  await waitFor(async () => (await starts(logPath)).length >= 4, "reload events missing");
  entries = await starts(logPath);
  assert.deepEqual(parsedCalls(entries.slice(2, 4)), [
    { event: "task_label_cleared", payload: {} },
    { event: "state_changed", payload: { state: "idle_prompt" } },
  ]);
  await shutdown(reloaded);
  return starts(logPath);
}

// Agent API tools: registration shape, argv contract, and the session gate.
async function testAgentToolContract() {
  const logPath = join(tempDir, "agent-tools.jsonl");
  setHarnessEnv(logPath);

  const cliDir = join(tempDir, "fake-cli-bin");
  const cliLog = join(tempDir, "agent-cli.jsonl");
  await mkdir(cliDir, { recursive: true });
  await writeFile(
    join(cliDir, "scribe"),
    `#!/usr/bin/env node
require("node:fs").appendFileSync(
  process.env.FAKE_AGENT_CLI_LOG,
  JSON.stringify(process.argv.slice(2)) + "\\n",
);
process.stdout.write('{"v":1,"ok":true,"data":{}}\\n');
`,
  );
  await chmod(join(cliDir, "scribe"), 0o755);

  const priorPath = process.env.PATH;
  process.env.PATH = `${cliDir}:${priorPath}`;
  process.env.FAKE_AGENT_CLI_LOG = cliLog;
  try {
    const api = new FakeExtensionAPI();
    extensionFactory(api);

    const expected = [
      "scribe_agent_action",
      "scribe_agent_capabilities",
      "scribe_agent_read",
      "scribe_agent_siblings",
      "scribe_agent_world",
      "scribe_agent_write",
    ];
    assert.deepEqual([...api.tools.keys()].sort(), expected, "typed agent tools must register");
    for (const name of expected) {
      const tool = api.tools.get(name);
      assert.ok(tool.label, `${name} needs a label`);
      assert.ok(tool.description, `${name} needs a description`);
      assert.equal(tool.parameters.type, "object", `${name} parameters must be an object schema`);
      assert.equal(typeof tool.execute, "function");
    }
    assert.deepEqual(api.tools.get("scribe_agent_read").parameters.required, ["session_id"]);
    assert.match(
      api.tools.get("scribe_agent_read").promptGuidelines.join("\n"),
      /scribe:\/\/tab\/<uuid>/,
      "pasted tab references must be explained to the model",
    );
    assert.deepEqual(api.tools.get("scribe_agent_write").parameters.required, [
      "session_id",
      "text",
    ]);
    const actionSchema = api.tools.get("scribe_agent_action").parameters;
    assert.ok(
      actionSchema.properties.action.enum.includes("focus-session"),
      "action must be a typed enum",
    );

    // Execution shells to `scribe agent … --agent pi` and returns stdout.
    const read = await api.tools
      .get("scribe_agent_read")
      .execute("t1", { session_id: "sess-1", scrollback: 12 }, undefined, undefined, {});
    assert.deepEqual(read.content, [{ type: "text", text: '{"v":1,"ok":true,"data":{}}' }]);
    const write = await api.tools
      .get("scribe_agent_write")
      .execute("t2", { session_id: "sess-1", text: "echo hi", submit: true }, undefined, undefined, {});
    assert.deepEqual(write.content, [{ type: "text", text: '{"v":1,"ok":true,"data":{}}' }]);
    const argvLog = (await readFile(cliLog, "utf8")).trim().split("\n").map((line) => JSON.parse(line));
    assert.deepEqual(argvLog, [
      ["agent", "read", "sess-1", "--scrollback", "12", "--agent", "pi"],
      ["agent", "write", "sess-1", "--text", "echo hi", "--submit", "--agent", "pi"],
    ]);

    // A registered tool no-ops when SCRIBE_SESSION_ID is unset: no spawn,
    // explanatory text instead.
    delete process.env.SCRIBE_SESSION_ID;
    const blocked = await api.tools
      .get("scribe_agent_world")
      .execute("t3", {}, undefined, undefined, {});
    assert.match(blocked.content[0].text, /SCRIBE_SESSION_ID is unset/);
    assert.equal(
      (await readFile(cliLog, "utf8")).trim().split("\n").length,
      2,
      "a gated tool call must not spawn the CLI",
    );

    process.env.SCRIBE_SESSION_ID = randomUUID();
    await shutdown(api);
    return starts(logPath);
  } finally {
    process.env.PATH = priorPath;
    delete process.env.FAKE_AGENT_CLI_LOG;
  }
}

// @lat: [[test#Test Harness#Pi Extension Harness#Tab reference paste markers]]
async function testTabReferencePasteMarkers() {
  const logPath = join(tempDir, "tab-paste.jsonl");
  setHarnessEnv(logPath);
  const api = new FakeExtensionAPI();
  extensionFactory(api);

  // The two pi-tui Editor methods the markers patch, one segment per char.
  const editor = {
    segment: (text) => [...text].map((segment, index) => ({ segment, index, input: text })),
    expandPasteMarkers: (text) => text,
  };
  let focused = editor;
  const listeners = new Set();
  const tui = { getFocusedComponent: () => focused };
  const ctx = {
    ...makeContext(),
    mode: "tui",
    ui: {
      setWidget: (_key, factory) => factory?.(tui, {}),
      onTerminalInput: (listener) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
    },
  };
  api.handler("session_start")({ type: "session_start", reason: "startup" }, ctx);
  assert.equal(listeners.size, 1, "TUI mode registers one paste listener");
  const [listener] = listeners;
  const paste = (text) => listener(`\x1b[200~${text}\x1b[201~`);

  const first = `scribe://tab/${randomUUID()}`;
  const second = `scribe://tab/${randomUUID()}`;
  assert.deepEqual(paste(`see ${first}, ${second} and ${first}`), {
    data: "\x1b[200~see [scribe-tab 1], [scribe-tab 2] and [scribe-tab 1]\x1b[201~",
  });
  assert.equal(
    editor.expandPasteMarkers("[scribe-tab 2] [scribe-tab 1] [scribe-tab 9]"),
    `${second} ${first} [scribe-tab 9]`,
    "known markers expand back, unknown ones stay literal",
  );
  assert.deepEqual(
    editor.segment("a[scribe-tab 1]b", "grapheme").map((segment) => segment.segment),
    ["a", "[scribe-tab 1]", "b"],
    "a marker is one atomic segment",
  );
  assert.equal(paste("plain text"), undefined);
  assert.equal(listener(first), undefined, "typed (unbracketed) input is untouched");

  focused = { handleInput() {} };
  assert.equal(paste(first), undefined, "a non-editor focus keeps the raw paste");

  await shutdown(api);
  assert.equal(listeners.size, 0, "shutdown removes the paste listener");
  return starts(logPath);
}

// @lat: [[test#Test Harness#Pi Extension Harness#Tab reference links]]
async function testTabReferenceLinks() {
  const logPath = join(tempDir, "tab-links.jsonl");
  setHarnessEnv(logPath);
  const cliDir = join(tempDir, "link-cli");
  const cliLog = join(tempDir, "link-cli.log");
  const stale = `scribe://tab/${randomUUID()}`;
  await mkdir(cliDir, { recursive: true });
  await writeFile(
    join(cliDir, "scribe"),
    `#!/usr/bin/env node
require("node:fs").appendFileSync(${JSON.stringify(cliLog)}, JSON.stringify(process.argv.slice(2)) + "\\n");
process.exit(process.argv.includes(${JSON.stringify(stale)}) ? 1 : 0);
`,
  );
  await chmod(join(cliDir, "scribe"), 0o755);
  await writeFile(
    join(cliDir, "scribe-dev-cli"),
    `#!/usr/bin/env node
require("node:fs").appendFileSync(${JSON.stringify(cliLog)}, JSON.stringify(["dev", ...process.argv.slice(2)]) + "\\n");
`,
  );
  await chmod(join(cliDir, "scribe-dev-cli"), 0o755);
  const priorPath = process.env.PATH;
  process.env.PATH = `${cliDir}:${priorPath}`;
  try {
    const api = new FakeExtensionAPI();
    extensionFactory(api);
    assert.equal(api.markdownTransformers.length, 1, "one Markdown transformer");
    const [linkify] = api.markdownTransformers;
    const reference = `scribe://tab/${randomUUID()}`;
    assert.equal(
      linkify(`see ${reference}, \`${reference}\`, [tab](${reference}), <${reference}>`, {}),
      `see <${reference}>, \`${reference}\`, [tab](${reference}), <${reference}>`,
      "only bare references outside code become autolinks",
    );
    assert.equal(linkify(`${reference}x`, {}), `${reference}x`);

    const opened = [];
    const tui = { openUrl: (url) => opened.push(url), getFocusedComponent: () => undefined };
    const notices = [];
    const ctx = {
      ...makeContext(),
      mode: "tui",
      ui: {
        setWidget: (_key, factory) => factory?.(tui, {}),
        onTerminalInput: () => () => {},
        notify: (message) => notices.push(message),
      },
    };
    api.handler("session_start")({ type: "session_start", reason: "startup" }, ctx);
    tui.openUrl("https://example.com");
    tui.openUrl(reference);
    tui.openUrl(stale);
    assert.deepEqual(opened, ["https://example.com"], "tab links never reach Pi's opener");
    await waitFor(() => notices.length === 1, "a refused focus is reported");
    const argv = (await readFile(cliLog, "utf8")).trim().split("\n").map((line) => JSON.parse(line));
    assert.deepEqual(argv, [
      ["action", "focus-session", reference],
      ["action", "focus-session", stale],
    ]);

    // A devScribe pane's helper lives in /usr/share/scribe-dev, and its CLI is
    // scribe-dev-cli: the stable CLI would ask the stable server.
    const stableHelper = process.env.SCRIBE_HOOK_HELPER;
    process.env.SCRIBE_HOOK_HELPER = join(tempDir, "scribe-dev", "scribe-hook-helper");
    tui.openUrl(reference);
    process.env.SCRIBE_HOOK_HELPER = stableHelper;
    await waitFor(
      async () => (await readFile(cliLog, "utf8")).trim().split("\n").length === 3,
      "the dev CLI was not called",
    );
    assert.deepEqual(
      JSON.parse((await readFile(cliLog, "utf8")).trim().split("\n")[2]),
      ["dev", "action", "focus-session", reference],
    );

    await shutdown(api);
    tui.openUrl(reference);
    assert.deepEqual(opened, ["https://example.com", reference], "shutdown restores Pi's opener");
    return starts(logPath);
  } finally {
    process.env.PATH = priorPath;
  }
}

/** The pi-tui package of the Pi on PATH, or undefined without one. */
function installedPiTui() {
  for (const dir of (process.env.PATH ?? "").split(delimiter)) {
    try {
      const fromPi = nodeModule.createRequire(realpathSync(join(dir, "pi")));
      return {
        url: pathToFileURL(fromPi.resolve("@earendil-works/pi-tui")).href,
        version: fromPi("@earendil-works/pi-tui/package.json").version,
      };
    } catch {
      // Not on this PATH entry, or not a Pi that carries pi-tui.
    }
  }
  return undefined;
}

// Stands in for `scribe-hook-helper --event=mirror_stream`: relays the lines
// the test appends to MIRROR_COMMANDS as the server's viewport commands and
// records the frames the extension streams back.
const mirrorHelperSource = `#!/usr/bin/env node
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
if (!process.argv.includes("--event=mirror_stream")) {
  for await (const _chunk of process.stdin);
  process.exit(0);
}
process.stdin.on("data", (chunk) => appendFileSync(process.env.MIRROR_FRAMES, chunk));
process.stdin.on("end", () => process.exit(0));
writeFileSync(process.env.MIRROR_READY, "");
let sent = 0;
setInterval(() => {
  let commands = "";
  try {
    commands = readFileSync(process.env.MIRROR_COMMANDS, "utf8");
  } catch {}
  if (commands.length > sent) {
    process.stdout.write(commands.slice(sent));
    sent = commands.length;
  }
}, 10);
`;

// @lat: [[test#Test Harness#Pi Extension Harness#Mirror rendering on the installed pi-tui]]
async function testMirrorOnInstalledPiTui() {
  const piTui = nodeModule.registerHooks ? installedPiTui() : undefined;
  if (!piTui) {
    console.log("pi-extension harness: no Pi on PATH, mirror rendering NOT checked");
    return [];
  }
  const helper = join(tempDir, "mirror-helper.mjs");
  const framesPath = join(tempDir, "mirror-frames.jsonl");
  const commandsPath = join(tempDir, "mirror-commands.jsonl");
  const readyPath = join(tempDir, "mirror-ready");
  await writeFile(helper, mirrorHelperSource);
  await chmod(helper, 0o755);
  setHarnessEnv(join(tempDir, "mirror.jsonl"), 0, helper);
  process.env.MIRROR_FRAMES = framesPath;
  process.env.MIRROR_COMMANDS = commandsPath;
  process.env.MIRROR_READY = readyPath;
  const frames = () =>
    existsSync(framesPath)
      ? readFileSync(framesPath, "utf8").trim().split("\n").filter(Boolean).map((line) => JSON.parse(line))
      : [];
  const frameShowing = (text) => () => frames().some((frame) => frame.frame.includes(text));

  const { Container, Markdown, Text, TuiAltScreen } = await import(piTui.url);
  const terminal = {
    columns: 50,
    rows: 12,
    output: "",
    kittyProtocolActive: false,
    write(data) {
      this.output += data;
    },
    drainInput: async () => {},
  };
  for (const name of [
    "start", "stop", "moveBy", "hideCursor", "showCursor", "clearLine", "clearFromCursor",
    "clearScreen", "setTitle", "setProgress", "setProgramStatus",
  ]) {
    terminal[name] = () => {};
  }
  const tabShowing = (text) => () => terminal.output.includes(text);
  const clickable = () => ({
    render: () => ["prompt"],
    invalidate() {},
    handleInput() {},
    handleMouse: () => ({ handled: true, focus: true }),
  });

  // The shape of Pi's prompt slot: a container whose one child is replaced
  // when an extension installs its own editor.
  const tui = new TuiAltScreen(terminal, false);
  const history = Array.from({ length: 40 }, (_line, index) => `line ${index + 1}`).join("\n");
  const text = new Text("alpha", 0, 0);
  const slot = new Container();
  const defaultEditor = clickable();
  const customEditor = clickable();
  slot.addChild(defaultEditor);
  tui.addChild(new Text(history, 0, 0));
  tui.addChild(text);
  tui.addChild(slot);
  const shipped = [Container, Text, Markdown].map((cls) => cls.prototype.render);
  const shippedDoRender = TuiAltScreen.prototype.doRender;
  // A frame input no pi-tui has yet: read and cleared by each render, the way
  // 1.6.0 began treating `contentChanged`.
  const inputSeen = [];
  const consumingDoRender = function () {
    inputSeen.push(this.futureInput);
    this.futureInput = false;
    return shippedDoRender.call(this);
  };
  const unpatched = () =>
    TuiAltScreen.prototype.doRender === consumingDoRender &&
    [Container, Text, Markdown].every((cls, index) => cls.prototype.render === shipped[index]);
  TuiAltScreen.prototype.doRender = consumingDoRender;

  const api = new FakeExtensionAPI();
  const ctx = {
    ...makeContext(),
    mode: "tui",
    ui: { setWidget: (_key, factory) => factory?.(tui, {}), onTerminalInput: () => () => {} },
  };
  piTuiUrl = piTui.url;
  try {
    tui.start();
    await waitFor(tabShowing("alpha"), "pi-tui did not draw the tab");
    const { default: factory } = await import(
      `${pathToFileURL(extensionPath).href}?harness=${importCounter++}`
    );
    factory(api);
    api.handler("session_start")({ type: "session_start", reason: "startup" }, ctx);
    await waitFor(() => existsSync(readyPath), "the mirror stream helper was not spawned");
    assert.ok(unpatched(), "pi-tui must run unpatched while no mirror is open");

    appendFileSync(commandsPath, `${JSON.stringify({ cols: 30, rows: 8 })}\n`);
    await waitFor(frameShowing("alpha"), "opening a mirror produced no frame");
    assert.deepEqual(
      { cols: frames()[0].cols, rows: frames()[0].rows },
      { cols: 30, rows: 8 },
      "frames are tagged with the mirror's grid",
    );

    // Eight rows at the end show lines 35 to 40; five rows back brings line 30.
    const scrollView = tui.getPrimaryScrollView();
    const tabScrollTop = scrollView.scrollTop;
    appendFileSync(commandsPath, `${JSON.stringify({ scroll: 5 })}\n`);
    await waitFor(frameShowing("line 30"), "the mirror did not scroll back");
    assert.equal(scrollView.scrollTop, tabScrollTop, "scrolling the mirror must not move the tab");
    appendFileSync(commandsPath, `${JSON.stringify({ scroll: -5 })}\n`);

    // Dead prompt regression: the slot swaps its editor while the patches
    // are in, and a click must reach the editor that is on screen.
    const rendersBefore = inputSeen.length;
    slot.clear();
    slot.addChild(customEditor);
    tui.requestRender();
    await waitFor(() => inputSeen.length >= rendersBefore + 2, "the editor swap was not rendered");
    const click = { type: "click", button: "left", x: 1, y: 0, screenX: 1, screenY: 1 };
    assert.equal(
      slot.handleMouse({ ...click, width: terminal.columns, height: 1 })?.target.component,
      customEditor,
      "a click must reach the mounted editor, not the one it replaced",
    );

    terminal.output = "";
    inputSeen.length = 0;
    tui.futureInput = true;
    text.setText("bravo");
    tui.requestRender();
    await waitFor(tabShowing("bravo"), "the tab stopped drawing changes while mirrored");
    await waitFor(frameShowing("bravo"), "the mirror did not draw the change");
    assert.deepEqual(
      inputSeen.slice(0, 2),
      [true, true],
      "what the mirror's render consumes must still be there for the tab's",
    );

    appendFileSync(commandsPath, `${JSON.stringify({ cols: 0, rows: 0 })}\n`);
    await waitFor(unpatched, "closing the mirror left pi-tui patched");
    text.setText("charlie");
    tui.requestRender();
    await waitFor(tabShowing("charlie"), "the tab stopped drawing after the mirror closed");
    console.log(`pi-extension harness: mirror rendering checked on pi-tui ${piTui.version}`);
  } finally {
    piTuiUrl = undefined;
    await shutdown(api);
    tui.stop();
    TuiAltScreen.prototype.doRender = shippedDoRender;
    delete process.env.MIRROR_FRAMES;
    delete process.env.MIRROR_COMMANDS;
    delete process.env.MIRROR_READY;
  }
  return [];
}

// @lat: [[test#Test Harness#Pi Extension Harness#Absent environment, child suppression, and missing helper]]
async function testAbsentEnvironmentHelperAndChildSuppression() {
  const absentLog = join(tempDir, "absent.jsonl");
  delete process.env.SCRIBE_HOOK_HELPER;
  delete process.env.SCRIBE_HOOK_SOCK;
  delete process.env.SCRIBE_SESSION_ID;
  delete process.env.PI_SUBAGENT_CHILD;
  process.env.FAKE_HELPER_LOG = absentLog;
  const absent = new FakeExtensionAPI();
  extensionFactory(absent);
  assert.equal(absent.handlers.size, 0, "absent Scribe environment must no-op");
  assert.equal(absent.tools.size, 0, "absent Scribe environment must register no tools");

  const childLog = join(tempDir, "child.jsonl");
  setHarnessEnv(childLog);
  process.env.PI_SUBAGENT_CHILD = "1";
  const child = new FakeExtensionAPI();
  extensionFactory(child);
  assert.equal(child.handlers.size, 0, "Pi child process must no-op");
  assert.equal(child.tools.size, 0, "Pi child process must register no tools");
  assert.equal((await starts(childLog)).length, 0);

  const missingLog = join(tempDir, "missing-helper.jsonl");
  setHarnessEnv(missingLog, 0, join(tempDir, "does-not-exist"));
  const missing = new FakeExtensionAPI();
  extensionFactory(missing);
  assert.doesNotThrow(() => missing.handler("session_start")(
    { type: "session_start", reason: "startup" },
    makeContext(),
  ));
  await new Promise((resolve) => setTimeout(resolve, 50));
  assert.equal((await starts(missingLog)).length, 0, "missing helper must fail silently");
  await shutdown(missing);
  return [];
}

const allStarts = [];
try {
  allStarts.push(...await testStartupAndDuplicateGuard());
  allStarts.push(...await testSessionFileRidesStateEdges());
  allStarts.push(...await testInputSourcesAndOrder());
  allStarts.push(...await testSharedQuestionnaireWait());
  allStarts.push(...await testRetryAndSettleBehavior());
  allStarts.push(...await testBackgroundSubagentActivity());
  allStarts.push(...await testBackgroundTaskWait());
  allStarts.push(...await testMidRunContextAndCompaction());
  allStarts.push(...await testMalformedMessagesAndNoPolling());
  allStarts.push(...await testIssueFocusedFromBdClaim());
  allStarts.push(...await testCallbacksDoNotAwaitHelper());
  allStarts.push(...await testSerialQueueCap());
  allStarts.push(...await testGenerationCancelledShutdownAndReload());
  allStarts.push(...await testAgentToolContract());
  allStarts.push(...await testTabReferencePasteMarkers());
  allStarts.push(...await testTabReferenceLinks());
  allStarts.push(...await testMirrorOnInstalledPiTui());
  allStarts.push(...await testAbsentEnvironmentHelperAndChildSuppression());
  assertFixedArgv(allStarts);
  assertNoPermissionPrompt(allStarts);
  await assertRealHelperAccepts(allStarts);
  console.log("pi-extension harness: ok");
} finally {
  restoreEnv();
  await rm(tempDir, { recursive: true, force: true });
}
