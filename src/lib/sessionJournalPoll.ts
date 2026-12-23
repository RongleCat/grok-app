/** One post-turn journal repair chain per viewed transcript. */
import type { JournalPollResult } from "./api/session";
import type { StoredJournalMessage } from "./mapStoredMessages";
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

const cancellations = new Set<(id: string) => void>();

/** A rewind must invalidate reads of the old tail, even for the same id. */
export function cancelSessionJournalPoll(id: string): void {
  for (const cancel of cancellations) cancel(id);
}

export function createSessionJournalPoll(opts: {
  isViewing: (id: string) => boolean;
  /** Never restore text already on its way through the live token buffer. */
  isStreaming?: (id: string) => boolean;
  projection: (id: string) => object | undefined;
  read: (id: string, knownRevision: string) => Promise<JournalPollResult>;
  /** Only a successfully settled projection may skip unchanged retries. */
  apply: (id: string, rows: StoredJournalMessage[], clearStreaming: boolean) => boolean;
}) {
  let current: Poll | null = null;
  let disposed = false;
  function cancel(id: string) {
    if (!current || current.id !== id) return;
    clearTimeout(current.timer);
    current = null;
  }
  cancellations.add(cancel);

  function active(poll: Poll): boolean {
    if (current !== poll) return false;
    if (opts.isViewing(poll.id)) return true;
    cancel(poll.id);
    return false;
  }

  async function run(poll: Poll): Promise<void> {
    if (!active(poll)) return;
    poll.timer = undefined;
    try {
      const revision = poll.projection === opts.projection(poll.id) ? poll.revision : "";
      const result = await withJournalLoadDeadline(opts.read(poll.id, revision));
      if (!active(poll)) return;
      if (result.messages !== null && !opts.isStreaming?.(poll.id)) {
        poll.revision = opts.apply(poll.id, result.messages, poll.clearStreaming)
          ? result.revision
          : "";
        poll.projection = opts.projection(poll.id);
      }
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
    current = { id, attempt: 0, clearStreaming: !!options?.clearStreaming, revision: "" };
    void run(current);
  }

  function dispose() {
    disposed = true;
    if (current) cancel(current.id);
    cancellations.delete(cancel);
  }

  return { schedule, dispose };
}
