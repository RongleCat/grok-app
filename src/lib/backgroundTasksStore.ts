/**
 * Open state and live fleet events for the background-tasks pane.
 * The pane sits on the right of the open chat. Open state is per session.
 * Subscribed from that pane. Not App or AppWorkbench state.
 */
import { useSyncExternalStore } from "react";
import { buildBackgroundFleet, type FleetWireEvent } from "./backgroundFleet";
import { pushLiveWorkflow, settleLiveWorkflows } from "./liveWorkflowRuns";

export type { FleetWireEvent } from "./backgroundFleet";

type Listener = () => void;

const EMPTY: FleetWireEvent[] = [];
const MAX_PENDING_EVENTS = 32;
const MAX_COMPLETED_TASKS = 128;
const MAX_SEEN_KEYS = 600;
const MAX_SESSIONS = 64;
// Off-screen transcript rows may get no terminal observation until reopened.
// Protect recent activity, without pinning abandoned transcript caches forever.
const ACTIVE_TRANSCRIPT_GRACE_MS = 30 * 60_000;
/** Pane id for a new chat that does not have a session id yet. */
export const FLEET_DRAFT_ID = "__draft__";

let focusId: string | null = null;
let revision = 0;
let chatSessionId: string | null = null;
let chatStreaming = false;
type SessionFleet = {
  open?: boolean;
  events: FleetWireEvent[];
  /** Cache only until the next event, used when choosing a cold victim. */
  liveWire?: boolean;
  seen: Set<string>;
  activeUntil: number;
};

const sessions = new Map<string, SessionFleet>();

/** Keep the session's events, dismissals and pane state together. Evict
 * completed, least-recently-used sessions before any running work. */
function touch(sid: string): SessionFleet {
  const session: SessionFleet = sessions.get(sid) ?? {
    events: [],
    seen: new Set<string>(),
    activeUntil: 0,
  };
  sessions.delete(sid);
  sessions.set(sid, session);
  pruneIdleSessions(sid);
  return session;
}

function pruneIdleSessions(keep?: string): void {
  if (sessions.size > MAX_SESSIONS) {
    for (const [id, candidate] of sessions) {
      if (id === keep || id === chatSessionId || id === FLEET_DRAFT_ID || candidate.activeUntil > Date.now()) continue;
      candidate.liveWire ??= candidate.events.length > 0 &&
        buildBackgroundFleet({ events: candidate.events }).rows.some((row) => row.running);
      if (candidate.liveWire) continue;
      sessions.delete(id);
      if (sessions.size <= MAX_SESSIONS) break;
    }
  }
}

/** Fold bursts into one bounded snapshot using the same shell projection
 * as the drawer. Never discard a live task because newer history arrived. */
function compactEvents(events: FleetWireEvent[], parentClosed = false): FleetWireEvent[] {
  const rows = buildBackgroundFleet({ events }).rows;
  const live = rows.filter((row) => row.running);
  if (parentClosed && !live.length) return events;
  const history = rows.filter((row) => !row.running);
  if (history.length + (parentClosed ? live.length : 0) > MAX_COMPLETED_TASKS) {
    // The projection keeps original spawn order. A long-lived task that
    // just finished must stay ahead of older history, despite its early id.
    const changed = new Set(buildBackgroundFleet({ events: events.slice(1) }).rows.flatMap(rowKeys));
    const touched = (row: typeof rows[number]) => changed.has(row.id) ||
      (row.toolCallId != null && changed.has(row.toolCallId));
    history.sort((a, b) => Number(touched(a)) - Number(touched(b)));
  }
  // Interrupted tasks are the newest history. Preserve their aliases so an
  // older transcript cannot restart their clocks when the cache is full.
  const retained = parentClosed
    ? [...history, ...live].slice(-MAX_COMPLETED_TASKS)
    : [...live, ...history.slice(-MAX_COMPLETED_TASKS)];
  const tasks = retained.map((row) => ({
    task_id: row.id,
    tool_call_id: row.toolCallId,
    kind: row.shellKind,
    status: !parentClosed && row.running ? "running" : "finished",
    command: row.title === row.id ? undefined : row.title,
    output: row.lastLine,
    output_file: row.outputFile,
    exit_code: row.exitCode,
    tokens: row.tokens,
    started_at: row.startedAtMs == null ? undefined : { secs_since_epoch: row.startedAtMs / 1000 },
    ended_at: row.endedAtMs == null ? undefined : { secs_since_epoch: row.endedAtMs / 1000 },
  }));
  return [{ kind: "background_tasks", body: { tasks } }];
}

const listeners = new Set<Listener>();

export type BackgroundTasksSnapshot = {
  open: boolean;
  focusId: string | null;
  revision: number;
  sessionId: string | null;
  streaming: boolean;
};

let snapshot: BackgroundTasksSnapshot = {
  open: false,
  focusId: null,
  revision: 0,
  sessionId: null,
  streaming: false,
};

function sessionPaneOpen(sessionId: string | null): boolean {
  if (!sessionId) return false;
  return sessions.get(sessionId)?.open === true;
}

function publish(): void {
  revision += 1;
  snapshot = {
    open: sessionPaneOpen(chatSessionId),
    focusId,
    revision,
    sessionId: chatSessionId,
    streaming: chatStreaming,
  };
  for (const listener of listeners) listener();
}

/**
 * Carry the new-chat pane onto the session that chat just created.
 * Does nothing when that session already has its own open state.
 * A missing draft stays closed. A manual open or close is copied as-is.
 */
export function adoptDraftFleet(sessionId: string): void {
  const sid = sessionId.trim();
  const draft = sessions.get(FLEET_DRAFT_ID);
  sessions.delete(FLEET_DRAFT_ID);
  if (sid && sid !== FLEET_DRAFT_ID && draft?.open != null && sessions.get(sid)?.open == null) {
    touch(sid).open = draft.open;
  }
}

/** Drop the new-chat pane so it does not leak onto another chat. */
export function clearDraftFleet(): void {
  sessions.delete(FLEET_DRAFT_ID);
}

function rowKeys(row: {
  id: string;
  toolCallId?: string;
  childSessionId?: string;
  runId?: string;
}): string[] {
  const keys = [row.id, row.toolCallId, row.childSessionId, row.runId];
  const out: string[] = [];
  for (const key of keys) {
    const trimmed = key?.trim();
    if (trimmed) out.push(trimmed);
  }
  return out;
}

/**
 * Remember the rows on screen. Returns true only when a row is not already
 * remembered and it is running. A finished row, or one that omits `running`,
 * stays closed. An empty list does not remember anything, so a later finished
 * row is still a cold look. The same task changing id (tool call → task id)
 * does not count as a new row.
 */
export function noteFleetRowsForAutoOpen(
  sessionId: string,
  rows: readonly {
    id: string;
    toolCallId?: string;
    childSessionId?: string;
    runId?: string;
    running?: boolean;
    kind?: string;
  }[],
): boolean {
  const sid = sessionId.trim();
  if (!sid || rows.length === 0) return false;
  const session = touch(sid);
  const { seen } = session;
  const active = new Set<string>();
  let open = false;
  for (const row of rows) {
    const keys = rowKeys(row);
    if (keys.length === 0) continue;
    if (row.running && !keys.some((key) => seen.has(key))) open = true;
    for (const key of keys) {
      seen.add(key);
      if (row.running) active.add(key);
    }
  }
  // Shell liveness is tracked by wire snapshots even if an off-screen
  // completion arrived after the pane last rendered.
  session.activeUntil = rows.some((row) => row.running && row.kind !== "shell")
    ? Date.now() + ACTIVE_TRANSCRIPT_GRACE_MS
    : 0;
  if (seen.size > MAX_SEEN_KEYS) {
    for (const key of seen) {
      if (!active.has(key)) seen.delete(key);
      if (seen.size <= MAX_SEEN_KEYS) break;
    }
  }
  return open;
}

/** Forget remembered row ids. Tests use this so auto-open starts clean. */
export function forgetFleetAutoOpen(): void {
  for (const session of sessions.values()) {
    session.seen.clear();
    session.activeUntil = 0;
  }
}

/** Which open chat the right-hand list belongs to. */
export function setFleetChatContext(sessionId: string | null, streaming: boolean): void {
  const sid = (sessionId || "").trim() || null;
  if (chatSessionId === sid && chatStreaming === streaming) return;
  if (chatSessionId !== sid) focusId = null;
  chatSessionId = sid;
  if (sid) touch(sid);
  chatStreaming = streaming;
  publish();
}

export function subscribeBackgroundTasks(listener: Listener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function getBackgroundTasksSnapshot(): BackgroundTasksSnapshot {
  return snapshot;
}

export function useBackgroundTasks(): BackgroundTasksSnapshot {
  return useSyncExternalStore(
    subscribeBackgroundTasks,
    getBackgroundTasksSnapshot,
    getBackgroundTasksSnapshot,
  );
}

export function backgroundFleetEvents(sessionId: string): readonly FleetWireEvent[] {
  return sessions.get(sessionId)?.events ?? EMPTY;
}

/** A dead process cannot send its remaining task completions. Keep a bounded
 * history and allow those sessions to be evicted like other finished chats. */
export function settleFleetTasks(sessionId?: string): void {
  settleLiveWorkflows(sessionId);
  if (sessionId !== undefined && !sessions.has(sessionId)) return;
  let changed = false;
  for (const [id, session] of sessions) {
    if (sessionId !== undefined && id !== sessionId) continue;
    session.activeUntil = 0;
    if (!session.events.length || session.liveWire === false) continue;
    const events = compactEvents(session.events, true);
    session.liveWire = false;
    if (events === session.events) continue;
    session.events = events;
    if (id === chatSessionId) changed = true;
  }
  pruneIdleSessions();
  if (changed) publish();
}

export function pushFleetEvent(sessionId: string, kind: string, body: unknown): void {
  const sid = sessionId.trim();
  const eventKind = kind.trim();
  if (!sid || !eventKind) return;
  if (eventKind === "workflow_updated") {
    pushLiveWorkflow(sid, body);
    return;
  }
  const session = touch(sid);
  const events = [...session.events, { kind: eventKind, body }];
  session.events = events.length > MAX_PENDING_EVENTS ? compactEvents(events) : events;
  session.liveWire = undefined;
  if (sid === chatSessionId) publish();
}

export function setBackgroundTasksOpen(next: boolean): void {
  if (!chatSessionId) return;
  if (sessionPaneOpen(chatSessionId) === next) return;
  touch(chatSessionId).open = next;
  publish();
}

export function toggleBackgroundTasks(): void {
  if (!chatSessionId) return;
  touch(chatSessionId).open = !sessionPaneOpen(chatSessionId);
  publish();
}

/** Open this chat's pane and scroll the matching row into view. */
export function focusFleetRow(sessionId: string, id: string): void {
  const rowId = id.trim();
  const sid = sessionId.trim();
  if (!rowId || !sid || sid !== chatSessionId) return;
  focusId = rowId;
  touch(sid).open = true;
  publish();
}

export function clearFleetFocus(): void {
  if (!focusId) return;
  focusId = null;
  publish();
}
