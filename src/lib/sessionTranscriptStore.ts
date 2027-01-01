/**
 * External transcript store for the viewing session.
 *
 * Stream tokens update messages without forcing the whole App shell to
 * re-render: ConversationThread subscribes to full snapshots; App shell
 * only subscribes to a cheap structural meta snapshot.
 *
 * **Ownership invariant (P0 multi-session):** `this.messages` always belongs
 * to `messagesOwnerSessionId`. `openSession` points `viewingSessionId` at the
 * target *before* disk load finishes — any stream/rehydrate/clear that reduced
 * against the *previous* chat's array under the new id wrote cross-project
 * pollution into the wrong cache (#529). Reducers must never treat a foreign
 * transcript as `prev` for another session.
 */

import type { ChatMessage } from "@/lib/session";
import { isClientOptimisticId } from "@/lib/session/rewind";
import { isSessionBusy } from "@/lib/session/types";
import { cancelSessionJournalPoll } from "@/lib/sessionJournalPoll";
import { sessionLiveMapStore } from "@/lib/sessionLiveMapStore";
import { resolveTranscriptContentNotifyMs } from "@/lib/streamRenderPolicy";

/** Soft limits for inactive transcripts that can be rebuilt from disk. */
export const MAX_IDLE_JOURNALS = 16;
export const MAX_IDLE_JOURNAL_CHARS = 8 * 1024 * 1024;

export type TranscriptMeta = {
  /** Message count in the viewing transcript. */
  length: number;
  lastUserId: string | null;
  hasError: boolean;
  /** Any assistant row still marked streaming. */
  hasStreamingAssistant: boolean;
  /** Last message id (structural identity). */
  tailId: string | null;
  /**
   * Bumps only on structural changes (add/remove/role/streaming flag/error),
   * not on content growth of an existing streaming row.
   */
  structuralRev: number;
  /**
   * Viewing session journal is awaiting a cold read, including after eviction.
   * Distinguishes "start chatting" from "loading conversation".
   */
  journalLoading: boolean;
  /**
   * Viewing session has a resident journal, including a confirmed empty one.
   */
  journalHydrated: boolean;
};

export type MessagesReducer = (prev: ChatMessage[]) => ChatMessage[];

function computeMeta(messages: readonly ChatMessage[]): Omit<
  TranscriptMeta,
  "structuralRev" | "journalLoading" | "journalHydrated"
> {
  let lastUserId: string | null = null;
  let hasError = false;
  let hasStreamingAssistant = false;
  for (let i = 0; i < messages.length; i++) {
    const m = messages[i]!;
    if (m.role === "user") lastUserId = m.id;
    if (m.isError) hasError = true;
    if (m.role === "assistant" && m.streaming) hasStreamingAssistant = true;
  }
  const tail = messages.length > 0 ? messages[messages.length - 1]! : null;
  return {
    length: messages.length,
    lastUserId,
    hasError,
    hasStreamingAssistant,
    tailId: tail?.id ?? null,
  };
}

function metaStructuralEqual(
  a: Omit<TranscriptMeta, "structuralRev" | "journalLoading" | "journalHydrated">,
  b: Omit<TranscriptMeta, "structuralRev" | "journalLoading" | "journalHydrated">,
): boolean {
  return (
    a.length === b.length &&
    a.lastUserId === b.lastUserId &&
    a.hasError === b.hasError &&
    a.hasStreamingAssistant === b.hasStreamingAssistant &&
    a.tailId === b.tailId
  );
}

type Listener = () => void;

// Shallow comparison only. Nested tool metadata is kept unless identical by
// reference, and token reveal offsets are deliberately absent after replay.
function sameJournalList(
  local?: readonly (string | object)[],
  saved?: readonly (string | object)[],
): boolean {
  if (local === saved) return true;
  if ((local?.length ?? 0) !== (saved?.length ?? 0)) return false;
  if (!local || !saved) return true;
  return local.every((a, i) => {
    const b = saved[i]!;
    if (a === b) return true;
    if (typeof a === "string" || typeof b === "string") return false;
    return Object.keys(a).every((key) =>
      key === "chunkEnds" || Reflect.get(a, key) === Reflect.get(b, key));
  });
}

// Compare live fields only on a successful journal read, never on token
// delivery. Host ids and timestamps replace optimistic user ids on disk.
function matchesJournalRow(row: ChatMessage, disk: ChatMessage, answered: boolean): boolean {
  if (row === disk) return true;
  if (row.role !== disk.role || row.content !== disk.content ||
      row.thought !== disk.thought || row.marker !== disk.marker ||
      !!row.isError !== !!disk.isError || row.streaming || disk.streaming) return false;
  if (row.id !== disk.id && !(answered && row.role === "user" &&
      isClientOptimisticId(row.id) && !isClientOptimisticId(disk.id))) return false;
  if (!sameJournalList(row.attachments, disk.attachments)) return false;
  for (const key of Object.keys(row) as (keyof ChatMessage)[]) {
    if (key === "createdAt" || key === "id" || key === "streaming" ||
        key === "attachments" || key === "isError" || row[key] === disk[key]) continue;
    if (key === "segments" || key === "thoughtPhases" || key === "leadFragments") {
      if (!sameJournalList(row[key], disk[key])) return false;
    } else {
      return false;
    }
  }
  return true;
}

// The host stops the session before acknowledging deletion. Briefly remember
// recent ids for queued events, including writes through the shared Map ref.
class TranscriptCache extends Map<string, ChatMessage[]> {
  readonly deleted = new Set<string>();

  forget(id: string): void {
    this.delete(id);
    this.deleted.add(id);
    if (this.deleted.size > 512) this.deleted.delete(this.deleted.values().next().value!);
  }

  override set(id: string, rows: ChatMessage[]): this {
    return this.deleted.has(id) ? this : super.set(id, rows);
  }
}

class SessionTranscriptStore {
  private messages: ChatMessage[] = [];
  /**
   * Session id that `this.messages` currently represents.
   * Distinct from viewing id during the openSession handoff window.
   */
  private messagesOwnerSessionId: string | null = null;
  private meta: TranscriptMeta = {
    length: 0,
    lastUserId: null,
    hasError: false,
    hasStreamingAssistant: false,
    tailId: null,
    structuralRev: 0,
    journalLoading: false,
    journalHydrated: false,
  };
  private bySession = new TranscriptCache();
  // Key by array identity: replacing a cached projection with a live turn,
  // an optimistic send or a rewind automatically removes its eligibility.
  private readonly diskSnapshots = new WeakMap<ChatMessage[], { id: string; chars: number }>();
  /** Session ids with resident journals, including confirmed empty ones. */
  private hydratedSessionIds = new Set<string>();
  /** Session currently waiting on a cold journal read. */
  private loadingSessionId: string | null = null;
  private viewingSessionId: string | null = null;
  /** Prefer App's viewingSessionIdRef when set (ahead of React session state). */
  private viewingIdResolver: (() => string | null) | null = null;
  private contentListeners = new Set<Listener>();
  private metaListeners = new Set<Listener>();
  private evictionListeners = new Set<(id: string) => void>();

  /** Derived caches can release the same idle session as its journal. */
  subscribeEviction(listener: (id: string) => void): () => void {
    this.evictionListeners.add(listener);
    return () => { this.evictionListeners.delete(listener); };
  }

  /** Leading+trailing throttle for non-structural content growth. */
  private contentThrottleTimer: ReturnType<typeof setTimeout> | null = null;
  private contentNotifyQueued = false;

  /** Full viewing messages — for ConversationThread / export. */
  subscribeContent = (listener: Listener): (() => void) => {
    this.contentListeners.add(listener);
    return () => {
      this.contentListeners.delete(listener);
    };
  };

  getContentSnapshot = (): ChatMessage[] => this.messages;

  /** Structural meta — for App shell (welcome empty, a11y stream edge, …). */
  subscribeMeta = (listener: Listener): (() => void) => {
    this.metaListeners.add(listener);
    return () => {
      this.metaListeners.delete(listener);
    };
  };

  getMetaSnapshot = (): TranscriptMeta => this.meta;

  getMessages(): ChatMessage[] {
    return this.messages;
  }

  getMessagesRef(): ChatMessage[] {
    return this.messages;
  }

  /** Which session `getMessages()` currently represents (tests / diagnostics). */
  getMessagesOwnerSessionId(): string | null {
    return this.messagesOwnerSessionId;
  }

  getBySessionMap(): Map<string, ChatMessage[]> {
    return this.bySession;
  }

  getCached(sessionId: string): ChatMessage[] | undefined {
    return this.bySession.get(sessionId);
  }

  wasDeleted(sessionId: string | null | undefined): boolean {
    return !!sessionId && this.bySession.deleted.has(sessionId);
  }

  setViewingSessionId(sessionId: string | null): void {
    this.viewingSessionId = sessionId;
    this.syncJournalMeta();
  }

  /** App wires this to `() => viewingSessionIdRef.current`. */
  setViewingIdResolver(fn: (() => string | null) | null): void {
    this.viewingIdResolver = fn;
  }

  getViewingSessionId(): string | null {
    if (this.viewingIdResolver) {
      const id = this.viewingIdResolver();
      if (id !== undefined) return id;
    }
    return this.viewingSessionId;
  }

  private flushContentListeners(): void {
    for (const l of this.contentListeners) l();
  }

  /**
   * Content listeners: structural changes notify immediately; pure token growth
   * uses leading+trailing throttle so ConversationThread is not re-rendered on
   * every coalesced stream flush.
   */
  private scheduleContentNotify(immediate: boolean): void {
    if (immediate) {
      if (this.contentThrottleTimer != null) {
        clearTimeout(this.contentThrottleTimer);
        this.contentThrottleTimer = null;
      }
      this.contentNotifyQueued = false;
      this.flushContentListeners();
      return;
    }
    if (this.contentThrottleTimer == null) {
      // Leading edge.
      this.flushContentListeners();
      this.contentThrottleTimer = setTimeout(() => {
        this.contentThrottleTimer = null;
        if (this.contentNotifyQueued) {
          this.contentNotifyQueued = false;
          this.flushContentListeners();
        }
      }, resolveTranscriptContentNotifyMs());
      return;
    }
    this.contentNotifyQueued = true;
  }

  private notifyMeta(): void {
    for (const l of this.metaListeners) l();
  }

  /**
   * Base list for a session reducer: own cache → owned viewing messages → [].
   * Never returns another session's transcript.
   */
  private baseForSession(sessionId: string): ChatMessage[] {
    if (this.bySession.has(sessionId)) {
      return this.bySession.get(sessionId)!;
    }
    if (
      this.messagesOwnerSessionId === sessionId &&
      this.getViewingSessionId() === sessionId
    ) {
      return this.messages;
    }
    return [];
  }

  private commitViewing(
    next: ChatMessage[],
    opts?: { forceStructural?: boolean; ownerSessionId?: string | null },
  ): void {
    const prevMetaCore = {
      length: this.meta.length,
      lastUserId: this.meta.lastUserId,
      hasError: this.meta.hasError,
      hasStreamingAssistant: this.meta.hasStreamingAssistant,
      tailId: this.meta.tailId,
    };
    const nextCore = computeMeta(next);
    const structural =
      !!opts?.forceStructural || !metaStructuralEqual(prevMetaCore, nextCore);

    this.messages = next;
    const viewing =
      opts?.ownerSessionId !== undefined
        ? opts.ownerSessionId
        : this.getViewingSessionId();
    // A draft also replaces the prior owner. Deleting that prior chat later
    // must not clear a pending first message with no assigned session id.
    this.messagesOwnerSessionId = viewing;
    if (viewing) this.bySession.set(viewing, next);

    if (structural) {
      this.meta = {
        ...nextCore,
        structuralRev: this.meta.structuralRev + 1,
        ...this.journalFlags(),
      };
      this.notifyMeta();
    } else {
      // Keep structuralRev stable; still refresh non-rev fields if needed.
      this.meta = {
        ...nextCore,
        structuralRev: this.meta.structuralRev,
        ...this.journalFlags(),
      };
    }
    this.scheduleContentNotify(structural);
  }

  private journalLoadingNow(): boolean {
    const viewing = this.getViewingSessionId();
    return !!viewing && this.loadingSessionId === viewing;
  }

  private journalHydratedNow(): boolean {
    const viewing = this.getViewingSessionId();
    return !!viewing && this.hydratedSessionIds.has(viewing);
  }

  private journalFlags(): Pick<TranscriptMeta, "journalLoading" | "journalHydrated"> {
    return {
      journalLoading: this.journalLoadingNow(),
      journalHydrated: this.journalHydratedNow(),
    };
  }

  private syncJournalMeta(): void {
    const next = this.journalFlags();
    if (
      this.meta.journalLoading === next.journalLoading &&
      this.meta.journalHydrated === next.journalHydrated
    ) {
      return;
    }
    this.meta = { ...this.meta, ...next };
    this.notifyMeta();
  }

  isJournalHydrated(sessionId: string): boolean {
    return this.hydratedSessionIds.has(sessionId);
  }

  isJournalLoading(sessionId: string): boolean {
    return this.loadingSessionId === sessionId;
  }

  /** Mark the viewing session as waiting on a cold journal read. */
  beginJournalLoad(sessionId: string): void {
    if (this.wasDeleted(sessionId)) return;
    this.loadingSessionId = sessionId;
    this.syncJournalMeta();
  }

  /** Journal read finished (including a confirmed empty journal). */
  finishJournalLoad(sessionId: string): void {
    if (this.wasDeleted(sessionId)) return;
    this.hydratedSessionIds.add(sessionId);
    if (this.loadingSessionId === sessionId) {
      this.loadingSessionId = null;
    }
    this.syncJournalMeta();
  }

  /** Load failed or was abandoned before any journal rows were known. */
  abortJournalLoad(sessionId: string): void {
    if (this.loadingSessionId !== sessionId) return;
    this.loadingSessionId = null;
    this.syncJournalMeta();
  }

  /** New draft — not a session journal load. */
  clearJournalLoad(): void {
    this.loadingSessionId = null;
    this.syncJournalMeta();
  }

  /**
   * Replace viewing messages (open session / clear / optimistic full set).
   *
   * Functional updates use the **viewing session's** base, not a foreign
   * transcript that may still be painted during openSession handoff.
   */
  setMessages(next: ChatMessage[] | MessagesReducer): void {
    const viewing = this.getViewingSessionId();
    if (this.wasDeleted(viewing)) return;
    const resolved =
      typeof next === "function"
        ? (next as MessagesReducer)(
            viewing ? this.baseForSession(viewing) : this.messages,
          )
        : next;
    this.commitViewing(resolved);
  }

  /**
   * Apply reducer to a session. Only notifies React when the target is the
   * viewing session (background sessions stay in the cache only).
   *
   * Always reduces against that session's own cache (or empty) — never against
   * a still-painted previous chat when viewing id already moved (#529).
   */
  patchSession(
    targetSessionId: string | null | undefined,
    reduce: MessagesReducer,
  ): void {
    if (!targetSessionId || this.wasDeleted(targetSessionId)) return;
    const base = this.baseForSession(targetSessionId);
    const next = reduce(base);
    this.bySession.set(targetSessionId, next);
    if (this.getViewingSessionId() === targetSessionId) {
      this.commitViewing(next);
    }
  }

  /** Cache helper used when switching sessions (leave behind). */
  cacheSession(sessionId: string, messages: ChatMessage[]): void {
    this.bySession.delete(sessionId);
    this.bySession.set(sessionId, messages);
  }

  isConfirmedSnapshot(id: string, projection: object): boolean {
    return Array.isArray(projection) && this.diskSnapshots.get(projection)?.id === id;
  }

  /** A live turn becomes evictable only after a matching persisted replay.
   * A verified, unchanged prefix may already have passed this comparison. */
  confirmJournalSnapshot(id: string, current: ChatMessage[], journal: ChatMessage[], start = 0): void {
    if (this.bySession.get(id) !== current) return;
    // A shorter or rewritten journal can leave the live array untouched.
    // Recheck it before a new revision inherits the previous confirmation.
    const confirmed = this.isConfirmedSnapshot(id, current);
    let matches = current.length === start + journal.length;
    // Reject stale tails before walking a long history. A repeated user prompt
    // alone cannot prove that a newly queued send has reached the host.
    let answered = false;
    for (let i = current.length - 1; matches && i >= start; i--) {
      const row = current[i]!;
      matches = matchesJournalRow(row, journal[i - start]!, answered);
      if (row.role === "assistant") answered = true;
      if (row.role === "user") answered = false;
    }
    if (confirmed && !matches) this.diskSnapshots.delete(current);
    if (!confirmed && matches) this.rememberDiskSnapshot(id, undefined, current);
  }

  /** Mark only projections built entirely from a successful journal read. */
  rememberDiskSnapshot(id: string, before: ChatMessage[] | undefined, after: ChatMessage[]): void {
    if (this.bySession.get(id) !== after) return;
    if (before?.length && this.diskSnapshots.get(before)?.id !== id) return;
    let chars = 0;
    for (const row of after) {
      if (row.streaming) return;
      chars += row.content.length + (row.thought?.length ?? 0) + (row.toolOutput?.length ?? 0);
    }
    this.diskSnapshots.set(after, { id, chars });
    const viewing = this.getViewingSessionId();
    let remaining = MAX_IDLE_JOURNAL_CHARS;
    let slots = MAX_IDLE_JOURNALS;
    // Walk from the most recent switch. Never evict a live owner in the
    // view handoff window, a background turn or an unconfirmed projection.
    for (const [sid, rows] of [...this.bySession].reverse()) {
      if (sid === viewing || sid === this.messagesOwnerSessionId ||
          sid === this.loadingSessionId || sid === "__draft__") continue;
      const disk = this.diskSnapshots.get(rows);
      if (disk?.id !== sid) continue;
      const live = sessionLiveMapStore.getSnapshot(sid);
      if (live && isSessionBusy(live.state)) continue;
      if (slots > 0 && disk.chars <= remaining) {
        slots--;
        remaining -= disk.chars;
      } else {
        this.bySession.delete(sid);
        this.hydratedSessionIds.delete(sid);
        for (const notify of this.evictionListeners) notify(sid);
      }
    }
  }

  deleteSession(sessionId: string): void {
    cancelSessionJournalPoll(sessionId);
    this.bySession.forget(sessionId);
    this.hydratedSessionIds.delete(sessionId);
    if (this.loadingSessionId === sessionId) {
      this.loadingSessionId = null;
    }
    if (this.messagesOwnerSessionId === sessionId) {
      this.commitViewing([], { forceStructural: true, ownerSessionId: null });
    } else {
      this.syncJournalMeta();
    }
  }

  /** Test / hot-reload reset. */
  resetForTests(): void {
    if (this.contentThrottleTimer != null) {
      clearTimeout(this.contentThrottleTimer);
      this.contentThrottleTimer = null;
    }
    this.contentNotifyQueued = false;
    this.messages = [];
    this.messagesOwnerSessionId = null;
    this.hydratedSessionIds.clear();
    this.loadingSessionId = null;
    this.meta = {
      length: 0,
      lastUserId: null,
      hasError: false,
      hasStreamingAssistant: false,
      tailId: null,
      structuralRev: 0,
      journalLoading: false,
      journalHydrated: false,
    };
    this.bySession.clear();
    this.bySession.deleted.clear();
    this.viewingSessionId = null;
    this.viewingIdResolver = null;
  }
}

/** App-wide singleton (one desktop window = one viewing transcript). */
export const sessionTranscriptStore = new SessionTranscriptStore();
