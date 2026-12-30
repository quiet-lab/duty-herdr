import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import fs from "node:fs";
import net, { createServer, type Server, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";

// Official Pi integration v11: the durable outbox pump is exercised against a mock
// Herdr server that implements the outbox RPC contracts (agent.prompt_status,
// agent.prompt_consumer_register, agent.prompt_next, agent.prompt_ack,
// agent.prompt_nack, agent.prompt_wait) on a real Unix socket.

const ASSET = "./herdr-agent-state.ts";
const LEASE_MS = 20_000;
const ORIGINAL_ENVIRONMENT = {
  HERDR_ENV: process.env.HERDR_ENV,
  HERDR_PANE_ID: process.env.HERDR_PANE_ID,
  HERDR_SOCKET_PATH: process.env.HERDR_SOCKET_PATH,
};
const ORIGINAL_READ_FILE = fs.promises.readFile;
const ORIGINAL_OPEN = fs.promises.open;

let server: MockHerdr | undefined;
let socketPath: string | undefined;
const harnesses: Harness[] = [];
const tempDirs: string[] = [];
let importCounter = 0;

afterEach(async () => {
  for (const harness of harnesses) {
    harness.shutdown("quit");
  }
  harnesses.length = 0;
  fs.promises.readFile = ORIGINAL_READ_FILE;
  fs.promises.open = ORIGINAL_OPEN;
  await server?.close();
  server = undefined;
  for (const dir of tempDirs) {
    await fs.promises.rm(dir, { recursive: true, force: true }).catch(() => {});
  }
  tempDirs.length = 0;
  for (const [name, value] of Object.entries(ORIGINAL_ENVIRONMENT)) {
    if (value === undefined) {
      delete process.env[name];
    } else {
      process.env[name] = value;
    }
  }
});

type Json = Record<string, unknown>;

type RpcRequest = { id: string; method: string; params: Json; receivedAt: number };

type ItemStatus = "queued" | "inflight" | "in_memory";

type MockItem = {
  delivery_id: string;
  text: string;
  body_hash: string;
  queue_seq: number;
  status: ItemStatus;
  previous_session_files: string[];
  session_file?: string;
  session_id?: string;
  entry_id?: string;
  consumer_id?: string;
  lease_generation: number;
  reservation_expires_at: number;
  attempts: number;
  consecutive_unobserved: number;
  eligible_after_ms: number;
};

type MockOptions = {
  oldHerdr?: boolean;
  leaseMs?: number;
  dropAckResponses?: number;
  dropPersistedAckResponses?: number;
  refusePersistedAck?: boolean;
  fragmentResponses?: boolean;
  probeReply?: "ok" | "invalid_request" | "empty" | "wrong_id";
  promptNextDelayMs?: number;
  onPromptNext?: () => void;
};

type Waiter = { socket: Socket; id: string; afterVersion: number; deadline: ReturnType<typeof setTimeout> };

class MockHerdr {
  readonly server: Server;
  readonly requests: RpcRequest[] = [];
  readonly items = new Map<string, MockItem>();
  readonly persisted = new Map<string, { body_hash: string; entry_id: string; session_id: string; session_file: string }>();
  readonly knownSessionFiles: string[] = [];
  readonly waiters = new Set<Waiter>();
  readonly openWaitSockets = new Set<Socket>();
  private readonly sockets = new Set<Socket>();
  activeConsumer: { consumer_id: string; session_id: string; pid: number } | undefined;
  stateVersion = 1;
  guardClosed = false;
  resetCount = 0;
  readonly options: MockOptions;
  private readonly leaseMs: number;
  private queueSeq = 0;

  constructor(options: MockOptions) {
    this.options = options;
    this.leaseMs = options.leaseMs ?? LEASE_MS;
    this.server = createServer((socket) => this.handle(socket));
  }

  async listen(path: string): Promise<void> {
    await new Promise<void>((resolve, reject) => {
      this.server.once("error", reject);
      this.server.listen(path, resolve);
    });
  }

  async close(): Promise<void> {
    for (const waiter of this.waiters) {
      clearTimeout(waiter.deadline);
    }
    this.waiters.clear();
    for (const socket of this.sockets) {
      socket.destroy();
    }
    this.sockets.clear();
    await new Promise<void>((resolve) => this.server.close(() => resolve()));
  }

  requestsFor(method: string): RpcRequest[] {
    return this.requests.filter((request) => request.method === method);
  }

  count(method: string): number {
    return this.requestsFor(method).length;
  }

  item(deliveryId: string): MockItem | "persisted" | undefined {
    if (this.persisted.has(deliveryId)) {
      return "persisted";
    }
    return this.items.get(deliveryId);
  }

  enqueue(text: string, extra: Partial<MockItem> = {}): MockItem {
    this.queueSeq += 1;
    const item: MockItem = {
      delivery_id: extra.delivery_id ?? `delivery-${this.queueSeq}`,
      text,
      body_hash: createHash("sha256").update(text).digest("hex"),
      queue_seq: this.queueSeq,
      status: "queued",
      previous_session_files: [],
      lease_generation: 0,
      reservation_expires_at: 0,
      attempts: 0,
      consecutive_unobserved: 0,
      eligible_after_ms: 0,
      ...extra,
    };
    this.items.set(item.delivery_id, item);
    this.bump();
    return item;
  }

  setGuardClosed(closed: boolean): void {
    this.guardClosed = closed;
    this.bump();
  }

  release(): void {
    this.guardClosed = false;
    this.bump();
  }

  private bump(): void {
    this.stateVersion += 1;
    for (const waiter of [...this.waiters]) {
      if (this.stateVersion > waiter.afterVersion) {
        clearTimeout(waiter.deadline);
        this.waiters.delete(waiter);
        this.respond(waiter.socket, waiter.id, {
          changed: true,
          guard_active: this.guardClosed,
          state_version: this.stateVersion,
        });
      }
    }
  }

  private expireDueLeases(): void {
    const now = Date.now();
    let changed = false;
    for (const item of this.items.values()) {
      if (item.status === "inflight" && item.reservation_expires_at <= now) {
        item.status = "queued";
        item.reservation_expires_at = 0;
        item.consumer_id = undefined;
        changed = true;
      }
    }
    if (changed) {
      this.bump();
    }
  }

  private respond(socket: Socket, requestId: string, result: unknown): void {
    const line = `${JSON.stringify({ id: requestId, result })}\n`;
    if (this.options.fragmentResponses) {
      const cut = Math.floor(line.length / 2);
      socket.write(line.slice(0, cut));
      setImmediate(() => {
        if (!socket.destroyed) socket.write(line.slice(cut));
      });
      return;
    }
    socket.end(line);
  }

  private respondError(socket: Socket, requestId: string, code: string, message: string): void {
    socket.end(`${JSON.stringify({ id: requestId, error: { code, message } })}\n`);
  }

  private handle(socket: Socket): void {
    let input = "";
    this.sockets.add(socket);
    socket.setEncoding("utf8");
    socket.on("error", () => {});
    socket.on("close", () => {
      this.sockets.delete(socket);
      this.openWaitSockets.delete(socket);
      for (const waiter of [...this.waiters]) {
        if (waiter.socket === socket) {
          clearTimeout(waiter.deadline);
          this.waiters.delete(waiter);
        }
      }
    });
    socket.on("data", (chunk) => {
      input += chunk;
      let newline = input.indexOf("\n");
      while (newline !== -1) {
        const line = input.slice(0, newline);
        input = input.slice(newline + 1);
        const request = JSON.parse(line) as RpcRequest;
        request.receivedAt = Date.now();
        this.requests.push(request);
        this.dispatch(socket, request);
        newline = input.indexOf("\n");
      }
    });
  }

  private dispatch(socket: Socket, request: RpcRequest): void {
    const { id, method, params } = request;
    if (!method.startsWith("agent.prompt_")) {
      // Fire-and-forget reports of the v10 path: any data acknowledges.
      socket.end("{}\n");
      return;
    }
    if (this.options.oldHerdr) {
      this.respondError(socket, id, "invalid_request", "unknown method");
      return;
    }
    switch (method) {
      case "agent.prompt_status":
        return this.promptStatus(socket, id);
      case "agent.prompt_consumer_register":
        return this.register(socket, id, params);
      case "agent.prompt_next":
        return this.promptNext(socket, id, params);
      case "agent.prompt_ack":
        return this.ack(socket, id, params);
      case "agent.prompt_nack":
        return this.nack(socket, id, params);
      case "agent.prompt_wait":
        return this.wait(socket, id, params);
      default:
        this.respondError(socket, id, "invalid_request", "unknown method");
    }
  }

  private promptStatus(socket: Socket, id: string): void {
    const reply = this.options.probeReply ?? "ok";
    if (reply === "invalid_request") {
      this.respondError(socket, id, "invalid_request", "unknown method");
      return;
    }
    if (reply === "empty") {
      socket.end("{}\n");
      return;
    }
    const result = {
      supported: true,
      state_version: this.stateVersion,
      structured_consumer: !!this.activeConsumer,
      counts: this.counts(),
    };
    this.respond(socket, reply === "wrong_id" ? "not-the-request-id" : id, result);
  }

  private counts(): Record<ItemStatus, number> {
    const counts: Record<ItemStatus, number> = { queued: 0, inflight: 0, in_memory: 0 };
    for (const item of this.items.values()) {
      counts[item.status] += 1;
    }
    return counts;
  }

  private rememberFile(file: unknown): void {
    if (typeof file === "string" && file && !this.knownSessionFiles.includes(file)) {
      this.knownSessionFiles.push(file);
      if (this.knownSessionFiles.length > 16) {
        this.knownSessionFiles.shift();
      }
    }
  }

  private register(socket: Socket, id: string, params: Json): void {
    const consumerId = params.consumer_id;
    const sessionId = params.session_id;
    const pid = params.pid;
    if (typeof consumerId !== "string" || !consumerId) {
      this.respondError(socket, id, "invalid_request", "consumer_id required");
      return;
    }
    if (typeof sessionId !== "string" || !sessionId) {
      this.respondError(socket, id, "invalid_request", "session_id required");
      return;
    }
    if (pid !== process.pid) {
      this.respondError(socket, id, "input_guard_owner_not_pane_process", "pid outside the pane");
      return;
    }
    const previous = this.activeConsumer;
    if (previous && (previous.consumer_id !== consumerId || previous.session_id !== sessionId)) {
      // Unified in_memory -> queued reset: only on a consumer_id or session_id change.
      for (const item of this.items.values()) {
        if (item.status !== "in_memory") continue;
        item.status = "queued";
        if (item.session_file && !item.previous_session_files.includes(item.session_file)) {
          item.previous_session_files.push(item.session_file);
        }
        item.consumer_id = undefined;
      }
      this.resetCount += 1;
    }
    this.activeConsumer = { consumer_id: consumerId, session_id: sessionId, pid: pid as number };
    this.rememberFile(params.session_file);
    this.rememberFile(params.previous_session_file);
    this.bump();
    this.respond(socket, id, { ok: true, state_version: this.stateVersion });
  }

  private promptNext(socket: Socket, id: string, params: Json): void {
    this.expireDueLeases();
    const finish = () => {
      this.options.onPromptNext?.();
      const consumer = this.activeConsumer;
      if (!consumer || consumer.consumer_id !== params.consumer_id || consumer.session_id !== params.session_id) {
        this.respond(socket, id, { state_version: this.stateVersion, item: null, reason: "consumer_stale" });
        return;
      }
      if (this.guardClosed) {
        this.respond(socket, id, { state_version: this.stateVersion, item: null, reason: "input_guard_active" });
        return;
      }
      const now = Date.now();
      const items = [...this.items.values()];
      if (items.some((item) => item.status === "inflight" && item.reservation_expires_at > now)) {
        this.respond(socket, id, { state_version: this.stateVersion, item: null, reason: "inflight_busy" });
        return;
      }
      const candidates = items.filter((item) => item.status === "queued" && item.eligible_after_ms <= now);
      if (candidates.length === 0) {
        this.respond(socket, id, { state_version: this.stateVersion, item: null, reason: "empty" });
        return;
      }
      const item = candidates.reduce((best, candidate) => (candidate.queue_seq < best.queue_seq ? candidate : best));
      item.status = "inflight";
      item.consumer_id = consumer.consumer_id;
      item.session_id = consumer.session_id;
      item.session_file = this.knownSessionFiles[this.knownSessionFiles.length - 1];
      item.reservation_expires_at = now + this.leaseMs;
      item.lease_generation += 1;
      item.attempts += 1;
      item.eligible_after_ms = 0;
      this.bump();
      this.respond(socket, id, {
        state_version: this.stateVersion,
        item: {
          delivery_id: item.delivery_id,
          text: item.text,
          body_hash: item.body_hash,
          queue_seq: item.queue_seq,
          lease_generation: item.lease_generation,
          previous_session_files: item.previous_session_files,
          known_session_files: this.knownSessionFiles,
        },
      });
    };
    if (this.options.promptNextDelayMs) {
      setTimeout(finish, this.options.promptNextDelayMs).unref?.();
      return;
    }
    finish();
  }

  private ack(socket: Socket, id: string, params: Json): void {
    const deliveryId = params.delivery_id;
    const found = typeof deliveryId === "string" ? this.item(deliveryId) : undefined;
    if (!found) {
      this.respondError(socket, id, "delivery_not_found", "unknown delivery");
      return;
    }
    if (found === "persisted") {
      this.respond(socket, id, { ok: true, status: "persisted", already_acknowledged: true, state_version: this.stateVersion });
      return;
    }
    if (params.body_hash !== found.body_hash) {
      this.respondError(socket, id, "delivery_conflict", "body_hash mismatch");
      return;
    }
    if (typeof params.entry_id !== "string" || !params.entry_id) {
      this.respondError(socket, id, "invalid_request", "entry_id required");
      return;
    }
    const consumer = this.activeConsumer;
    if (params.persisted === false) {
      if (!consumer || consumer.consumer_id !== params.consumer_id || consumer.session_id !== params.session_id) {
        this.respondError(socket, id, "consumer_stale", "stale consumer");
        return;
      }
      if (found.status === "inflight" && params.lease_generation !== found.lease_generation) {
        this.respondError(socket, id, "consumer_stale", "stale lease");
        return;
      }
      found.status = "in_memory";
      found.reservation_expires_at = 0;
      found.entry_id = params.entry_id;
      found.session_id = params.session_id as string;
      found.consecutive_unobserved = 0;
      found.eligible_after_ms = 0;
      if (typeof params.session_file === "string") {
        found.session_file = params.session_file;
        this.rememberFile(params.session_file);
      }
      this.bump();
      this.ackResponse(socket, id, { ok: true, status: "in_memory", state_version: this.stateVersion });
      return;
    }
    const sessionFile = params.session_file;
    const sessionId = params.session_id;
    if (typeof sessionFile !== "string" || !sessionFile) {
      this.respondError(socket, id, "invalid_request", "session_file required");
      return;
    }
    if (typeof sessionId !== "string" || !sessionId) {
      this.respondError(socket, id, "invalid_request", "session_id required");
      return;
    }
    const known =
      this.knownSessionFiles.includes(sessionFile) ||
      found.previous_session_files.includes(sessionFile) ||
      found.session_file === sessionFile;
    if (!known || this.options.refusePersistedAck) {
      this.respondError(socket, id, "invalid_request", "session_file unknown");
      return;
    }
    this.persisted.set(found.delivery_id, {
      body_hash: found.body_hash,
      entry_id: params.entry_id,
      session_id: sessionId,
      session_file: sessionFile,
    });
    this.items.delete(found.delivery_id);
    this.bump();
    this.ackResponse(socket, id, { ok: true, status: "persisted", state_version: this.stateVersion });
  }

  private ackResponse(socket: Socket, id: string, result: { status?: string }): void {
    const dropPersisted =
      result.status === "persisted" && (this.options.dropPersistedAckResponses ?? 0) > 0;
    const dropAny = !dropPersisted && (this.options.dropAckResponses ?? 0) > 0;
    if (dropPersisted || dropAny) {
      if (dropPersisted) this.options.dropPersistedAckResponses! -= 1;
      if (dropAny) this.options.dropAckResponses! -= 1;
      // Applied on the server, but the answer never reaches the client.
      socket.destroy();
      return;
    }
    this.respond(socket, id, result);
  }

  private nack(socket: Socket, id: string, params: Json): void {
    this.expireDueLeases();
    const deliveryId = params.delivery_id;
    const found = typeof deliveryId === "string" ? this.item(deliveryId) : undefined;
    if (!found || found === "persisted" || found.status !== "inflight" || found.consumer_id !== params.consumer_id) {
      this.respond(socket, id, { ok: true, ignored: true, state_version: this.stateVersion });
      return;
    }
    found.status = "queued";
    found.reservation_expires_at = 0;
    found.consumer_id = undefined;
    if (params.reason === "send_unobserved") {
      found.consecutive_unobserved += 1;
      found.eligible_after_ms = found.consecutive_unobserved >= 3 ? Date.now() + 60_000 : 0;
    } else {
      found.eligible_after_ms = 0;
    }
    this.bump();
    this.respond(socket, id, { ok: true, state_version: this.stateVersion });
  }

  private wait(socket: Socket, id: string, params: Json): void {
    this.expireDueLeases();
    const afterVersion = Number(params.after_version ?? 0);
    const answer = (changed: boolean) =>
      this.respond(socket, id, {
        changed,
        guard_active: this.guardClosed,
        state_version: this.stateVersion,
      });
    if (this.stateVersion > afterVersion) {
      answer(true);
      return;
    }
    this.openWaitSockets.add(socket);
    const waiter: Waiter = {
      socket,
      id,
      afterVersion,
      deadline: setTimeout(() => {
        this.waiters.delete(waiter);
        this.openWaitSockets.delete(socket);
        answer(false);
      }, Math.min(Number(params.timeout_ms ?? 30_000), 30_000)),
    };
    waiter.deadline.unref?.();
    this.waiters.add(waiter);
  }
}

type Handler = (event: unknown, context: unknown) => unknown;

type SendMessageBehavior = "append" | "silent" | "throw";

class Harness {
  readonly handlers = new Map<string, Handler>();
  readonly eventHandlers = new Map<string, Handler>();
  readonly emitted = new Map<string, unknown[]>();
  readonly branch: Json[] = [];
  readonly sent: Array<{ message: Json; options: Json | undefined; at: number }> = [];
  readonly persistDeliveryIds = new Set<string>();
  readonly dir: string;
  sessionId = "sess-1";
  sessionFile: string | undefined;
  idle = true;
  pending = 0;
  sendMessageBehavior: SendMessageBehavior = "append";
  appendDelayMs = 5;
  persistDelayMs = 50;
  rowWrittenAt: number | undefined;
  private leafId: string | null = null;
  private entrySeq = 0;
  private stopped = false;

  constructor(dir: string, sessionFile?: string) {
    this.dir = dir;
    this.sessionFile = sessionFile;
  }

  readonly pi = {
    on: (event: string, handler: Handler) => {
      this.handlers.set(event, handler);
    },
    events: {
      on: (event: string, handler: Handler) => {
        this.eventHandlers.set(event, handler);
        return () => {
          this.eventHandlers.delete(event);
        };
      },
      emit: (event: string, data: unknown) => {
        const list = this.emitted.get(event) ?? [];
        list.push(data);
        this.emitted.set(event, list);
      },
    },
    sendMessage: (message: Json, options?: Json) => this.sendMessage(message, options),
  };

  sendMessage(message: Json, options?: Json): void {
    this.sent.push({ message, options, at: Date.now() });
    if (this.sendMessageBehavior === "throw") {
      throw new Error("stale context");
    }
    if (this.sendMessageBehavior === "silent") {
      return;
    }
    // The real Pi marks the run active synchronously inside sendMessage.
    this.idle = false;
    setTimeout(() => this.appendMessage(message), this.appendDelayMs).unref?.();
  }

  // Pi emits message_end before the row is appended to the session.
  appendMessage(message: Json): Json {
    this.handlers.get("message_end")?.({ message: { role: "custom", ...message } }, this.ctx());
    const entry: Json = {
      type: "custom_message",
      id: `entry-${++this.entrySeq}`,
      parentId: this.leafId,
      timestamp: new Date().toISOString(),
      customType: message.customType,
      content: message.content,
      display: message.display,
      details: message.details,
    };
    this.branch.push(entry);
    this.leafId = entry.id as string;
    const deliveryId = String(message.details?.delivery_id);
    if (this.sessionFile && this.persistDeliveryIds.has(deliveryId)) {
      setTimeout(() => this.writeRow(entry), this.persistDelayMs).unref?.();
    }
    return entry;
  }

  writeHeader(sessionId = this.sessionId): void {
    if (!this.sessionFile) throw new Error("no session file");
    fs.writeFileSync(
      this.sessionFile,
      `${JSON.stringify({ type: "session", version: 3, id: sessionId, timestamp: new Date().toISOString(), cwd: "/work" })}\n`,
    );
  }

  writeRow(entry: Json): void {
    if (!this.sessionFile || !fs.existsSync(this.sessionFile)) return;
    fs.appendFileSync(this.sessionFile, `${JSON.stringify(entry)}\n`);
    this.rowWrittenAt = Date.now();
  }

  rowsOnDisk(): Json[] {
    if (!this.sessionFile || !fs.existsSync(this.sessionFile)) return [];
    return fs
      .readFileSync(this.sessionFile, "utf8")
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line) as Json);
  }

  ctx(mode = "tui"): Json {
    return {
      hasUI: true,
      mode,
      cwd: "/work/pi",
      isIdle: () => this.idle,
      hasPendingMessages: () => this.pending > 0,
      sessionManager: {
        getSessionId: () => this.sessionId,
        getSessionFile: () => this.sessionFile,
        getBranch: () => [...this.branch],
      },
    };
  }

  fire(event: string, payload: unknown = {}, ctx: Json = this.ctx()): unknown {
    return this.handlers.get(event)?.(payload, ctx);
  }

  emitEvent(channel: string, data: unknown): void {
    this.eventHandlers.get(channel)?.(data, this.ctx());
  }

  shutdown(reason: string): void {
    if (this.stopped) return;
    this.stopped = true;
    this.handlers.get("session_shutdown")?.({ type: "session_shutdown", reason }, this.ctx());
  }
}

async function startMock(name: string, options: MockOptions = {}): Promise<{ mock: MockHerdr; dir: string }> {
  const dir = await fs.promises.mkdtemp(join(tmpdir(), `herdr-pi-${name}-`));
  tempDirs.push(dir);
  socketPath = join(dir, "herdr.sock");
  const mock = new MockHerdr(options);
  server = mock;
  await mock.listen(socketPath);
  process.env.HERDR_ENV = "1";
  process.env.HERDR_SOCKET_PATH = socketPath;
  process.env.HERDR_PANE_ID = "test:p1";
  return { mock, dir };
}

async function createHarness(dir: string, options: { sessionFile?: boolean } = {}): Promise<Harness> {
  const file = options.sessionFile === false ? undefined : join(dir, "session.jsonl");
  const harness = new Harness(dir, file);
  harnesses.push(harness);
  importCounter += 1;
  const mod = await import(`${ASSET}?test=${importCounter}`);
  mod.default(harness.pi);
  return harness;
}

function startSession(harness: Harness, event: Json = { reason: "startup" }): { promise: unknown; at: number } {
  const at = Date.now();
  const promise = harness.fire("session_start", event, harness.ctx());
  return { promise, at };
}

function settle(harness: Harness): void {
  harness.idle = true;
  harness.fire("agent_settled", { aborted: false }, harness.ctx());
}

async function waitFor(predicate: () => boolean, timeoutMs = 3_000, stepMs = 5): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline && !predicate()) {
    await Bun.sleep(stepMs);
  }
  expect(predicate()).toBe(true);
}

async function observe(ms: number): Promise<void> {
  await Bun.sleep(ms);
}

function paramsOf(request: RpcRequest): Json {
  return request.params;
}

function sourceText(): string {
  return fs.readFileSync(new URL(ASSET, import.meta.url), "utf8");
}

// ---------------------------------------------------------------------------
// 1. Old Herdr probe, TUI-only, HERDR_ENV, RPC client contract
// ---------------------------------------------------------------------------

test("an old Herdr without the outbox keeps the v10 behaviour", async () => {
  const { mock, dir } = await startMock("old-herdr", { oldHerdr: true });
  const harness = await createHarness(dir, { sessionFile: false });
  harness.fire("session_start", { reason: "startup" }, harness.ctx());
  await observe(3_000);

  expect(mock.count("agent.prompt_status")).toBe(1);
  expect(mock.count("agent.prompt_next")).toBe(0);
  expect(mock.count("agent.prompt_consumer_register")).toBe(0);
  expect(mock.count("agent.prompt_wait")).toBe(0);
  // The watchdog is cleared after invalid_request: no further probes.
  expect(mock.requests.map((request) => request.method)).toEqual([
    "agent.prompt_status",
    "pane.report_agent_session",
    "pane.report_agent",
  ]);
  expect(harness.emitted.get("herdr:blocked:restore")).toEqual([
    { workspace: process.env.HERDR_WORKSPACE_ID, cwd: "/work/pi" },
  ]);
  // v10 reporting is intact and the lifecycle triggers stay off the outbox.
  harness.idle = false;
  harness.fire("agent_start", {}, harness.ctx());
  await waitFor(() => mock.count("pane.report_agent") === 2);
  harness.fire("agent_end", {}, harness.ctx());
  harness.fire("turn_end", {}, harness.ctx());
  harness.fire("session_compact", {}, harness.ctx());
  harness.fire("session_tree", {}, harness.ctx());
  await observe(50);
  expect(mock.requests.filter((request) => request.method.startsWith("agent.prompt_"))).toHaveLength(1);
});

test("pump, consumer, watchdog and prompt_wait are never created outside the TUI", async () => {
  const { mock, dir } = await startMock("modes");
  const harness = await createHarness(dir, { sessionFile: false });
  for (const mode of ["rpc", "print", "json"]) {
    harness.fire("session_start", { reason: "startup" }, harness.ctx(mode));
  }
  harness.fire("agent_settled", {}, harness.ctx("rpc"));
  harness.fire("agent_end", {}, harness.ctx("print"));
  harness.fire("turn_end", {}, harness.ctx("json"));
  harness.fire("session_tree", {}, harness.ctx("rpc"));
  await observe(2_300);
  expect(mock.requests).toEqual([]);
  expect(harness.eventHandlers.has("herdr:ask_user_protection_ready")).toBe(true);
});

test("nothing connects without the Herdr environment", async () => {
  const { mock, dir } = await startMock("env-off");
  process.env.HERDR_ENV = "0";
  const harness = await createHarness(dir, { sessionFile: false });
  harness.fire("session_start", { reason: "startup" }, harness.ctx());
  harness.fire("agent_settled", {}, harness.ctx());
  await observe(100);
  expect(mock.requests).toEqual([]);
  expect(harness.handlers.size).toBe(0);
});

test("a probe answer without the matching id is not a capability", async () => {
  const { mock, dir } = await startMock("probe-empty", { probeReply: "empty" });
  const harness = await createHarness(dir, { sessionFile: false });
  startSession(harness);
  mock.enqueue("held");
  // The watchdog re-probes while the capability is unknown; nothing is pumped.
  await waitFor(() => mock.count("agent.prompt_status") >= 2, 6_000);
  expect(mock.count("agent.prompt_next")).toBe(0);
  expect(mock.count("agent.prompt_consumer_register")).toBe(0);
  expect(harness.sent).toHaveLength(0);
});

test("a probe result with a foreign id is ignored", async () => {
  const { mock, dir } = await startMock("probe-wrong-id", { probeReply: "wrong_id" });
  const harness = await createHarness(dir, { sessionFile: false });
  startSession(harness);
  await observe(2_300);
  expect(mock.count("agent.prompt_status")).toBe(2);
  expect(mock.count("agent.prompt_next")).toBe(0);
});

test("the RPC client buffers a fragmented answer up to the newline and matches the id", async () => {
  const { mock, dir } = await startMock("fragmented", { fragmentResponses: true });
  const harness = await createHarness(dir);
  harness.writeHeader();
  harness.persistDeliveryIds.add("d1");
  mock.enqueue("fragmented", { delivery_id: "d1" });
  startSession(harness);
  await waitFor(() => harness.sent.length === 1, 3_000);
  await observe(100);
  for (const method of [
    "agent.prompt_status",
    "agent.prompt_consumer_register",
    "agent.prompt_next",
    "agent.prompt_wait",
  ]) {
    expect(mock.requestsFor(method).length, method).toBeGreaterThanOrEqual(1);
    for (const request of mock.requestsFor(method)) {
      expect(request.id).toMatch(/^[0-9a-f-]{36}$/);
    }
  }
  expect(mock.activeConsumer?.pid).toBe(process.pid);
});

// ---------------------------------------------------------------------------
// 2. sendMessage returns void: delivery, persisted ack from the disk row, orphans
// ---------------------------------------------------------------------------

test("a queued item is delivered once in idle and acknowledged only from the disk row", async () => {
  const { mock, dir } = await startMock("deliver");
  const harness = await createHarness(dir);
  harness.writeHeader();
  harness.persistDeliveryIds.add("d1");
  const syncs: string[] = [];
  fs.promises.open = (async (...args: Parameters<typeof fs.promises.open>) => {
    const handle = await ORIGINAL_OPEN(...args);
    const file = String(args[0]);
    const originalSync = handle.sync.bind(handle);
    handle.sync = async () => {
      syncs.push(`${String(args[1])}:${file}`);
      return originalSync();
    };
    return handle;
  }) as typeof fs.promises.open;
  const item = mock.enqueue("event one", { delivery_id: "d1" });
  startSession(harness);

  await waitFor(() => harness.sent.length === 1);
  expect(harness.sent[0].message).toEqual({
    customType: "herdr.agent.prompt",
    content: "event one",
    display: true,
    details: { delivery_id: "d1", body_hash: item.body_hash, format: "herdr-agent-prompt/v1" },
  });
  expect(harness.sent[0].options).toEqual({ triggerTurn: true });
  await waitFor(() => mock.item("d1") === "persisted", 6_000);
  expect(harness.sent).toHaveLength(1);
  const acks = mock.requestsFor("agent.prompt_ack");
  const persistedAck = acks.filter((request) => request.params.persisted === true).at(-1)!;
  expect(persistedAck.params).toEqual({
    pane_id: "test:p1",
    delivery_id: "d1",
    body_hash: item.body_hash,
    persisted: true,
    session_id: "sess-1",
    session_file: harness.sessionFile,
    entry_id: "entry-1",
    consumer_id: mock.activeConsumer?.consumer_id,
    lease_generation: 1,
  });
  // No persisted:true before the row was on disk; the best-effort sync ran on it.
  expect(harness.rowWrittenAt).toBeDefined();
  expect(persistedAck.receivedAt).toBeGreaterThanOrEqual(harness.rowWrittenAt!);
  expect(syncs).toContain(`r+:${harness.sessionFile}`);
  expect(harness.rowsOnDisk().filter((row) => row.details?.delivery_id === "d1")).toHaveLength(1);
  for (const ack of acks.filter((request) => request.params.persisted === false)) {
    expect(acks.indexOf(ack)).toBeLessThan(acks.indexOf(persistedAck));
  }
  settle(harness);
  await observe(2_200);
  expect(harness.sent).toHaveLength(1);
  expect(mock.counts()).toEqual({ queued: 0, inflight: 0, in_memory: 0 });
});

test("an in-memory row of a session without a file does not block the queue", async () => {
  const { mock, dir } = await startMock("fresh-session");
  const harness = await createHarness(dir, { sessionFile: false });
  mock.enqueue("first", { delivery_id: "d1" });
  mock.enqueue("second", { delivery_id: "d2" });
  startSession(harness);
  await waitFor(() => harness.sent.length === 1);
  await waitFor(() => mock.item("d1")?.status === "in_memory");
  expect(mock.requestsFor("agent.prompt_ack").at(-1)?.params).toMatchObject({
    delivery_id: "d1",
    persisted: false,
    session_id: "sess-1",
    entry_id: "entry-1",
  });
  expect(mock.requestsFor("agent.prompt_ack").at(-1)?.params.session_file).toBeUndefined();
  // FIFO is free: the next queued item is delivered once the agent settles.
  settle(harness);
  await waitFor(() => harness.sent.length === 2);
  expect(harness.sent[1].message.details?.delivery_id).toBe("d2");
  await waitFor(() => mock.item("d2")?.status === "in_memory");
  expect(mock.item("d1")?.status).toBe("in_memory");
  expect(mock.requestsFor("agent.prompt_ack").filter((request) => request.params.persisted === true)).toHaveLength(0);

  // The file appears later: the re-registration keeps the same consumer and session
  // id, so the in_memory rows are not reset.
  harness.sessionFile = join(dir, "late.jsonl");
  harness.writeHeader();
  await waitFor(() => mock.count("agent.prompt_consumer_register") === 2, 4_000);
  const registrations = mock.requestsFor("agent.prompt_consumer_register").map(paramsOf);
  expect(registrations[0].session_file).toBeUndefined();
  expect(registrations[1]).toMatchObject({
    consumer_id: registrations[0].consumer_id,
    session_id: registrations[0].session_id,
    session_file: harness.sessionFile,
  });
  expect(registrations[1].previous_session_file).toBeUndefined();
  expect(mock.resetCount).toBe(0);
  expect(mock.counts().in_memory).toBe(2);
});

test("a silently lost sendMessage is released after the grace and backed off server-side", async () => {
  const { mock, dir } = await startMock("orphan");
  const harness = await createHarness(dir);
  harness.writeHeader();
  harness.sendMessageBehavior = "silent";
  const first = mock.enqueue("lost", { delivery_id: "d1", consecutive_unobserved: 2 });
  const second = mock.enqueue("next", { delivery_id: "d2" });
  startSession(harness);
  await waitFor(() => harness.sent.length === 1);
  const sentAt = Date.now();
  await observe(4_500);
  // No repeat and no nack within the grace period.
  expect(harness.sent).toHaveLength(1);
  expect(mock.count("agent.prompt_nack")).toBe(0);
  expect(first.status).toBe("inflight");

  // Orphan watchdog: repeat search in memory and on disk, synchronous idle check
  // as the last step, then the release. The third unobserved attempt starts the
  // server-side 60 s backoff.
  await waitFor(() => mock.count("agent.prompt_nack") === 1, 3_000);
  expect(Date.now() - sentAt).toBeGreaterThanOrEqual(5_000);
  expect(mock.requestsFor("agent.prompt_nack")[0].params).toEqual({
    pane_id: "test:p1",
    delivery_id: "d1",
    consumer_id: mock.activeConsumer?.consumer_id,
    reason: "send_unobserved",
    release_reservation: true,
  });
  expect(first.consecutive_unobserved).toBe(3);
  expect(first.eligible_after_ms).toBeGreaterThan(Date.now());
  expect(first.status).toBe("queued");
  // The second item keeps flowing while the first one waits for its backoff.
  await waitFor(() => harness.sent.length === 2, 4_000);
  expect(harness.sent[1].message.details?.delivery_id).toBe("d2");
  await waitFor(() => second.status === "inflight");
  // No hot loop: only the 2 s watchdog touches prompt_next, nothing is sent for
  // the backed-off row and the versioned long-poll sleeps instead of spinning.
  const nextCount = mock.count("agent.prompt_next");
  await observe(2_500);
  expect(mock.count("agent.prompt_next") - nextCount).toBeLessThanOrEqual(2);
  expect(harness.sent).toHaveLength(2);
  expect(mock.waiters.size).toBe(1);
  const versions = mock.requestsFor("agent.prompt_wait").map((request) => Number(request.params.after_version));
  for (let index = 1; index < versions.length; index += 1) {
    expect(versions[index]).toBeGreaterThanOrEqual(versions[index - 1]);
  }
  // If the second row appears after all, it is acknowledged without a repeat.
  harness.appendMessage(harness.sent[1].message);
  await waitFor(() => second.status === "in_memory");
  expect(harness.sent).toHaveLength(2);
}, 30_000);

test("a late appearance between nack and the next issue is acknowledged, not resent", async () => {
  const { mock, dir } = await startMock("late");
  const harness = await createHarness(dir);
  harness.writeHeader();
  harness.persistDeliveryIds.add("d1");
  harness.sendMessageBehavior = "silent";
  const item = mock.enqueue("late", { delivery_id: "d1" });
  startSession(harness);
  await waitFor(() => harness.sent.length === 1);
  // The row shows up in the branch (and then on disk) exactly when the server
  // issues the released item again.
  let appended = false;
  mock.options.onPromptNext = () => {
    if (mock.count("agent.prompt_nack") === 1 && !appended) {
      appended = true;
      harness.appendMessage(harness.sent[0].message);
    }
  };
  await waitFor(() => mock.item("d1") === "persisted", 12_000);
  expect(mock.count("agent.prompt_nack")).toBe(1);
  expect(mock.requestsFor("agent.prompt_nack")[0].params.reason).toBe("send_unobserved");
  expect(item.attempts).toBe(2);
  expect(harness.sent).toHaveLength(1);
  const acks = mock.requestsFor("agent.prompt_ack").map(paramsOf);
  expect(acks[0]).toMatchObject({ delivery_id: "d1", persisted: false, entry_id: "entry-1" });
  expect(acks.at(-1)).toMatchObject({
    delivery_id: "d1",
    persisted: true,
    session_id: "sess-1",
    entry_id: "entry-1",
    session_file: harness.sessionFile,
  });
}, 20_000);

test("a synchronous sendMessage throw is contained and the entry is released by the watchdog", async () => {
  const { mock, dir } = await startMock("throw");
  const harness = await createHarness(dir);
  harness.writeHeader();
  harness.sendMessageBehavior = "throw";
  const item = mock.enqueue("boom", { delivery_id: "d1" });
  startSession(harness);
  await waitFor(() => harness.sent.length === 1);
  expect(harness.branch).toHaveLength(0);
  await observe(4_500);
  expect(harness.sent).toHaveLength(1);
  expect(mock.count("agent.prompt_nack")).toBe(0);
  await waitFor(() => mock.count("agent.prompt_nack") === 1, 3_000);
  expect(mock.requestsFor("agent.prompt_nack")[0].params).toMatchObject({
    delivery_id: "d1",
    reason: "send_unobserved",
    release_reservation: true,
  });
  expect(item.consecutive_unobserved).toBe(1);
  expect(item.eligible_after_ms).toBe(0);
  // The next pass goes through D4 again before retrying.
  await waitFor(() => harness.sent.length === 2, 4_000);
  expect(harness.sent[1].message.details?.delivery_id).toBe("d1");
  expect(item.attempts).toBe(2);
}, 20_000);

// ---------------------------------------------------------------------------
// 3. isIdle discipline, steer race, message_end without I/O, stale passes
// ---------------------------------------------------------------------------

test("agent_end and turn_end never touch the outbox while the agent is busy", async () => {
  const { mock, dir } = await startMock("busy");
  const harness = await createHarness(dir);
  harness.writeHeader();
  mock.enqueue("held", { delivery_id: "d1" });
  startSession(harness);
  await waitFor(() => mock.count("agent.prompt_consumer_register") === 1);
  harness.idle = false;
  for (let index = 0; index < 10; index += 1) {
    harness.fire("agent_end", { messages: [] }, harness.ctx());
    harness.fire("turn_end", {}, harness.ctx());
  }
  await observe(300);
  expect(mock.count("agent.prompt_next")).toBe(0);
  expect(mock.count("agent.prompt_nack")).toBe(0);

  // session_compact / session_tree wake the pump without waiting for the long-poll.
  harness.idle = true;
  const before = Date.now();
  harness.fire("session_compact", {}, harness.ctx());
  await waitFor(() => harness.sent.length === 1);
  expect(Date.now() - before).toBeLessThan(1_000);
  expect(harness.sent[0].message.details?.delivery_id).toBe("d1");
  // A pending user message also keeps the pump away from prompt_next.
  await waitFor(() => mock.item("d1")?.status === "in_memory");
  mock.enqueue("second", { delivery_id: "d2" });
  harness.pending = 1;
  harness.fire("session_tree", { newLeafId: "x", oldLeafId: "y" }, harness.ctx());
  const nextCount = mock.count("agent.prompt_next");
  await observe(100);
  expect(mock.count("agent.prompt_next")).toBe(nextCount);
  harness.pending = 0;
  settle(harness);
  await waitFor(() => harness.sent.length === 2);
  expect(harness.sent[1].message.details?.delivery_id).toBe("d2");
  // session_tree never re-registers with a new consumer.
  expect(mock.count("agent.prompt_consumer_register")).toBe(1);
});

test("a steer between prompt_next and sendMessage results in a busy nack only", async () => {
  const { mock, dir } = await startMock("steer");
  const harness = await createHarness(dir);
  harness.writeHeader();
  const item = mock.enqueue("steered", { delivery_id: "d1" });
  fs.promises.readFile = (async (...args: Parameters<typeof fs.promises.readFile>) => {
    // The user starts typing while D4 is reading the session files.
    harness.idle = false;
    return ORIGINAL_READ_FILE(...args);
  }) as typeof fs.promises.readFile;
  startSession(harness);
  await waitFor(() => mock.count("agent.prompt_nack") === 1);
  expect(mock.requestsFor("agent.prompt_nack")[0].params).toMatchObject({
    delivery_id: "d1",
    reason: "busy",
    release_reservation: true,
  });
  expect(harness.sent).toHaveLength(0);
  expect(item.status).toBe("queued");
  expect(item.consecutive_unobserved).toBe(0);
  expect(item.eligible_after_ms).toBe(0);

  // Once idle again the item is delivered normally.
  fs.promises.readFile = ORIGINAL_READ_FILE;
  settle(harness);
  await waitFor(() => harness.sent.length === 1);
  expect(harness.sent[0].message.details?.delivery_id).toBe("d1");
});

test("message_end does no I/O; the persisted check runs afterwards", async () => {
  const { mock, dir } = await startMock("message-end");
  const harness = await createHarness(dir);
  harness.writeHeader();
  harness.persistDeliveryIds.add("d1");
  let fsCalls = 0;
  fs.promises.readFile = (async (...args: Parameters<typeof fs.promises.readFile>) => {
    fsCalls += 1;
    return ORIGINAL_READ_FILE(...args);
  }) as typeof fs.promises.readFile;
  fs.promises.open = (async (...args: Parameters<typeof fs.promises.open>) => {
    fsCalls += 1;
    return ORIGINAL_OPEN(...args);
  }) as typeof fs.promises.open;
  mock.enqueue("row", { delivery_id: "d1" });
  startSession(harness);
  await waitFor(() => harness.sent.length === 1);
  await waitFor(() => mock.item("d1")?.status === "in_memory");
  fsCalls = 0;
  const result = harness.handlers.get("message_end")?.(
    { message: { role: "custom", customType: "herdr.agent.prompt" } },
    harness.ctx(),
  );
  expect(result).toBeUndefined();
  expect(fsCalls).toBe(0);
  // The deferred check does read the JSONL and completes the persisted ack.
  await waitFor(() => mock.item("d1") === "persisted", 6_000);
  expect(fsCalls).toBeGreaterThan(0);
});

test("a pump pass of a previous generation never sends or acknowledges into the new session", async () => {
  const { mock, dir } = await startMock("stale-pass", { leaseMs: 300 });
  const harness = await createHarness(dir);
  harness.writeHeader();
  const item = mock.enqueue("stale", { delivery_id: "d1" });
  let switched = false;
  fs.promises.readFile = (async (...args: Parameters<typeof fs.promises.readFile>) => {
    if (!switched) {
      switched = true;
      // Session replacement while the old pass awaits the disk read.
      harness.shutdown("new");
      harness.sessionId = "sess-2";
      startSession(harness, { reason: "new", previousSessionFile: harness.sessionFile });
    }
    return ORIGINAL_READ_FILE(...args);
  }) as typeof fs.promises.readFile;
  startSession(harness);
  await waitFor(() => mock.count("agent.prompt_consumer_register") === 2);
  await observe(400);
  expect(harness.sent).toHaveLength(0);
  expect(mock.requestsFor("agent.prompt_ack")).toHaveLength(0);
  expect(mock.requestsFor("agent.prompt_nack")).toHaveLength(0);
  expect(item.status).toBe("inflight");
  const firstConsumer = mock.requestsFor("agent.prompt_consumer_register")[0].params.consumer_id;
  const secondConsumer = mock.requestsFor("agent.prompt_consumer_register")[1].params.consumer_id;
  expect(secondConsumer).not.toBe(firstConsumer);
  expect(mock.requestsFor("agent.prompt_consumer_register")[1].params).toMatchObject({
    pid: process.pid,
    session_id: "sess-2",
    previous_session_file: harness.sessionFile,
  });

  // Once the old lease expired the new generation delivers exactly once.
  fs.promises.readFile = ORIGINAL_READ_FILE;
  await waitFor(() => harness.sent.length === 1, 6_000);
  expect(harness.sent[0].message.details?.delivery_id).toBe("d1");
  await waitFor(() => mock.item("d1")?.status === "in_memory");
  for (const request of mock.requestsFor("agent.prompt_ack")) {
    expect(request.params.consumer_id).toBe(secondConsumer);
    expect(request.params.session_id).toBe("sess-2");
  }
});

// ---------------------------------------------------------------------------
// 4. Guard hold and delivery after release
// ---------------------------------------------------------------------------

test("the outbox is held while the input guard is closed and flows after release", async () => {
  const { mock, dir } = await startMock("guard");
  const harness = await createHarness(dir);
  harness.writeHeader();
  harness.persistDeliveryIds.add("d1");
  mock.setGuardClosed(true);
  mock.enqueue("after guard", { delivery_id: "d1" });
  startSession(harness);
  await observe(4_500);
  expect(harness.sent).toHaveLength(0);
  expect(mock.count("agent.prompt_next")).toBeGreaterThanOrEqual(1);
  expect(mock.count("agent.prompt_nack")).toBe(0);
  expect(mock.item("d1")?.status).toBe("queued");
  const versionBeforeRelease = mock.stateVersion;

  mock.release();
  await waitFor(() => harness.sent.length === 1);
  expect(harness.sent[0].message.details?.delivery_id).toBe("d1");
  await waitFor(() => mock.item("d1") === "persisted", 6_000);
  expect(harness.rowsOnDisk().filter((row) => row.details?.delivery_id === "d1")).toHaveLength(1);
  expect(harness.sent).toHaveLength(1);
  // prompt_wait observed the release and the loop moved past that version.
  const lastWait = mock.requestsFor("agent.prompt_wait").at(-1)!;
  expect(Number(lastWait.params.after_version)).toBeGreaterThan(versionBeforeRelease);
}, 15_000);

// ---------------------------------------------------------------------------
// 5. protection_ready grace and non-blocking handlers
// ---------------------------------------------------------------------------

test("the first prompt_next waits for the protection grace when no package signals", async () => {
  const { mock, dir } = await startMock("grace-none");
  const harness = await createHarness(dir);
  harness.writeHeader();
  mock.enqueue("grace", { delivery_id: "d1" });
  const { promise, at } = startSession(harness);
  expect(typeof (promise as Promise<void>).then).toBe("function");
  const handlerStart = Date.now();
  await promise;
  // session_start never waits for the grace or for any pump RPC.
  expect(Date.now() - handlerStart).toBeLessThan(700);
  await waitFor(() => mock.count("agent.prompt_next") === 1 && harness.sent.length === 1, 2_500);
  const elapsed = mock.requestsFor("agent.prompt_next")[0].receivedAt - at;
  expect(elapsed).toBeGreaterThanOrEqual(750);
  expect(elapsed).toBeLessThanOrEqual(1_000);
  expect(harness.sent).toHaveLength(1);
});

test("herdr:ask_user_protection_ready shortens the grace", async () => {
  const { mock, dir } = await startMock("grace-ready");
  const harness = await createHarness(dir);
  harness.writeHeader();
  mock.enqueue("grace", { delivery_id: "d1" });
  const { at } = startSession(harness);
  setTimeout(() => harness.emitEvent("herdr:ask_user_protection_ready", { active: true, protected: true }), 40);
  await waitFor(() => mock.count("agent.prompt_next") === 1 && harness.sent.length === 1, 2_500);
  const elapsed = mock.requestsFor("agent.prompt_next")[0].receivedAt - at;
  expect(elapsed).toBeGreaterThanOrEqual(30);
  expect(elapsed).toBeLessThan(750);
});

test("lifecycle handlers return immediately even when prompt_next is slow", async () => {
  const { mock, dir } = await startMock("slow-next", { promptNextDelayMs: 2_000 });
  const harness = await createHarness(dir);
  harness.writeHeader();
  mock.enqueue("slow", { delivery_id: "d1" });
  startSession(harness);
  await waitFor(() => mock.count("agent.prompt_consumer_register") === 1);
  await observe(900);
  expect(mock.count("agent.prompt_next")).toBe(1);
  for (const event of ["agent_settled", "agent_end", "turn_end", "session_compact", "session_tree"]) {
    const started = Date.now();
    await harness.fire(event, {}, harness.ctx());
    expect(Date.now() - started).toBeLessThan(10);
  }
  // The slow answer still completes the pass with exactly one delivery.
  await waitFor(() => harness.sent.length === 1, 4_000);
  expect(harness.sent[0].message.details?.delivery_id).toBe("d1");
});

// ---------------------------------------------------------------------------
// 6. Every session_shutdown reason, re-registration, lost acks, reload
// ---------------------------------------------------------------------------

test.each(["quit", "reload", "new", "resume", "fork"])(
  "session_shutdown (%s) clears the watchdog, closes prompt_wait and silences the pump",
  async (reason) => {
    const { mock, dir } = await startMock(`shutdown-${reason}`);
    const harness = await createHarness(dir);
    harness.writeHeader();
    startSession(harness);
    await waitFor(() => mock.waiters.size === 1 && mock.count("agent.prompt_consumer_register") === 1);
    expect(mock.openWaitSockets.size).toBe(1);
    const cleared: unknown[] = [];
    const originalClearInterval = globalThis.clearInterval;
    (globalThis as unknown as Json).clearInterval = (handle: unknown) => {
      cleared.push(handle);
      return (originalClearInterval as (...args: unknown[]) => void)(handle);
    };
    harness.shutdown(reason);
    (globalThis as unknown as Json).clearInterval = originalClearInterval;
    expect(cleared).toHaveLength(1);
    await waitFor(() => mock.openWaitSockets.size === 0);
    expect(mock.waiters.size).toBe(0);
    const rpcCount = mock.requests.length;
    await observe(2_300);
    expect(mock.requests.length).toBe(rpcCount);
  },
);

test("a shut-down generation never acknowledges or releases the rows it tracked", async () => {
  const { mock, dir } = await startMock("shutdown-maps");
  const harness = await createHarness(dir);
  harness.writeHeader();
  const inMemory = mock.enqueue("in memory", { delivery_id: "memory" });
  const silent = mock.enqueue("silent", { delivery_id: "silent" });
  startSession(harness);
  await waitFor(() => harness.sent.length === 1);
  harness.appendMessage(harness.sent[0].message);
  await waitFor(() => inMemory.status === "in_memory");
  // The second send is never observed by Pi: it stays in sentTracking.
  harness.sendMessageBehavior = "silent";
  settle(harness);
  await waitFor(() => harness.sent.length === 2);
  harness.shutdown("reload");
  const ackCount = mock.count("agent.prompt_ack");
  const rpcCount = mock.requests.length;
  // The in-memory row reaches the disk after the shutdown, and the orphan grace
  // elapses: the dead generation stays silent.
  harness.writeRow(harness.branch[0]);
  await observe(5_600);
  expect(mock.count("agent.prompt_ack")).toBe(ackCount);
  expect(mock.count("agent.prompt_nack")).toBe(0);
  expect(mock.requests.length).toBe(rpcCount);
  expect(inMemory.status).toBe("in_memory");
  expect(silent.status).toBe("inflight");
}, 15_000);

test("session_start registers a new consumer with the session file and the previous one", async () => {
  const { mock, dir } = await startMock("register");
  const harness = await createHarness(dir);
  harness.writeHeader();
  startSession(harness, { reason: "fork", previousSessionFile: "/old/session.jsonl" });
  await waitFor(() => mock.count("agent.prompt_consumer_register") === 1);
  const registration = mock.requestsFor("agent.prompt_consumer_register")[0];
  expect(registration.params).toEqual({
    pane_id: "test:p1",
    consumer_id: mock.activeConsumer?.consumer_id,
    pid: process.pid,
    session_id: "sess-1",
    session_file: harness.sessionFile,
    previous_session_file: "/old/session.jsonl",
  });
  expect(registration.params.consumer_id).toMatch(/^[0-9a-f-]{36}$/);
  expect(mock.knownSessionFiles).toEqual([harness.sessionFile, "/old/session.jsonl"]);
  const first = registration.params.consumer_id;
  harness.shutdown("fork");
  harness.sessionId = "sess-2";
  startSession(harness, { reason: "fork" });
  await waitFor(() => mock.count("agent.prompt_consumer_register") === 2);
  const second = mock.requestsFor("agent.prompt_consumer_register")[1].params;
  expect(second.consumer_id).not.toBe(first);
  expect(second.session_id).toBe("sess-2");
  expect(second.previous_session_file).toBeUndefined();
});

test("a lost persisted ack is retried without a second sendMessage", async () => {
  const { mock, dir } = await startMock("lost-ack", { leaseMs: 300, dropPersistedAckResponses: 1 });
  const harness = await createHarness(dir);
  harness.writeHeader();
  harness.persistDeliveryIds.add("d1");
  mock.enqueue("once", { delivery_id: "d1" });
  startSession(harness);
  await waitFor(() => harness.sent.length === 1);
  // The persisted:true answer is lost; the retry comes from pendingPersistedAcks
  // on the next watchdog tick.
  harness.appendMessage(harness.sent[0].message);
  await waitFor(() => mock.item("d1") === "persisted");
  await waitFor(() => mock.requestsFor("agent.prompt_ack").filter((request) => request.params.persisted === true).length >= 2, 5_000);
  const persistedAcks = mock.requestsFor("agent.prompt_ack").filter((request) => request.params.persisted === true);
  expect(persistedAcks[0].params).toMatchObject({ delivery_id: "d1", session_id: "sess-1", entry_id: "entry-1" });
  expect(persistedAcks[1].params).toEqual(persistedAcks[0].params);
  await observe(2_300);
  expect(harness.sent).toHaveLength(1);
}, 12_000);

test("reload in the same process redelivers nothing", async () => {
  const { mock, dir } = await startMock("reload", { refusePersistedAck: true });
  const first = await createHarness(dir);
  first.writeHeader();
  first.persistDeliveryIds.add("disk");
  const onDisk = mock.enqueue("on disk", { delivery_id: "disk" });
  const inMemory = mock.enqueue("in memory", { delivery_id: "memory" });
  const neverSent = mock.enqueue("never sent", { delivery_id: "fresh" });
  startSession(first);
  await waitFor(() => first.sent.length === 1);
  expect(first.sent[0].message.details?.delivery_id).toBe("disk");
  await waitFor(() => onDisk.status === "in_memory");
  await waitFor(() => first.rowsOnDisk().some((row) => row.details?.delivery_id === "disk"));
  settle(first);
  await waitFor(() => first.sent.length === 2);
  expect(first.sent[1].message.details?.delivery_id).toBe("memory");
  // The guard closes before the third row can be issued; it stays queued.
  mock.setGuardClosed(true);
  await waitFor(() => inMemory.status === "in_memory");
  expect(neverSent.status).toBe("queued");
  first.shutdown("reload");
  mock.options.refusePersistedAck = false;
  await observe(100);

  // A fresh module instance in the same process: same session id, same branch
  // memory, same JSONL file.
  const second = await createHarness(dir);
  second.branch.push(...first.branch);
  startSession(second, { reason: "reload" });
  await waitFor(() => mock.count("agent.prompt_consumer_register") === 2);
  expect(mock.requestsFor("agent.prompt_consumer_register")[1].params.consumer_id).not.toBe(
    mock.requestsFor("agent.prompt_consumer_register")[0].params.consumer_id,
  );
  expect(mock.resetCount).toBe(1);
  // The guard still holds: nothing is issued until the release.
  await observe(300);
  expect(second.sent).toHaveLength(0);
  mock.release();
  await waitFor(() => mock.item("disk") === "persisted" && mock.item("memory")?.status === "in_memory", 6_000);
  await waitFor(() => second.sent.length === 1, 4_000);
  expect(second.sent[0].message.details?.delivery_id).toBe("fresh");
  expect(first.sent).toHaveLength(2);
  const diskAck = mock.requestsFor("agent.prompt_ack").filter(
    (request) => request.params.delivery_id === "disk" && request.params.persisted === true,
  );
  expect(diskAck.at(-1)?.params).toMatchObject({
    session_id: "sess-1",
    session_file: first.sessionFile,
    entry_id: first.branch[0].id,
  });
  expect(neverSent.attempts).toBe(1);
  // The second instance shares the branch memory with the first one.
  await waitFor(() => second.branch.some((row) => row.details?.delivery_id === "fresh"));
  await waitFor(() => mock.item("fresh")?.status === "in_memory");
  expect(second.branch.filter((row) => row.details?.delivery_id === "disk")).toHaveLength(1);
  expect(second.branch.filter((row) => row.details?.delivery_id === "memory")).toHaveLength(1);
  expect(second.branch.filter((row) => row.details?.delivery_id === "fresh")).toHaveLength(1);
}, 20_000);

test("consumer_stale re-registers with a new consumer and continues", async () => {
  const { mock, dir } = await startMock("stale-consumer");
  const harness = await createHarness(dir);
  harness.writeHeader();
  mock.enqueue("after stale", { delivery_id: "d1" });
  startSession(harness);
  await waitFor(() => mock.count("agent.prompt_consumer_register") === 1);
  const first = mock.activeConsumer?.consumer_id;
  // Another consumer (a reload in another process) took over the pane.
  mock.activeConsumer = { consumer_id: "other", session_id: "sess-1", pid: process.pid };
  mock.bump();
  await waitFor(() => mock.count("agent.prompt_consumer_register") === 2, 5_000);
  const second = mock.requestsFor("agent.prompt_consumer_register")[1].params.consumer_id;
  expect(second).not.toBe(first);
  expect(second).not.toBe("other");
  await waitFor(() => harness.sent.length === 1, 3_000);
  expect(harness.sent[0].message.details?.delivery_id).toBe("d1");
  expect(mock.requestsFor("agent.prompt_next").some((request) => request.params.consumer_id === first)).toBe(true);
});

// ---------------------------------------------------------------------------
// 7. Source contract
// ---------------------------------------------------------------------------

test("the asset never awaits or chains sendMessage and keeps the pump on the dedicated client", () => {
  const text = sourceText();
  expect(text).toContain("// HERDR_INTEGRATION_VERSION=11\n");
  expect(text).not.toMatch(/await\s+pi\.sendMessage/);
  expect(text).not.toMatch(/sendMessage\([^;]*\)\.catch/);
  const legacyClient = text.slice(text.indexOf("async function sendRequest("), text.indexOf("type HerdrRpcResponse"));
  for (const method of [
    "agent.prompt_status",
    "agent.prompt_consumer_register",
    "agent.prompt_next",
    "agent.prompt_ack",
    "agent.prompt_nack",
    "agent.prompt_wait",
  ]) {
    expect(text).toContain(`"${method}"`);
    expect(legacyClient).not.toContain(method);
  }
  const readySubscription = text.indexOf('pi.events.on("herdr:ask_user_protection_ready"');
  expect(readySubscription).toBeGreaterThan(0);
  expect(readySubscription).toBeLessThan(text.indexOf('pi.on("session_start"'));
  expect(text).toContain("getBranch()");
  expect(text).not.toContain("getEntries()");
  expect(text).toContain('pi.on("session_shutdown"');
  expect(text).toContain("clearInterval(watchdogTimer)");
  expect(text).toContain("unref?.()");
  // D4 order: disk, then the active branch, then sentTracking, then sendMessage.
  const body = text.slice(text.indexOf("async function deliverItem("), text.indexOf("async function runPumpPass()"));
  expect(body.indexOf("findOnDisk(")).toBeLessThan(body.indexOf("findPromptInBranch("));
  expect(body.indexOf("sentTracking.has(")).toBeGreaterThan(body.indexOf("findPromptInBranch("));
  expect(body.indexOf("sentTracking.set(")).toBeGreaterThan(body.indexOf("sentTracking.has("));
  expect(body.indexOf("sentTracking.set(")).toBeLessThan(body.indexOf("pi.sendMessage("));
  // persisted:true is produced only by the on-disk paths.
  expect(text.match(/persisted: true/g)).toHaveLength(1);
  expect(text.match(/persisted: false/g)).toHaveLength(1);
});
