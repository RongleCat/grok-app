import type { FleetToolHint } from "./types";

function validDurationMs(ms: unknown): ms is number {
  return typeof ms === "number" && Number.isSafeInteger(ms) && ms >= 0;
}

/** Older Build journals only retained child timing inside this result block. */
export function subagentMeta(output?: string): string {
  return output ? /<subagent_meta>([^<]*)<\/subagent_meta>/i.exec(output)?.[1] ?? "" : "";
}

export function durationFromMeta(meta: string): number | undefined {
  const raw = /(?:^|[\s,])duration_ms=(\d+)(?=$|[\s,])/.exec(meta)?.[1];
  const ms = Number(raw);
  return validDurationMs(ms) ? ms : undefined;
}

/** Read legacy metadata before a long result gets compacted or dropped. */
export function withChildDuration(
  hint: FleetToolHint | undefined,
  kind: string | undefined,
  status: string,
  output?: string,
  detail?: string,
): FleetToolHint | undefined {
  if (hint?.durationMs != null || status !== "completed" || !/^spawn[-_]subagent$/i.test(kind ?? "")) {
    return hint;
  }
  const durationMs = durationFromMeta(subagentMeta(output) || subagentMeta(detail));
  return durationMs == null ? hint : { ...hint, durationMs };
}

/** Persisted and IPC hints are untyped. Only real strings reach `trim`. */
export function hintText(value: unknown, storeTrimmed: boolean): string | undefined {
  if (typeof value !== "string") return undefined;
  const trimmed = value.trim();
  if (!trimmed) return undefined;
  return storeTrimmed ? trimmed : value;
}

function asHintRecord(value: unknown): Record<string, unknown> | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

export function mergeFleetHint(
  prev?: FleetToolHint,
  next?: unknown,
): FleetToolHint | undefined {
  const out: FleetToolHint = { ...(prev ?? {}) };
  const record = asHintRecord(next);
  if (record) {
    if (validDurationMs(record.durationMs)) out.durationMs = record.durationMs;
    const model = hintText(record.model, true);
    if (model) out.model = model;
    if (record.background === true) out.background = true;
    if (typeof record.blockUntilMs === "number") out.blockUntilMs = record.blockUntilMs;
    const prompt = hintText(record.prompt, false);
    if (prompt) out.prompt = prompt;
    const argsLine = hintText(record.argsLine, true);
    if (argsLine) out.argsLine = argsLine;
    const sourceName = hintText(record.sourceName, true);
    if (sourceName) out.sourceName = sourceName;
    if (typeof record.agentBudget === "number") out.agentBudget = record.agentBudget;
    if (typeof record.phaseIndex === "number") out.phaseIndex = record.phaseIndex;
    if (typeof record.phaseTotal === "number") out.phaseTotal = record.phaseTotal;
    if (typeof record.agentCount === "number") out.agentCount = record.agentCount;
    if (typeof record.tokens === "number") out.tokens = record.tokens;
    const isolation = hintText(record.isolation, true);
    if (isolation) out.isolation = isolation;
  }
  return Object.keys(out).length ? out : undefined;
}
