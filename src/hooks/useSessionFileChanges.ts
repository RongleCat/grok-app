/**
 * Per-session file-change records (Review panel / dirty-chip data source).
 *
 * Writers: the host-event layer (`session://tool` batch apply via ctx) and
 * journal hydration (`host.hydrate.applyOpenResult` + Review seeding).
 * Readers: chat stage, resources aside, and the dirty-chip summary — all
 * through `changesFor`, which owns the empty-list fallback.
 *
 * Extracted from AppWorkbench (WP: knowledge hiding — the host only routes
 * writers and readers; the record shape and fallback are this hook's business).
 */
import { useCallback, useMemo, useState } from "react";
import {
  completedSessionChanges,
  EMPTY_SESSION_FILE_CHANGES,
  type SessionFileChange,
} from "@/lib/sessionChanges";

export function useSessionFileChanges() {
  const [sessionChangesById, setSessionChangesById] = useState<
    Record<string, SessionFileChange[]>
  >({});

  // Keep provisional snapshots inside the event accumulator until ACP confirms
  // success. Memoize only the requested lists, never scan inactive sessions.
  const completed = useMemo(() => new WeakMap<SessionFileChange[], SessionFileChange[]>(), []);
  /** Changes recorded for a session; empty list when none recorded. */
  const changesFor = useCallback(
    (sessionId: string | null | undefined): SessionFileChange[] => {
      const list = sessionId ? sessionChangesById[sessionId] : undefined;
      if (!list) return EMPTY_SESSION_FILE_CHANGES;
      let visible = completed.get(list);
      if (!visible) {
        visible = completedSessionChanges(list);
        completed.set(list, visible);
      }
      return visible;
    },
    [sessionChangesById, completed],
  );

  return { sessionChangesById, setSessionChangesById, changesFor };
}
