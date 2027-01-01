/** @vitest-environment jsdom */
import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as api from "@/lib/api";
import { DIRECTOR_RULE } from "@/lib/directorMode";
import { setDirectorSettingEnabled } from "@/lib/directorSetting";
import { queueSessionKey, releaseSendClaimsOnUserStop } from "@/lib/sendQueue";
import { IDLE_SNAPSHOT, isSessionBusy, type SessionSnapshot } from "@/lib/session";
import { type ComposerSendHost, useComposerSend } from "./useComposerSend";
import { createSessionConnectHost, useSessionConnect } from "./useSessionConnect";

vi.mock("@/lib/api", () => ({
  hasHost: () => true,
  isTauri: vi.fn(() => false),
  sessionCreate: vi.fn(async () => ({ id: "new-chat" })),
  sessionDelete: vi.fn(async () => undefined),
  sessionConnect: vi.fn(),
  sessionSend: vi.fn(),
  sessionAutoTitle: vi.fn(async () => ({})),
}));

const ready: SessionSnapshot = { ...IDLE_SNAPSHOT, sessionId: "new-chat", state: "ready" };

function setup(
  speedTarget?: ComposerSendHost["speedTarget"],
  permissionGuard?: ComposerSendHost["permissionGuard"],
  openChat = false,
) {
  const host = createSessionConnectHost();
  if (openChat) {
    host.session = { ...ready, agentSessionId: "existing-agent" };
    host.liveHostRef.current = host.session;
    host.viewingSessionIdRef.current = host.session.sessionId;
  }
  host.setLocalError = vi.fn();
  const hostRef = { current: host };
  const claims = host.sendInFlightBySessionRef.current;
  const effortApplyRef = { current: Promise.resolve() };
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
      speedTarget,
      ensureConnected,
      sessions: [],
      skillInfos: [],
      attachments: [],
      chatAttachments: [],
      quotes: [],
      automationSetupDraftRef: { current: false },
      automationSetupSessionsRef: { current: new Set<string>() },
      sendEpochRef: { current: 0 },
      effortApplyRef,
      permissionGuard,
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
  return { host, claims, epochs, messages, send, result, effortApplyRef };
}

describe("first composer send during connection", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.isTauri).mockReturnValue(false);
    vi.mocked(api.sessionConnect).mockResolvedValue(ready);
    vi.mocked(api.sessionSend).mockResolvedValue({ ...ready, state: "streaming" });
  });

  describe("workflow commands in an open chat", () => {
    beforeEach(() => setDirectorSettingEnabled(true));
    afterEach(() => setDirectorSettingEnabled(false));

    it("keeps the literal command and arguments ahead of all prompt wrappers", async () => {
      const { host, result } = setup(undefined, undefined, true);
      host.sessionJsonSchemaRef.current = '{"type":"object"}';
      const command = '/workflow review  {"query":"每天上午 9 点检查  入口"}';
      await act(async () => {
        expect(await result.current.executeSend({
          storedDisplay: command, att: [], goalMode: false,
        })).toBe(true);
      });
      expect(api.sessionSend).toHaveBeenCalledTimes(1);
      expect(vi.mocked(api.sessionSend).mock.calls[0].slice(0, 3))
        .toEqual([command, command, "new-chat"]);
    });

    it.each([
      "Explain /workflow review",
      "/ workflow review",
      "/workflow review\nDo not run it.",
      "~~~\n/workflow review\n~~~",
      "> /workflow review",
    ])("keeps director guidance on ordinary text: %s", async (storedDisplay) => {
      const { result } = setup(undefined, undefined, true);
      await act(async () => {
        expect(await result.current.executeSend({ storedDisplay, att: [], goalMode: false })).toBe(true);
      });
      const [prompt, journal] = vi.mocked(api.sessionSend).mock.calls[0];
      expect(prompt).toBe(`${DIRECTOR_RULE}\n\nUser request:\n${storedDisplay}`);
      expect(journal).toBe(storedDisplay);
    });

    it("never extracts a command from a quoted excerpt or discards the quote", async () => {
      const { result } = setup(undefined, undefined, true);
      await act(async () => {
        expect(await result.current.executeSend({
          storedDisplay: "/workflow review", att: [], goalMode: false,
          quotes: [{ id: "q", text: "/workflow stop", comment: "" }],
        })).toBe(true);
      });
      const [prompt, journal] = vi.mocked(api.sessionSend).mock.calls[0];
      expect(prompt.startsWith(DIRECTOR_RULE)).toBe(true);
      expect(prompt).toContain('Quoted excerpt:\n"""\n/workflow stop\n"""');
      expect(prompt).toContain("/workflow review");
      expect(journal).toContain("[[quote]]");
    });
  });

  const route = { providerId: "relay-a", modelId: "model-a", effort: "high" };

  it.each(["another chat", "another draft"])("keeps the original route while opening %s", async (next) => {
    vi.mocked(api.isTauri).mockReturnValue(true);
    const { send, host } = setup();
    host.draftComposerRouteRef.current = route;
    host.draftPermission = () => "ask";
    let finish!: () => void;
    vi.mocked(api.sessionCreate).mockImplementationOnce(() => new Promise((resolve) => {
      finish = () => resolve({ id: "new-chat", ...route });
    }));
    let pending!: Promise<boolean>;
    await act(async () => { pending = send(); });
    expect(api.sessionCreate).toHaveBeenCalledExactlyOnceWith(undefined, "session.new", {
      permissionPolicy: "ask", draftRoute: route,
    });
    const other = next === "another draft" ? { ...route, providerId: "relay-b" } : null;
    host.currentViewFocus = () => ({ sessionId: other ? null : "other", epoch: 2 });
    host.draftComposerRouteRef.current = other;
    await act(async () => {
      finish();
      expect(await pending).toBe(true);
    });
    expect(host.draftComposerRouteRef.current).toBe(other);
    expect(api.sessionConnect).toHaveBeenCalledTimes(1);
    expect(api.sessionSend).toHaveBeenCalledTimes(1);
    expect(vi.mocked(api.sessionSend).mock.calls[0][2]).toBe("new-chat");
  });

  it.each(["write failure", "missing provider", "wrong model"])(
    "refuses an unconfirmed draft route after %s and retries only on demand", async (reason) => {
      vi.mocked(api.isTauri).mockReturnValue(true);
      const { send, host, claims, messages } = setup();
      host.draftComposerRouteRef.current = route;
      if (reason === "write failure") {
        vi.mocked(api.sessionCreate).mockRejectedValueOnce(new Error("index write failed"));
      } else {
        vi.mocked(api.sessionCreate).mockResolvedValueOnce(reason === "wrong model"
          ? { id: "unused", ...route, modelId: "wrong" }
          : { id: "unused" });
      }
      await act(async () => { expect(await send()).toBe(false); });
      expect(host.draftComposerRouteRef.current).toBe(route);
      expect(host.setLocalError).toHaveBeenCalledWith(expect.stringContaining(
        reason === "write failure" ? "index write failed" : "prov.err.validation",
      ));
      expect(api.sessionDelete).toHaveBeenCalledTimes(reason === "write failure" ? 0 : 1);
      expect(api.sessionConnect).not.toHaveBeenCalled();
      expect(api.sessionSend).not.toHaveBeenCalled();
      expect(claims.size).toBe(0);
      expect(messages()).toEqual([]);
      vi.mocked(api.sessionCreate).mockResolvedValueOnce({ id: "new-chat", ...route });
      await act(async () => { expect(await send()).toBe(true); });
      expect(host.draftComposerRouteRef.current).toBeNull();
      expect(api.sessionConnect).toHaveBeenCalledTimes(1);
      expect(api.sessionSend).toHaveBeenCalledTimes(1);
    },
  );

  it("does not send text to a new chat opened during a pending preference change", async () => {
    const { host, send, effortApplyRef, messages, claims } = setup();
    let finish!: () => void;
    effortApplyRef.current = new Promise<void>((resolve) => { finish = resolve; });
    await act(async () => {
      const pending = send();
      host.viewingSessionIdRef.current = "another-chat";
      finish();
      expect(await pending).toBe(false);
    });
    expect(claims.size).toBe(0);
    expect(messages()).toEqual([]);
    expect(api.sessionConnect).not.toHaveBeenCalled();
    expect(api.sessionSend).not.toHaveBeenCalled();
  });

  it("carries an explicit speed through draft creation and a cold reconnect", async () => {
    const { send, result } = setup({
      modelId: "grok-4.7",
      profile: { signedIn: true, userId: "alpha", email: null },
      source: "official",
      models: [{ id: "grok-4.7", label: "Grok", supportsFast: true }],
    });
    expect(result.current.fastMode?.enabled).toBe(false);
    act(() => result.current.fastMode!.onChange(true));
    vi.mocked(api.sessionSend).mockRejectedValueOnce(new Error("CONNECT_FAILED: no live agent process"));
    await act(async () => { expect(await send()).toBe(true); });
    expect(api.sessionSend).toHaveBeenCalledTimes(2);
    expect(vi.mocked(api.sessionConnect).mock.calls.map(([opts]) => opts?.forTurn)).toEqual([true, true]);
    for (const call of vi.mocked(api.sessionSend).mock.calls) {
      expect(call[2]).toBe("new-chat");
      expect(call[4]).toEqual({ modelId: "grok-4.7", enabled: true });
    }
    expect(result.current.fastMode?.enabled).toBe(true);
  });

  it("waits for a draft permission and passes it to its own creation only", async () => {
    const { send, host, effortApplyRef } = setup();
    let applied = false;
    let finish!: () => void;
    effortApplyRef.current = new Promise<void>((resolve) => {
      finish = () => { applied = true; resolve(); };
    });
    host.draftPermission = vi.fn(() => applied ? "accept_edits" as const : undefined);
    await act(async () => {
      const pending = send();
      expect(api.sessionCreate).not.toHaveBeenCalled();
      finish();
      expect(await pending).toBe(true);
    });
    expect(host.draftPermission).toHaveBeenCalledExactlyOnceWith({ sessionId: null, epoch: 1 }, null);
    expect(api.sessionCreate).toHaveBeenCalledExactlyOnceWith(undefined, "session.new", {
      permissionPolicy: "accept_edits",
    });
  });

  it("does not submit a prompt when the pending policy change failed", async () => {
    const { send, claims, messages } = setup(undefined, () => async () => false);
    await act(async () => { expect(await send()).toBe(false); });
    expect(api.sessionCreate).not.toHaveBeenCalled();
    expect(api.sessionSend).not.toHaveBeenCalled();
    expect(claims.size).toBe(0);
    expect(messages()).toEqual([]);
  });

  it.each(["FAST_MODE_NOT_APPLIED", "TURN_CANCELLED: FAST_MODE_NOT_APPLIED"])(
    "restores the unsent draft without a duplicate bubble on %s", async (reason) => {
      const { send, host, messages, claims } = setup({
        modelId: "one", source: "official", models: [{ id: "one", label: "One", supportsFast: true }],
      });
      vi.mocked(api.sessionSend).mockRejectedValueOnce(new Error(reason));
      await act(async () => { expect(await send()).toBe(false); });
      expect(messages()).toEqual([]);
      expect(claims.size).toBe(0);
      expect(host.session.state).toBe("ready");
      expect(api.sessionSend).toHaveBeenCalledTimes(1);
      expect(api.sessionAutoTitle).not.toHaveBeenCalled();
      if (reason.startsWith("TURN_CANCELLED")) {
        expect(host.setLocalError).not.toHaveBeenCalledWith("composer.fastFailed");
      } else {
        expect(host.setLocalError).toHaveBeenCalledWith("composer.fastFailed");
      }
    },
  );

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
