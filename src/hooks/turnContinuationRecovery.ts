import type { ChatMessage } from "../lib/session";

export type TurnRecoveryOperation = {
  sessionId: string;
  message: ChatMessage;
  storedDisplay: string;
};

export type TurnRecoveryDeps = {
  dismissErrorRow: (sessionId: string, messageId: string) => Promise<unknown>;
  removeErrorRow: (sessionId: string, messageId: string) => void;
  clearError: (sessionId: string) => void;
  sendContinue: (operation: TurnRecoveryOperation) => Promise<boolean>;
};

/**
 * 手动 Retry 与自动恢复共用一条操作。错误行只有在 Host 接受隐藏续跑后才移除，
 * 避免发送前失败把错误解释和再次 Retry 的入口一起吞掉。
 */
export async function retryTurnContinuation(
  deps: TurnRecoveryDeps,
  operation: TurnRecoveryOperation,
): Promise<boolean> {
  const { sessionId, message } = operation;
  const accepted = await deps.sendContinue(operation);
  if (!accepted) return false;
  deps.clearError(sessionId);
  deps.removeErrorRow(sessionId, message.id);
  void deps.dismissErrorRow(sessionId, message.id).catch((error) => {
    console.warn("[session] failed to dismiss recovered turn error", error);
  });
  return true;
}

