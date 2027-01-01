import type { ChatMessage } from "./session/types";

/**
 * A large journal has already been applied. Remember the positions of its
 * immutable UI rows, without pinning a second copy of the journal or any row.
 * The host independently verifies the original bytes before sending a tail.
 */
export type AppliedPrefix = {
  length: number;
  positions: WeakMap<ChatMessage, number>;
  confirmed: boolean;
};

export function unchangedPrefix(prefix: AppliedPrefix, live: object | undefined): live is ChatMessage[] {
  if (!Array.isArray(live) || live.length < prefix.length) return false;
  for (let i = 0; i < prefix.length; i++) {
    if (prefix.positions.get(live[i]) !== i) return false;
  }
  return true;
}

// Last-answer recovery counts prompts. It is safe to omit completed turns
// from both sides only when they have the same prompt boundaries. In
// particular a queued user message may be in the UI but not on disk yet.
function samePrompts(live: ChatMessage[], start: number, disk: ChatMessage[]): boolean {
  let cursor = start;
  let seen = false;
  for (const row of disk) {
    if (row.role !== "user") continue;
    while (cursor < live.length && live[cursor]!.role !== "user") cursor++;
    const match = live[cursor++];
    if (!match || match.id !== row.id || match.marker !== row.marker) return false;
    seen = true;
  }
  for (; cursor < live.length; cursor++) if (live[cursor]!.role === "user") return false;
  return seen;
}

export function rememberAppliedPrefix(
  live: object | undefined,
  disk: ChatMessage[],
  confirmed: boolean,
  previous?: AppliedPrefix,
): AppliedPrefix | undefined {
  if (!Array.isArray(live)) return;
  const start = previous?.length ?? 0;
  if (previous && !unchangedPrefix(previous, live)) return;
  if (!disk.length && previous && live.length === start) return previous;
  if (!samePrompts(live, start, disk)) return;
  const positions = previous?.positions ?? new WeakMap<ChatMessage, number>();
  for (let i = start; i < live.length; i++) {
    const row = live[i]!;
    if (row.streaming || positions.has(row)) return;
    positions.set(row, i);
  }
  return { length: live.length, positions, confirmed };
}

export function canRepairTail(
  prefix: AppliedPrefix,
  live: object | undefined,
  tail: ChatMessage[],
): boolean {
  if (!unchangedPrefix(prefix, live)) return false;
  // Steering and late tool events still need the original turn. A host
  // wake starts a separate assistant stream when both sides agree on its ID.
  if (!tail.length) return live.length === prefix.length;
  const prompt = tail[0]!;
  const next = live[prefix.length];
  return prompt.role === "user" && prompt.marker !== "interjection" &&
    next?.role === "user" && next.id === prompt.id && next.marker === prompt.marker;
}
