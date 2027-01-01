/**
 * Group workflow agents by the phase name on each agent record.
 * A later agent with that same name joins the phase. An agent with no phase
 * stays outside the phase list.
 */
import type { FleetRow } from "./backgroundFleet";

export interface WorkflowPhaseRecord {
  title: string;
  detail?: string;
  state?: string;
}

export interface WorkflowAgentRecord {
  agentId: string;
  label: string;
  phase?: string;
  state: string;
  running: boolean;
  /** Resolved model. Absent when the sub-agent record has none. */
  model?: string;
  tokensUsed?: number;
  durationMs?: number;
  /** Unix millis from the sub-agent record. Absent until that file exists. */
  startedAtMs?: number;
}

/** One merged `session://subagent` row, limited to the fields this view reads. */
export interface LiveSubagentTokens {
  subagentId: string;
  tokensUsed?: number;
  status?: string | null;
  durationMs?: number;
  toolCallCount?: number;
  output?: string | null;
  /** True after a finished update. A progress count must not replace a settled file total. */
  finished?: boolean;
}

export interface WorkflowRunRecord {
  runId: string;
  name: string;
  status: string;
  running: boolean;
  currentPhase?: string;
  agentBudget?: number;
  agentsUsed?: number;
  elapsedMs?: number;
  /** Anchors scoped to a live workflow revision in this chat. */
  startedAtMs?: number;
  endedAtMs?: number;
  objective?: string;
  phases: WorkflowPhaseRecord[];
  agents: WorkflowAgentRecord[];
}

export interface PhaseGroup {
  title: string;
  current: boolean;
  settled?: boolean;
  agents: WorkflowAgentRecord[];
}

export function workflowStatus(status?: string) {
  switch (status?.trim().toLowerCase()) {
    case "done": case "complete": case "completed": case "success": return "completed";
    case "active": case "in_progress": case "running": return "running";
    case "failed": case "error": return "failed";
    case "cancelled": case "canceled": return "cancelled";
    case "paused": return "paused";
    case "interrupted": return "interrupted";
    default: return undefined;
  }
}

export function phaseGroups(run: WorkflowRunRecord): {
  phases: PhaseGroup[];
  ungrouped: WorkflowAgentRecord[];
} {
  const seen = new Map<string, string | undefined>();
  for (const phase of run.phases) {
    const title = phase.title.trim();
    if (!title || seen.has(title)) continue;
    seen.set(title, phase.state);
  }
  const buckets = new Map<string, WorkflowAgentRecord[]>();
  const ungrouped: WorkflowAgentRecord[] = [];
  for (const agent of run.agents) {
    const phase = agent.phase?.trim() ?? "";
    if (!phase) {
      ungrouped.push(agent);
      continue;
    }
    if (!seen.has(phase)) seen.set(phase, undefined);
    const list = buckets.get(phase) ?? [];
    list.push(agent);
    buckets.set(phase, list);
  }
  const current = run.running ? (run.currentPhase?.trim() ?? "") : "";
  const settled = (agent: WorkflowAgentRecord): WorkflowAgentRecord =>
    run.running ? agent : { ...agent, running: false };
  return {
    phases: Array.from(seen, ([title, state]) => ({
      title,
      current: title === current,
      settled: state ? workflowStatus(state) === "completed" : undefined,
      agents: (buckets.get(title) ?? []).map(settled),
    })),
    ungrouped: ungrouped.map(settled),
  };
}

/** Wall-clock anchors so a polled elapsed value still ticks between reads. */
const runClockAnchor = new Map<string, number>();
const agentClockLatch = new Map<string, number>();

// When the pane unmounts, it can miss terminal events. Keep only recently
// used fallback clocks. A recorded start time always wins over a latch.
function rememberClock(clocks: Map<string, number>, id: string, start: number): number {
  clocks.delete(id);
  clocks.set(id, start);
  if (clocks.size > 1024) {
    const oldest = clocks.keys().next().value;
    if (oldest !== undefined) clocks.delete(oldest);
  }
  return start;
}

export function resetWorkflowClocks(): void {
  runClockAnchor.clear();
  agentClockLatch.clear();
}

/**
 * Elapsed time for one workflow session.
 * A running session counts from its start. A finished session keeps its duration.
 */
export function workflowAgentElapsedMs(
  agent: WorkflowAgentRecord,
  nowMs: number,
): number | undefined {
  if (!agent.running) {
    agentClockLatch.delete(agent.agentId);
    return agent.durationMs;
  }
  const recorded = agent.startedAtMs;
  const start =
    recorded != null && Number.isFinite(recorded)
      ? recorded
      : latchedAgentStart(agent.agentId, nowMs);
  return Math.max(0, nowMs - start);
}

function latchedAgentStart(id: string, nowMs: number): number {
  return rememberClock(agentClockLatch, id, agentClockLatch.get(id) ?? nowMs);
}

/**
 * Stable start for a running workflow row.
 * A later poll with the same elapsed does not move the start, so the clock ticks.
 */
export function runClockStartMs(run: WorkflowRunRecord, nowMs: number): number | undefined {
  if (run.startedAtMs != null) return run.running ? run.startedAtMs : undefined;
  if (!run.running) {
    runClockAnchor.delete(run.runId);
    return undefined;
  }
  if (run.elapsedMs != null && Number.isFinite(run.elapsedMs)) {
    const implied = nowMs - run.elapsedMs;
    const latched = runClockAnchor.get(run.runId);
    const start = latched == null || implied + 500 < latched ? implied : latched;
    return rememberClock(runClockAnchor, run.runId, start);
  }
  const starts = run.agents
    .map((agent) => agent.startedAtMs)
    .filter((value): value is number => value != null && Number.isFinite(value));
  if (starts.length > 0) {
    const start = Math.min(...starts);
    return rememberClock(runClockAnchor, run.runId, start);
  }
  return rememberClock(runClockAnchor, run.runId, runClockAnchor.get(run.runId) ?? nowMs);
}

/** Agent count and token sum for the workflow header. A missing count stays missing. */
export function workflowHeaderStats(run: WorkflowRunRecord): {
  agentCount: number;
  tokensUsed?: number;
} {
  let tokens = 0;
  let any = false;
  for (const agent of run.agents) {
    const count = agent.tokensUsed;
    if (count == null || !Number.isFinite(count) || count < 0) continue;
    tokens += count;
    any = true;
  }
  return {
    agentCount: run.startedAtMs == null ? run.agents.length : Math.max(run.agents.length, run.agentsUsed ?? 0),
    ...(any ? { tokensUsed: tokens } : {}),
  };
}

/**
 * Copy a live sub-agent token count onto the workflow agent with the same id.
 * A progress count fills a running row. A settled file total stays until the
 * sub-agent reports finished. A missing count stays missing.
 */
export function applyLiveSubagentTokens(
  run: WorkflowRunRecord,
  live: readonly LiveSubagentTokens[],
): WorkflowRunRecord {
  if (live.length === 0 || run.agents.length === 0) return run;
  const byAgent = new Map<string, LiveSubagentTokens>();
  for (const row of live) {
    const id = row.subagentId.trim();
    if (id) byAgent.set(id, row);
  }
  if (byAgent.size === 0) return run;
  let changed = false;
  const agents = run.agents.map((agent) => {
    const row = byAgent.get(agent.agentId);
    if (!row) return agent;
    const terminal = row.finished && agent.running;
    const liveCount = row.tokensUsed;
    const hasCount = liveCount != null && Number.isFinite(liveCount);
    const useCount = hasCount && (agent.running || agent.tokensUsed == null || row.finished);
    if (!terminal && (!useCount || agent.tokensUsed === liveCount)) return agent;
    changed = true;
    return {
      ...agent,
      ...(useCount ? { tokensUsed: liveCount } : {}),
      ...(terminal ? {
        running: false,
        state: row.status || "finished",
        durationMs: row.durationMs ?? agent.durationMs,
      } : {}),
    };
  });
  return changed ? { ...run, agents } : run;
}

/** A detached child may finish after its spawn tool returned, without
 * another tool update. Only an exact child id in this chat can settle it. */
export function applyLiveFleetAgents(
  rows: readonly FleetRow[],
  live: readonly LiveSubagentTokens[],
): readonly FleetRow[] {
  if (!live.length) return rows;
  const byId = new Map(live.map((row) => [row.subagentId, row]));
  return rows.map((row) => {
    if (row.kind !== "agent" || !row.childSessionId) return row;
    const event = byId.get(row.childSessionId);
    if (!event) return row;
    return {
      ...row,
      running: row.running && !event.finished,
      tokens: event.tokensUsed ?? row.tokens,
      toolCount: event.toolCallCount ?? row.toolCount,
      durationMs: event.durationMs ?? row.durationMs,
      completion: row.completion ?? event.output ?? undefined,
    };
  });
}

function withRunClock(row: FleetRow, run: WorkflowRunRecord, nowMs: number): FleetRow {
  const summary = row.summary || run.objective;
  const phase = run.phases.length && run.phases.every((p) => p.state)
    ? { done: run.phases.filter((p) => workflowStatus(p.state) === "completed").length, total: run.phases.length }
    : row.phase;
  if (!run.running) {
    return {
      ...row,
      running: false,
      summary,
      phase,
      endedAtMs: run.endedAtMs ?? row.endedAtMs,
      durationMs: run.elapsedMs ?? row.durationMs,
    };
  }
  const started = run.startedAtMs ?? row.startedAtMs ?? runClockStartMs(run, nowMs);
  return {
    ...row,
    running: true,
    summary,
    phase,
    ...(started != null ? { startedAtMs: started } : {}),
  };
}

/**
 * Pair a chip to a run only when both carry that run id.
 * A shared or prefixed display name is a different invocation.
 */
export function matchWorkflowRun(
  runId: string | undefined,
  runs: readonly WorkflowRunRecord[],
  used: ReadonlySet<string>,
): WorkflowRunRecord | null {
  const want = runId?.trim() ?? "";
  if (!want) return null;
  for (const run of runs) {
    if (used.has(run.runId)) continue;
    if (run.runId === want) return run;
  }
  return null;
}

function chipRunId(row: FleetRow, runs: readonly WorkflowRunRecord[]): string | undefined {
  const explicit = typeof row.runId === "string" ? row.runId.trim() : "";
  if (explicit) return explicit;
  const ids = [row.id, row.toolCallId];
  for (const value of ids) {
    const id = typeof value === "string" ? value.trim() : "";
    if (!id) continue;
    if (runs.some((run) => run.runId === id)) return id;
  }
  return undefined;
}

function syntheticRow(run: WorkflowRunRecord, nowMs: number): FleetRow {
  return withRunClock(
    {
      id: run.runId,
      kind: "workflow",
      running: run.running,
      title: run.name,
      summary: run.objective,
    },
    run,
    nowMs,
  );
}

/**
 * Attach a run only when the chip carries that run id. Runs the chat has not
 * linked are added as their own rows. An older chip does not take a newer
 * run that merely shares a name. Agents already drawn under a phase are
 * removed from the flat agent list.
 */
export function presentFleet(
  rows: readonly FleetRow[],
  runs: readonly WorkflowRunRecord[],
  nowMs: number,
): { rows: FleetRow[]; byId: Map<string, WorkflowRunRecord> } {
  const used = new Set<string>();
  const byId = new Map<string, WorkflowRunRecord>();
  const claimed = new Set<string>();
  const next: FleetRow[] = [];
  for (const row of rows) {
    if (row.kind !== "workflow") {
      next.push(row);
      continue;
    }
    const id = chipRunId(row, runs);
    if (id && used.has(id)) continue;
    const run = matchWorkflowRun(id, runs, used);
    if (!run) {
      next.push(row);
      continue;
    }
    used.add(run.runId);
    byId.set(row.id, run);
    for (const agent of run.agents) claimed.add(agent.agentId);
    next.push(withRunClock(row, run, nowMs));
  }
  for (const run of runs) {
    if (used.has(run.runId)) continue;
    used.add(run.runId);
    byId.set(run.runId, run);
    for (const agent of run.agents) claimed.add(agent.agentId);
    next.push(syntheticRow(run, nowMs));
  }
  return {
    rows: next.filter((row) => {
      if (row.kind !== "agent") return true;
      if (row.childSessionId && claimed.has(row.childSessionId)) return false;
      return !claimed.has(row.id);
    }),
    byId,
  };
}
