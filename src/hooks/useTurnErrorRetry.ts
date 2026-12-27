import { useCallback, useMemo, useRef } from "react";
import type { MessageKey } from "@/i18n";
import type { ChatMessage } from "@/lib/session";
import {
  buildRetryAfterErrorPrompt,
  type ContinueInterruptContext,
} from "@/lib/continueInterruptedTurn";
import {
  endOfTurnReasonForMessage,
  isErrorEndOfTurnMessageRow,
} from "@/lib/endOfTurn";
import type { ExecuteSendOpts } from "@/hooks/useComposerSend";
import {
  retryTurnContinuation,
  type TurnRecoveryOperation,
} from "./turnContinuationRecovery";

/** Manual and automatic recovery share the same continuation transaction. */
export function useTurnErrorRetry(opts: {
  canRetry: boolean;
  tr: (key: MessageKey) => string;
  showToast: (msg: string, ms?: number) => void;
  sessionId: string | null;
  sendContinue: (args: ExecuteSendOpts) => Promise<unknown>;
  patchSessionMessages: (
    sessionId: string,
    fn: (messages: ChatMessage[]) => ChatMessage[],
  ) => void;
  clearError: () => void;
  dismissErrorRow: (sessionId: string, messageId: string) => Promise<unknown>;
  /** Pending tool context from an interrupted turn (`host_exit` / `agent_exit`). */
  loadInterruptContext?: (
    sessionId: string,
  ) => Promise<ContinueInterruptContext | null>;
}) {
  const optsRef = useRef(opts);
  optsRef.current = opts;
  const recover = useMemo(
    () => async (operation: TurnRecoveryOperation) =>
      retryTurnContinuation(
        {
          removeErrorRow: (sessionId, messageId) => {
            optsRef.current.patchSessionMessages(sessionId, (rows) =>
              rows.filter((row) => row.id !== messageId),
            );
          },
          clearError: () => optsRef.current.clearError(),
          dismissErrorRow: (sessionId, messageId) =>
            optsRef.current.dismissErrorRow(sessionId, messageId),
          sendContinue: async ({ sessionId, storedDisplay, message }) => {
            const reason = endOfTurnReasonForMessage(message);
            const loadContext = optsRef.current.loadInterruptContext;
            const interruptContext =
              (reason === "host_exit" || reason === "agent_exit") && loadContext
                ? await loadContext(sessionId).catch(() => null)
                : null;
            return !!(await optsRef.current.sendContinue({
              storedDisplay,
              att: [],
              goalMode: false,
              targetSessionId: sessionId,
              agentTextOverride: buildRetryAfterErrorPrompt({
                reason,
                interruptContext,
              }),
              hidden: true,
              injectedOrigin: "retry_continue",
            }));
          },
        },
        operation,
      ),
    [],
  );
  const recoverRef = useRef(recover);
  recoverRef.current = recover;
  return useCallback(async (message: ChatMessage) => {
    if (!message.isError && !isErrorEndOfTurnMessageRow(message)) return;
    const o = optsRef.current;
    if (!o.canRetry) {
      o.showToast(o.tr("message.regenerateBusy"));
      return;
    }
    const sessionId = o.sessionId;
    if (!sessionId) return;
    await recoverRef.current({
      sessionId,
      message,
      storedDisplay: o.tr("endOfTurn.continuePrompt"),
    });
  }, []);
}
