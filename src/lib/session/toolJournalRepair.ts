import { maybeCompactToolOutputForMemory } from "../toolOutputMemory";
import { mergeFleetHint } from "./fleetHint";
import { buildSegmentsFromLegacy, isGenericToolLabel } from "./segments";
import { isNegativeToolStatus, isTerminalToolStatus, toolTurnId } from "./toolIdentity";
import { toolCallIdOf, toolSegmentFromMessageRow } from "./tools";
import type { ChatMessage, MessageSegment, MessageToolSegment } from "./types";

type Fragment = { owner: string; end: number; assistant?: number };
type Call = {
  source: ChatMessage;
  owner: string;
  fragment: string;
  disk?: MessageToolSegment;
  liveFragment?: Fragment;
  row?: number;
  inline?: { assistant: number; index: number; tool: MessageToolSegment };
};

function recordedCalls(journal: ChatMessage[]) {
  const calls = new Map<string, Call>();
  const inline = new Map<string, MessageToolSegment>();
  let owner = "";
  let fragment = "";
  for (const m of journal) {
    if (m.role === "user") {
      if (m.marker !== "interjection") owner = m.id;
      fragment = m.id;
    } else if (m.role === "assistant") {
      // Weaving releases the standalone copy of the output.
      for (const seg of m.segments ?? []) {
        if (seg.kind === "tool" && toolTurnId(seg.toolCallId) === owner) inline.set(seg.toolCallId, seg);
      }
    } else if (isTerminalToolStatus(m.toolStatus)) {
      const id = toolCallIdOf(m);
      if (toolTurnId(id) !== owner) continue;
      if (!calls.has(id) || m.isError || isNegativeToolStatus(m.toolStatus)) {
        calls.set(id, { source: m, owner, fragment });
      }
    }
  }
  for (const [id, call] of calls) call.disk = inline.get(id);
  return calls;
}

// Insert a missing run before the next surviving tool, leaving the relative
// order of existing text, thought, tools and markers completely unchanged.
class Edits<T> {
  replace = new Map<number, T>();
  insert = new Map<number, T[]>();
  pending: T[] = [];

  flush(index: number) {
    if (!this.pending.length) return;
    const earlier = this.insert.get(index);
    if (earlier) {
      for (const item of this.pending) earlier.push(item);
    } else {
      this.insert.set(index, this.pending);
    }
    this.pending = [];
  }

  apply(rows: T[]): T[] {
    const out: T[] = [];
    for (let i = 0; i <= rows.length; i++) {
      const before = this.insert.get(i);
      if (before) for (const item of before) out.push(item);
      if (i < rows.length) out.push(this.replace.get(i) ?? rows[i]!);
    }
    return out;
  }
}

function longer(a?: string, b?: string) {
  return (a?.length ?? 0) >= (b?.length ?? 0) ? a : b;
}

function restoredTool(call: Call, row?: ChatMessage): MessageToolSegment | undefined {
  const old = call.inline?.tool;
  if (row?.isError || old?.isError || isNegativeToolStatus(row?.toolStatus) ||
      isNegativeToolStatus(old?.status)) return;
  const src = call.source;
  const negative = src.isError || isNegativeToolStatus(src.toolStatus);
  const pending = (row && (row.streaming || !isTerminalToolStatus(row.toolStatus))) ||
    (old && (old.streaming || !isTerminalToolStatus(old.status)));
  if ((row || old) && !pending && !negative) return;
  const disk = call.disk ?? toolSegmentFromMessageRow(src);
  if (!disk) return;
  const title = old?.title || row?.content;
  const liveKind = old?.toolKind || row?.toolKind;
  const status = src.isError && !isNegativeToolStatus(src.toolStatus) ? "failed" : src.toolStatus!;
  // A later, definitive refusal may invalidate a longer optimistic result.
  const corrected = negative && !pending && (row || old);
  const output = corrected ? disk.output : longer(longer(old?.output, row?.toolOutput), disk.output);
  return {
    ...disk,
    status,
    streaming: false,
    isError: !!src.isError || /^(denied|failed|error|rejected)$/i.test(status),
    title: title && !isGenericToolLabel(title) ? title : disk.title,
    toolKind: !liveKind || /^(tool|other)$/i.test(liveKind) ? disk.toolKind || liveKind : liveKind,
    path: old?.path || row?.toolPath || disk.path,
    input: old?.input || row?.toolInput || disk.input,
    output: maybeCompactToolOutputForMemory(output, false),
    detail: corrected ? disk.detail : longer(longer(old?.detail, row?.toolDetail), disk.detail),
    meta: old?.meta ?? row?.toolMeta ?? disk.meta,
    createdAt: old?.createdAt ?? row?.createdAt ?? disk.createdAt,
    completedAt: old?.completedAt ?? row?.toolCompletedAt ?? disk.completedAt,
    fleetHint: mergeFleetHint(disk.fleetHint, old?.fleetHint ?? row?.fleetHint),
  };
}

/**
 * A missed terminal event can leave a running chip even after body repair.
 * Match the host prompt UUID on both sides, never user text or a legacy raw
 * call id. A known call stays on its original side of a mid-turn steer.
 */
export function repairJournalTools(
  ui: ChatMessage[], journal: ChatMessage[], repaired?: MessageToolSegment[],
): ChatMessage[] {
  const calls = recordedCalls(journal);
  if (!calls.size) return ui;
  const fragments = new Map<string, Fragment>();
  let current: Fragment | undefined;
  let owner = "";
  for (let i = 0; i < ui.length; i++) {
    const m = ui[i]!;
    if (m.role === "user") {
      if (current) current.end = Math.min(current.end, i);
      if (m.marker !== "interjection") owner = m.id;
      current = { owner, end: ui.length };
      fragments.set(m.id, current);
    } else if (m.role === "assistant") {
      if (current && !m.isError) current.assistant = i;
      m.segments?.forEach((tool, index) => {
        if (tool.kind !== "tool") return;
        const call = calls.get(tool.toolCallId);
        if (!call) return;
        // Never add a second copy if a damaged live projection has the
        // scoped id in another turn. A fresh load can restore the order.
        if (!current || call.owner !== owner || call.inline) {
          calls.delete(tool.toolCallId);
          return;
        }
        call.inline = { assistant: i, index, tool };
        call.liveFragment = current;
      });
    } else if (m.role === "tool") {
      if (current && (m.marker === "turn_end" || m.marker === "turn_cancelled")) {
        current.end = Math.min(current.end, i);
      }
      const id = toolCallIdOf(m);
      const call = calls.get(id);
      if (!call) continue;
      if (!current || call.owner !== owner || call.row != null) {
        calls.delete(id);
        continue;
      }
      call.row = i;
      call.liveFragment ??= current;
    }
  }

  const rows = new Edits<ChatMessage>();
  const segments = new Map<number, Edits<MessageSegment>>();
  let active: Fragment | undefined;
  let changed = false;
  for (const call of calls.values()) {
    const part = call.liveFragment ?? fragments.get(call.fragment);
    if (!part || part.owner !== call.owner) continue;
    if (active && active !== part) rows.flush(active.end);
    active = part;
    if (call.row != null) rows.flush(call.row);
    const assistant = call.inline?.assistant ?? part.assistant;
    if (call.inline) segments.get(call.inline.assistant)?.flush(call.inline.index);
    const row = call.row != null ? ui[call.row] : undefined;
    const tool = restoredTool(call, row);
    if (!tool) continue;
    changed = true;
    repaired?.push(tool);
    if (assistant != null) {
      let patch = segments.get(assistant);
      if (!patch) segments.set(assistant, patch = new Edits());
      if (call.inline) patch.replace.set(call.inline.index, tool);
      else patch.pending.push(tool);
    }
    const stored: ChatMessage = {
      ...(row ?? call.source),
      content: tool.title, toolStatus: tool.status, streaming: false, isError: tool.isError,
      toolKind: tool.toolKind, toolPath: tool.path, toolInput: tool.input,
      toolDetail: tool.detail, toolOutput: assistant == null ? tool.output : undefined,
      toolMeta: tool.meta, fleetHint: tool.fleetHint,
    };
    if (call.row == null) rows.pending.push(stored);
    else rows.replace.set(call.row, stored);
  }
  if (!changed) return ui;
  if (active) rows.flush(active.end);
  for (const [i, patch] of segments) {
    const m = ui[i]!;
    const prior = m.segments?.length
      ? m.segments : buildSegmentsFromLegacy(m.content, m.thought, m.thoughtPhases);
    let end = prior.length;
    while (end && prior[end - 1]!.kind === "content") end--;
    patch.flush(end);
    rows.replace.set(i, { ...m, segments: patch.apply(prior) });
  }
  return rows.apply(ui);
}
