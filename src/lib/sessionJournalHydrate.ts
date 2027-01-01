/**
 * Open-session journal pipeline: disk rows → painted transcript.
 *
 * Rapid-switch abort is the caller's `stillThisOpen()`. This module owns
 * map / prefer / weave / busy-streaming / fence strip / attachment refine /
 * reconcile equality — not chrome, composer, or warm-connect.
 */
import * as api from "@/lib/api";
import {
  applyResolvedSessionMedia,
  collectSessionRelativeMediaRefs,
  isDisplayableAttachmentPath,
} from "@/lib/attachments";
import { extractAutomationPayload } from "@/lib/automationSetup";
import { parseScheduledUserContent } from "@/lib/automations";
import {
  restoreContextUsageForSession,
  type ContextUsageState,
} from "@/lib/contextUsage";
import {
  mapStoredMessagesToChat,
  type StoredJournalMessage,
} from "@/lib/mapStoredMessages";
import {
  sessionChangesFromMessages,
  type SessionFileChange,
} from "@/lib/sessionChanges";
import { sessionJournalLooksUnchanged } from "@/lib/sessionOpenSwitch";
import {
  ensureBusyTurnStreaming,
  preferSessionMessages,
  upgradeMessagesFromJournal,
  weaveToolsIntoAssistantSegments,
  type ChatMessage,
  type SessionState,
} from "@/lib/session";
import { isHostPromptId } from "./session/toolIdentity";
import { sessionTranscriptStore } from "@/lib/sessionTranscriptStore";
import { seedSessionJournalPoll, wantsJournalRevision } from "./sessionJournalPoll";
import {
  SESSION_JOURNAL_LOAD_TIMEOUT_MS,
  isSessionJournalTimeoutError,
  withJournalLoadDeadline,
} from "./sessionJournalTimeout";

export type JournalIo = {
  isTauri: () => boolean;
  journalSnapshot?: (id: string) => Promise<api.JournalPollResult>;
  sessionMessages: (
    id: string,
    opts: { reconcile: boolean },
  ) => Promise<StoredJournalMessage[]>;
  sessionResolveRelativeMedia: (
    id: string,
    rels: string[],
  ) => Promise<Array<{ path: string; name?: string; isDir?: boolean }>>;
  pathsClassify: (
    paths: string[],
  ) => Promise<
    Array<{ path: string; name: string; isDir: boolean; exists?: boolean }>
  >;
};

export type PathClassify = {
  path: string;
  name: string;
  isDir: boolean;
  exists?: boolean;
};

export type HydrateSessionJournalResult = {
  status: "applied" | "aborted" | "failed" | "timed_out";
  /** True when deferred reconcile projected the same ids (no second paint). */
  unchanged?: boolean;
  painted: ChatMessage[];
  changesFromHistory: SessionFileChange[];
  scheduledFromJournal: boolean;
  usage: ContextUsageState;
  refinePromise?: Promise<void>;
};

export { SESSION_JOURNAL_LOAD_TIMEOUT_MS };

const defaultIo: JournalIo = {
  isTauri: () => api.isTauri(),
  journalSnapshot: (id) => api.pollSessionJournal(id, ""),
  sessionMessages: (id, opts) => api.sessionMessages(id, opts),
  sessionResolveRelativeMedia: (id, rels) =>
    api.sessionResolveRelativeMedia(id, rels),
  pathsClassify: (paths) => api.pathsClassify(paths),
};

async function readJournal(io: JournalIo, id: string, reconcile: boolean, withRevision: boolean) {
  if (withRevision && !reconcile && io.isTauri() && io.journalSnapshot) {
    // Same non-reconciling read as before, with the exact disk revision.
    // Missing or malformed files require the ordinary open/recovery path.
    const result = await io.journalSnapshot(id).catch(() => null);
    if (result?.messages && result.appendedTo == null) {
      return { stored: result.messages, revision: result.revision };
    }
  }
  return { stored: await io.sessionMessages(id, { reconcile }), revision: "" };
}

/** Strip grok-automation fences from assistant bodies for display. */
export function stripAutomationFences(rows: ChatMessage[]): ChatMessage[] {
  return rows.map((m) => {
    if (m.role !== "assistant" || !m.content) return m;
    const { cleanText } = extractAutomationPayload(m.content);
    return cleanText === m.content ? m : { ...m, content: cleanText };
  });
}

export function journalHasScheduledUser(
  rows: readonly ChatMessage[],
): boolean {
  return rows.some(
    (m) => m.role === "user" && !!parseScheduledUserContent(m.content || ""),
  );
}

/**
 * Map stored journal → UI rows: prefer in-memory cache, weave tools, mark
 * the busy turn streaming so reload does not look idle mid-turn.
 */
export function projectJournalToChat(opts: {
  stored: StoredJournalMessage[];
  cached: ChatMessage[] | undefined;
  liveState: SessionState | string | null | undefined;
}): ChatMessage[] {
  return projectJournal(opts, opts.cached).chosen;
}

function projectJournal(opts: Parameters<typeof projectJournalToChat>[0], initial?: ChatMessage[]) {
  const mapped = mapStoredMessagesToChat(opts.stored);
  let preferred = preferSessionMessages(opts.cached, mapped);
  let liveState = opts.liveState;
  // A reply can finish while IPC is outstanding. The normal completed-chat
  // preference would replace that same ID with an older disk row, then mark
  // it streaming again using the state captured at the start of the read.
  if (opts.cached?.length && opts.cached !== initial) {
    const before = new Map<string, ChatMessage>();
    for (const row of initial ?? []) {
      if (row.role === "assistant") before.set(row.id, row);
    }
    const recent = new Map<string, ChatMessage>();
    for (const row of opts.cached) {
      if (row.role === "assistant" && before.get(row.id) !== row) recent.set(row.id, row);
    }
    if (recent.size) {
      let latestChanged = false;
      preferred = preferred.map(row => {
        if (row.role !== "assistant") return row;
        const live = recent.get(row.id);
        latestChanged = !!live;
        if (!live || live === row || live.streaming || live.isError || row.isError) return live ?? row;
        // An advancing journal may fill a missing stream suffix. An echo
        // of the pre-read text must not undo a shorter final correction.
        return row.content !== before.get(row.id)?.content &&
          row.content.length > live.content.length && row.content.startsWith(live.content)
          ? upgradeMessagesFromJournal([live], [row])[0]!
          : live;
      });
      if (latestChanged) liveState = undefined;
    }
  }
  // Check provenance before weaving tools, which creates new assistant rows.
  // A completed live cache often yields the exact disk rows in a new array.
  const fromDisk = preferred === mapped || (preferred.length === mapped.length &&
    preferred.every((row, index) => row === mapped[index]));
  const chosen = ensureBusyTurnStreaming(
    weaveToolsIntoAssistantSegments(preferred), liveState,
  );
  return { chosen, fromDisk, mapped };
}

/**
 * Partial-fork follow-up: Host already cut the child journal. Disk is
 * authoritative — never prefer/merge the in-memory cache, which can still
 * hold the parent's later turns.
 */
export function projectTrimmedJournalToChat(
  stored: StoredJournalMessage[],
): ChatMessage[] {
  return stripAutomationFences(
    weaveToolsIntoAssistantSegments(mapStoredMessagesToChat(stored)),
  );
}

/**
 * Drop missing local thumbs; keep http(s); on classify failure keep only
 * displayable paths. Relative-media resolve is applied first when present.
 */
export function refineJournalAttachments(
  rows: ChatMessage[],
  opts: {
    resolved: Array<{ path: string; name: string; isDir: boolean }>;
    classifyByPath: Map<string, PathClassify> | null;
    classifyFailed: boolean;
  },
): ChatMessage[] {
  let next = opts.resolved.length
    ? applyResolvedSessionMedia(rows, opts.resolved)
    : rows;
  if (opts.classifyByPath) {
    const byPath = opts.classifyByPath;
    next = next.map((msg) => {
      if (!msg.attachments?.length) return msg;
      const nextAtts = msg.attachments
        .map((a) => {
          if (!isDisplayableAttachmentPath(a.path)) return null;
          const remote = /^https?:\/\//i.test(a.path);
          const c = byPath.get(a.path);
          if (remote) {
            return c
              ? { path: c.path, name: c.name, isDir: c.isDir }
              : a;
          }
          if (c && !c.exists) return null;
          return c ? { path: c.path, name: c.name, isDir: c.isDir } : a;
        })
        .filter((a): a is NonNullable<typeof a> => a != null);
      return {
        ...msg,
        attachments: nextAtts.length ? nextAtts : undefined,
      };
    });
  } else if (opts.classifyFailed) {
    next = next.map((msg) => {
      if (!msg.attachments?.length) return msg;
      const nextAtts = msg.attachments.filter((a) =>
        isDisplayableAttachmentPath(a.path),
      );
      return {
        ...msg,
        attachments: nextAtts.length ? nextAtts : undefined,
      };
    });
  }
  return next;
}

async function refinePaintedJournal(opts: {
  sessionId: string;
  source: ChatMessage[];
  stillThisOpen: () => boolean;
  io: JournalIo;
  store: typeof sessionTranscriptStore;
}): Promise<void> {
  const { sessionId, source, stillThisOpen, io, store } = opts;
  const rels = io.isTauri() ? collectSessionRelativeMediaRefs(source) : [];
  let resolved: Array<{ path: string; name: string; isDir: boolean }> = [];
  if (rels.length) {
    try {
      const list = await io.sessionResolveRelativeMedia(sessionId, rels);
      resolved = list.map((a) => ({
        path: a.path,
        name: a.name || a.path.split(/[/\\]/).pop() || a.path,
        isDir: !!a.isDir,
      }));
    } catch {
      /* ignore */
    }
  }
  const pathSource = resolved.length
    ? applyResolvedSessionMedia(source, resolved)
    : source;
  const allPaths = pathSource.flatMap(
    (m) => m.attachments?.map((a) => a.path) ?? [],
  );
  let classifyByPath: Map<string, PathClassify> | null = null;
  let classifyFailed = false;
  if (allPaths.length && io.isTauri()) {
    try {
      const list = await io.pathsClassify(allPaths);
      if (list.length) {
        classifyByPath = new Map(list.map((c) => [c.path, c]));
      }
    } catch {
      classifyFailed = true;
    }
  } else if (allPaths.length) {
    classifyFailed = true;
  }
  if (!resolved.length && !classifyByPath && !classifyFailed) return;
  // An older classification must not recreate an evicted or rewound chat.
  if (!stillThisOpen() || store.wasDeleted(sessionId)) return;
  const latest = store.getCached(sessionId);
  if (!latest) return;
  const next = refineJournalAttachments(latest, {
    resolved,
    classifyByPath,
    classifyFailed,
  });
  const stripped = stripAutomationFences(next);
  store.setMessages(stripped);
  store.rememberDiskSnapshot(sessionId, latest, stripped);
}

/** A sidebar return can already be painted while its disk read is in flight.
 * Reconcile only the completed part. A new host prompt must start exactly
 * after the untouched cache; never cut through a stream or an interjection. */
function repairWarmJournal(
  initial: ChatMessage[], current: ChatMessage[] | undefined, projected: ChatMessage[], disk: ChatMessage[],
) {
  let end = projected.length;
  if (current !== initial) {
    const next = current?.[initial.length];
    if (!next || next.role !== "user" || next.marker === "interjection" || !isHostPromptId(next.id) ||
        !initial.every((row, i) => current?.[i] === row)) return;
    end = projected.findIndex(row => row.id === next.id);
    if (end <= 0) return;
  }
  const head = end === projected.length ? projected : projected.slice(0, end);
  if (head.some(row => row.streaming)) return;
  const repaired = upgradeMessagesFromJournal(head, weaveToolsIntoAssistantSegments(disk));
  const chosen = repaired === head ? projected : repaired.concat(projected.slice(end));
  return { chosen, prefix: { disk, length: repaired.length } };
}

export async function hydrateSessionJournal(opts: {
  sessionId: string;
  sessionScheduled: boolean;
  stillThisOpen: () => boolean;
  liveState: SessionState | string | null | undefined;
  reconcile?: boolean;
  /** Override journal-load deadline (tests). Default: SESSION_JOURNAL_LOAD_TIMEOUT_MS. */
  loadTimeoutMs?: number;
  io?: JournalIo;
  store?: typeof sessionTranscriptStore;
}): Promise<HydrateSessionJournalResult> {
  const io = opts.io ?? defaultIo;
  const store = opts.store ?? sessionTranscriptStore;
  const sessionId = opts.sessionId;
  const reconcile = opts.reconcile === true;
  const emptyUsage = restoreContextUsageForSession(sessionId, []);
  const loadTimeoutMs = opts.loadTimeoutMs ?? SESSION_JOURNAL_LOAD_TIMEOUT_MS;
  const initial = store.getCached(sessionId);

  try {
    const { stored, revision } = await withJournalLoadDeadline(
      readJournal(io, sessionId, reconcile, !reconcile && wantsJournalRevision(initial)),
      loadTimeoutMs,
    );
    if (!opts.stillThisOpen() || store.wasDeleted(sessionId)) {
      // Warm an abandoned open only if a newer send/rewind has not replaced
      // the cache during the read. Deferred reconciles always drop.
      if (!reconcile && !store.wasDeleted(sessionId) && initial === store.getCached(sessionId)) {
        try {
          const mappedEarly = mapStoredMessagesToChat(stored);
          const early = preferSessionMessages(initial, mappedEarly);
          store.cacheSession(sessionId, early);
          store.finishJournalLoad(sessionId);
          store.rememberDiskSnapshot(sessionId, initial, early);
        } catch {
          store.abortJournalLoad(sessionId);
        }
      }
      return {
        status: "aborted",
        painted: store.getCached(sessionId) ?? [],
        changesFromHistory: [],
        scheduledFromJournal: false,
        usage: emptyUsage,
      };
    }

    const cachedBeforePaint = store.getCached(sessionId);
    const { chosen: projected, fromDisk, mapped } = projectJournal({
      stored,
      cached: cachedBeforePaint,
      liveState: opts.liveState,
    }, initial);
    const warm = revision && !fromDisk && initial?.length
      ? repairWarmJournal(initial, cachedBeforePaint, projected, mapped)
      : undefined;
    const chosen = warm?.chosen ?? projected;

    if (
      reconcile &&
      sessionJournalLooksUnchanged(store.getCached(sessionId), chosen)
    ) {
      // The cheap no-paint test only checks ids. Certify actual rows separately.
      if (fromDisk && cachedBeforePaint) {
        store.confirmJournalSnapshot(sessionId, cachedBeforePaint, chosen);
      }
      return {
        status: "applied",
        unchanged: true,
        painted: store.getCached(sessionId) ?? chosen,
        changesFromHistory: [],
        scheduledFromJournal: false,
        usage: restoreContextUsageForSession(
          sessionId,
          store.getCached(sessionId) ?? chosen,
        ),
      };
    }

    store.cacheSession(sessionId, chosen);
    const stripped = stripAutomationFences(chosen);
    store.setMessages(stripped);
    if (!reconcile) store.finishJournalLoad(sessionId);
    store.rememberDiskSnapshot(sessionId, fromDisk ? undefined : cachedBeforePaint, stripped);
    if (fromDisk && revision) seedSessionJournalPoll(sessionId, revision, stripped);
    if (warm) seedSessionJournalPoll(sessionId, revision, stripped, warm.prefix);
    // A host prompt can arrive before the first snapshot. Reuse only the
    // exact disk rows, never the prompt itself or a mixed/optimistic cache.
    if (revision && !initial?.length && cachedBeforePaint?.length === 1 &&
        mapped.length && stripped.length === mapped.length + 1) {
      const prompt = cachedBeforePaint[0]!;
      if (prompt === stripped[mapped.length] && prompt.role === "user" &&
          !prompt.marker && !prompt.streaming && !prompt.isError && isHostPromptId(prompt.id) &&
          mapped.every((row, i) => row === stripped[i] && row.id !== prompt.id)) {
        seedSessionJournalPoll(sessionId, revision, stripped, { disk: mapped, length: mapped.length });
      }
    }

    const refinePromise = reconcile
      ? undefined
      : refinePaintedJournal({
          sessionId,
          source: store.getCached(sessionId) ?? chosen,
          stillThisOpen: opts.stillThisOpen,
          io,
          store,
        });

    return {
      status: "applied",
      painted: stripped,
      changesFromHistory: sessionChangesFromMessages(chosen),
      scheduledFromJournal:
        !opts.sessionScheduled && journalHasScheduledUser(chosen),
      usage: restoreContextUsageForSession(sessionId, stripped),
      refinePromise,
    };
  } catch (err) {
    const timedOut = isSessionJournalTimeoutError(err);
    const status = timedOut ? "timed_out" : "failed";
    if (timedOut) {
      console.warn("[session] journal_load_timeout", {
        sessionId,
        reconcile,
        budgetMs: loadTimeoutMs,
      });
    } else {
      console.warn("[session] journal_load_failed", {
        sessionId,
        reconcile,
        error: err instanceof Error ? err.message : String(err),
      });
    }
    if (reconcile) {
      return {
        status,
        painted: store.getCached(sessionId) ?? [],
        changesFromHistory: [],
        scheduledFromJournal: false,
        usage: emptyUsage,
      };
    }
    if (!opts.stillThisOpen() || store.wasDeleted(sessionId)) {
      store.abortJournalLoad(sessionId);
      return {
        status: "aborted",
        painted: store.getCached(sessionId) ?? [],
        changesFromHistory: [],
        scheduledFromJournal: false,
        usage: emptyUsage,
      };
    }
    const cached = store.getCached(sessionId) ?? [];
    // Keep cached transcript visible; clear loading so the user can retry.
    store.setMessages(cached);
    store.finishJournalLoad(sessionId);
    return {
      status,
      painted: cached,
      changesFromHistory: [],
      scheduledFromJournal: false,
      usage: restoreContextUsageForSession(sessionId, cached),
    };
  }
}
