/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { act, cleanup, render } from "@testing-library/react";
import { useState } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { ConversationThread } from "@/components/lobe-chat/ConversationThread";
import { IDLE_SNAPSHOT, type ChatMessage, type SessionSnapshot } from "@/lib/session";
import { createStopLatchState } from "@/lib/stopLatch";
import { useSessionHostEvents, type SessionHostEventsCtx } from "./useSessionHostEvents";

const listeners = new Map<string, (snapshot: SessionSnapshot) => void>();
vi.mock("@/lib/api", async (original) => ({
  ...(await original<typeof import("@/lib/api")>()),
  isTauri: () => true,
  sessionGetState: async () => IDLE_SNAPSHOT,
  pollSessionJournal: async () => ({ messages: null, revision: "" }),
  listen: async (event: string, callback: (snapshot: SessionSnapshot) => void) => {
    listeners.set(event, callback);
    return () => listeners.delete(event);
  },
}));

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const pending: ChatMessage[] = [
  { id: "u-1", role: "user", content: "hello" },
  { id: "a-pending-1", role: "assistant", content: "", streaming: true },
];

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
