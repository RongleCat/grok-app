/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ChatFindLive } from "./ChatFindLive";
import { ConversationThreadLive } from "./lobe-chat/ConversationThreadLive";
import { sessionTranscriptStore as transcript } from "@/lib/sessionTranscriptStore";
import { getChatFindLiveSnapshot } from "@/lib/chatFindLiveStore";
import type { ChatMessage, SessionState } from "@/lib/session";

afterEach(() => {
  cleanup();
  transcript.resetForTests();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function chat(sessionState: SessionState) {
  return (
    <>
      <ChatFindLive
        labels={{
          aria: "Find", placeholder: "Find", prev: "Previous", next: "Next",
          close: "Close", count: "{current}/{total}", noMatches: "None",
        }}
        focusNonce={0}
        onClose={() => {}}
      />
      <ConversationThreadLive
        locale="en"
        sessionState={sessionState}
        sessionKey="search"
        attachLabels={{
          open: "", reveal: "", copyPath: "", copyImage: "", addToComposer: "", remove: "",
        }}
      />
    </>
  );
}

const round = (i: number): ChatMessage[] => [
  { id: "u" + i, role: "user", content: "prompt " + i, marker: i > 1 ? "auto_wake" : undefined },
  { id: "a" + i, role: "assistant", content: "Round " + i + " ready" },
];

it("keeps a single search hit through background turns and re-centers it only on explicit navigation", () => {
  vi.useFakeTimers();
  vi.stubGlobal("CSS", { escape: (id: string) => id });
  transcript.setViewingSessionId("search");
  transcript.setMessages(Array.from({ length: 48 }, (_, i) => round(i + 1)).flat());
  const { container, rerender, getByRole, getByText } = render(chat("ready"));
  const viewport = container.querySelector<HTMLElement>(".lobe-chat__scroll")!;
  let top = 0;
  let height = 10000;
  const writes = vi.fn((value: number) => { top = value; });
  Object.defineProperties(viewport, {
    clientHeight: { value: 600 },
    scrollHeight: { get: () => height },
    scrollTop: { get: () => top, set: writes },
  });
  const rect = Element.prototype.getBoundingClientRect;
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) {
    if (this.matches('[data-find-mark="current"]')) return new DOMRect(0, 550 - top, 50, 20);
    return rect.call(this);
  });
  const advance = (ms: number) => act(() => { vi.advanceTimersByTime(ms); });
  advance(50);
  expect(top).toBe(height - 600);
  const input = getByRole("searchbox");
  fireEvent.change(input, { target: { value: "Round 3 ready" } });
  advance(16);
  advance(100);
  expect(getByText("1/1")).toBeTruthy();
  expect(container.querySelector('[data-find-mark="current"]')?.textContent).toBe("Round 3 ready");
  expect(top).toBeCloseTo(260);
  writes.mockClear();
  const hit = getChatFindLiveSnapshot();
  for (let i = 49; i <= 70; i++) {
    // Busy can arrive before the host posts its injected user row.
    rerender(chat("streaming"));
    height += 200;
    act(() => transcript.setMessages((rows) => [...rows, ...round(i)]));
    advance(250);
    rerender(chat("ready"));
    advance(250);
    expect(top).toBeCloseTo(260);
    expect(getChatFindLiveSnapshot()).toBe(hit);
  }
  expect(writes).not.toHaveBeenCalled();

  const back = getByRole("button", { name: "Scroll to latest" });
  expect(back.classList.contains("is-visible")).toBe(true);
  viewport.scrollTo = (options) => {
    if (typeof options === "object") viewport.scrollTop = options.top ?? top;
  };
  fireEvent.keyDown(back, { key: "Enter" });
  fireEvent.click(back);
  advance(700);
  expect(top).toBe(height - 600);
  expect(back.classList.contains("is-visible")).toBe(false);
  fireEvent.keyDown(input, { key: "Enter", isComposing: true });
  expect(getChatFindLiveSnapshot()).toBe(hit);

  for (const navigate of [
    () => fireEvent.keyDown(input, { key: "Enter" }),
    () => fireEvent.keyDown(input, { key: "Enter", shiftKey: true }),
    () => fireEvent.click(getByRole("button", { name: "Next" })),
    () => fireEvent.click(getByRole("button", { name: "Previous" })),
  ]) {
    navigate();
    advance(16);
    advance(50);
    expect(top).toBeCloseTo(260);
    top = 440;
  }

  // Sending takes priority even over a pending navigation frame.
  fireEvent.keyDown(input, { key: "Enter" });
  act(() => transcript.setMessages((rows) => [...rows, { id: "u-manual", role: "user", content: "go" }]));
  advance(800);
  expect(top).toBe(height - 600);
// This mounts a virtualized transcript and simulates 22 background turns.
// Its assertions use fake time; the larger wall-clock limit avoids unrelated
// worker contention turning the integration test into a false failure.
}, 15_000);
