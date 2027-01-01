import type { ChatMessage } from "./session/types";
import { sessionConnect, sessionMessages } from "./api/session";
import { isSessionNotLiveError, type SessionSnapshot } from "./session/types";
import { truncateBeforeLastUser, truncateThroughUserPrompt } from "./session/rewind";
import { projectTrimmedJournalToChat } from "./sessionJournalHydrate";
import { cancelSessionJournalPoll } from "./sessionJournalPoll";
import { withJournalLoadDeadline } from "./sessionJournalTimeout";
import { sessionTranscriptStore as transcripts } from "./sessionTranscriptStore";

export function rewindFailureMessage(
  tr: (key: "session.rewindFailed" | "session.rewindFilesNotConfirmed" | "session.rewindChanged") => string,
  error: unknown,
): string {
  const reason = error instanceof Error ? error.message : String(error);
  if (reason === "journal changed during rewind") return tr("session.rewindChanged");
  if (reason === "agent did not restore files") return tr("session.rewindFilesNotConfirmed");
  if (reason === "agent declined rewind" || reason === "agent rewound to a different prompt") {
    return tr("session.rewindFailed");
  }
  return tr("session.rewindFailed") + ": " + reason;
}

/** Invalidate old reads only after the host committed the cut. */
export function invalidateRewoundHistory(id: string, invalidateOpen: () => void): void {
  cancelSessionJournalPoll(id);
  if (transcripts.getViewingSessionId() === id) invalidateOpen();
}

/** Keep the immediate local cut if reloading fails. Re-running a successful
 * drop-last because the post-commit read failed would delete another turn. */
export async function refreshRewoundTranscript(
  id: string,
  keep: number | null,
  invalidateOpen: () => void,
  read = sessionMessages,
  onProjection?: (id: string, rows: ChatMessage[]) => void,
): Promise<void> {
  invalidateRewoundHistory(id, invalidateOpen);
  transcripts.patchSession(id, (rows) =>
    keep == null ? truncateBeforeLastUser(rows) : truncateThroughUserPrompt(rows, keep),
  );
  const cut = transcripts.getCached(id);
  onProjection?.(id, cut ?? []);
  if (transcripts.getViewingSessionId() !== id) return;
  try {
    const stored = await withJournalLoadDeadline(read(id, { reconcile: false }));
    // A later send, navigation or rewind owns its own projection.
    if (transcripts.getCached(id) !== cut) return;
    const restored = projectTrimmedJournalToChat(stored);
    transcripts.patchSession(id, () => restored);
    onProjection?.(id, restored);
    transcripts.finishJournalLoad(id);
  } catch (error) {
    transcripts.abortJournalLoad(id);
    console.warn("[session] rewind journal refresh failed", error);
  }
}

/** Retry only the host's pre-dispatch refusal. The original session's binding
 * supplies its cwd, even if the user has switched projects during the rewind. */
export async function resendAfterRewind(
  id: string,
  send: () => Promise<unknown>,
  connect: (opts: { sessionId: string }) => Promise<Pick<SessionSnapshot, "sessionId" | "state" | "lastError">> = sessionConnect,
): Promise<void> {
  try {
    await send();
  } catch (error) {
    if (!isSessionNotLiveError(error)) throw error;
    const snap = await connect({ sessionId: id });
    if (snap.sessionId !== id || snap.state !== "ready" || snap.lastError) {
      throw snap.lastError?.message || error;
    }
    await send();
  }
}
