/**
 * @vitest-environment jsdom
 */
import { act, renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { ChatMessage } from "@/lib/session";
import type { ExecuteSendOpts } from "@/hooks/useComposerSend";
import { useTurnErrorRetry } from "./useTurnErrorRetry";

function makeHook(
  overrides: Partial<Parameters<typeof useTurnErrorRetry>[0]> = {},
) {
  const options = {
    canRetry: true,
    tr: (key: string) => key,
    showToast: vi.fn(),
    sessionId: "sid-a",
    sendContinue: vi.fn(async (_args: ExecuteSendOpts) => true),
    patchSessionMessages: vi.fn(
      (sid: string, fn: (messages: ChatMessage[]) => ChatMessage[]) => {
        void sid;
        void fn;
      },
    ),
    clearError: vi.fn(),
    dismissErrorRow: vi.fn(async () => true),
    loadInterruptContext: vi.fn(async () => null),
    ...overrides,
  };
  const { result } = renderHook(() => useTurnErrorRetry(options));
  return { retry: result.current, ...options };
}

const hostExit: ChatMessage = {
  id: "host-exit",
  role: "tool",
  content: "turn_cancelled|host_exit",
  marker: "turn_cancelled",
  toolStatus: "host_exit",
  isError: true,
};

describe("useTurnErrorRetry", () => {
  it("discards a host_exit error row and wakes hidden with the interrupt context", async () => {
    const messages: ChatMessage[] = [
      { id: "u1", role: "user", content: "fix it" },
      hostExit,
    ];
    const patchSessionMessages = vi.fn(
      (_sid: string, fn: (rows: ChatMessage[]) => ChatMessage[]) => {
        expect(fn(messages).map((m) => m.id)).toEqual(["u1"]);
      },
    );
    const loadInterruptContext = vi.fn(async () => ({
      command: "pnpm test",
      title: "tests",
      toolName: "shell",
    }));
    const hook = makeHook({ patchSessionMessages, loadInterruptContext });

    await act(async () => {
      await hook.retry(hostExit);
    });

    expect(patchSessionMessages).toHaveBeenCalledOnce();
    expect(hook.clearError).toHaveBeenCalledOnce();
    expect(hook.dismissErrorRow).toHaveBeenCalledWith("sid-a", "host-exit");
    expect(loadInterruptContext).toHaveBeenCalledWith("sid-a");
    expect(hook.sendContinue).toHaveBeenCalledOnce();
    expect(hook.sendContinue).toHaveBeenCalledWith(
      expect.objectContaining({
        targetSessionId: "sid-a",
        hidden: true,
        injectedOrigin: "retry_continue",
        storedDisplay: "endOfTurn.continuePrompt",
        agentTextOverride: expect.stringMatching(/host process restarted/i),
      }),
    );
    const sentArgs = vi.mocked(hook.sendContinue).mock.calls[0]?.[0];
    expect(sentArgs?.agentTextOverride).toContain("pnpm test");
  });

  it("uses the generic error prompt for an error marker", async () => {
    const errorRow: ChatMessage = {
      id: "turn-error",
      role: "tool",
      content: "turn_end|error",
      marker: "turn_end",
      toolStatus: "error",
      isError: true,
    };
    const hook = makeHook();

    await act(async () => {
      await hook.retry(errorRow);
    });

    expect(hook.loadInterruptContext).not.toHaveBeenCalled();
    expect(hook.sendContinue).toHaveBeenCalledWith(
      expect.objectContaining({
        hidden: true,
        injectedOrigin: "retry_continue",
        agentTextOverride: expect.stringMatching(/stopped with an error/i),
      }),
    );
  });

  it("keeps the error row until the continuation is accepted", async () => {
    const hook = makeHook({
      sendContinue: vi.fn(async () => false),
    });
    const errorRow: ChatMessage = {
      id: "turn-error",
      role: "assistant",
      content: "NETWORK_PROVIDER: timeout",
      isError: true,
    };
    await act(async () => {
      await hook.retry(errorRow);
    });
    expect(hook.sendContinue).toHaveBeenCalledOnce();
    expect(hook.patchSessionMessages).not.toHaveBeenCalled();
    expect(hook.dismissErrorRow).not.toHaveBeenCalled();
    expect(hook.clearError).not.toHaveBeenCalled();
  });

  it("ignores rows that are not errors", async () => {
    const hook = makeHook();
    await act(async () => {
      await hook.retry({
        id: "a1",
        role: "assistant",
        content: "done",
      });
    });
    expect(hook.patchSessionMessages).not.toHaveBeenCalled();
    expect(hook.sendContinue).not.toHaveBeenCalled();
  });
});
