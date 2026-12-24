/** @vitest-environment jsdom */
import { act, renderHook } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import * as api from "@/lib/api";
import { queueSessionKey, releaseSendClaimsOnUserStop } from "@/lib/sendQueue";
import { IDLE_SNAPSHOT, isSessionBusy, type SessionSnapshot } from "@/lib/session";
import { type ComposerSendHost, useComposerSend } from "./useComposerSend";
import { createSessionConnectHost, useSessionConnect } from "./useSessionConnect";

vi.mock("@/lib/api", () => ({
  hasHost: () => true,
  isTauri: () => false,
  sessionCreate: vi.fn(async () => ({ id: "new-chat" })),
  sessionConnect: vi.fn(),
  sessionSend: vi.fn(),
  sessionAutoTitle: vi.fn(async () => ({})),
}));

const ready: SessionSnapshot = { ...IDLE_SNAPSHOT, sessionId: "new-chat", state: "ready" };

function setup() {
  const host = createSessionConnectHost();
  const hostRef = { current: host };
  const claims = host.sendInFlightBySessionRef.current;
  const epochs = host.sendEpochBySessionRef.current;
  const cache = host.messagesBySessionRef.current;
  const viewedKey = () => queueSessionKey(host.viewingSessionIdRef.current);
  const messages = () => cache.get(viewedKey()) ?? [];
  host.currentViewFocus = () => ({ sessionId: host.viewingSessionIdRef.current, epoch: 1 });
  host.setSession = (next) => {
    host.session = typeof next === "function" ? next(host.session) : next;
  };
  host.setLiveHost = (next) => {
    host.liveHostRef.current = typeof next === "function" ? next(host.liveHostRef.current) : next;
  };

  const { result } = renderHook(() => {
    const { ensureConnected } = useSessionConnect({
      hostRef,
      liveMapEnabled: false,
      viewedSessionId: host.session.sessionId,
    });
    // Supply only the composer bindings used by executeSend, sharing the
    // actual connect host's refs across draft creation, failure and retry.
    const composer: Partial<ComposerSendHost> = {
      ...host,
      ensureConnected,
      sessions: [],
      skillInfos: [],
      attachments: [],
      chatAttachments: [],
      quotes: [],
      automationSetupDraftRef: { current: false },
      automationSetupSessionsRef: { current: new Set<string>() },
      sendEpochRef: { current: 0 },
      effortApplyRef: { current: Promise.resolve() },
      sendQueueRef: {
        current: { migrateDraft: vi.fn(), enqueue: vi.fn(), releaseFlushHold: vi.fn() },
      },
      sendRef: { current: null },
      executeSendLatestRef: { current: vi.fn() },
      executeSendFromQueueRef: { current: vi.fn() },
      isPlaceholderTitle: () => true,
      setRetryStatus: vi.fn(),
      clearStopLatch: vi.fn(),
      restartTurnClock: vi.fn(),
      setRecentPromptHistory: vi.fn(),
      claimSendForSession(id) {
        const key = queueSessionKey(id);
        if (claims.has(key)) return false;
        claims.add(key);
        host.sendInFlightRef.current = true;
        return true;
      },
      setMessages(next) {
        cache.set(viewedKey(), typeof next === "function" ? next(messages()) : next);
      },
      patchSessionMessages(id, reduce) {
        if (id) cache.set(id, reduce(cache.get(id) ?? []));
      },
    };
    return useComposerSend(composer as ComposerSendHost);
  });
  const send = () =>
    result.current.executeSend({ storedDisplay: "hello", att: [], goalMode: false });
  return { host, claims, epochs, messages, send };
}

describe("first composer send during connection", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.sessionConnect).mockResolvedValue(ready);
    vi.mocked(api.sessionSend).mockResolvedValue({ ...ready, state: "streaming" });
  });

  it("leaves the draft idle if creation fails before a session id exists", async () => {
    vi.mocked(api.sessionCreate).mockRejectedValueOnce(new Error("creation failed"));
    const { host, claims, messages, send } = setup();
    await act(async () => {
      expect(await send()).toBe(false);
    });
    expect(host.session.state).toBe("idle");
    expect(claims.size).toBe(0);
    expect(messages().some((m) => m.streaming)).toBe(false);
    expect(api.sessionSend).not.toHaveBeenCalled();
  });

  it("releases the materialized claim and removes the empty assistant on connect failure", async () => {
    vi.mocked(api.sessionConnect).mockRejectedValueOnce(new Error("connect failed"));
    const { host, claims, epochs, messages, send } = setup();
    await act(async () => {
      expect(await send()).toBe(false);
    });
    expect(host.viewingSessionIdRef.current).toBe("new-chat");
    expect(isSessionBusy(host.session.state)).toBe(false);
    expect(claims.size).toBe(0);
    expect(epochs.size).toBe(0);
    expect(host.sendInFlightRef.current).toBe(false);
    expect(messages()).toEqual([]);
    expect(api.sessionSend).not.toHaveBeenCalled();

    await act(async () => {
      expect(await send()).toBe(true);
    });
    expect(api.sessionCreate).toHaveBeenCalledTimes(1);
    expect(api.sessionConnect).toHaveBeenCalledTimes(2);
    expect(messages().filter((m) => m.role === "user")).toHaveLength(1);
    expect(api.sessionSend).toHaveBeenCalledTimes(1);
    expect(vi.mocked(api.sessionSend).mock.calls[0][2]).toBe("new-chat");
  });

  it("does not send when Stop releases the claim before connection succeeds", async () => {
    let resolveConnect!: (snap: SessionSnapshot) => void;
    vi.mocked(api.sessionConnect).mockImplementationOnce(
      () => new Promise((resolve) => { resolveConnect = resolve; }),
    );
    const { host, claims, epochs, messages, send } = setup();
    let pending!: Promise<boolean>;
    await act(async () => {
      pending = send();
    });
    expect(claims.has("new-chat")).toBe(true);
    expect(messages().at(-1)).toMatchObject({ role: "assistant", streaming: true });
    host.sendInFlightRef.current =
      releaseSendClaimsOnUserStop(claims, epochs, "new-chat").inFlight;
    await act(async () => {
      resolveConnect(ready);
      await pending;
    });
    expect(api.sessionSend).not.toHaveBeenCalled();
    expect(claims.size).toBe(0);
  });

  it("sends exactly once and keeps the pending assistant until the stream arrives", async () => {
    const { host, claims, messages, send } = setup();
    await act(async () => {
      expect(await send()).toBe(true);
    });
    expect(api.sessionSend).toHaveBeenCalledTimes(1);
    expect(vi.mocked(api.sessionSend).mock.calls[0][2]).toBe("new-chat");
    expect(messages()).toMatchObject([
      { role: "user", content: "hello" },
      { role: "assistant", content: "", streaming: true },
    ]);
    expect(host.session.state).toBe("streaming");
    expect(claims.size).toBe(0);
  });
});
