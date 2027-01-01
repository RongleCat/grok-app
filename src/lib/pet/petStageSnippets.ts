/**
 * Stage-reply snippets for pet bubbles.
 *
 * A chip is only shown once the agent emits assistant body text (not thinking,
 * not the session title). Each session keeps its own latest stage independently
 * so concurrent chats stack instead of overwriting each other.
 */

import { PET_TASK_LIMIT } from "./petTasks";

export const PET_SNIPPET_MAX = 96;
/** Room for a full stack of live chips and another stack of recent replies. */
export const PET_SNIPPET_SESSION_LIMIT = 2 * PET_TASK_LIMIT;
const STAGE_TEXT_CAP = 2_000;

export type PetStageStreamChunk = {
  sessionId?: string | null;
  text?: string | null;
  kind?: string | null;
  messageId?: string | null;
  done?: boolean;
};

export type PetStageRow = {
  text: string;
  snippet: string;
  updatedAt: number;
  messageId: string;
  turnKey: number;
};

/** Fold host stream payloads: full snapshots replace, deltas append. */
export function foldStageDelta(prev: string, incoming: string): string {
  if (!incoming) return prev;
  if (!prev) return incoming;
  if (incoming === prev) return prev;
  if (incoming.startsWith(prev)) return incoming;
  if (prev.startsWith(incoming) && incoming.length < prev.length) return prev;
  if (prev.endsWith(incoming)) return prev;
  const looksLikeDelta = incoming.length <= 8 || /^\s/.test(incoming);
  if (looksLikeDelta) return prev + incoming;
  // Unrelated snapshot (missing messageId, or a peer chat mis-attributed).
  return incoming;
}

/** Latest paragraph, clipped — this is the chip headline. */
export function petStageSnippetFromText(full: string): string {
  const paras = full
    .split(/\n{2,}/)
    .map((p) => p.replace(/\s+/g, " ").trim())
    .filter(Boolean);
  const last = paras[paras.length - 1] || full.replace(/\s+/g, " ").trim();
  if (!last) return "";
  if (last.length <= PET_SNIPPET_MAX) return last;
  return `${last.slice(0, PET_SNIPPET_MAX).trimEnd()}…`;
}

function capStageText(text: string): string {
  if (text.length <= STAGE_TEXT_CAP) return text;
  const tail = text.slice(-STAGE_TEXT_CAP);
  // Chromium can retain the entire IPC snapshot behind a slice. Only
  // materialize a copy for large snapshots, not every small stream delta.
  return text.length > 2 * STAGE_TEXT_CAP ? tail.split("").join("") : tail;
}

export function applyPetStageStream(
  prev: PetStageRow | undefined,
  chunk: PetStageStreamChunk,
  turnKey = 0,
  now = Date.now(),
): PetStageRow | null {
  const sessionId = chunk.sessionId?.trim();
  if (!sessionId) return prev ?? null;
  if ((chunk.kind || "assistant") === "thought") return prev ?? null;
  const incoming = chunk.text ?? "";
  if (!incoming) return prev ?? null;

  const msgId = (chunk.messageId ?? "").trim();
  const newTurn = !!(prev && turnKey && prev.turnKey && turnKey > prev.turnKey);
  const newStage = !!(prev && !newTurn && msgId && prev.messageId && msgId !== prev.messageId);
  const base = newTurn || newStage || !prev ? "" : prev.text;
  const text = capStageText(foldStageDelta(base, incoming));
  const snippet = petStageSnippetFromText(text);
  if (!snippet) return prev ?? null;
  if (
    prev &&
    !newTurn &&
    !newStage &&
    prev.text === text &&
    prev.snippet === snippet
  ) {
    return prev;
  }
  return {
    text,
    snippet,
    updatedAt: now,
    messageId: msgId || prev?.messageId || "",
    turnKey: turnKey || prev?.turnKey || 0,
  };
}

type Listener = () => void;

class PetStageSnippetStore {
  private readonly rows = new Map<string, PetStageRow>();
  private listeners = new Set<Listener>();

  subscribe = (listener: Listener): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  getMap(): Readonly<Record<string, string>> {
    const out: Record<string, string> = {};
    for (const [id, row] of this.rows) {
      if (row.snippet) out[id] = row.snippet;
    }
    return out;
  }

  get(sessionId: string): string {
    return this.rows.get(sessionId)?.snippet ?? "";
  }

  updatedAt(sessionId: string): number {
    return this.rows.get(sessionId)?.updatedAt ?? 0;
  }

  applyStream(
    chunk: PetStageStreamChunk,
    turnKey = 0,
    now = Date.now(),
    isLive?: (sessionId: string) => boolean,
  ): boolean {
    const id = chunk.sessionId?.trim();
    if (!id) return false;
    const prev = this.rows.get(id);
    const next = applyPetStageStream(prev, chunk, turnKey, now);
    if (next === prev || next == null) return false;
    this.rows.delete(id);
    if (this.rows.size >= PET_SNIPPET_SESSION_LIMIT) {
      // A quiet but still-running tool must not lose its chip to idle history.
      const ids = [...this.rows.keys()];
      const oldest = ids.find((key) => !isLive?.(key)) ?? ids[0]!;
      this.rows.delete(oldest);
    }
    this.rows.set(id, next);
    this.notify();
    return true;
  }

  /** Drop a snippet from a previous turn once a new live turn has started. */
  pruneStale(sessionId: string, startedAt: number | null | undefined): boolean {
    const id = sessionId.trim();
    if (!id) return false;
    const row = this.rows.get(id);
    if (!row) return false;
    if (!startedAt || !row.turnKey || startedAt <= row.turnKey) return false;
    this.rows.delete(id);
    this.notify();
    return true;
  }

  clear(sessionId: string): void {
    if (!this.rows.delete(sessionId)) return;
    this.notify();
  }

  clearAll(): void {
    if (!this.rows.size) return;
    this.rows.clear();
    this.notify();
  }

  resetForTests(): void {
    this.rows.clear();
  }

  private notify(): void {
    for (const l of this.listeners) l();
  }
}

export const petStageSnippetStore = new PetStageSnippetStore();
