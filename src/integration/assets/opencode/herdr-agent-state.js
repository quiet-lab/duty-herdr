// installed by herdr
// managed by herdr; reinstalling or updating the integration overwrites this file.
// add custom hooks/plugins beside this file instead of editing it.
// HERDR_INTEGRATION_ID=opencode
// HERDR_INTEGRATION_VERSION=14

import net from "node:net";
import { Effect, Stream } from "effect";

const SOURCE = "herdr:opencode";
const AGENT = "opencode";
let reportSeq = Date.now() * 1000;
let requestChain = Promise.resolve();
let reportedRootSessionID;

// Track child sessions so their events cannot replace the pane's root session.
// User prompts carry the root id to preserve its identity and cross-talk guard.
const childSessions = new Map();
const v2Sessions = new Map();
const reportedV2Sessions = new Set();
const CHILD_EVENT_STATES = new Map([
  ["permission.asked", "blocked"],
  ["question.asked", "blocked"],
  ["permission.replied", "working"],
  ["question.replied", "working"],
  ["question.rejected", "working"],
]);

function nextReportSeq() {
  reportSeq += 1;
  return reportSeq;
}

function sessionIDFromProperties(properties) {
  return typeof properties?.sessionID === "string" && properties.sessionID
    ? properties.sessionID
    : undefined;
}

const SESSION_STATE_BY_STATUS = new Map([
  ["idle", "idle"],
  ["active", "working"],
  ["busy", "working"],
  ["pending", "working"],
  ["retry", "working"],
  ["running", "working"],
  ["streaming", "working"],
  ["working", "working"],
]);

function stateFromSessionStatus(status) {
  const kind = typeof status === "string" ? status : status?.type;
  return typeof kind === "string"
    ? SESSION_STATE_BY_STATUS.get(kind.toLowerCase())
    : undefined;
}

function request(method, params) {
  const pending = requestChain.then(() => requestOnce(method, params));
  requestChain = pending.catch(() => {});
  return pending;
}

function requestOnce(method, params) {
  const paneId = process.env.HERDR_PANE_ID;
  const socketPath = process.env.HERDR_SOCKET_PATH;

  if (!paneId || !socketPath) {
    return Promise.resolve();
  }

  const socketEndpoint =
    process.platform === "win32" ? `\\\\.\\pipe\\${socketPath}` : socketPath;

  const requestId = `${SOURCE}:${Date.now()}:${Math.floor(Math.random() * 1_000_000)
    .toString()
    .padStart(6, "0")}`;
  const request = {
    id: requestId,
    method,
    params: {
      pane_id: paneId,
      source: SOURCE,
      agent: AGENT,
      seq: nextReportSeq(),
      ...params,
    },
  };

  return new Promise((resolve) => {
    const client = net.createConnection(socketEndpoint, () => {
      client.write(`${JSON.stringify(request)}\n`);
    });

    const finish = () => {
      client.destroy();
      resolve();
    };

    client.setTimeout(500, finish);
    client.on("data", finish);
    client.on("error", finish);
    client.on("end", finish);
    client.on("close", resolve);
  });
}

function reportSession(sessionID) {
  if (!sessionID) {
    return Promise.resolve();
  }
  return request("pane.report_agent_session", { agent_session_id: sessionID });
}

function reportV2Session(sessionID) {
  return request("pane.report_agent_session", {
    agent_session_id: sessionID,
    session_start_source: "startup",
  });
}

function reportState(state, sessionID) {
  const params = { state };
  if (sessionID) {
    reportedRootSessionID = sessionID;
    params.agent_session_id = sessionID;
  }
  return request("pane.report_agent", params);
}

function localLifecycleKind() {
  const args = process.argv.slice(2);
  const separator = args.indexOf("--");
  if (separator !== -1) args.splice(separator);
  if (args.some((arg) => arg === "--attach" || arg.startsWith("--attach="))) return;
  while (args[0] === "--print-logs" || args[0] === "--log-level" || args[0]?.startsWith("--log-level=")) {
    args.splice(0, args[0] === "--log-level" ? 2 : 1);
  }
  if (
    args[0] === "run" ||
    (args[0] === "mini" && args.includes("--standalone")) ||
    (args[0] === "serve" && args.includes("--stdio") && !args.includes("--service"))
  ) {
    return "v2";
  }
  if (!["serve", "web", "attach"].includes(args[0]) && args.includes("--mini")) return "v1";
}

function ownsLocalLifecycle() {
  // These local clients have no TUI plugin. Shared servers and the TUI worker
  // cannot identify their attached panes; their lifecycle belongs to each TUI.
  return localLifecycleKind() !== undefined;
}

export const HerdrAgentStatePlugin = async () => {
  if (
    !ownsLocalLifecycle() ||
    process.env.HERDR_ENV !== "1" ||
    !process.env.HERDR_SOCKET_PATH ||
    !process.env.HERDR_PANE_ID
  ) {
    return {};
  }

  return {
    "chat.message": async ({ sessionID }) => {
      if (sessionID && childSessions.has(sessionID)) {
        return;
      }
      await reportState("working", sessionID);
    },
    event: async ({ event }) => {
      const type = event?.type;
      const properties = event?.properties ?? {};
      const sessionID = sessionIDFromProperties(properties);

      const info = properties.info;
      if (info?.id && info.parentID) {
        childSessions.set(info.id, info.parentID);
      }
      if (sessionID && childSessions.has(sessionID)) {
        const state = CHILD_EVENT_STATES.get(type);
        if (state) {
          let rootSessionID = sessionID;
          while (childSessions.has(rootSessionID)) {
            rootSessionID = childSessions.get(rootSessionID);
          }
          await reportState(state, rootSessionID);
        }
        return;
      }

      switch (type) {
        case "session.created":
          // Creation is server-global, so an attached client may own it. The
          // TUI plugin separately reports the root selected in this pane.
          reportedRootSessionID = sessionID;
          break;
        case "session.updated":
          if (sessionID && sessionID !== reportedRootSessionID) {
            await reportSession(sessionID);
          }
          break;
        case "session.status": {
          const state = stateFromSessionStatus(properties.status);
          if (state) {
            await reportState(state, sessionID);
          } else {
            await reportSession(sessionID);
          }
          break;
        }
        case "tool.execute.before":
        case "tool.execute.after":
        case "permission.replied":
        case "question.replied":
        case "question.rejected":
        case "session.compacted":
          await reportState("working", sessionID);
          break;
        case "permission.asked":
        case "question.asked":
        case "session.error":
          await reportState("blocked", sessionID);
          break;
        case "session.idle":
          await reportState("idle", sessionID);
          break;
        case "session.deleted":
          break;
        default:
          break;
      }
    },
  };
};

const V2_EVENT_STATES = new Map([
  ["session.execution.started", "working"],
  ["session.execution.succeeded", "idle"],
  ["session.execution.interrupted", "idle"],
  ["session.execution.failed", "blocked"],
  ["session.shell.started", "working"],
  ["session.shell.ended", "idle"],
  ["permission.asked", "blocked"],
  ["permission.replied", "working"],
  ["form.created", "blocked"],
  ["form.replied", "working"],
  ["form.cancelled", "working"],
]);

function resolveV2Root(context, sessionID) {
  return Effect.gen(function* () {
    const seen = new Set();
    let current = sessionID;
    while (typeof current === "string" && current && !seen.has(current)) {
      seen.add(current);
      let parentID = v2Sessions.get(current);
      if (typeof parentID !== "string" || !parentID) {
        v2Sessions.delete(current);
        const session = yield* context.session.get({ sessionID: current }).pipe(
          Effect.catchCause(() => Effect.succeed(undefined)),
        );
        if (!session || session.id !== current) return;
        parentID = session.parentID;
        if (typeof parentID === "string" && parentID) {
          v2Sessions.set(current, parentID);
        } else {
          v2Sessions.delete(current);
          parentID = undefined;
        }
      }
      if (!parentID) return current;
      current = parentID;
    }
  });
}

function handleV2Event(context, event) {
  return Effect.gen(function* () {
    const data = event?.data;
    const sessionID = event?.type === "form.created"
      ? data?.form?.sessionID
      : data?.sessionID;
    if (event?.type === "session.created") {
      if (typeof sessionID === "string" && sessionID) {
        const parentID = data?.parentID;
        if (typeof parentID === "string" && parentID) {
          v2Sessions.set(sessionID, parentID);
        } else {
          v2Sessions.delete(sessionID);
        }
      }
      return;
    }
    if (event?.type === "session.deleted") {
      v2Sessions.delete(sessionID);
      return;
    }
    const state = V2_EVENT_STATES.get(event?.type);
    if (!state || typeof sessionID !== "string" || !sessionID) return;
    const rootSessionID = yield* resolveV2Root(context, sessionID);
    if (!rootSessionID) return;
    if (!reportedV2Sessions.has(sessionID)) {
      reportedV2Sessions.add(sessionID);
      yield* Effect.promise(() => reportV2Session(rootSessionID));
    }
    yield* Effect.promise(() => reportState(state, rootSessionID));
  });
}

function v2Effect(context) {
  if (
    localLifecycleKind() !== "v2" ||
    process.env.HERDR_ENV !== "1" ||
    !process.env.HERDR_SOCKET_PATH ||
    !process.env.HERDR_PANE_ID
  ) {
    return Effect.void;
  }
  return context.event.subscribe({
    types: ["session.created", "session.deleted", ...V2_EVENT_STATES.keys()],
  }).pipe(
    Stream.runForEach((event) => handleV2Event(context, event)),
    Effect.forkScoped({ startImmediately: true }),
  );
}

// V1 local run/Mini retain their server hooks. V1/V2 full TUIs own both
// selection and lifecycle, including when attached to a shared remote server.
export default {
  id: "herdr.opencode",
  server: HerdrAgentStatePlugin,
  setup() {},
  effect: v2Effect,
};
