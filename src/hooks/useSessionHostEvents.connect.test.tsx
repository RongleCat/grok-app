/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { act, cleanup, render, renderHook } from "@testing-library/react";
import { useState } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { ConversationThread } from "@/components/lobe-chat/ConversationThread";
import { IDLE_SNAPSHOT, type ChatMessage, type PermissionPayload, type SessionSnapshot } from "@/lib/session";
import { gateClockKey } from "@/lib/gateClock";
import { emptySessionPlan } from "@/lib/planSession";
import { createStopLatchState } from "@/lib/stopLatch";
import { buildBackgroundFleet } from "@/lib/backgroundFleet";
import { backgroundFleetEvents, pushFleetEvent } from "@/lib/backgroundTasksStore";
import { subagentStore } from "@/lib/subagentStore";
import { MAX_IDLE_JOURNALS, sessionTranscriptStore } from "@/lib/sessionTranscriptStore";
import { pollSessionJournal } from "@/lib/api";
import { cancelSessionJournalPoll } from "@/lib/sessionJournalPoll";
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

function setupPendingGates() {
  const active: PermissionPayload = {
    sessionId: "chat", rpcId: 0, toolCallId: "c1", toolName: "write",
    title: "Write", preview: "", scopeKey: "file", options: [],
  };
  const background = { ...active, sessionId: "other" };
  const permissions = new Map([["chat", active], ["other", background]]);
  const clocks = new Map([
    [gateClockKey("chat", 0), 10],
    [gateClockKey("chat", 1), 20],
    [gateClockKey("other", 0), 30],
  ]);
  const ask = { sessionId: "chat", rpcId: 2, questions: [] };
  const asks = new Map([["chat", ask], ["other", { ...ask, sessionId: "other" }]]);
  const plan = { ...emptySessionPlan(), rpcId: 3 };
  const plans = new Map([["chat", plan], ["other", plan]]);
  const clear = vi.fn();
  const host: Partial<SessionHostEventsCtx> = {
    viewingSessionIdRef: { current: "chat" },
    pendingPermBySessionRef: { current: permissions },
    permRaisedAtRef: { current: clocks },
    pendingAskUserBySessionRef: { current: asks },
    planBySessionRef: { current: plans },
    clearPendingGatesRef: { current: clear },
    setAskUser: vi.fn(), setPlan: vi.fn(),
  };
  const { result } = renderHook(() => {
    const [perm, setPerm] = useState<PermissionPayload | null>(active);
    useSessionHostEvents({ ...host, setPerm } as SessionHostEventsCtx);
    return perm;
  });
  const emit = (payload: unknown) =>
    act(() => listeners.get("session://permissions_invalidated")!(payload));
  return { emit, host, result, active, permissions, clocks, asks, ask, plans, plan, clear };
}

it("retires only a finished child's permission, including id zero, without clearing a newer card or sibling gates", () => {
  const { emit, host, result, active, permissions, clocks, asks, ask, plans, plan, clear } = setupPendingGates();
  const finish = (sessions?: unknown) => emit({ reason: "subagent_finished", sessions });
  finish();
  finish([{ sessionId: "chat", permissionRpcId: null }, { permissionRpcId: 0 }]);
  finish([{ sessionId: "chat", permissionRpcId: 1 }, { sessionId: "other", permissionRpcId: 0 }]);
  expect(result.current).toBe(active);
  expect([...permissions.values()]).toEqual([active]);
  expect([...clocks.values()]).toEqual([10]);
  finish([{ sessionId: "chat", permissionRpcId: 0 }]);
  expect(result.current).toBeNull();
  expect(permissions.size).toBe(0);
  expect(clocks.size).toBe(0);
  expect(asks.get("chat")).toBe(ask);
  expect(asks.has("other")).toBe(true);
  expect(plans.get("chat")).toBe(plan);
  expect(plans.get("other")).toBe(plan);
  expect(host.setAskUser).not.toHaveBeenCalled();
  expect(host.setPlan).not.toHaveBeenCalled();
  expect(clear).not.toHaveBeenCalled();

  // Exiting the whole process still removes all three gates for that session.
  emit({ reason: "agent_exit", sessions: [{ sessionId: "chat" }] });
  expect(asks.has("chat")).toBe(false);
  expect(host.setAskUser).toHaveBeenCalledWith(null);
  expect(host.setPlan).toHaveBeenCalledOnce();
  expect(clear).toHaveBeenCalledWith("chat");
});

it("targets user_stop gates at the stopped chat, keeping legacy global cleanup for hosts without targets", () => {
  const { emit, host, result, active, permissions, asks, plans, plan, clear } = setupPendingGates();
  emit({ reason: "user_stop", gates: [{ sessionId: "other", rpcId: 0 }] });
  expect(result.current).toBe(active);
  expect([...permissions.keys()]).toEqual(["chat"]);
  expect([...asks.keys()]).toEqual(["chat"]);
  expect(plans.get("chat")).toBe(plan);
  expect(plans.get("other")?.gateStale).toBe(true);
  expect(clear).toHaveBeenCalledWith("other");
  expect(host.setAskUser).not.toHaveBeenCalled();
  emit({ reason: "agent_exit" });
  expect(permissions.size).toBe(0);
  expect(asks.size).toBe(0);
  expect(result.current).toBeNull();
  expect(host.setAskUser).toHaveBeenCalledWith(null);
  expect(host.setPlan).toHaveBeenCalledOnce();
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

function setupLargeJournal(saved: ChatMessage[]) {
  vi.useFakeTimers();
  const store = sessionTranscriptStore;
  const id = "large";
  store.setViewingSessionId(id);
  store.setMessages(saved);
  const host: Partial<SessionHostEventsCtx> = {
    viewingSessionIdRef: { current: id },
    messagesBySessionRef: { current: store.getBySessionMap() },
    patchSessionMessages: store.patchSession.bind(store),
    sendInFlightBySessionRef: { current: new Set() },
    liveHostRef: { current: IDLE_SNAPSHOT }, liveMapRef: { current: {} },
    isSecondaryWindowRef: { current: false }, secondaryFocusSessionIdRef: { current: null },
    setLiveHost: vi.fn(), setLiveMap: vi.fn(),
    tryApplyAutomationFromSession: vi.fn(),
  };
  renderHook(() => useSessionHostEvents(host as SessionHostEventsCtx));
  const repair = async () => act(async () => {
    listeners.get("session://journal_reconciled")!({ sessionId: id });
    await vi.advanceTimersByTimeAsync(0);
  });
  return { store, id, repair };
}

it.each([undefined, "auto_wake"] as const)("repairs only a fresh large-journal turn (%s) without losing older rows", async marker => {
  const saved: ChatMessage[] = [
    { id: "old", role: "user", content: "question" },
    { id: "answer", role: "assistant", content: "earlier" },
  ];
  const { store, id, repair } = setupLargeJournal(saved);
  const revision = "8500000:" + "a".repeat(64);
  const next = "8500400:" + "b".repeat(64);
  vi.mocked(pollSessionJournal).mockResolvedValueOnce({ revision, messages: saved });
  await repair();
  expect(store.isConfirmedSnapshot(id, store.getCached(id)!)).toBe(true);
  cancelSessionJournalPoll(id, "new-turn");
  const prompt: ChatMessage = { role: "user", id: "new", content: "question", marker };
  const reply: ChatMessage = { role: "assistant", id: "reply", content: "new answer" };
  store.setMessages([...saved, prompt, { ...reply, content: "new" }]);
  vi.mocked(pollSessionJournal).mockResolvedValueOnce({
    revision: next, appendedTo: revision, messages: [prompt, reply],
  });
  await repair();
  expect(pollSessionJournal).toHaveBeenLastCalledWith(id, "", revision);
  const updated = store.getCached(id)!;
  expect(updated).toHaveLength(4);
  expect(updated[0]).toBe(saved[0]);
  expect(updated[1]).toBe(saved[1]);
  expect(updated.at(-1)?.content).toBe(reply.content);
  expect(store.isConfirmedSnapshot(id, updated)).toBe(true);
});

it.each(["shortened", "removed"])("revokes stale prefix confirmation after a reply is %s on disk", async edit => {
  const saved: ChatMessage[] = Array.from({ length: 8200 }, (_, i) => ({
    id: "row-" + i, role: i % 2 ? "assistant" : "user", content: "original " + i,
  }));
  const { store, id, repair } = setupLargeJournal(saved);
  const read = vi.mocked(pollSessionJournal).mockClear();
  const original = "880000:" + "a".repeat(64);
  const rewritten = "879900:" + "b".repeat(64);
  const appended = "880100:" + "c".repeat(64);
  read.mockResolvedValueOnce({ revision: original, messages: saved });
  await repair();
  expect(store.isConfirmedSnapshot(id, saved)).toBe(true);

  // Same user IDs and unchanged UI objects. The host rejected the old
  // prefix, so the previous confirmation must not attach to this revision.
  const disk = saved.slice(0, -1);
  if (edit === "shortened") disk.push({ ...saved.at(-1)!, content: "original" });
  read.mockResolvedValueOnce({ revision: rewritten, messages: disk });
  await act(async () => { await vi.advanceTimersByTimeAsync(400); });
  expect(read).toHaveBeenLastCalledWith(id, original, original);
  expect(store.getCached(id)).toBe(saved);
  expect(store.isConfirmedSnapshot(id, saved)).toBe(false);
  await act(async () => { await vi.advanceTimersByTimeAsync(500); });
  expect(read).toHaveBeenLastCalledWith(id, rewritten, rewritten);

  cancelSessionJournalPoll(id, "new-turn");
  const prompt: ChatMessage = { role: "user", id: "new", content: "question" };
  const reply: ChatMessage = { role: "assistant", id: "reply", content: "new answer" };
  store.setMessages([...saved, prompt, { ...reply, content: "new" }]);
  read.mockResolvedValueOnce({ revision: appended, appendedTo: rewritten, messages: [prompt, reply] });
  await repair();
  expect(read).toHaveBeenLastCalledWith(id, "", rewritten);
  const updated = store.getCached(id)!;
  expect(updated.at(-1)?.content).toBe(reply.content);
  expect(store.isConfirmedSnapshot(id, updated)).toBe(false);
  await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
  expect(read.mock.calls.slice(4)).toEqual(Array(3).fill([id, appended, appended]));
});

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
