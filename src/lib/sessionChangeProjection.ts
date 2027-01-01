import type { ChatMessage } from "./session";
import { toolCallIdOf, toolStepStatus } from "./session/tools";
import { editCompleted, isTerminalToolStatus, type SessionFileChange } from "./sessionChanges";

function activeCalls(rows: ChatMessage[]): Set<string> {
  const ids = new Set<string>();
  const remember = (id: string, status: string, running?: boolean) => {
    if (id && !isTerminalToolStatus(status) &&
      (running || /^(pending|in_progress|running)$/i.test(status))) ids.add(id);
  };
  for (const row of rows) {
    if (row.role === "tool") remember(toolCallIdOf(row), toolStepStatus(row), row.streaming);
    for (const seg of row.segments ?? []) {
      if (seg.kind === "tool" && !seg.isError) remember(seg.toolCallId, seg.status, seg.streaming);
    }
  }
  return ids;
}

/** The projected transcript owns membership. A cached patch can enrich its
 * own call, never reintroduce a removed edit or confirm a different call. */
export function projectSessionChanges(
  history: SessionFileChange[],
  cached: SessionFileChange[] | undefined,
  rows: ChatMessage[],
): SessionFileChange[] {
  if (!cached?.length) return history;
  const byPath = new Map(history.map((edit) => [edit.path, edit]));
  let active: Set<string> | undefined;
  for (const old of cached) {
    const confirmed = byPath.get(old.path);
    const proposals = old.pendingEdits ?? [];
    const candidates = editCompleted(old.status) ? proposals : [old, ...proposals];
    const patch = confirmed?.toolCallId && confirmed.before == null && confirmed.after == null
      ? [old, ...proposals].find((edit) =>
          edit.toolCallId === confirmed.toolCallId && (edit.before != null || edit.after != null))
      : undefined;
    const pending = candidates.filter((edit) =>
      edit.toolCallId && edit.toolCallId !== confirmed?.toolCallId &&
      (active ??= activeCalls(rows)).has(edit.toolCallId));
    if (!patch && !pending.length) continue;
    const current = confirmed ?? pending.shift()!;
    const { pendingEdits: _, ...next } = current;
    if (patch) {
      next.before = patch.before;
      next.after = patch.after;
    }
    byPath.set(old.path, pending.length ? { ...next, pendingEdits: pending } : next);
  }
  return [...byPath.values()];
}
