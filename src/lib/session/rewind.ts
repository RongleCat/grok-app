import {
  mergeAttachments,
  parseAttachmentsFromContent,
} from "../attachments";
import { localPathIdentity } from "../pathNormalize";
import type { ChatMessage, MessageSegment, MessageToolSegment, SessionState } from "./types";
import { repairJournalTools } from "./toolJournalRepair";
import { toolTurnId } from "./toolIdentity";
import { isInjectedPromptMarker, isTurnPromptMessage, lastUserRowIndex } from "./types";
import {
  buildSegmentsFromLegacy,
  contentLooksLikeThought,
  syncContentIntoSegments,
} from "./segments";

export function truncateBeforeLastUser(messages: ChatMessage[]): ChatMessage[] {
  let cut = messages.length;
  for (let i = messages.length - 1; i >= 0; i--) {
    if (isTurnPromptMessage(messages[i])) {
      cut = i;
      break;
    }
  }
  return messages.slice(0, cut);
}

/**
 * Id of the last non-streaming assistant message in the current (last user) turn.
 * Used to gate regenerate-last-reply UI.
 */
export function lastRegenerableAssistantId(
  messages: ChatMessage[],
): string | null {
  let lastUserIdx = -1;
  for (let i = messages.length - 1; i >= 0; i--) {
    if (isTurnPromptMessage(messages[i])) {
      lastUserIdx = i;
      break;
    }
  }
  if (lastUserIdx < 0) return null;

  let lastAssistantId: string | null = null;
  for (let i = lastUserIdx + 1; i < messages.length; i++) {
    const m = messages[i]!;
    if (m.role === "assistant" && !m.streaming) {
      lastAssistantId = m.id;
    }
  }
  return lastAssistantId;
}

/** True when `assistantId` is the regenerable last assistant for the last user turn. */
export function canRegenerateAssistant(
  messages: ChatMessage[],
  assistantId: string,
): boolean {
  return lastRegenerableAssistantId(messages) === assistantId;
}

/** Number of user-role messages (0-based prompt index length). */
export function countUserPrompts(messages: ChatMessage[]): number {
  return messages.reduce((n, m) => (isTurnPromptMessage(m) ? n + 1 : n), 0);
}

/**
 * 0-based user prompt index for a message id, or `-1` when not a user message.
 */
export function userPromptIndexOf(
  messages: ChatMessage[],
  messageId: string,
): number {
  let idx = 0;
  for (const m of messages) {
    if (!isTurnPromptMessage(m)) continue;
    if (m.id === messageId) return idx;
    idx += 1;
  }
  return -1;
}

/**
 * 0-based user-prompt index of the turn that contains `messageId`, or -1.
 * Prompt rows map to themselves; assistant/tool/interjection map to the
 * nearest preceding real user prompt (`isTurnPromptMessage`).
 */
export function userPromptIndexContaining(
  messages: ChatMessage[],
  messageId: string,
): number {
  let lastPrompt = -1;
  let idx = -1;
  for (const m of messages) {
    if (isTurnPromptMessage(m)) {
      idx += 1;
      lastPrompt = idx;
    }
    if (m.id === messageId) return lastPrompt;
  }
  return -1;
}

/**
 * End index (exclusive) of the full turn for `userPromptIndex` (0-based).
 * A turn = that user message + following non-user rows until the next user.
 * Returns `-1` when the index is out of range.
 */
export function endIndexThroughUserPrompt(
  messages: ChatMessage[],
  userPromptIndex: number,
): number {
  let userI = 0;
  for (let i = 0; i < messages.length; i++) {
    if (!isTurnPromptMessage(messages[i])) continue;
    if (userI === userPromptIndex) {
      let j = i + 1;
      while (j < messages.length && !isTurnPromptMessage(messages[j])) j += 1;
      return j;
    }
    userI += 1;
  }
  return -1;
}

/**
 * Keep messages through the end of the turn for `userPromptIndex` (0-based).
 * Matches ACP `/rewind` semantics: discard everything **after** the selected turn.
 * Returns a copy; empty when index is out of range.
 */
export function truncateThroughUserPrompt(
  messages: ChatMessage[],
  userPromptIndex: number,
): ChatMessage[] {
  const end = endIndexThroughUserPrompt(messages, userPromptIndex);
  if (end < 0) return [];
  return messages.slice(0, end);
}

/** True when journal has rows after the selected user turn (something to drop). */
export function canRewindToUserPrompt(
  messages: ChatMessage[],
  userPromptIndex: number,
): boolean {
  const end = endIndexThroughUserPrompt(messages, userPromptIndex);
  return end >= 0 && end < messages.length;
}

/**
 * Prompt index to **keep** when the user clicks rewind on a user bubble.
 *
 * - Older bubbles: keep that full turn, drop everything after (CLI `/rewind`).
 * - Last bubble: undo that turn (CLI `/undo`) — keep the previous prompt, or
 *   `null` when this is the only user turn (drop last / empty the chat).
 */
export function rewindKeepPromptIndex(
  messages: ChatMessage[],
  clickedUserPromptIndex: number,
): number | null {
  if (clickedUserPromptIndex < 0) return null;
  if (canRewindToUserPrompt(messages, clickedUserPromptIndex)) {
    return clickedUserPromptIndex;
  }
  if (clickedUserPromptIndex === 0) return null;
  return clickedUserPromptIndex - 1;
}

/** Same keep-index rule from a disk rewind-point count (not the UI cache). */
export function rewindKeepPromptIndexFromCount(
  clickedUserPromptIndex: number,
  userCount: number,
): number | null {
  if (clickedUserPromptIndex < 0 || clickedUserPromptIndex >= userCount) {
    return null;
  }
  if (clickedUserPromptIndex < userCount - 1) return clickedUserPromptIndex;
  if (clickedUserPromptIndex === 0) return null;
  return clickedUserPromptIndex - 1;
}

export type RewindPointLike = {
  promptIndex: number;
  messageId?: string | null;
};

/** Prefer Host journal points so UI cache bubbles after an agent restart
 * cannot send a Host index the live agent session does not have (#1216). */
export async function resolveRewindKeepForUserMessage(input: {
  messageId: string;
  messages: ChatMessage[];
  loadPoints?: () => Promise<RewindPointLike[]>;
}): Promise<{ keep: number | null; reason: "ok" | "unavailable" | "missing" }> {
  if (input.loadPoints) {
    try {
      const points = await input.loadPoints();
      const hit = points.find((p) => p.messageId === input.messageId);
      if (!hit) return { keep: null, reason: "unavailable" };
      return {
        keep: rewindKeepPromptIndexFromCount(hit.promptIndex, points.length),
        reason: "ok",
      };
    } catch {
      /* local journal index */
    }
  }
  const idx = userPromptIndexOf(input.messages, input.messageId);
  if (idx < 0) return { keep: null, reason: "missing" };
  return { keep: rewindKeepPromptIndex(input.messages, idx), reason: "ok" };
}

/**
 * First discarded user prompt after a rewind — restore into the composer
 * so the user can edit and send again instead of losing the text.
 *
 * - `keepPromptIndex == null` (drop last / empty chat): last user prompt.
 * - Keep index K: first user prompt after that turn.
 * - Nothing discarded, or only assistant/tool rows dropped: null.
 */
export type RewindComposerRestore = {
  text: string;
  attachments: Array<{ path: string; name: string; isDir: boolean }>;
};

export function rewindComposerRestore(
  messages: ChatMessage[],
  keepPromptIndex: number | null,
): RewindComposerRestore | null {
  const fromUser = (m: ChatMessage): RewindComposerRestore | null => {
    const text = m.content ?? "";
    const attachments = (m.attachments ?? []).map((a) => ({
      path: a.path,
      name: a.name,
      isDir: !!a.isDir,
    }));
    if (!text.trim() && attachments.length === 0) return null;
    return { text, attachments };
  };

  if (keepPromptIndex == null) {
    for (let i = messages.length - 1; i >= 0; i--) {
      const m = messages[i];
      if (m && isTurnPromptMessage(m)) return fromUser(m);
    }
    return null;
  }

  const end = endIndexThroughUserPrompt(messages, keepPromptIndex);
  if (end < 0 || end >= messages.length) return null;
  for (let i = end; i < messages.length; i++) {
    const m = messages[i];
    if (m && isTurnPromptMessage(m)) return fromUser(m);
  }
  return null;
}

export interface LocalRewindPoint {
  promptIndex: number;
  messageId: string;
  preview: string;
}

/** Build rewind points from the local journal (one per user prompt). */
export function localRewindPoints(
  messages: ChatMessage[],
  opts?: { previewMax?: number },
): LocalRewindPoint[] {
  const max = opts?.previewMax ?? 80;
  const out: LocalRewindPoint[] = [];
  let idx = 0;
  for (const m of messages) {
    if (!isTurnPromptMessage(m)) continue;
    const raw = (m.content || "").replace(/\s+/g, " ").trim();
    const preview =
      raw.length > max ? `${raw.slice(0, Math.max(1, max - 1))}…` : raw || "…";
    out.push({ promptIndex: idx, messageId: m.id, preview });
    idx += 1;
  }
  return out;
}

/**
 * Messages for a forked session: through optional user prompt (full turn), or full history.
 * Remaps ids by default so the fork is independent of the source journal.
 */
export function forkMessages(
  messages: ChatMessage[],
  options?: {
    throughUserPromptIndex?: number | null;
    remapIds?: boolean;
    idPrefix?: string;
  },
): ChatMessage[] {
  const through = options?.throughUserPromptIndex;
  const sliced =
    through == null || through === undefined
      ? messages.slice()
      : truncateThroughUserPrompt(messages, through);
  const remap = options?.remapIds !== false;
  if (!remap) {
    return sliced.map((m) => ({
      ...m,
      streaming: false,
      thoughtPhases: m.thoughtPhases ? [...m.thoughtPhases] : undefined,
      segments: m.segments ? m.segments.map((s) => ({ ...s })) : undefined,
      attachments: m.attachments
        ? m.attachments.map((a) => ({ ...a }))
        : undefined,
    }));
  }
  const prefix = options?.idPrefix ?? `fork-${Date.now().toString(36)}`;
  return sliced.map((m, i) => ({
    ...m,
    id: `${prefix}-${i}-${m.id}`,
    streaming: false,
    thoughtPhases: m.thoughtPhases ? [...m.thoughtPhases] : undefined,
    segments: m.segments ? m.segments.map((s) => ({ ...s })) : undefined,
    attachments: m.attachments
      ? m.attachments.map((a) => ({ ...a }))
      : undefined,
  }));
}

/** Default fork title from source title. */
export function forkSessionTitle(sourceTitle: string | undefined | null): string {
  const base = (sourceTitle || "").trim() || "chat";
  if (/^fork of\b/i.test(base)) return base;
  return `Fork of ${base}`;
}

/** Client-only ids from optimistic send UI (`u-171…`, `a-pending-…`, etc.). */
export function isClientOptimisticId(id: string): boolean {
  return (
    /^u-\d+$/.test(id) ||
    id.startsWith("u-auto-") ||
    id.startsWith("u-batch-") ||
    id.startsWith("a-pending-") ||
    /^a-\d+$/.test(id) ||
    /^t-\d+$/.test(id)
  );
}

/** Drop client optimistic shells (keep host UUIDs and tool-* journal rows). */
export function stripClientOptimistic(
  messages: ChatMessage[],
): ChatMessage[] {
  return messages.filter((m) => !isClientOptimisticId(m.id));
}

/**
 * Peel trailing sole-line `@/abs/path` dual-write off a user bubble and fold
 * those paths into structured attachments. Host journal stores both; the
 * optimistic composer row only has the display body + cards.
 */
export function stripUserAttachmentRefs(message: ChatMessage): ChatMessage {
  if (message.role !== "user") return message;
  const parsed = parseAttachmentsFromContent(message.content ?? "");
  const merged = mergeAttachments(parsed.attachments, message.attachments ?? []);
  const nextContent = parsed.text;
  const sameText = nextContent === (message.content ?? "");
  const sameAtts =
    merged.length === (message.attachments?.length ?? 0) &&
    merged.every((a, i) => a.path === message.attachments?.[i]?.path);
  if (sameText && sameAtts) return message;
  return {
    ...message,
    content: nextContent,
    attachments: merged.length ? merged : message.attachments,
  };
}

/**
 * Match optimistic `u-${ts}` rows to the host UUID even when journal
 * dual-wrote `@/path` lines the composer never showed.
 */
export function userBubbleDedupeKey(message: ChatMessage): string {
  const parsed = parseAttachmentsFromContent(message.content ?? "");
  // Windows composers may keep CRLF; Host journal normalizes to LF.
  const text = parsed.text.replace(/\r\n/g, "\n").replace(/\r/g, "\n").trim();
  const paths = new Set<string>();
  for (const a of message.attachments ?? []) {
    const key = localPathIdentity(a.path);
    if (key) paths.add(key);
  }
  for (const a of parsed.attachments) {
    const key = localPathIdentity(a.path);
    if (key) paths.add(key);
  }
  return `${text}\n---\n${[...paths].sort().join("\n")}`;
}

export const EMPTY_USER_KEY = "\n---\n";

/**
 * Remove optimistic user/pending-assistant rows that host journal already
 * replaced under a different id (same body). Fixes: switch away after a turn
 * completes → switch back → first user bubble duplicated at the end.
 *
 * Optimistic users are **replaced in place** by the host row (not dropped then
 * left at the tail), so order stays U → A → … instead of A → … → U.
 */
export function reconcileOptimisticDuplicates(
  messages: ChatMessage[],
): ChatMessage[] {
  const realUsersByContent = new Map<string, ChatMessage>();
  for (const m of messages) {
    if (m.role === "user" && !isClientOptimisticId(m.id)) {
      const key = userBubbleDedupeKey(m);
      if (key === EMPTY_USER_KEY) continue;
      if (!realUsersByContent.has(key)) {
        realUsersByContent.set(key, stripUserAttachmentRefs(m));
      }
    }
  }
  const hasHostAssistant = messages.some(
    (m) =>
      m.role === "assistant" &&
      !isClientOptimisticId(m.id) &&
      !m.id.startsWith("a-pending-"),
  );
  const placedRealUserIds = new Set<string>();
  const out: ChatMessage[] = [];

  for (const m of messages) {
    if (m.role === "user" && isClientOptimisticId(m.id)) {
      const real = realUsersByContent.get(userBubbleDedupeKey(m));
      if (real) {
        if (!placedRealUserIds.has(real.id)) {
          out.push(real);
          placedRealUserIds.add(real.id);
        }
        continue;
      }
      out.push(m);
      continue;
    }
    if (m.role === "user" && !isClientOptimisticId(m.id)) {
      if (placedRealUserIds.has(m.id)) continue;
      out.push(stripUserAttachmentRefs(m));
      placedRealUserIds.add(m.id);
      continue;
    }
    if (m.id.startsWith("a-pending-")) {
      if (!m.streaming) continue;
      if (hasHostAssistant) continue;
      out.push(m);
      continue;
    }
    out.push(m);
  }
  return out;
}

/**
 * Snapshot the thread being navigated away from.
 *
 * Never replaces a populated cache with an empty view: the workbench can be
 * mid-clear (or was never painted, because the send belonged to a chat the user
 * had already left) while the cache still holds that turn's real bubbles.
 * Clobbering it there is how a user prompt went missing from the cache and had
 * to be recovered from disk on the next open.
 */
export function snapshotOutgoingMessages(
  cached: ChatMessage[] | undefined,
  viewed: ChatMessage[],
): ChatMessage[] {
  if (viewed.length) return viewed;
  return cached?.length ? cached : viewed;
}

/**
 * When reopening a session, prefer the in-memory cache over disk if the cache
 * is ahead (optimistic user bubble, partial stream). If disk has messages the
 * cache lacks (e.g. Remote IM appends), merge by id so IM turns are never lost.
 *
 * After a turn completes (nothing streaming), disk is the base of truth and
 * client optimistic ids must not reappear as trailing duplicates.
 */
export function preferSessionMessages(
  cached: ChatMessage[] | undefined,
  stored: ChatMessage[],
): ChatMessage[] {
  if (!cached?.length) return stored;
  if (!stored.length) return cached;

  if (cached.some((m) => m.streaming)) {
    // Keep streaming cache; fold disk-only rows (Remote IM); drop optimistic
    // duplicates already persisted under host UUIDs.
    return reconcileOptimisticDuplicates(
      mergeSessionMessagesById(cached, stored),
    );
  }

  // Completed: prefer cache when it has live-interleaved tool segments that
  // disk cannot represent yet; otherwise disk is authoritative.
  const cacheHasLiveToolSegs = cached.some(
    (m) =>
      m.role === "assistant" &&
      m.segments?.some((s) => s.kind === "tool"),
  );
  const storedHasLiveToolSegs = stored.some(
    (m) =>
      m.role === "assistant" &&
      m.segments?.some((s) => s.kind === "tool"),
  );

  if (cacheHasLiveToolSegs && !storedHasLiveToolSegs) {
    return reconcileOptimisticDuplicates(
      mergeSessionMessagesById(cached, stored),
    );
  }

  // Disk base + non-optimistic cache-only extras (never reattach u-${ts}).
  return reconcileOptimisticDuplicates(
    mergeSessionMessagesById(stored, stripClientOptimistic(cached)),
  );
}

/**
 * Last non-error assistant after the last user prompt (current turn body).
 */
function lastTurnAssistantIndex(messages: ChatMessage[]): number {
  const lastUser = lastUserRowIndex(messages);
  for (let i = messages.length - 1; i > lastUser; i--) {
    const m = messages[i]!;
    if (m.role === "assistant" && !m.isError) return i;
  }
  return -1;
}

/** User prompts that start a turn (skip mid-turn 引导). */
function promptUserCount(messages: ChatMessage[]): number {
  let n = 0;
  for (const m of messages) {
    if (m.role === "user" && !isInjectedPromptMarker(m.marker)) n += 1;
  }
  return n;
}

/**
 * Cross-id last-turn lift is only valid when journal has caught up to the
 * UI's last user prompt. Queue flush paints the next `u-*` + empty
 * `a-pending-*` while turn-1 rehydrate retries (400/900ms) still hold the
 * previous journal; copying that longer body onto the pending bubble then
 * makes turn-2 tokens look like a replay.
 */
export function canLiftJournalLastTurn(
  ui: ChatMessage[],
  journal: ChatMessage[],
): boolean {
  const current = ui[lastUserRowIndex(ui)];
  const stored = journal[lastUserRowIndex(journal)];
  if (!current || !stored) return !current && !stored;
  if (current.id === stored.id) return true;
  // External sends and interjections have their own stream boundary even
  // when grouped under one editable prompt. A stale read cannot supply a
  // different wake's reply, including repeated prompts with identical text.
  if (isInjectedPromptMarker(current.marker) || isInjectedPromptMarker(stored.marker)) {
    return false;
  }
  return promptUserCount(ui) === promptUserCount(journal) &&
    userBubbleDedupeKey(current) === userBubbleDedupeKey(stored);
}

/**
 * After a turn ends, lift any longer body/thought/attachments from the journal
 * into the live UI list (same id, or last-turn id-mismatch heal).
 *
 * Host stream coalesce can leave the bubble short of the journal when the last
 * IPC batch is dropped on force-end — reopening already recovered via disk;
 * this heals the open chat without a full remount.
 *
 * Cross-id heal: mid-turn reconcile can mint a new assistant UUID while the
 * live bubble still uses the stream id. Match the last turn's richest journal
 * body onto the UI's last assistant when it is strictly longer.
 * Skip when the UI already has a newer user prompt than disk (queued
 * follow-up painted during turn-1 rehydrate retries).
 */
export function upgradeMessagesFromJournal(
  ui: ChatMessage[],
  journal: ChatMessage[],
  repairedTools?: MessageToolSegment[],
): ChatMessage[] {
  if (!ui.length || !journal.length) return ui;
  const jById = new Map(journal.map((m) => [m.id, m] as const));
  let changed = false;
  const next = ui.map((m) => {
    // Scoped tools settle as a row and an inline segment together below.
    if (m.role === "tool" && toolTurnId(m.toolCallId ?? m.id)) return m;
    const j = jById.get(m.id);
    if (!j) return m;

    const uiContent = m.content ?? "";
    const jContent = j.content ?? "";
    const uiThought = m.thought ?? "";
    const jThought = j.thought ?? "";
    const liveThoughtAsBody = contentLooksLikeThought(uiContent, uiThought);
    const journalHasRealBody =
      !!jContent.trim() && !contentLooksLikeThought(jContent, jThought);
    const richerContent =
      jContent.length > uiContent.length ||
      (liveThoughtAsBody && journalHasRealBody && jContent !== uiContent);
    const richerThought = jThought.length > uiThought.length;
    const richerAtts =
      (j.attachments?.length ?? 0) > (m.attachments?.length ?? 0);
    const segsMissingBody =
      !!jContent.trim() &&
      !!m.segments?.length &&
      !m.segments.some(
        (s) =>
          s.kind === "content" &&
          (s.text.includes(jContent) || jContent.includes(s.text.trim())),
      );
    if (!richerContent && !richerThought && !richerAtts && !segsMissingBody) {
      return m;
    }

    changed = true;
    let out: ChatMessage = {
      ...m,
      content: richerContent ? jContent : uiContent,
      thought: richerThought ? jThought : m.thought,
      thoughtPhases: richerThought
        ? (j.thoughtPhases ?? m.thoughtPhases)
        : m.thoughtPhases,
      attachments: richerAtts ? j.attachments : m.attachments,
      // Mid-turn switch-back reconcile must not freeze a still-running
      // bubble (that stopped the thinking timer while the agent kept going).
      // Turn-end callers clear streaming on `ui` *before* this merge.
      streaming: !!m.streaming,
    };

    const hasLiveTools = out.segments?.some((s) => s.kind === "tool");
    if (!hasLiveTools) {
      out = {
        ...out,
        segments: buildSegmentsFromLegacy(
          out.content,
          out.thought,
          out.thoughtPhases,
        ),
      };
    } else {
      const segs = (out.segments ?? []).map((s) =>
        s.kind === "content" || s.kind === "thought" || s.kind === "tool"
          ? { ...s }
          : s,
      ) as MessageSegment[];
      if (richerContent) {
        let found = false;
        for (let i = segs.length - 1; i >= 0; i--) {
          if (segs[i]!.kind === "content") {
            segs[i] = { kind: "content", text: out.content };
            found = true;
            break;
          }
        }
        if (!found && out.content) {
          segs.push({ kind: "content", text: out.content });
        }
        out = { ...out, segments: segs };
      } else {
        out = {
          ...out,
          segments: syncContentIntoSegments(segs, out.content, out.thought),
        };
      }
    }
    return out;
  });

  // Last-turn cross-id heal (after per-id pass). Skip when the UI already
  // has a newer user prompt than disk — that's the queued follow-up, not
  // an id mismatch on the turn that just finished.
  const uiAsstIdx = lastTurnAssistantIndex(next);
  const jAsstIdx = lastTurnAssistantIndex(journal);
  if (
    uiAsstIdx >= 0 &&
    jAsstIdx >= 0 &&
    canLiftJournalLastTurn(next, journal)
  ) {
    const uiAsst = next[uiAsstIdx]!;
    const jAsst = journal[jAsstIdx]!;
    // Prefer the richest journal assistant in the same turn (not only the
    // last row — mid-status reconcile can trail a full stream row).
    let bestJ = jAsst;
    {
      const lastUser = lastUserRowIndex(journal);
      for (let i = lastUser + 1; i < journal.length; i++) {
        const m = journal[i]!;
        if (m.role !== "assistant" || m.isError) continue;
        if ((m.content ?? "").length > (bestJ.content ?? "").length) {
          bestJ = m;
        }
      }
    }
    const uiContent = uiAsst.content ?? "";
    const jContent = bestJ.content ?? "";
    const liveThoughtAsBody = contentLooksLikeThought(
      uiContent,
      uiAsst.thought,
    );
    const journalHasRealBody =
      !!jContent.trim() &&
      !contentLooksLikeThought(jContent, bestJ.thought);
    const shouldLift =
      jContent.length > uiContent.length ||
      (liveThoughtAsBody && journalHasRealBody && jContent !== uiContent);
    if (shouldLift) {
      changed = true;
      let out: ChatMessage = {
        ...uiAsst,
        content: jContent,
        thought:
          (bestJ.thought ?? "").length > (uiAsst.thought ?? "").length
            ? bestJ.thought
            : uiAsst.thought,
        leadFragments: bestJ.leadFragments ?? uiAsst.leadFragments,
        streaming: !!uiAsst.streaming,
      };
      const hasLiveTools = out.segments?.some((s) => s.kind === "tool");
      if (!hasLiveTools) {
        out = {
          ...out,
          segments: buildSegmentsFromLegacy(
            out.content,
            out.thought,
            out.thoughtPhases,
          ),
        };
      } else {
        const segs = (out.segments ?? []).map((s) =>
          s.kind === "content" || s.kind === "thought" || s.kind === "tool"
            ? { ...s }
            : s,
        ) as MessageSegment[];
        let found = false;
        for (let i = segs.length - 1; i >= 0; i--) {
          if (segs[i]!.kind === "content") {
            segs[i] = { kind: "content", text: jContent };
            found = true;
            break;
          }
        }
        if (!found && jContent) {
          segs.push({ kind: "content", text: jContent });
        }
        out = { ...out, segments: segs };
      }
      next[uiAsstIdx] = out;
    }
  }

  return repairJournalTools(changed ? next : ui, journal, repairedTools);
}

/**
 * Host `ready` for the turn that just finished. Freeze leftover streaming on
 * older rows, but keep an *empty* optimistic queued pending (`a-pending-*` /
 * `t-*`) after the last user when a follow-up is already on screen — auto-flush
 * may have painted that shell, and a stale ready must not settle it.
 *
 * A filled pending (journal already lifted the body) is frozen so a later
 * replay chunk cannot append. A solo current-turn pending is frozen the same
 * as a host-id bubble.
 */
export function settleStreamingOnHostReady(
  messages: ChatMessage[],
): ChatMessage[] {
  let lastUser = -1;
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i];
    if (m?.role === "user" && !isInjectedPromptMarker(m.marker)) {
      lastUser = i;
      break;
    }
  }
  const queuedFollowUp = promptUserCount(messages) >= 2;
  let changed = false;
  const next = messages.map((m, i) => {
    if (m.role !== "assistant" || !m.streaming) return m;
    if (
      queuedFollowUp &&
      i > lastUser &&
      (m.id.startsWith("a-pending-") || m.id.startsWith("t-")) &&
      !(m.content ?? "").trim()
    ) {
      return m;
    }
    changed = true;
    return { ...m, streaming: false };
  });
  return changed ? next : messages;
}

/**
 * Switch-back / journal-heal safety net: if Host still has a live turn but
 * disk rows never carry `streaming`, mark the current-turn assistant live
 * so thinking chrome and stream attach keep ticking.
 *
 * No-op when the session is idle/ready, an assistant is already streaming,
 * or the turn has no assistant yet (quiet thinking covers that).
 */
export function ensureBusyTurnStreaming(
  messages: ChatMessage[],
  sessionState: SessionState | string | null | undefined,
): ChatMessage[] {
  if (sessionState !== "streaming" && sessionState !== "awaiting_permission") {
    return messages;
  }
  if (messages.some((m) => m.role === "assistant" && m.streaming)) {
    return messages;
  }
  const idx = lastTurnAssistantIndex(messages);
  if (idx < 0) return messages;
  const row = messages[idx]!;
  if (row.isError) return messages;
  const next = messages.slice();
  next[idx] = { ...row, streaming: true };
  return next;
}

/**
 * Union of two message lists by `id`. First list wins on conflict; extras from
 * second are appended. Order: **primary array order** (journal order), then
 * second-only rows in their order.
 *
 * Do **not** re-sort by `createdAt`: Host journal often finalizes the assistant
 * row with a later timestamp than tool_step rows (tools ran mid-turn). Sorting
 * by createdAt turns `U → A → tools` into `U → tools → A` and breaks the
 * transcript timeline on reload.
 */
export function mergeSessionMessagesById(
  primary: ChatMessage[],
  secondary: ChatMessage[],
): ChatMessage[] {
  const primaryIds = new Set(primary.map((m) => m.id));

  // Secondary-only rows are placed **before the next row both lists share**,
  // not appended at the tail. Appending reordered the thread whenever the
  // cache was missing an early row: a mid-turn switch could leave the cache
  // holding only the streaming assistant, and the journal's user prompt — the
  // first thing in the turn — then rendered *after* the whole answer.
  const beforeAnchor = new Map<string, ChatMessage[]>();
  const tail: ChatMessage[] = [];
  const takenIds = new Set<string>();
  let bucket: ChatMessage[] = [];
  for (const m of secondary) {
    if (!m.id) continue;
    if (primaryIds.has(m.id)) {
      if (bucket.length) {
        beforeAnchor.set(m.id, [...(beforeAnchor.get(m.id) ?? []), ...bucket]);
        bucket = [];
      }
      continue;
    }
    if (takenIds.has(m.id)) continue;
    takenIds.add(m.id);
    bucket.push(m);
  }
  tail.push(...bucket);

  // Primary is copied verbatim — including repeated ids, which journal
  // `tool_step` rows legitimately have.
  const out: ChatMessage[] = [];
  const anchored = new Set<string>();
  for (const m of primary) {
    const extras = beforeAnchor.get(m.id);
    if (extras && !anchored.has(m.id)) {
      anchored.add(m.id);
      out.push(...extras);
    }
    out.push(m);
  }
  out.push(...tail);
  return out;
}
