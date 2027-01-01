/** One post-turn journal repair chain per viewed transcript. */
import type { JournalPollResult } from "./api/session";
import type { ChatMessage } from "./session";
import { mapStoredMessagesToChat } from "./mapStoredMessages";
import { canRepairTail, rememberAppliedPrefix, unchangedPrefix, type AppliedPrefix } from "./sessionJournalPrefix";
import { isSessionJournalTimeoutError, withJournalLoadDeadline } from "./sessionJournalTimeout";
import { JOURNAL_REHYDRATE_RETRY_GAPS_MS } from "./streamLateToken";

type Poll = {
  id: string;
  revision: string;
  projection?: object;
  attempt: number;
  clearStreaming: boolean;
  timer?: ReturnType<typeof setTimeout>;
};

// One bounded, already-mapped disk projection for the viewed chat. Never
// retain raw tool output, and never use the mutable live projection as a base.
const MAX_JOURNAL_BYTES = 8 * 1024 * 1024;
const MAX_JOURNAL_ROWS = 8_192;
type Replay = { id: string; revision: string } & (
  { rows: ChatMessage[]; prefix?: never } | { rows?: never; prefix: AppliedPrefix }
);

type WarmRepair = { disk: ChatMessage[]; length: number };

const listeners = new Set<{
  cancel: (id: string, keepReplay: boolean) => void;
  seed: (id: string, revision: string, rows: ChatMessage[], repairedAgainst?: WarmRepair) => void;
}>();

/** Estimate only whether to request a revision on a warm open. The actual
 * revision byte count below still decides whether to use a large cursor. */
export function wantsJournalRevision(rows?: ChatMessage[]): boolean {
  if (!rows?.length || rows.length > MAX_JOURNAL_ROWS) return true;
  let chars = 0;
  for (const row of rows) {
    chars += row.content.length + (row.thought?.length ?? 0) + (row.toolOutput?.length ?? 0);
    if (chars >= MAX_JOURNAL_BYTES / 4) return true;
  }
  return false;
}

function revisionBytes(revision: string): number {
  return Number(/^(\d+):[a-f0-9]{64}$/.exec(revision)?.[1]);
}

/** The first large post-turn read may never finish before a new turn starts.
 * Use the already painted open result, without retaining its disk projection. */
export function seedSessionJournalPoll(
  id: string, revision: string, rows: ChatMessage[], repairedAgainst?: WarmRepair,
): void {
  const bytes = revisionBytes(revision);
  if (!(bytes > 0) || (bytes <= MAX_JOURNAL_BYTES && rows.length <= MAX_JOURNAL_ROWS)) return;
  for (const listener of listeners) listener.seed(id, revision, rows, repairedAgainst);
}

/** A rewind must invalidate reads of the old tail, even for the same id. */
export function cancelSessionJournalPoll(id: string, reason?: "new-turn"): void {
  for (const listener of listeners) listener.cancel(id, reason === "new-turn");
}

export function createSessionJournalPoll(opts: {
  isViewing: (id: string) => boolean;
  /** Never restore text already on its way through the live token buffer. */
  isStreaming?: (id: string) => boolean;
  projection: (id: string) => object | undefined;
  read: (id: string, knownRevision: string, appendAfter?: string) => Promise<JournalPollResult>;
  /** Only a successfully settled projection may skip unchanged retries. */
  apply: (id: string, rows: ChatMessage[], clearStreaming: boolean, prefix?: AppliedPrefix) => boolean;
  /** Opt into applying only new turns on top of an unchanged large transcript. */
  confirmed?: (id: string, projection: object) => boolean;
}) {
  let current: Poll | null = null;
  let disposed = false;
  let replay: Replay | undefined;
  function cancel(id: string, keepReplay = false) {
    if (!keepReplay && replay?.id === id) replay = undefined;
    if (!current || current.id !== id) return;
    clearTimeout(current.timer);
    current = null;
  }
  function seed(id: string, revision: string, rows: ChatMessage[], repairedAgainst?: WarmRepair) {
    if (!opts.isViewing(id) || opts.projection(id) !== rows) return;
    // A warm projection may include richer live tools. As after a normal
    // repair, require matching prompts and never certify it for eviction.
    if (!repairedAgainst && !opts.confirmed?.(id, rows)) return;
    const prefix = repairedAgainst
      ? rememberAppliedPrefix(rows.slice(0, repairedAgainst.length), repairedAgainst.disk, false)
      : rememberAppliedPrefix(rows, rows, true);
    if (prefix) replay = { id, revision, prefix };
  }
  const listener = { cancel, seed };
  listeners.add(listener);

  function active(poll: Poll): boolean {
    if (current !== poll) return false;
    if (opts.isViewing(poll.id)) return true;
    cancel(poll.id);
    return false;
  }

  async function repair(poll: Poll): Promise<void> {
    const id = poll.id;
    // A previous turn's retries can overlap the next stream. Do not ask
    // the host for a transcript we're already certain to discard.
    if (opts.isStreaming?.(id)) return;
    const live = opts.projection(id);
    const revision = poll.projection === live ? poll.revision : "";
    if (replay?.prefix && !unchangedPrefix(replay.prefix, live)) replay = undefined;
    const base = replay?.id === id ? replay : undefined;
    const result = await withJournalLoadDeadline(opts.read(id, revision, base?.revision));
    if (!active(poll) || result.messages === null || opts.isStreaming?.(id)) return;
    if (result.appendedTo != null && (!base || result.appendedTo !== base.revision)) {
      // A stale or incompatible transport must never replace history with a tail.
      replay = undefined;
      poll.revision = "";
      return;
    }
    const mapped = mapStoredMessagesToChat(result.messages);
    const append = result.appendedTo != null ? base : undefined;
    const prefix = append?.prefix;
    if (prefix && !canRepairTail(prefix, opts.projection(id), mapped)) {
      // The view changed during IPC, or disk appended to the previous turn.
      // Retry once without a cursor, even on the last scheduled attempt.
      replay = undefined;
      poll.revision = "";
      return repair(poll);
    }
    const rows = append?.rows ? append.rows.concat(mapped) : mapped;
    const applied = prefix
      ? opts.apply(id, rows, poll.clearStreaming, prefix)
      : opts.apply(id, rows, poll.clearStreaming);
    if (!applied) {
      poll.revision = "";
      return;
    }
    if (!active(poll)) return;
    poll.revision = result.revision;
    poll.projection = opts.projection(id);
    const bytes = revisionBytes(result.revision);
    replay = undefined;
    if (!(bytes > 0)) return;
    if (!prefix && bytes <= MAX_JOURNAL_BYTES && rows.length <= MAX_JOURNAL_ROWS) {
      replay = { id, revision: result.revision, rows };
    } else if (opts.confirmed && poll.projection) {
      const next = rememberAppliedPrefix(poll.projection, rows, opts.confirmed(id, poll.projection), prefix);
      if (next) replay = { id, revision: result.revision, prefix: next };
    }
  }

  async function run(poll: Poll): Promise<void> {
    if (!active(poll)) return;
    poll.timer = undefined;
    try {
      await repair(poll);
    } catch (error) {
      // A timed-out IPC may still be running. Don't keep stacking more work.
      if (current === poll && isSessionJournalTimeoutError(error)) cancel(poll.id);
      // A missing first journal or a transient read error can heal on a retry.
    }
    if (!active(poll)) return;
    const gap = JOURNAL_REHYDRATE_RETRY_GAPS_MS[poll.attempt++];
    if (gap == null) {
      current = null;
      return;
    }
    poll.timer = setTimeout(() => void run(poll), gap);
  }

  function schedule(id: string, options?: { clearStreaming?: boolean }): void {
    if (disposed || !opts.isViewing(id)) return;
    if (current?.id === id) {
      // done, ready and journal_reconciled may arrive together. Extend one
      // recovery window instead of launching three independent full reads.
      current.attempt = current.timer === undefined ? 0 : 1;
      if (options?.clearStreaming && !current.clearStreaming) {
        current.clearStreaming = true;
        current.revision = "";
      }
      return;
    }
    if (current) cancel(current.id);
    if (replay?.id !== id) replay = undefined;
    current = { id, attempt: 0, clearStreaming: !!options?.clearStreaming, revision: "" };
    void run(current);
  }

  function dispose() {
    disposed = true;
    replay = undefined;
    if (current) cancel(current.id);
    listeners.delete(listener);
  }

  return { schedule, dispose };
}
