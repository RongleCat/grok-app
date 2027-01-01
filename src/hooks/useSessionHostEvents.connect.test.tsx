/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { act, cleanup, render, renderHook } from "@testing-library/react";
import { useState } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { ConversationThread } from "@/components/lobe-chat/ConversationThread";
import { IDLE_SNAPSHOT, type ChatMessage, type SessionSnapshot } from "@/lib/session";
import { createStopLatchState } from "@/lib/stopLatch";
import { buildBackgroundFleet } from "@/lib/backgroundFleet";
import { backgroundFleetEvents, pushFleetEvent } from "@/lib/backgroundTasksStore";
import { subagentStore } from "@/lib/subagentStore";
import { MAX_IDLE_JOURNALS, sessionTranscriptStore } from "@/lib/sessionTranscriptStore";
import { pollSessionJournal } from "@/lib/api";
import { completedSessionChanges, type SessionFileChange } from "@/lib/sessionChanges";
import { useSessionHostEvents, type SessionHostEventsCtx } from "./useSessionHostEvents";

const listeners = new Map<string, (payload: unknown) => void>();
vi.mock("@/lib/api", async (original) => ({
  ...(await original<typeof import("@/lib/api")>()),
  isTauri: () => true,
  sessionGetState: async () => IDLE_SNAPSHOT,
  pollSessionJournal: vi.fn(async () => ({ messages: null, revision: "" })),
  listen: async (event: string, callback: (payload: unknown) => void) => {
    listeners.set(event, callback);
    return () => listeners.delete(event);
  },
}));

afterEach(() => {
  cleanup();
  sessionTranscriptStore.resetForTests();
  vi.useRealTimers();
});

it("retires journal-confirmed live chats and drops queued events after deletion", async () => {
  vi.useFakeTimers();
  const store = sessionTranscriptStore;
  const viewing = { current: null as string | null };
  const patch = vi.fn(store.patchSession.bind(store));
  const host: Partial<SessionHostEventsCtx> = {
    viewingSessionIdRef: viewing,
    messagesBySessionRef: { current: store.getBySessionMap() },
    patchSessionMessages: patch,
    sendInFlightBySessionRef: { current: new Set() },
    liveHostRef: { current: IDLE_SNAPSHOT },
    liveMapRef: { current: {} },
    isSecondaryWindowRef: { current: false },
    secondaryFocusSessionIdRef: { current: null },
    clearTurnClock: vi.fn(), setLiveMap: vi.fn(), setLiveHost: vi.fn(),
    setSessionChangesById: vi.fn(),
    planBySessionRef: { current: new Map() },
    clearPendingGatesRef: { current: vi.fn() },
    tryApplyAutomationFromSession: vi.fn(),
  };
  const { result } = renderHook(() => useSessionHostEvents(host as SessionHostEventsCtx));
  await act(async () => { await vi.advanceTimersByTimeAsync(0); });
  for (let i = 0; i < MAX_IDLE_JOURNALS + 2; i++) {
    const id = "turn" + i;
    viewing.current = id;
    store.setViewingSessionId(id);
    const answer: ChatMessage = { id: "answer", role: "assistant", content: "ok" };
    store.setMessages([pending[0]!, { ...answer, streaming: true }]);
    vi.mocked(pollSessionJournal).mockResolvedValueOnce({
      revision: id, messages: [{ ...pending[0]!, id: "host-user" }, answer],
    });
    await act(async () => {
      listeners.get("session://journal_reconciled")!({ sessionId: id });
      await vi.advanceTimersByTimeAsync(0);
    });
  }
  expect(patch).toHaveBeenCalledTimes(MAX_IDLE_JOURNALS + 2);
  expect(store.getCached("turn0")).toBeUndefined();
  const sessionId = viewing.current!;
  const chunk = { sessionId, messageId: "missing", text: "late", kind: "assistant" };
  act(() => {
    listeners.get("session://subagent")!({ sessionId, subagentId: "worker", phase: "spawned" });
    listeners.get("session://stream")!(chunk);
    result.current(sessionId);
    patch.mockClear();
    listeners.get("session://stream")!({ ...chunk, done: true });
    listeners.get("session://subagent")!({ sessionId, subagentId: "late", phase: "spawned" });
    listeners.get("session://journal_reconciled")!({ sessionId });
  });
  await act(async () => { await vi.advanceTimersByTimeAsync(2_000); });
  expect(subagentStore.list(sessionId).map((run) => run.finished)).toEqual([true]);
  expect(patch).not.toHaveBeenCalled();
  expect(store.getCached(sessionId)).toBeUndefined();
});

const pending: ChatMessage[] = [
  { id: "u-1", role: "user", content: "hello" },
  { id: "a-pending-1", role: "assistant", content: "", streaming: true },
];

it("keeps Review and live tools consistent on a late refusal, journal repair and rewind", async () => {
  vi.useFakeTimers();
  const store = sessionTranscriptStore;
  const first = "ad725f6a-a3fc-49dd-9b57-aea20212d4eb";
  const second = "687e4ac3-a229-460f-a22b-f809088dc29e";
  const prompt = (id: string): ChatMessage[] => [
    { id, role: "user", content: "write" },
    { id: "a-" + id, role: "assistant", content: "ok" },
  ];
  store.setViewingSessionId("chat");
  store.setMessages(prompt(first));
  let changes: Record<string, SessionFileChange[]> = {};
  const clock = vi.fn();
  const host: Partial<SessionHostEventsCtx> = {
    viewingSessionIdRef: { current: "chat" },
    messagesBySessionRef: { current: store.getBySessionMap() },
    patchSessionMessages: store.patchSession.bind(store),
    sendInFlightBySessionRef: { current: new Set() },
    liveHostRef: { current: IDLE_SNAPSHOT }, liveMapRef: { current: {} },
    isSecondaryWindowRef: { current: false }, secondaryFocusSessionIdRef: { current: null },
    startTurnClock: clock, setLiveMap: vi.fn(), setStreamStall: vi.fn(), setLiveHost: vi.fn(),
    setSessionChangesById: (fn) => { changes = typeof fn === "function" ? fn(changes) : fn; },
    tryApplyAutomationFromSession: vi.fn(),
  };
  renderHook(() => useSessionHostEvents(host as SessionHostEventsCtx));
  await act(async () => { await vi.advanceTimersByTimeAsync(0); });
  const send = (turn: string, status: string) =>
    act(() => listeners.get("session://tool")!({
      sessionId: "chat", toolCallId: "w::turn:" + turn, kind: "write", status, path: "file.txt", after: turn,
    }));
  const visible = () => completedSessionChanges(changes.chat ?? []);
  send(first, "completed");
  store.setMessages([...store.getCached("chat")!, ...prompt(second)]);
  send(second, "completed");
  expect(visible()[0]?.after).toBe(second);
  send(first, "completed");
  expect(visible()[0]?.after).toBe(second);
  send(second, "denied");
  expect(visible()).toMatchObject([{ toolCallId: "w::turn:" + first }]);
  clock.mockClear();
  send(second, "completed");
  expect(store.getCached("chat")?.at(-1)?.toolStatus).toBe("denied");
  store.setMessages(prompt(first));
  send(second, "completed");
  expect(store.getCached("chat")).toEqual(prompt(first));
  expect(clock).not.toHaveBeenCalled();
  expect(visible()).toMatchObject([{ toolCallId: "w::turn:" + first }]);

  // Lose the last live refusal. The persisted result must revoke the patch.
  send(first, "completed");
  vi.mocked(pollSessionJournal).mockResolvedValueOnce({
    revision: "repair", messages: [
      ...prompt(first),
      { id: "tool-w::turn:" + first, role: "tool", marker: "tool_step", isError: true,
        content: "tool_step|denied|write|Write\ninput:file.txt" },
    ],
  });
  await act(async () => {
    listeners.get("session://journal_reconciled")!({ sessionId: "chat" });
    await vi.advanceTimersByTimeAsync(500);
  });
  expect(visible()).toEqual([]);
});

function setup(channel: string, connectingId = "chat") {
  const started = Date.now();
  const connections = new Set([connectingId]);
  const clearTurnClock = vi.fn();
  const snapshot = { ...IDLE_SNAPSHOT, sessionId: "chat" };
  const host: Partial<SessionHostEventsCtx> = {
    viewingSessionIdRef: { current: "chat" },
    messagesBySessionRef: { current: new Map([["chat", pending]]) },
    liveHostRef: { current: snapshot },
    liveMapRef: { current: {} },
    sendInFlightBySessionRef: { current: new Set(["chat"]) },
    connectingBySessionRef: { current: connections },
    stopLatchRef: { current: createStopLatchState() },
    isSecondaryWindowRef: { current: false },
    secondaryFocusSessionIdRef: { current: null },
    setLiveHost: vi.fn(), setLiveMap: vi.fn(), setRetryStatus: vi.fn(),
    setStreamStall: vi.fn(), clearTurnClock, startTurnClock: vi.fn(),
    tryApplyAutomationFromSession: vi.fn(),
  };
  function Thread() {
    const [messages, setMessages] = useState(pending);
    const [session, setSession] = useState(snapshot);
    useSessionHostEvents({ ...host, setMessages, setSession } as SessionHostEventsCtx);
    return (
      <ConversationThread
        locale="en"
        sessionKey="chat"
        sessionState={session.state}
        connecting={connections.has("chat")}
        turnStartedAt={started}
        messages={messages}
        onRegenerateAssistant={vi.fn()}
        attachLabels={{ open: "", reveal: "", copyPath: "", copyImage: "", addToComposer: "", remove: "" }}
      />
    );
  }
  const ui = render(<Thread />);
  const emit = (state: SessionSnapshot["state"]) =>
    act(() => listeners.get(channel)!({ ...snapshot, state }));
  return { ...ui, emit, connections, clearTurnClock };
}

it.each(["session://state", "session://runtime"])(
  "keeps one continuous first reply through %s handshake, then restores actions on completion",
  (channel) => {
    vi.useFakeTimers();
    const { container, emit, connections, clearTurnClock, getByRole } = setup(channel);
    const header = () => container.querySelector(".grok-thought__header");
    const first = header();
    expect(first).toBeTruthy();
    for (const state of ["connecting", "ready"] as const) {
      emit(state);
      act(() => vi.advanceTimersByTime(1500));
      expect(header()).toBe(first);
      expect(getByRole("status").textContent).toBe("Connecting…");
      expect(container.querySelector(".lobe-chat-regen")).toBeNull();
      expect(clearTurnClock).not.toHaveBeenCalled();
    }
    connections.clear();
    emit("streaming");
    expect(header()).toBe(first);
    expect(container.querySelector(".grok-thought__label")?.textContent).toBe("Thinking for 3s");
    expect(container.querySelector(".lobe-chat-regen")).toBeNull();
    emit("ready");
    expect(header()).toBeNull();
    expect(container.querySelectorAll(".lobe-chat-regen")).toHaveLength(1);
  },
);

it("a different chat connecting cannot keep this chat's completed turn live", () => {
  const { container, emit } = setup("session://state", "other");
  emit("ready");
  expect(container.querySelector(".grok-thought.is-live")).toBeNull();
  expect(container.querySelectorAll(".lobe-chat-regen")).toHaveLength(1);
});

it.each(["session://state", "session://runtime"])(
  "stops orphan task clocks on %s disconnect but not when the parent's turn ends",
  (channel) => {
    const { emit } = setup(channel, "other");
    const id = "shell-" + channel;
    const row = (sid: string) => buildBackgroundFleet({ events: backgroundFleetEvents(sid) })
      .rows.find((r) => r.id === id);
    for (const sid of ["chat", "peer"]) pushFleetEvent(sid, "task_backgrounded", { task_id: id });
    emit("ready");
    expect(row("chat")?.running).toBe(true);
    emit("disconnected");
    expect(row("chat")?.running).toBe(false);
    expect(row("chat")?.exitCode).toBeUndefined();
    expect(row("peer")?.running).toBe(true);
    pushFleetEvent("chat", "task_completed", { task_id: id, exit_code: 1, output: "failed" });
    expect(row("chat")).toMatchObject({ running: false, exitCode: 1, lastLine: "failed" });
  },
);

it("settles only the parked owner on process exit and all owners on global recycle", () => {
  setup("session://runtime");
  const running = (sessionId: string) => [
    buildBackgroundFleet({ events: backgroundFleetEvents(sessionId) }).rows[0]?.running,
    !subagentStore.list(sessionId)[0]?.finished,
  ];
  for (const sessionId of ["parked-chat", "live-chat"]) {
    act(() => {
      listeners.get("session://fleet")!({
        sessionId, kind: "task_backgrounded", body: { task_id: "shell" },
      });
      listeners.get("session://subagent")!({
        sessionId, subagentId: "child", phase: "spawned",
      });
    });
    expect(running(sessionId)).toEqual([true, true]);
  }
  act(() => listeners.get("session://subagent")!({
    sessionId: "parked-chat", phase: "parent_closed",
  }));
  expect(running("parked-chat")).toEqual([false, false]);
  expect(running("live-chat")).toEqual([true, true]);
  act(() => listeners.get("session://agents_recycled")!({ reason: "provider_route" }));
  expect(running("live-chat")).toEqual([false, false]);
});
