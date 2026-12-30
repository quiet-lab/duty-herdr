// installed by herdr
// managed by herdr; reinstalling or updating the integration overwrites this file.
// add custom hooks/plugins beside this file instead of editing it.
// HERDR_INTEGRATION_ID=pi
// HERDR_INTEGRATION_VERSION=11
// @ts-nocheck

import { randomUUID } from "node:crypto";
import fs from "node:fs";
import net from "node:net";
import path from "node:path";

const HERDR_ENV = process.env.HERDR_ENV;
const socketPath = process.env.HERDR_SOCKET_PATH;
const socketEndpoint =
  process.platform === "win32" && socketPath ? `\\\\.\\pipe\\${socketPath}` : socketPath;
const paneId = process.env.HERDR_PANE_ID;
const source = "herdr:pi";

// v11: durable prompt outbox pump (TUI only), delivered through pi.sendMessage in idle.
const PROTECTION_GRACE_MS = 800;
const WATCHDOG_INTERVAL_MS = 2000;
const ORPHAN_GRACE_MS = 5000;
const SENT_DISK_CHECK_MIN_AGE_MS = 1000;
const PROMPT_WAIT_TIMEOUT_MS = 30000;
const PROMPT_WAIT_RPC_TIMEOUT_MS = 36000;
const PROMPT_CUSTOM_TYPE = "herdr.agent.prompt";
const PROMPT_DETAILS_FORMAT = "herdr-agent-prompt/v1";

function enabled() {
  return HERDR_ENV === "1" && !!socketPath && !!paneId;
}

function sendRequestAttempt(request: unknown, timeoutMs: number): Promise<boolean> {
  if (!enabled()) {
    return Promise.resolve(true);
  }

  return new Promise((resolve) => {
    let done = false;
    let timeout: ReturnType<typeof setTimeout> | undefined;
    const finish = (delivered: boolean) => {
      if (done) return;
      done = true;
      if (timeout) {
        clearTimeout(timeout);
      }
      socket.destroy();
      resolve(delivered);
    };

    const socket = net.createConnection(socketEndpoint!);
    socket.on("error", () => finish(false));
    socket.on("connect", () => socket.write(`${JSON.stringify(request)}\n`));
    socket.on("data", () => finish(true));
    socket.on("end", () => finish(false));
    timeout = setTimeout(() => finish(false), timeoutMs);
    timeout.unref?.();
  });
}

async function sendRequest(request: unknown): Promise<void> {
  if (await sendRequestAttempt(request, 500)) {
    return;
  }
  await sendRequestAttempt(request, 1500);
}

// v11: dedicated request/response client for the outbox RPCs. One socket per request,
// the answer is buffered up to the first newline, parsed and matched by id. Unlike
// sendRequestAttempt it never resolves on an arbitrary chunk of data, and it is the
// only client used by the pump, ack and nack paths.
type HerdrRpcResponse<T = any> =
  | { ok: true; result: T }
  | { ok: false; error: { code: string; message: string } | undefined };

function callHerdrRpc<T = any>(
  method: string,
  params: unknown,
  timeoutMs: number,
  tracked?: Set<net.Socket>,
): Promise<HerdrRpcResponse<T>> {
  if (!enabled()) {
    return Promise.resolve({ ok: false, error: undefined });
  }

  return new Promise((resolve) => {
    const requestId = randomUUID();
    let done = false;
    let buffer = "";
    let socket: net.Socket;
    try {
      socket = net.createConnection(socketEndpoint!);
    } catch {
      resolve({ ok: false, error: undefined });
      return;
    }
    tracked?.add(socket);
    const finish = (response: HerdrRpcResponse<T>) => {
      if (done) return;
      done = true;
      tracked?.delete(socket);
      socket.destroy();
      resolve(response);
    };

    socket.setEncoding("utf8");
    socket.setTimeout(timeoutMs, () => finish({ ok: false, error: undefined }));
    socket.on("connect", () =>
      socket.write(`${JSON.stringify({ id: requestId, method, params })}\n`),
    );
    socket.on("data", (chunk: string) => {
      if (done) return;
      buffer += chunk;
      const newline = buffer.indexOf("\n");
      if (newline === -1) {
        return;
      }
      const line = buffer.slice(0, newline);
      buffer = buffer.slice(newline + 1);
      let response: any;
      try {
        response = JSON.parse(line);
      } catch {
        finish({ ok: false, error: undefined });
        return;
      }
      if (!response || typeof response !== "object" || response.id !== requestId) {
        return;
      }
      if (response.error) {
        finish({
          ok: false,
          error: {
            code: String(response.error?.code ?? ""),
            message: String(response.error?.message ?? ""),
          },
        });
        return;
      }
      if (Object.prototype.hasOwnProperty.call(response, "result")) {
        finish({ ok: true, result: response.result });
        return;
      }
      finish({ ok: false, error: undefined });
    });
    socket.on("timeout", () => finish({ ok: false, error: undefined }));
    socket.on("error", () => finish({ ok: false, error: undefined }));
    socket.on("end", () => finish({ ok: false, error: undefined }));
    socket.on("close", () => finish({ ok: false, error: undefined }));
  });
}

function sleepUnref(ms: number): Promise<void> {
  return new Promise((resolve) => {
    const timer = setTimeout(resolve, ms);
    timer.unref?.();
  });
}

type SessionRef = { sessionId?: string; sessionFile?: string };

function readSessionRef(ctx: any): SessionRef {
  let sessionId: string | undefined;
  let sessionFile: string | undefined;
  try {
    const id = ctx?.sessionManager?.getSessionId?.();
    sessionId = typeof id === "string" && id.length > 0 ? id : undefined;
  } catch {
    sessionId = undefined;
  }
  try {
    const file = ctx?.sessionManager?.getSessionFile?.();
    sessionFile = typeof file === "string" && file.length > 0 ? file : undefined;
  } catch {
    sessionFile = undefined;
  }
  return { sessionId, sessionFile };
}

// Active model branch only (ctx.sessionManager.getBranch()); rows of other branches
// live in the same append-only JSONL and are covered by the on-disk search.
function findPromptInBranch(
  ctx: any,
  deliveryId: string,
  bodyHash?: string,
): { id: string; body_hash?: string } | undefined {
  try {
    const branch = ctx?.sessionManager?.getBranch?.();
    if (!Array.isArray(branch)) {
      return undefined;
    }
    const found = branch.find(
      (entry: any) =>
        entry?.type === "custom_message" &&
        entry.customType === PROMPT_CUSTOM_TYPE &&
        entry?.details?.delivery_id === deliveryId &&
        (!bodyHash || !entry.details?.body_hash || entry.details.body_hash === bodyHash),
    );
    if (!found || typeof found.id !== "string") {
      return undefined;
    }
    return { id: found.id, body_hash: found.details?.body_hash };
  } catch {
    return undefined;
  }
}

function parseSessionHeader(line: string): string | undefined {
  try {
    const header = JSON.parse(line);
    return header?.type === "session" && typeof header.id === "string" && header.id
      ? header.id
      : undefined;
  } catch {
    return undefined;
  }
}

// Search a session JSONL for a herdr.agent.prompt row. Only lines containing the
// delivery id substring are parsed; the session id comes from the "session" header.
function findPromptInJsonl(
  text: string,
  deliveryId: string,
  bodyHash?: string,
  entryId?: string,
): { entryId: string; sessionId?: string } | undefined {
  const lines = text.split("\n");
  let sessionId: string | undefined;
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index];
    if (!line) {
      continue;
    }
    if (index === 0) {
      sessionId = parseSessionHeader(line);
      if (sessionId) {
        continue;
      }
    }
    if (!line.includes(deliveryId)) {
      continue;
    }
    let record: any;
    try {
      record = JSON.parse(line);
    } catch {
      continue;
    }
    if (record?.type !== "custom_message" || record?.details?.delivery_id !== deliveryId) {
      continue;
    }
    if (entryId && record.id !== entryId) {
      continue;
    }
    if (bodyHash && record.details?.body_hash && record.details.body_hash !== bodyHash) {
      continue;
    }
    if (typeof record.id !== "string" || record.id.length === 0) {
      continue;
    }
    return { entryId: record.id, sessionId };
  }
  return undefined;
}

type AgentState = "working" | "blocked" | "idle";

type QueuedState = {
  state: AgentState;
  message?: string;
  seq: number;
};

let reportSeq = Date.now() * 1000;
let currentAgentSessionId: string | undefined;
let currentAgentSessionPath: string | undefined;

function nextReportSeq(): number {
  reportSeq += 1;
  return reportSeq;
}

function updateSessionRef(ctx: any): void {
  try {
    const file = ctx?.sessionManager?.getSessionFile?.();
    currentAgentSessionPath =
      typeof file === "string" &&
      (path.posix.isAbsolute(file) || path.win32.isAbsolute(file))
        ? file
        : undefined;
  } catch {
    currentAgentSessionPath = undefined;
  }

  try {
    const id = ctx?.sessionManager?.getSessionId?.();
    currentAgentSessionId = typeof id === "string" && id.length > 0 ? id : undefined;
  } catch {
    currentAgentSessionId = undefined;
  }
}

function withSessionRef(params: Record<string, unknown>): Record<string, unknown> {
  if (currentAgentSessionPath) {
    return { ...params, agent_session_path: currentAgentSessionPath };
  }
  if (currentAgentSessionId) {
    return { ...params, agent_session_id: currentAgentSessionId };
  }
  return params;
}

function currentSessionRef(): Record<string, unknown> | undefined {
  if (currentAgentSessionPath) {
    return { agent_session_path: currentAgentSessionPath };
  }
  if (currentAgentSessionId) {
    return { agent_session_id: currentAgentSessionId };
  }
  return undefined;
}

function reportSession(sessionStartSource?: string): Promise<void> {
  const sessionRef = currentSessionRef();
  if (!sessionRef) {
    return Promise.resolve();
  }

  return sendRequest({
    id: `${source}:session:${Date.now()}:${Math.random().toString(36).slice(2)}`,
    method: "pane.report_agent_session",
    params: {
      pane_id: paneId,
      source,
      agent: "pi",
      seq: nextReportSeq(),
      session_start_source: sessionStartSource,
      ...sessionRef,
    },
  });
}

function sendState(state: AgentState, message?: string, seq = nextReportSeq()): Promise<void> {
  return sendRequest({
    id: `${source}:${Date.now()}:${Math.random().toString(36).slice(2)}`,
    method: "pane.report_agent",
    params: withSessionRef({
      pane_id: paneId,
      source,
      agent: "pi",
      state,
      message,
      seq,
    }),
  });
}

let sendInFlight = false;
let queuedState: QueuedState | undefined;

function queueState(state: AgentState, message?: string): void {
  queuedState = { state, message, seq: nextReportSeq() };
  if (!sendInFlight) {
    void drainStateQueue();
  }
}

async function drainStateQueue(): Promise<void> {
  if (sendInFlight) {
    return;
  }

  sendInFlight = true;
  try {
    while (queuedState) {
      const next = queuedState;
      queuedState = undefined;
      await sendState(next.state, next.message, next.seq);
    }
  } finally {
    sendInFlight = false;
    if (queuedState) {
      void drainStateQueue();
    }
  }
}

export default function (pi) {
  if (!enabled()) {
    return;
  }

  let agentActive = false;
  let blockedCount = 0;
  let blockedMessage: string | undefined;
  let lastState: AgentState | undefined;
  let lastMessage: string | undefined;
  let rootSession = false;

  // v11 pump state, scoped to this extension instance and rebuilt for every session
  // generation (session_start .. session_shutdown). Nothing here is shared.
  const pumpSockets = new Set<net.Socket>();
  const sentTracking = new Map<
    string,
    { sentAt: number; sessionId: string; bodyHash: string; leaseGeneration?: number }
  >();
  const inMemoryUnpersisted = new Map<
    string,
    {
      entry_id: string;
      body_hash: string;
      session_id: string;
      session_file?: string;
      lease_generation?: number;
    }
  >();
  const pendingPersistedAcks = new Map<string, Record<string, unknown>>();
  const knownSessionFiles = new Set<string>();
  let pumpSessionActive = false;
  let sessionEpoch = 0;
  let stopped = true;
  let pumpDisposed = true;
  let quitReceived = false;
  let outboxSupported: boolean | undefined;
  let probing = false;
  let sessionCtx: any;
  let consumerId: string | undefined;
  let currentSessionId: string | undefined;
  let currentSessionFile: string | undefined;
  let generationPreviousSessionFile: string | undefined;
  let consumerRegistered = false;
  let registeredWithoutSessionFile = false;
  let registeredConsumerOk = false;
  let registering = false;
  let lastSeenVersion = 0;
  let pumping = false;
  let pumpAgain = false;
  let persistCheckScheduled = false;
  let persistCheckRunning = false;
  let persistCheckAgain = false;
  let persistCheckWanted = false;
  let protectionReadyEpoch = -1;
  let resolveProtectionReady: (() => void) | undefined;
  let protectionGraceTimer: ReturnType<typeof setTimeout> | undefined;
  let protectionGraceDone = false;
  let watchdogTimer: ReturnType<typeof setInterval> | undefined;
  let waitLoopRunning = false;
  let waitLoopGen = -1;

  function desiredState() {
    if (blockedCount > 0) {
      return { state: "blocked" as const, message: blockedMessage };
    }
    if (agentActive) {
      return { state: "working" as const, message: undefined };
    }
    return { state: "idle" as const, message: undefined };
  }

  function publishState(force = false) {
    const next = desiredState();
    if (!force && next.state === lastState && next.message === lastMessage) {
      return;
    }
    lastState = next.state;
    lastMessage = next.message;
    queueState(next.state, next.message);
  }

  pi.events.on("herdr:blocked", (data) => {
    if (!rootSession) {
      return;
    }
    if (!data?.active) {
      blockedCount = Math.max(0, blockedCount - 1);
      if (blockedCount === 0) {
        blockedMessage = undefined;
      }
      publishState();
      return;
    }

    blockedCount += 1;
    blockedMessage = data.label;
    publishState();
  });

  // Accelerator only (subscribed exactly once per extension instance): the server
  // gate holds the outbox regardless, this just lets the first pump pass start early
  // once the ask-user package finished its session_start reconcile.
  pi.events.on("herdr:ask_user_protection_ready", () => {
    protectionReadyEpoch = sessionEpoch;
    resolveProtectionReady?.();
  });

  // --- v11 pump: generation and helpers --------------------------------------

  function bumpVersion(version: unknown) {
    if (typeof version === "number" && Number.isFinite(version)) {
      lastSeenVersion = Math.max(lastSeenVersion, version);
    }
  }

  function generationLive(gen: number): boolean {
    return gen === sessionEpoch && !stopped && !pumpDisposed;
  }

  function notePumpContext(ctx: any) {
    if (!pumpSessionActive || stopped || pumpDisposed) {
      return;
    }
    sessionCtx = ctx;
    const ref = readSessionRef(ctx);
    if (ref.sessionId) {
      currentSessionId = ref.sessionId;
    }
    if (ref.sessionFile) {
      currentSessionFile = ref.sessionFile;
    }
  }

  // ctx.isIdle()/hasPendingMessages() throw once Pi invalidated this runner ctx.
  function safeIsIdle(): boolean {
    try {
      return !!sessionCtx && sessionCtx.isIdle() && !sessionCtx.hasPendingMessages();
    } catch {
      return false;
    }
  }

  function safeSessionFile(): string | undefined {
    try {
      const file = sessionCtx?.sessionManager?.getSessionFile?.();
      return typeof file === "string" && file.length > 0 ? file : undefined;
    } catch {
      return undefined;
    }
  }

  function clearWatchdog() {
    if (watchdogTimer) {
      clearInterval(watchdogTimer);
      watchdogTimer = undefined;
    }
  }

  function stopProtectionGrace() {
    if (protectionGraceTimer) {
      clearTimeout(protectionGraceTimer);
      protectionGraceTimer = undefined;
    }
    const resolve = resolveProtectionReady;
    resolveProtectionReady = undefined;
    resolve?.();
  }

  // Every session_shutdown reason: this generation never sends or acknowledges again.
  function stopPump(reason: string | undefined) {
    stopped = true;
    pumpDisposed = true;
    quitReceived = reason === "quit";
    clearWatchdog();
    stopProtectionGrace();
    for (const socket of pumpSockets) {
      socket.destroy();
    }
    pumpSockets.clear();
    sessionEpoch += 1;
    sentTracking.clear();
    inMemoryUnpersisted.clear();
    pendingPersistedAcks.clear();
    knownSessionFiles.clear();
    consumerRegistered = false;
    registeredWithoutSessionFile = false;
    registeredConsumerOk = false;
    registering = false;
    probing = false;
    pumpAgain = false;
    persistCheckAgain = false;
    persistCheckWanted = false;
  }

  function schedulePump() {
    if (!pumpSessionActive || stopped || pumpDisposed) {
      return;
    }
    queueMicrotask(() => {
      if (!pumpSessionActive || stopped || pumpDisposed) {
        return;
      }
      if (pumping) {
        pumpAgain = true;
        return;
      }
      void runPumpPass().catch(() => {});
    });
  }

  function waitForProtectionReady(gen: number): Promise<void> {
    if (protectionReadyEpoch === gen) {
      return Promise.resolve();
    }
    return new Promise<void>((resolve) => {
      const done = () => {
        protectionGraceTimer = undefined;
        resolveProtectionReady = undefined;
        resolve();
      };
      resolveProtectionReady = done;
      protectionGraceTimer = setTimeout(done, PROTECTION_GRACE_MS);
      protectionGraceTimer.unref?.();
    });
  }

  function rememberSessionFiles(...lists: Array<Array<string> | undefined>) {
    for (const list of lists) {
      if (!Array.isArray(list)) continue;
      for (const file of list) {
        if (typeof file === "string" && file.length > 0) {
          knownSessionFiles.add(file);
        }
      }
    }
  }

  function registerParams() {
    const params: Record<string, unknown> = {
      pane_id: paneId,
      consumer_id: consumerId,
      pid: process.pid,
      session_id: currentSessionId,
    };
    if (currentSessionFile) {
      params.session_file = currentSessionFile;
    }
    if (generationPreviousSessionFile) {
      params.previous_session_file = generationPreviousSessionFile;
    }
    return params;
  }

  // Same consumer_id/session_id on re-registration (a session_file that appeared
  // later) never resets in_memory rows on the server; a new consumer_id does.
  async function registerConsumer(gen: number) {
    if (!generationLive(gen) || outboxSupported !== true || !consumerId || !currentSessionId) {
      return;
    }
    if (registering) {
      return;
    }
    registering = true;
    try {
      if (currentSessionFile) {
        knownSessionFiles.add(currentSessionFile);
      }
      const response = await callHerdrRpc(
        "agent.prompt_consumer_register",
        registerParams(),
        2000,
        pumpSockets,
      );
      if (!generationLive(gen)) {
        return;
      }
      if (response.ok) {
        bumpVersion(response.result?.state_version);
        consumerRegistered = true;
        registeredConsumerOk = true;
        registeredWithoutSessionFile = !currentSessionFile;
        generationPreviousSessionFile = undefined;
        schedulePump();
        return;
      }
      // Server rejections and network errors are retried by the watchdog tick.
      consumerRegistered = false;
      registeredConsumerOk = false;
    } finally {
      registering = false;
    }
  }

  async function ensureOutboxSupportAndRegister(gen: number) {
    if (!generationLive(gen)) {
      return;
    }
    if (outboxSupported === undefined) {
      if (probing) {
        return;
      }
      probing = true;
      let probe: HerdrRpcResponse;
      try {
        probe = await callHerdrRpc("agent.prompt_status", { pane_id: paneId }, 2000, pumpSockets);
      } finally {
        probing = false;
      }
      if (!generationLive(gen)) {
        return;
      }
      if (!probe.ok) {
        if (probe.error?.code === "invalid_request") {
          // Old Herdr without the outbox: no pump, exactly the v10 behaviour.
          outboxSupported = false;
          clearWatchdog();
        }
        return;
      }
      outboxSupported = probe.result?.supported === true;
      if (outboxSupported !== true) {
        clearWatchdog();
        return;
      }
      startWaitLoop(gen);
    }
    if (outboxSupported !== true) {
      return;
    }
    await registerConsumer(gen);
    if (!generationLive(gen)) {
      return;
    }
    schedulePump();
  }

  async function reRegisterAfterStale(gen: number) {
    if (!generationLive(gen)) {
      return;
    }
    registeredConsumerOk = false;
    consumerRegistered = false;
    consumerId = randomUUID();
    await registerConsumer(gen);
    if (!generationLive(gen)) {
      return;
    }
    schedulePump();
  }

  // Versioned long-poll: every return (including a 30 s timeout) plans a pump pass.
  async function waitLoop(gen: number): Promise<void> {
    if (waitLoopRunning && waitLoopGen === gen) {
      return;
    }
    waitLoopRunning = true;
    waitLoopGen = gen;
    let retryDelay = 1000;
    try {
      while (!quitReceived && generationLive(gen) && outboxSupported === true) {
        const response = await callHerdrRpc(
          "agent.prompt_wait",
          {
            pane_id: paneId,
            after_version: lastSeenVersion,
            timeout_ms: PROMPT_WAIT_TIMEOUT_MS,
          },
          PROMPT_WAIT_RPC_TIMEOUT_MS,
          pumpSockets,
        );
        if (!generationLive(gen)) {
          break;
        }
        if (!response.ok) {
          if (response.error?.code === "invalid_request") {
            outboxSupported = false;
            clearWatchdog();
            break;
          }
          retryDelay = Math.min(retryDelay, 30_000);
          await sleepUnref(retryDelay);
          retryDelay = Math.min(retryDelay * 2, 30_000);
          if (!generationLive(gen)) {
            break;
          }
          if (!registeredConsumerOk) {
            await registerConsumer(gen);
            if (!generationLive(gen)) {
              break;
            }
          }
          continue;
        }
        retryDelay = 1000;
        bumpVersion(response.result?.state_version);
        schedulePump();
      }
    } finally {
      if (waitLoopGen === gen) {
        waitLoopRunning = false;
      }
    }
  }

  function startWaitLoop(gen: number) {
    if (!generationLive(gen) || outboxSupported !== true) {
      return;
    }
    void waitLoop(gen).catch(() => {});
  }

  function watchdogTick() {
    if (!pumpSessionActive || stopped || pumpDisposed) {
      return;
    }
    if (outboxSupported === false) {
      return;
    }
    const gen = sessionEpoch;
    if (outboxSupported === undefined) {
      void ensureOutboxSupportAndRegister(gen).catch(() => {});
      return;
    }
    if (!sessionCtx) {
      return;
    }
    const ref = readSessionRef(sessionCtx);
    if (ref.sessionId && currentSessionId && ref.sessionId !== currentSessionId) {
      // The session changed without a session_start event: rebuild the generation.
      beginPumpGeneration(undefined, sessionCtx);
      return;
    }
    if (!consumerRegistered || (registeredWithoutSessionFile && ref.sessionFile)) {
      // Re-registration with the same consumer_id/session_id once the session file
      // is known never resets in_memory rows on the server.
      currentSessionFile = ref.sessionFile || currentSessionFile;
      void registerConsumer(gen).catch(() => {});
    }
    schedulePersistAndOrphanCheck();
    schedulePump();
  }

  function beginPumpGeneration(event: any, ctx: any) {
    stopPump(undefined);
    pumpSessionActive = true;
    sessionCtx = ctx;
    const ref = readSessionRef(ctx);
    currentSessionId = ref.sessionId;
    currentSessionFile = ref.sessionFile;
    generationPreviousSessionFile =
      typeof event?.previousSessionFile === "string" && event.previousSessionFile
        ? event.previousSessionFile
        : undefined;
    consumerId = randomUUID();
    sessionEpoch += 1;
    stopped = false;
    pumpDisposed = false;
    quitReceived = false;
    lastSeenVersion = 0;
    protectionGraceDone = false;
    pumping = false;
    persistCheckRunning = false;
    persistCheckScheduled = false;
    if (outboxSupported === false) {
      return;
    }
    if (!watchdogTimer) {
      watchdogTimer = setInterval(watchdogTick, WATCHDOG_INTERVAL_MS);
      watchdogTimer.unref?.();
    }
    const gen = sessionEpoch;
    void ensureOutboxSupportAndRegister(gen).catch(() => {});
  }

  // --- v11 pump: D4 dedup and delivery ----------------------------------------

  function nackParams(deliveryId: string, reason: string) {
    return {
      pane_id: paneId,
      delivery_id: deliveryId,
      consumer_id: consumerId,
      reason,
      release_reservation: true,
    };
  }

  function fireNack(deliveryId: string, reason: string, gen: number) {
    void callHerdrRpc("agent.prompt_nack", nackParams(deliveryId, reason), 5000, pumpSockets).then(
      (response) => {
        if (!generationLive(gen)) return;
        bumpVersion(response.ok ? response.result?.state_version : undefined);
      },
    );
  }

  function persistedAckParams(
    hit: { entryId: string; sessionId?: string },
    file: string,
    deliveryId: string,
    bodyHash: string,
    leaseGeneration?: number,
  ) {
    const params: Record<string, unknown> = {
      pane_id: paneId,
      delivery_id: deliveryId,
      body_hash: bodyHash,
      persisted: true,
      session_id: hit.sessionId || currentSessionId,
      session_file: file,
      entry_id: hit.entryId,
      consumer_id: consumerId,
    };
    if (typeof leaseGeneration === "number") {
      params.lease_generation = leaseGeneration;
    }
    return params;
  }

  function inMemoryAckParams(deliveryId: string, bodyHash: string, entryId: string, leaseGeneration?: number) {
    const params: Record<string, unknown> = {
      pane_id: paneId,
      delivery_id: deliveryId,
      body_hash: bodyHash,
      persisted: false,
      session_id: currentSessionId,
      entry_id: entryId,
      consumer_id: consumerId,
    };
    if (currentSessionFile) {
      params.session_file = currentSessionFile;
    }
    if (typeof leaseGeneration === "number") {
      params.lease_generation = leaseGeneration;
    }
    return params;
  }

  function sendAck(params: Record<string, unknown>) {
    return callHerdrRpc("agent.prompt_ack", params, 5000, pumpSockets);
  }

  async function handleAckResponse(
    gen: number,
    deliveryId: string,
    params: Record<string, unknown>,
    response: HerdrRpcResponse,
  ) {
    if (!generationLive(gen)) {
      return;
    }
    if (response.ok) {
      pendingPersistedAcks.delete(deliveryId);
      bumpVersion(response.result?.state_version);
      return;
    }
    if (!response.error) {
      // Lost answer: a persisted ack is retried from pendingPersistedAcks; an
      // in_memory ack is repeated by the next D4 pass after the lease expires.
      if (params.persisted === true) {
        pendingPersistedAcks.set(deliveryId, params);
      }
      return;
    }
    if (response.error.code === "consumer_stale") {
      registeredConsumerOk = false;
      void reRegisterAfterStale(gen).catch(() => {});
    }
  }

  async function readSessionFile(file: string, gen: number): Promise<string | null> {
    let text: string | null = null;
    try {
      text = await fs.promises.readFile(file, "utf8");
    } catch {
      text = null;
    }
    return generationLive(gen) ? text : null;
  }

  async function syncFileBestEffort(file: string) {
    let handle: any = null;
    try {
      handle = await fs.promises.open(file, "r+");
    } catch {
      handle = null;
    }
    if (!handle) {
      return;
    }
    try {
      await handle.sync();
    } catch {}
    try {
      await handle.close();
    } catch {}
  }

  // D4 step 1: the on-disk JSONL rows of every known session file.
  async function findOnDisk(gen: number, deliveryId: string, bodyHash?: string) {
    const files: string[] = [];
    for (const file of [...knownSessionFiles, safeSessionFile()]) {
      if (file && !files.includes(file)) {
        files.push(file);
      }
    }
    for (const file of files) {
      const text = await readSessionFile(file, gen);
      if (!generationLive(gen)) {
        return null;
      }
      if (text === null) {
        continue;
      }
      const hit = findPromptInJsonl(text, deliveryId, bodyHash);
      if (hit) {
        return { file, entryId: hit.entryId, sessionId: hit.sessionId };
      }
    }
    return null;
  }

  // Branch A: the row is on disk, acknowledge it, never send again.
  async function ackPersistedFromDisk(gen: number, item: any, hit: any) {
    sentTracking.delete(item.delivery_id);
    inMemoryUnpersisted.delete(item.delivery_id);
    const params = persistedAckParams(
      hit,
      hit.file,
      item.delivery_id,
      item.body_hash,
      item.lease_generation,
    );
    await handleAckResponse(gen, item.delivery_id, params, await sendAck(params));
  }

  // Branch B: the row is in the active branch memory only, mark it in_memory.
  async function ackInMemory(
    gen: number,
    deliveryId: string,
    bodyHash: string,
    entryId: string,
    leaseGeneration?: number,
  ) {
    inMemoryUnpersisted.set(deliveryId, {
      entry_id: entryId,
      body_hash: bodyHash,
      session_id: currentSessionId,
      session_file: currentSessionFile,
      lease_generation: leaseGeneration,
    });
    sentTracking.delete(deliveryId);
    const params = inMemoryAckParams(deliveryId, bodyHash, entryId, leaseGeneration);
    await handleAckResponse(gen, deliveryId, params, await sendAck(params));
  }

  async function deliverItem(gen: number, item: any): Promise<void> {
    rememberSessionFiles(item.previous_session_files, item.known_session_files);

    // (1) Disk: all known session files, including other branches of the same JSONL.
    const onDisk = await findOnDisk(gen, item.delivery_id, item.body_hash);
    if (!generationLive(gen)) return;
    if (onDisk) {
      await ackPersistedFromDisk(gen, item, onDisk);
      if (!generationLive(gen)) return;
      pumpAgain = true;
      return;
    }

    // (2) Active model branch.
    const inBranch = findPromptInBranch(sessionCtx, item.delivery_id, item.body_hash);
    if (inBranch) {
      await ackInMemory(gen, item.delivery_id, item.body_hash, inBranch.id, item.lease_generation);
      if (!generationLive(gen)) return;
      pumpAgain = true;
      return;
    }

    // (3) Already sent in this session and not observed yet: the orphan watchdog owns it.
    if (sentTracking.has(item.delivery_id)) {
      return;
    }

    // (4) Final synchronous block: no await between the re-checks and sendMessage.
    let nackBusy = false;
    let againHit: { id: string; body_hash?: string } | undefined;
    try {
      if (!generationLive(gen)) return;
      againHit = findPromptInBranch(sessionCtx, item.delivery_id, item.body_hash);
      if (!againHit) {
        const idleNow = sessionCtx.isIdle();
        const hasPending = sessionCtx.hasPendingMessages();
        if (!idleNow || hasPending) {
          nackBusy = true;
        } else {
          // Tracked before the call: sendMessage returns void and swallows async
          // failures, so the orphan watchdog is the safety net for this entry.
          sentTracking.set(item.delivery_id, {
            sentAt: Date.now(),
            sessionId: String(currentSessionId),
            bodyHash: item.body_hash,
            leaseGeneration: item.lease_generation,
          });
          try {
            pi.sendMessage(
              {
                customType: PROMPT_CUSTOM_TYPE,
                content: item.text,
                display: true,
                details: {
                  delivery_id: item.delivery_id,
                  body_hash: item.body_hash,
                  format: PROMPT_DETAILS_FORMAT,
                },
              },
              { triggerTurn: true },
            );
          } catch {
            // Stays in sentTracking; the orphan watchdog resolves it after the grace.
          }
          return;
        }
      }
    } catch {
      return;
    }
    if (nackBusy) {
      fireNack(item.delivery_id, "busy", gen);
      return;
    }
    if (againHit) {
      await ackInMemory(gen, item.delivery_id, item.body_hash, againHit.id, item.lease_generation);
      if (!generationLive(gen)) return;
      pumpAgain = true;
    }
  }

  async function runPumpPass(): Promise<void> {
    if (pumping) {
      pumpAgain = true;
      return;
    }
    if (!pumpSessionActive || stopped || pumpDisposed || outboxSupported !== true) {
      return;
    }
    if (!registeredConsumerOk) {
      return;
    }
    if (!safeIsIdle()) {
      return;
    }
    const gen = sessionEpoch;
    pumping = true;
    try {
      if (!protectionGraceDone) {
        await waitForProtectionReady(gen);
        if (!generationLive(gen)) return;
        protectionGraceDone = true;
        if (!safeIsIdle()) return;
      }
      const response = await callHerdrRpc(
        "agent.prompt_next",
        { pane_id: paneId, consumer_id: consumerId, session_id: currentSessionId },
        5000,
        pumpSockets,
      );
      if (!generationLive(gen)) return;
      if (!response.ok) {
        if (response.error?.code === "consumer_stale") {
          await reRegisterAfterStale(gen);
        }
        return;
      }
      bumpVersion(response.result?.state_version);
      const item = response.result?.item;
      if (!item || typeof item.delivery_id !== "string" || typeof item.text !== "string") {
        if (response.result?.reason === "consumer_stale") {
          await reRegisterAfterStale(gen);
        }
        return;
      }
      await deliverItem(gen, item);
    } finally {
      if (gen === sessionEpoch) {
        pumping = false;
        if (pumpAgain && !stopped && !pumpDisposed) {
          pumpAgain = false;
          schedulePump();
        } else {
          pumpAgain = false;
        }
      }
    }
  }

  // --- v11 pump: persisted-ack worker and orphan watchdog ----------------------

  function schedulePersistAndOrphanCheck() {
    if (!pumpSessionActive || stopped || pumpDisposed) {
      return;
    }
    if (persistCheckScheduled) {
      return;
    }
    persistCheckScheduled = true;
    setImmediate(() => {
      persistCheckScheduled = false;
      if (!pumpSessionActive || stopped || pumpDisposed) {
        return;
      }
      void runPersistAndOrphanCheck().catch(() => {});
    });
  }

  // Synchronous revision of sentTracking against the active branch: rows that
  // appeared in memory move to in_memory (branch B) before P1 reads the disk.
  function reviseSentTrackingSync(gen: number) {
    if (sentTracking.size === 0) {
      return;
    }
    for (const [deliveryId, record] of [...sentTracking]) {
      const found = findPromptInBranch(sessionCtx, deliveryId, record.bodyHash);
      if (!found) {
        continue;
      }
      sentTracking.delete(deliveryId);
      void ackInMemory(gen, deliveryId, record.bodyHash, found.id, record.leaseGeneration).catch(
        () => {},
      );
    }
  }

  async function retryPendingPersistedAcks(gen: number) {
    for (const [deliveryId, params] of [...pendingPersistedAcks]) {
      if (!generationLive(gen)) return;
      const response = await sendAck(params);
      if (!generationLive(gen)) return;
      if (response.ok) {
        pendingPersistedAcks.delete(deliveryId);
        bumpVersion(response.result?.state_version);
      } else if (response.error) {
        if (response.error.code === "consumer_stale") {
          registeredConsumerOk = false;
          void reRegisterAfterStale(gen).catch(() => {});
        }
        pendingPersistedAcks.delete(deliveryId);
      }
    }
  }

  // P1: in_memory rows, independently of isIdle (Pi appends JSONL after a turn).
  async function persistUnpersistedEntries(gen: number) {
    if (inMemoryUnpersisted.size === 0) {
      return;
    }
    const currentFile = safeSessionFile();
    for (const [deliveryId, record] of [...inMemoryUnpersisted]) {
      if (!generationLive(gen)) return;
      const file = record.session_file || currentFile;
      if (!file) {
        continue;
      }
      const text = await readSessionFile(file, gen);
      if (!generationLive(gen) || text === null) {
        continue;
      }
      const hit = findPromptInJsonl(text, deliveryId, record.body_hash, record.entry_id);
      if (!hit) {
        continue;
      }
      inMemoryUnpersisted.delete(deliveryId);
      await syncFileBestEffort(file);
      if (!generationLive(gen)) return;
      const params = persistedAckParams(
        hit,
        file,
        deliveryId,
        record.body_hash,
        record.lease_generation,
      );
      await handleAckResponse(gen, deliveryId, params, await sendAck(params));
    }
  }

  // P2: rows sent via sendMessage that nobody has observed yet.
  async function orphanCheck(gen: number) {
    if (sentTracking.size === 0) {
      return;
    }
    for (const [deliveryId, record] of [...sentTracking]) {
      if (!generationLive(gen)) return;
      if (Date.now() - record.sentAt < SENT_DISK_CHECK_MIN_AGE_MS) {
        continue;
      }
      if (findPromptInBranch(sessionCtx, deliveryId, record.bodyHash)) {
        reviseSentTrackingSync(gen);
        continue;
      }
      const file = safeSessionFile();
      if (file) {
        const text = await readSessionFile(file, gen);
        if (!generationLive(gen)) return;
        if (text !== null) {
          const hit = findPromptInJsonl(text, deliveryId, record.bodyHash);
          if (hit) {
            sentTracking.delete(deliveryId);
            await syncFileBestEffort(file);
            if (!generationLive(gen)) return;
            const params = persistedAckParams(
              hit,
              file,
              deliveryId,
              record.bodyHash,
              record.leaseGeneration,
            );
            await handleAckResponse(gen, deliveryId, params, await sendAck(params));
            continue;
          }
        }
      }
      if (Date.now() - record.sentAt < ORPHAN_GRACE_MS) {
        continue;
      }
      // Last synchronous step: no await between the idle check and the nack.
      try {
        if (!generationLive(gen)) return;
        if (sessionCtx.isIdle() !== true || sessionCtx.hasPendingMessages()) {
          continue;
        }
        sentTracking.delete(deliveryId);
      } catch {
        continue;
      }
      fireNack(deliveryId, "send_unobserved", gen);
    }
  }

  async function runPersistAndOrphanCheck(): Promise<void> {
    if (persistCheckRunning) {
      persistCheckAgain = true;
      return;
    }
    if (!pumpSessionActive || stopped || pumpDisposed || outboxSupported !== true) {
      return;
    }
    const gen = sessionEpoch;
    persistCheckRunning = true;
    persistCheckWanted = false;
    try {
      reviseSentTrackingSync(gen);
      await retryPendingPersistedAcks(gen);
      if (!generationLive(gen)) return;
      await persistUnpersistedEntries(gen);
      if (!generationLive(gen)) return;
      await orphanCheck(gen);
    } finally {
      if (gen === sessionEpoch) {
        persistCheckRunning = false;
        if (persistCheckAgain && !stopped && !pumpDisposed) {
          persistCheckAgain = false;
          schedulePersistAndOrphanCheck();
        } else {
          persistCheckAgain = false;
        }
      }
    }
  }

  // --- events -------------------------------------------------------------------

  pi.on("session_start", async (event, ctx) => {
    // TUI only: RPC/JSON/print modes are headless (no PTY herdr can display),
    // and RPC still reports hasUI=true, so mode is the reliable gate.
    if (ctx?.mode !== "tui") {
      return;
    }
    rootSession = true;
    updateSessionRef(ctx);
    // Ask the ask-user package to restore any still-pending question before the
    // first state publication so a reload never loses the blocked state.
    pi.events.emit("herdr:blocked:restore", {
      workspace: process.env.HERDR_WORKSPACE_ID,
      cwd: ctx?.cwd,
    });
    // v11: synchronous local pump generation; the outbox probe, consumer
    // registration and pump passes run in the background and never delay Pi.
    beginPumpGeneration(event, ctx);
    await reportSession(event?.reason);
    // A reload can replace this extension mid-run without emitting another agent_start.
    agentActive = ctx?.isIdle?.() === false;
    publishState(true);
  });

  pi.on("session_shutdown", (event) => {
    stopPump(event?.reason);
    pumpSessionActive = false;
  });

  pi.on("agent_start", (_event, ctx) => {
    if (!rootSession) {
      return;
    }
    updateSessionRef(ctx);
    void reportSession();
    agentActive = true;
    publishState();
  });

  pi.on("agent_settled", (_event, ctx) => {
    notePumpContext(ctx);
    schedulePersistAndOrphanCheck();
    schedulePump();
    if (!rootSession || ctx?.isIdle?.() !== true) {
      return;
    }

    agentActive = false;
    publishState();
  });

  pi.on("agent_end", (_event, ctx) => {
    notePumpContext(ctx);
    schedulePersistAndOrphanCheck();
    schedulePump();
  });

  pi.on("turn_end", (_event, ctx) => {
    notePumpContext(ctx);
    schedulePersistAndOrphanCheck();
    schedulePump();
  });

  pi.on("session_compact", (_event, ctx) => {
    notePumpContext(ctx);
    schedulePersistAndOrphanCheck();
    schedulePump();
  });

  // /tree: same consumer_id and session_id, no re-registration with a new consumer.
  pi.on("session_tree", (_event, ctx) => {
    notePumpContext(ctx);
    schedulePersistAndOrphanCheck();
    schedulePump();
  });

  // Emitted before Pi appends the message to the session: no I/O here at all.
  pi.on("message_end", (_event, ctx) => {
    if (!pumpSessionActive || stopped || pumpDisposed) {
      return;
    }
    notePumpContext(ctx);
    persistCheckWanted = true;
    setImmediate(() => {
      if (!persistCheckWanted) {
        return;
      }
      schedulePersistAndOrphanCheck();
    });
  });
}
