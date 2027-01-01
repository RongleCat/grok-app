/**
 * JS workflows have no state.json. Keep only their latest projected revision
 * while a pane is closed or another chat is selected. This is separate from
 * the shell event queue: a workflow tick must not re-scan the transcript.
 */
import { useSyncExternalStore } from "react";
import type { WorkflowRunRecord } from "./workflowRunView";

const MAX_RUNS = 64;
const HISTORY_MS = 2 * 60 * 60_000;
const EMPTY: readonly WorkflowRunRecord[] = [];

interface Entry {
  sessionId: string;
  revision: number;
  run: WorkflowRunRecord;
  expires: number;
}

let entries: Entry[] = [];
let expiry: ReturnType<typeof setTimeout> | undefined;
const snapshots = new Map<string, readonly WorkflowRunRecord[]>();
const listeners = new Set<() => void>();

function publish(next: Entry[]) {
  // Oldest first. Prefer keeping live work over finished history.
  if (next.length > MAX_RUNS) {
    const victim = next.findIndex((item) => !item.run.running);
    next.splice(Math.max(0, victim), 1);
  }
  entries = next;
  const grouped = new Map<string, WorkflowRunRecord[]>();
  let nextExpiry = Infinity;
  for (const { sessionId, run, expires } of entries) {
    nextExpiry = Math.min(nextExpiry, expires);
    const runs = grouped.get(sessionId);
    if (runs) runs.push(run);
    else grouped.set(sessionId, [run]);
  }
  for (const id of snapshots.keys()) {
    if (!grouped.has(id)) snapshots.delete(id);
  }
  for (const [id, runs] of grouped) {
    const old = snapshots.get(id);
    if (old?.length !== runs.length || runs.some((run, i) => run !== old[i])) snapshots.set(id, runs);
  }
  clearTimeout(expiry);
  if (Number.isFinite(nextExpiry)) {
    expiry = setTimeout(() => {
      const now = Date.now();
      publish(entries.filter((item) => item.expires > now));
    }, Math.max(0, nextExpiry - Date.now()));
  }
  for (const listener of listeners) listener();
}

function optionalCount(value: unknown) {
  return value == null || (typeof value === "number" && Number.isSafeInteger(value) && value >= 0);
}

/** The host sends only a bounded WorkflowRunDto, with no objective or output. */
export function pushLiveWorkflow(sessionId: string, body: unknown) {
  const { revision, run } = (body ?? {}) as { revision?: number; run?: WorkflowRunRecord };
  if (revision == null || !Number.isSafeInteger(revision) || revision < 0 ||
      !run || typeof run.runId !== "string" || !run.runId || typeof run.name !== "string" ||
      typeof run.running !== "boolean" || typeof run.status !== "string" ||
      !optionalCount(run.elapsedMs) || !optionalCount(run.agentBudget) || !optionalCount(run.agentsUsed) ||
      (run.currentPhase != null && typeof run.currentPhase !== "string") ||
      !Array.isArray(run.phases) || run.phases.length > 128 || !run.phases.every((p) =>
        typeof p?.title === "string" && (p.state == null || typeof p.state === "string")) ||
      !Array.isArray(run.agents) || run.agents.length > 128 || !run.agents.every((a) =>
        typeof a?.agentId === "string" && typeof a.label === "string" &&
        optionalCount(a.durationMs) && optionalCount(a.tokensUsed) &&
        (a.phase == null || typeof a.phase === "string") && (a.model == null || typeof a.model === "string") &&
        typeof a.state === "string" && typeof a.running === "boolean")) return;
  const now = Date.now();
  const active = entries.filter((item) => item.expires > now);
  const previous = active.find((item) => item.sessionId === sessionId && item.run.runId === run.runId);
  if (previous && (previous.revision >= revision || (!previous.run.running && run.running))) return;

  // The first update may name a placeholder agent. Replace the list wholesale;
  // only carry clock anchors across the exact same agent in this same run.
  const starts = new Map(previous?.run.agents.map((agent) => [agent.agentId, agent.startedAtMs]));
  const current: WorkflowRunRecord = {
    runId: run.runId, name: run.name, status: run.status, running: run.running,
    currentPhase: run.currentPhase, agentBudget: run.agentBudget, agentsUsed: run.agentsUsed,
    elapsedMs: run.elapsedMs,
    startedAtMs: Math.min(previous?.run.startedAtMs ?? now, now - (run.elapsedMs ?? 0)),
    endedAtMs: run.running ? undefined : now,
    phases: run.phases.map(({ title, state }) => ({ title, state })),
    agents: run.agents.map(({ agentId, label, phase, state, running, model, tokensUsed, durationMs }) => ({
      agentId, label, phase, state, running: run.running && running, model, tokensUsed, durationMs,
      startedAtMs: running ? Math.min(starts.get(agentId) ?? now, now - (durationMs ?? 0)) : undefined,
    })),
  };
  const next = active.filter((item) => item !== previous);
  // An agent can work for hours without changing phase. Parent exit or a
  // terminal revision starts retention, never the last progress timestamp.
  next.push({ sessionId, revision, run: current, expires: run.running ? Infinity : now + HISTORY_MS });
  publish(next);
}

/** An exited parent cannot send more progress. A late real finish may still
 * correct this interrupted state, but stale activity must not restart it. */
export function settleLiveWorkflows(sessionId?: string) {
  if (!entries.length) return;
  const now = Date.now();
  const next = entries.map((item) => {
    if (!item.run.running || (sessionId !== undefined && item.sessionId !== sessionId)) return item;
    return { ...item, expires: now + HISTORY_MS, run: {
      ...item.run, status: "interrupted", running: false, endedAtMs: now,
      elapsedMs: Math.max(0, now - (item.run.startedAtMs ?? now)),
      agents: item.run.agents.map((agent) => agent.running ? {
        ...agent, running: false, state: "interrupted",
        durationMs: Math.max(0, now - (agent.startedAtMs ?? now)),
      } : agent),
    } };
  });
  if (next.some((item, i) => item !== entries[i])) publish(next);
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function liveWorkflowRuns(sessionId: string | null) {
  return (sessionId && snapshots.get(sessionId)) || EMPTY;
}

export function useLiveWorkflowRuns(sessionId: string | null) {
  const read = () => liveWorkflowRuns(sessionId);
  return useSyncExternalStore(subscribe, read, read);
}
