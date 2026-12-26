import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { Effect, Exit, Scope, Stream } from "./effect-test-double";

const originalArgv = process.argv;
const activeScopes: Array<ReturnType<typeof Scope.makeUnsafe>> = [];
afterEach(async () => {
  process.argv = originalArgv;
  for (const scope of activeScopes.splice(0)) {
    await Effect.runPromise(Scope.close(scope, Exit.void));
  }
});

const requests: unknown[] = [];
const clients: FakeClient[] = [];
const requestWaiters: Array<() => void> = [];
const requestCountWaiters: Array<{ count: number; resolve: () => void }> = [];
let autoAcknowledge = true;
let importCounter = 0;

type FakeClient = {
  emit: (event: string) => void;
};

mock.module("node:net", () => ({
  default: {
    createConnection(_path: string, onConnect: () => void) {
      const handlers = new Map<string, () => void>();
      const client = {
        write(input: string) {
          requests.push(JSON.parse(input.trim()));
          requestWaiters.shift()?.();
          for (let index = requestCountWaiters.length - 1; index >= 0; index -= 1) {
            const waiter = requestCountWaiters[index]!;
            if (requests.length >= waiter.count) {
              requestCountWaiters.splice(index, 1);
              waiter.resolve();
            }
          }
          if (autoAcknowledge) {
            queueMicrotask(() => client.emit("data"));
          }
        },
        setTimeout() {},
        on(event: string, handler: () => void) {
          handlers.set(event, handler);
        },
        destroy() {},
        emit(event: string) {
          handlers.get(event)?.();
        },
      };
      clients.push(client);
      queueMicrotask(onConnect);
      return client;
    },
  },
}));

beforeEach(() => {
  requests.length = 0;
  clients.length = 0;
  requestWaiters.length = 0;
  requestCountWaiters.length = 0;
  autoAcknowledge = true;
  process.argv = ["bun", "/$bunfs/root/src/index.js", "run"];
  process.env.HERDR_ENV = "1";
  process.env.HERDR_SOCKET_PATH = "test.sock";
  process.env.HERDR_PANE_ID = "test:p1";
});

async function loadPlugin() {
  importCounter += 1;
  const { HerdrAgentStatePlugin } = await import(`./herdr-agent-state.js?test=${importCounter}`);
  return HerdrAgentStatePlugin();
}

function waitForNextRequest(): Promise<void> {
  return new Promise((resolve) => requestWaiters.push(resolve));
}

function waitForRequestCount(count: number): Promise<void> {
  if (requests.length >= count) return Promise.resolve();
  return new Promise((resolve) => requestCountWaiters.push({ count, resolve }));
}

test("serializes lifecycle reports", async () => {
  autoAcknowledge = false;
  const plugin = await loadPlugin();
  const firstDispatched = waitForNextRequest();
  const working = plugin.event({
    event: {
      type: "session.status",
      properties: { sessionID: "root-session", status: { type: "busy" } },
    },
  });
  await firstDispatched;

  const secondDispatched = waitForNextRequest();
  const idle = plugin.event({
    event: {
      type: "session.status",
      properties: { sessionID: "root-session", status: { type: "idle" } },
    },
  });
  expect(clients).toHaveLength(1);

  clients[0]?.emit("data");
  await secondDispatched;
  expect(clients).toHaveLength(2);
  clients[1]?.emit("data");
  await Promise.all([working, idle]);

  expect(requests.map(requestState)).toEqual(["working", "idle"]);
  const sequences = requests.map(requestSeq);
  expect(sequences[0]).toEqual(expect.any(Number));
  expect(sequences[1]).toBe((sequences[0] as number) + 1);
});

test("suppresses redundant same-session updates", async () => {
  const plugin = await loadPlugin();

  await plugin.event({
    event: {
      type: "session.status",
      properties: { sessionID: "root-session", status: { type: "busy" } },
    },
  });
  await plugin.event({
    event: { type: "session.updated", properties: { sessionID: "root-session" } },
  });
  await plugin.event({
    event: { type: "session.updated", properties: { sessionID: "replacement-session" } },
  });

  expect(requests.map(requestMethod)).toEqual([
    "pane.report_agent",
    "pane.report_agent_session",
  ]);
  expect(requests.map(requestSessionID)).toEqual(["root-session", "replacement-session"]);
});

test("does not classify server activity in another root session as a selection", async () => {
  const plugin = await loadPlugin();

  await plugin["chat.message"]({ sessionID: "visible-session" });
  await plugin["chat.message"]({ sessionID: "attached-client-session" });

  expect(requests.map(requestMethod)).toEqual([
    "pane.report_agent",
    "pane.report_agent",
  ]);
  expect(requests.map(requestSessionID)).toEqual([
    "visible-session",
    "attached-client-session",
  ]);
});

test("does not classify server-global root creation as a local selection", async () => {
  const plugin = await loadPlugin();

  await plugin.event({
    event: { type: "session.created", properties: { sessionID: "attached-session" } },
  });
  await plugin.event({
    event: { type: "session.updated", properties: { sessionID: "attached-session" } },
  });
  await plugin["chat.message"]({ sessionID: "attached-session" });

  expect(requests.map(requestMethod)).toEqual(["pane.report_agent"]);
  expect(requests.map(requestSessionID)).toEqual(["attached-session"]);
});

test("reports retry status as working", async () => {
  const plugin = await loadPlugin();

  await plugin.event({
    event: {
      type: "session.status",
      properties: { sessionID: "root-session", status: { type: "retry" } },
    },
  });

  expect(requests.map(requestMethod)).toEqual(["pane.report_agent"]);
  expect(requests.map(requestState)).toEqual(["working"]);
  expect(requests.map(requestSessionID)).toEqual(["root-session"]);
});

test("reports child prompts without replacing the root session", async () => {
  const plugin = await loadPlugin();

  await plugin.event({
    event: {
      type: "session.created",
      properties: {
        info: { id: "child-session", parentID: "root-session" },
      },
    },
  });

  for (const type of ["permission.asked", "question.asked"]) {
    await plugin.event({ event: { type, properties: { sessionID: "child-session" } } });
  }
  for (const type of ["permission.replied", "question.replied", "question.rejected"]) {
    await plugin.event({ event: { type, properties: { sessionID: "child-session" } } });
  }

  expect(requests.map(requestState)).toEqual([
    "blocked",
    "blocked",
    "working",
    "working",
    "working",
  ]);
  expect(requests.map(requestSessionID)).toEqual([
    "root-session",
    "root-session",
    "root-session",
    "root-session",
    "root-session",
  ]);
});

test("routes nested child prompts to their own root, not the last active root", async () => {
  const plugin = await loadPlugin();
  for (const info of [
    { id: "child-session", parentID: "root-session" },
    { id: "nested-session", parentID: "child-session" },
  ]) {
    await plugin.event({ event: { type: "session.created", properties: { info } } });
  }
  await plugin["chat.message"]({ sessionID: "other-root" });
  await plugin.event({
    event: { type: "permission.asked", properties: { sessionID: "nested-session" } },
  });
  await plugin.event({
    event: { type: "permission.replied", properties: { sessionID: "nested-session" } },
  });
  await plugin.event({
    event: { type: "session.idle", properties: { sessionID: "nested-session" } },
  });
  await plugin["chat.message"]({ sessionID: "nested-session" });

  expect(requests.map(requestState)).toEqual(["working", "blocked", "working"]);
  expect(requests.map(requestSessionID)).toEqual([
    "other-root",
    "root-session",
    "root-session",
  ]);
});

test("only local run and Mini own server lifecycle, never shared servers or TUI workers", async () => {
  for (const args of [
    ["run"], ["run", "--session", "existing"], ["--mini"], ["--mini", "--session", "existing"],
    ["--print-logs", "--log-level", "DEBUG", "run"], ["run", "--", "--attach"],
  ]) {
    process.argv = ["bun", "/$bunfs/root/src/index.js", ...args];
    expect((await loadPlugin()).event).toBeFunction();
  }
  for (const args of [
    [], ["--session", "existing"], ["serve"], ["web"], ["attach", "http://localhost:4096"],
    ["run", "--attach", "http://localhost:4096"], ["--mini", "--attach=http://localhost:4096"],
    ["serve", "--", "--mini"],
  ]) {
    process.argv = ["bun", "/$bunfs/root/src/index.js", ...args];
    expect(await loadPlugin()).toEqual({});
  }
  process.argv = ["bun", "/$bunfs/root/src/cli/tui/worker.js"];
  expect(await loadPlugin()).toEqual({});
  expect(requests).toHaveLength(0);
});

function requestMethod(request: unknown): unknown {
  return isRecord(request) ? request.method : undefined;
}

test("dual server entrypoint keeps V1 hooks and never reports from the V2 shared server", async () => {
  const module = await import(`./herdr-agent-state.js?test=${++importCounter}`);
  expect(module.default.server).toBe(module.HerdrAgentStatePlugin);
  expect(await module.default.setup({})).toBeUndefined();
  expect(requests).toHaveLength(0);
  const hooks = await module.default.server();
  await hooks["chat.message"]({ sessionID: "v1-root" });
  expect(requests.map(requestState)).toEqual(["working"]);
});

function requestState(request: unknown): unknown {
  return requestParam(request, "state");
}

function requestSeq(request: unknown): unknown {
  return requestParam(request, "seq");
}

function requestSessionID(request: unknown): unknown {
  return requestParam(request, "agent_session_id");
}

function requestParam(request: unknown, name: string): unknown {
  if (!isRecord(request) || !isRecord(request.params)) {
    return undefined;
  }
  return request.params[name];
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

type V2Event = {
  id: string;
  type: string;
  data: Record<string, unknown>;
};

type V2Session = {
  id: string;
  parentID?: string;
};

function v2Event(type: string, sessionID: string, data: Record<string, unknown> = {}): V2Event {
  return { id: `evt_${type}`, type, data: { sessionID, ...data } };
}

function fakeV2Context(sessions: Map<string, V2Session>) {
  const queued: V2Event[] = [];
  const waiting: Array<(result: IteratorResult<V2Event>) => void> = [];
  const subscriptions: Array<{ types?: readonly string[] }> = [];
  const getCalls: string[] = [];
  const events: AsyncIterable<V2Event> = {
    [Symbol.asyncIterator]() {
      return {
        next(): Promise<IteratorResult<V2Event>> {
          const event = queued.shift();
          if (event) return Promise.resolve({ value: event, done: false });
          return new Promise((resolve) => waiting.push(resolve));
        },
        return(): Promise<IteratorResult<V2Event>> {
          for (const resolve of waiting.splice(0)) resolve({ value: undefined, done: true });
          return Promise.resolve({ value: undefined, done: true });
        },
      };
    },
  };
  return {
    subscriptions,
    sessions,
    getCalls,
    emit(event: V2Event) {
      const resolve = waiting.shift();
      if (resolve) resolve({ value: event, done: false });
      else queued.push(event);
    },
    context: {
      event: {
        subscribe(options: { types?: readonly string[] }) {
          subscriptions.push(options);
          return Stream.fromAsyncIterable(events, (error) => error);
        },
      },
      session: {
        get({ sessionID }: { sessionID: string }) {
          getCalls.push(sessionID);
          const session = sessions.get(sessionID);
          return session
            ? Effect.succeed(session)
            : Effect.fail(new Error(`unknown session ${sessionID}`));
        },
      },
    },
  };
}

async function loadV2Plugin(
  args: string[],
  context: ReturnType<typeof fakeV2Context>["context"],
) {
  const module = await import(`./herdr-agent-state.js?test=${++importCounter}`);
  expect(module.default.effect).toBeFunction();
  process.argv = ["bun", "opencode", ...args];
  const scope = Scope.makeUnsafe();
  activeScopes.push(scope);
  await Effect.runPromise(Scope.provide(scope)(module.default.effect(context)));
  return module.default;
}

for (const args of [["run"], ["mini", "--standalone"]]) {
  test(`V2 ${args.join(" ")} reports startup before the first supported state`, async () => {
    const sessions = new Map([["root", { id: "root" }]]);
    const driver = fakeV2Context(sessions);
    await loadV2Plugin(args, driver.context);

    driver.emit(v2Event("session.created", "root"));
    driver.emit(v2Event("session.execution.started", "root"));
    await waitForRequestCount(2);

    expect(requests.map(requestMethod)).toEqual([
      "pane.report_agent_session",
      "pane.report_agent",
    ]);
    expect(requests.map(requestSessionID)).toEqual(["root", "root"]);
    expect(requestParam(requests[0], "session_start_source")).toBe("startup");
    expect(requestParam(requests[1], "state")).toBe("working");
    expect(requestSeq(requests[0])).toBeLessThan(requestSeq(requests[1]) as number);
    expect(requestParam(requests[0], "source")).toBe("herdr:opencode");
    expect(requestParam(requests[0], "agent")).toBe("opencode");
    expect(driver.subscriptions[0]?.types).toContain("session.execution.started");
  });
}

test("V2 deduplicates session reports by the incoming root session id", async () => {
  const driver = fakeV2Context(new Map([["root", { id: "root" }]]));
  await loadV2Plugin(["run"], driver.context);

  driver.emit(v2Event("session.execution.started", "root"));
  await waitForRequestCount(2);
  driver.emit(v2Event("session.execution.started", "root"));
  await waitForRequestCount(3);

  expect(requests.map(requestMethod)).toEqual([
    "pane.report_agent_session",
    "pane.report_agent",
    "pane.report_agent",
  ]);
  expect(requests.filter((request) => requestMethod(request) === "pane.report_agent_session"))
    .toHaveLength(1);
  expect(requests.every((request) => requestSessionID(request) === "root")).toBe(true);
});

test("V2 child events report their root and deduplicate the incoming child id", async () => {
  const driver = fakeV2Context(new Map([
    ["root", { id: "root" }],
    ["child", { id: "child", parentID: "root" }],
  ]));
  await loadV2Plugin(["run"], driver.context);
  driver.emit(v2Event("session.created", "root"));
  driver.emit(v2Event("session.created", "child", { parentID: "root" }));

  driver.emit(v2Event("session.execution.started", "root"));
  await waitForRequestCount(2);
  driver.emit(v2Event("session.execution.started", "child"));
  await waitForRequestCount(4);
  driver.emit(v2Event("session.execution.started", "child"));
  await waitForRequestCount(5);

  expect(requests.map(requestMethod)).toEqual([
    "pane.report_agent_session",
    "pane.report_agent",
    "pane.report_agent_session",
    "pane.report_agent",
    "pane.report_agent",
  ]);
  expect(requests.every((request) => requestSessionID(request) === "root")).toBe(true);
  expect(requestParam(requests[2], "session_start_source")).toBe("startup");
  expect(requestSeq(requests[2])).toBeLessThan(requestSeq(requests[3]) as number);
});

test("V2 session.created without parentID resolves the root through session.get", async () => {
  const driver = fakeV2Context(new Map([
    ["root", { id: "root" }],
    ["child", { id: "child", parentID: "root" }],
  ]));
  await loadV2Plugin(["run"], driver.context);

  driver.emit(v2Event("session.created", "child"));
  driver.emit(v2Event("session.execution.started", "child"));
  await waitForRequestCount(2);

  expect(driver.getCalls).toEqual(["child", "root"]);
  expect(requests.map(requestMethod)).toEqual([
    "pane.report_agent_session",
    "pane.report_agent",
  ]);
  expect(requests.map(requestSessionID)).toEqual(["root", "root"]);
  expect(requestParam(requests[0], "session_start_source")).toBe("startup");
  expect(requestState(requests[1])).toBe("working");
});

test("V2 deleted sessions discard cached ancestry", async () => {
  const driver = fakeV2Context(new Map([
    ["root", { id: "root" }],
    ["replacement", { id: "replacement" }],
    ["child", { id: "child", parentID: "root" }],
  ]));
  await loadV2Plugin(["run"], driver.context);

  driver.emit(v2Event("session.created", "child", { parentID: "root" }));
  driver.emit(v2Event("session.deleted", "child"));
  driver.sessions.set("child", { id: "child", parentID: "replacement" });
  driver.emit(v2Event("session.execution.started", "child"));
  await waitForRequestCount(2);

  expect(requests.map(requestSessionID)).toEqual(["replacement", "replacement"]);
  expect(driver.getCalls).toEqual(["child", "replacement"]);
});

test("V2 unknown child roots suppress both reports without blocking later known roots", async () => {
  const driver = fakeV2Context(new Map([
    ["root", { id: "root" }],
    ["child", { id: "child", parentID: "missing" }],
  ]));
  await loadV2Plugin(["run"], driver.context);

  driver.emit(v2Event("session.execution.started", "child"));
  driver.emit(v2Event("session.execution.started", "root"));
  await waitForRequestCount(2);

  expect(requests.map(requestMethod)).toEqual([
    "pane.report_agent_session",
    "pane.report_agent",
  ]);
  expect(requests.every((request) => requestSessionID(request) === "root")).toBe(true);
  expect(requests.map(requestState)).toEqual([undefined, "working"]);
});

test("V2 serve --stdio survives an unknown-session lookup failure", async () => {
  const driver = fakeV2Context(new Map([["root", { id: "root" }]]));
  await loadV2Plugin(["serve", "--stdio", "--port", "0"], driver.context);

  driver.emit(v2Event("session.shell.started", "unknown", { shell: "true" }));
  driver.emit(v2Event("session.shell.started", "root", { shell: "echo hi" }));
  await waitForRequestCount(2);

  expect(driver.getCalls).toEqual(["unknown", "root"]);
  expect(requests.map(requestMethod)).toEqual([
    "pane.report_agent_session",
    "pane.report_agent",
  ]);
  expect(requests.map(requestSessionID)).toEqual(["root", "root"]);
  expect(requestParam(requests[0], "session_start_source")).toBe("startup");
  expect(requestState(requests[1])).toBe("working");
});

test("V2 maps execution and permission events on the supported OpenCode 2.2 surface", async () => {
  const driver = fakeV2Context(new Map([["root", { id: "root" }]]));
  await loadV2Plugin(["run"], driver.context);
  const events = [
    v2Event("session.execution.started", "root"),
    v2Event("permission.asked", "root", { id: "permission" }),
    v2Event("permission.replied", "root", { requestID: "permission" }),
    v2Event("session.execution.succeeded", "root"),
    v2Event("session.execution.interrupted", "root"),
    v2Event("session.execution.failed", "root"),
  ];
  for (const [index, event] of events.entries()) {
    driver.emit(event);
    await waitForRequestCount(index + 2);
  }

  expect(requests.map(requestState)).toEqual([
    undefined,
    "working",
    "blocked",
    "working",
    "idle",
    "idle",
    "blocked",
  ]);
  expect(requests.filter((request) => requestMethod(request) === "pane.report_agent_session"))
    .toHaveLength(1);
});

test("V2 form events read the session id from their public payload", async () => {
  const driver = fakeV2Context(new Map([["root", { id: "root" }]]));
  await loadV2Plugin(["run"], driver.context);

  driver.emit(v2Event("form.created", "ignored", {
    form: { id: "form", sessionID: "root" },
  }));
  await waitForRequestCount(2);
  expect(requests.map(requestMethod)).toEqual([
    "pane.report_agent_session",
    "pane.report_agent",
  ]);
  expect(requests.map(requestSessionID)).toEqual(["root", "root"]);
  expect(requestState(requests[1])).toBe("blocked");

  driver.emit(v2Event("form.replied", "root", { id: "form" }));
  await waitForRequestCount(3);
  expect(requestState(requests[2])).toBe("working");

  driver.emit(v2Event("form.cancelled", "root", { id: "form" }));
  await waitForRequestCount(4);
  expect(requestState(requests[3])).toBe("working");
});

test("V2 shell events report working and idle without a model turn", async () => {
  const driver = fakeV2Context(new Map([["root", { id: "root" }]]));
  await loadV2Plugin(["run"], driver.context);
  expect(driver.subscriptions[0]?.types).toEqual(
    expect.arrayContaining(["session.shell.started", "session.shell.ended"]),
  );

  driver.emit(v2Event("session.shell.started", "root", { shell: "echo hi" }));
  await waitForRequestCount(2);
  expect(requests.map(requestMethod)).toEqual([
    "pane.report_agent_session",
    "pane.report_agent",
  ]);
  expect(requests.map(requestSessionID)).toEqual(["root", "root"]);
  expect(requestParam(requests[0], "session_start_source")).toBe("startup");
  expect(requestState(requests[1])).toBe("working");
  expect(requestSeq(requests[0])).toBeLessThan(requestSeq(requests[1]) as number);

  driver.emit(v2Event("session.shell.ended", "root", { shell: "echo hi" }));
  await waitForRequestCount(3);
  expect(requestState(requests[2])).toBe("idle");

  driver.emit(v2Event("session.shell.started", "root", { shell: "echo again" }));
  await waitForRequestCount(4);
  expect(requestState(requests[3])).toBe("working");
  expect(requests.filter((request) => requestMethod(request) === "pane.report_agent_session"))
    .toHaveLength(1);
});

test("V2 private server serve --stdio reports the local lifecycle", async () => {
  const driver = fakeV2Context(new Map([["root", { id: "root" }]]));
  const module = await import(`./herdr-agent-state.js?test=${++importCounter}`);
  process.argv = ["bun", "/$bunfs/root/opencode", "serve", "--stdio", "--port", "0"];
  const scope = Scope.makeUnsafe();
  activeScopes.push(scope);
  await Effect.runPromise(Scope.provide(scope)(module.default.effect(driver.context)));
  expect(driver.subscriptions[0]?.types).toEqual(
    expect.arrayContaining(["session.shell.started", "session.shell.ended"]),
  );

  driver.emit(v2Event("session.created", "root"));
  driver.emit(v2Event("session.shell.started", "root", { shell: "echo hi" }));
  await waitForRequestCount(2);
  expect(requests.map(requestMethod)).toEqual([
    "pane.report_agent_session",
    "pane.report_agent",
  ]);
  expect(requests.map(requestSessionID)).toEqual(["root", "root"]);
  expect(requestParam(requests[0], "session_start_source")).toBe("startup");
  expect(requestState(requests[1])).toBe("working");
  expect(requestSeq(requests[0])).toBeLessThan(requestSeq(requests[1]) as number);

  driver.emit(v2Event("session.shell.ended", "root", { shell: "echo hi" }));
  await waitForRequestCount(3);
  expect(requestState(requests[2])).toBe("idle");

  driver.emit(v2Event("session.shell.started", "root", { shell: "echo again" }));
  await waitForRequestCount(4);
  expect(requestState(requests[3])).toBe("working");
  expect(requests.filter((request) => requestMethod(request) === "pane.report_agent_session"))
    .toHaveLength(1);
});

test("V2 effect excludes shared servers, TUI workers, and legacy Mini", async () => {
  for (const args of [
    [],
    ["serve"],
    ["serve", "--service"],
    ["serve", "--stdio", "--service"],
    ["web"],
    ["attach", "http://localhost:4096"],
    ["run", "--attach", "http://localhost:4096"],
    ["--mini"],
    ["--mini", "--session", "existing"],
  ]) {
    const driver = fakeV2Context(new Map([["root", { id: "root" }]]));
    await loadV2Plugin(args, driver.context);
    expect(driver.subscriptions).toHaveLength(0);
    expect(requests).toHaveLength(0);
  }
  const driver = fakeV2Context(new Map());
  const module = await import(`./herdr-agent-state.js?test=${++importCounter}`);
  process.argv = ["bun", "/$bunfs/root/src/cli/tui/worker.js"];
  await Effect.runPromise(module.default.effect(driver.context));
  expect(driver.subscriptions).toHaveLength(0);
  expect(requests).toHaveLength(0);
});
