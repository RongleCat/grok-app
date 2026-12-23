import { useEffect, useRef } from "react";
import { shouldRestoreLastSession, type RestorableSession } from "@/lib/sessionRestore";

type StartupSession<T extends RestorableSession> = {
  workbenchReady: boolean;
  windowRoleReady: boolean;
  desktop: boolean;
  hydrated: boolean;
  secondary: boolean;
  focusId: string | null;
  sessions: T[];
  enabled: boolean;
  lastSessionId: string | null;
  hasUserSelection: () => boolean;
  open: (row: T) => void;
  missing: () => void;
  restoreDraft: () => void;
};

/**
 * The shell may already accept input while the CLI is starting. The one-shot
 * decision belongs to the first hydrated session list and preferences, never
 * the placeholder list. A user who started a chat during boot keeps it.
 */
export function useStartupSessionRestore<T extends RestorableSession>(input: StartupSession<T>) {
  const decided = useRef(false);
  useEffect(() => {
    if (decided.current || !input.workbenchReady || !input.windowRoleReady) return;
    if (input.desktop && !input.hydrated) return;
    decided.current = true;
    if (input.hasUserSelection()) return;
    if (input.focusId) {
      const target = input.sessions.find((row) => row.id === input.focusId);
      if (target) input.open(target);
      else input.missing();
      return;
    }
    if (input.secondary) return;
    const id = input.desktop && shouldRestoreLastSession(input);
    const row = id && input.sessions.find((item) => item.id === id);
    if (row) input.open(row);
    else input.restoreDraft();
  }, [input]);
}
