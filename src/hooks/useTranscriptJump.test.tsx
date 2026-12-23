/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useChatMessageVirtualizer } from "./useChatMessageVirtualizer";
import { useTranscriptJump } from "./useTranscriptJump";
import { paintIndexAtY } from "@/lib/sessionMessageNodes";

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("CSS", { escape: (id: string) => id });
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function setup(enabled = true) {
  const rows = Array.from({ length: 2000 }, (_, i) => ({ id: "r" + i }));
  const viewport = document.createElement("div");
  Object.defineProperty(viewport, "clientHeight", { value: 600 });
  Object.defineProperty(viewport, "scrollHeight", { value: 200000 });
  const isPinnedRef = { current: true };
  const scrollRef = { current: viewport };
  const navLockUntilRef = { current: 0 };
  const setLocateTargetId = vi.fn();
  const hook = renderHook(({ sessionKey }) => {
    const window = useChatMessageVirtualizer({
      enabled,
      viewportRef: scrollRef,
      itemCount: rows.length,
      isPinnedRef,
      conversationKey: sessionKey,
      getKey: (i) => rows[i]!.id,
      // Every fourth turn has a 42px tool summary. A text-only jump
      // will miss the target by over 10,000px near the end of this chat.
      getEstimateHeight: (i) => 80 + (i % 8 === 1 ? 42 : 0),
    });
    const jump = useTranscriptJump({
      ...window, sessionKey, rows, scrollRef, isPinnedRef, navLockUntilRef, setLocateTargetId,
    });
    return { window, jump };
  }, { initialProps: { sessionKey: "a" } });
  return { ...hook, viewport, isPinnedRef, navLockUntilRef, setLocateTargetId };
}

describe("transcript navigation", () => {
  it("mounts distant targets in the rich window using the virtualizer's own coordinates", () => {
    const { result, viewport, isPinnedRef, setLocateTargetId } = setup();
    viewport.style.scrollBehavior = "smooth";
    for (const i of [1997, 1891, 999, 0]) {
      act(() => { expect(result.current.jump("r" + i)).toBe(true); });
      const win = result.current.window;
      expect(isPinnedRef.current).toBe(false);
      expect(win.richStart).toBeLessThanOrEqual(i);
      expect(win.richEnd).toBeGreaterThan(i);
      expect(win.end - win.start).toBeLessThan(100);
      const offsets = win.getRowOffsets!();
      expect(viewport.scrollTop).toBe(Math.max(0, offsets[i]! - 48));
      expect(viewport.style.scrollBehavior).toBe("smooth");
      expect(paintIndexAtY(offsets, offsets[i]! + 1, 2000)).toBe(i);
    }
    act(() => { vi.advanceTimersByTime(800); });
    expect(setLocateTargetId.mock.calls.map(([id]) => id)).toEqual(["r1997", "r1891", "r999", "r0", null]);
  });

  it("uses actual mark geometry in the current viewport and cancels stale frames on switch", () => {
    const { result, viewport, rerender, navLockUntilRef } = setup(false);
    viewport.innerHTML = '<div data-message-id="r3"><mark data-find-mark="current"></mark></div>';
    const mark = viewport.querySelector("mark")!;
    mark.getBoundingClientRect = () => new DOMRect(0, 500 - viewport.scrollTop, 40, 20);
    act(() => { result.current.jump("r3", true); vi.advanceTimersByTime(50); });
    expect(viewport.scrollTop).toBe(210);
    act(() => { result.current.jump("r3"); });
    rerender({ sessionKey: "b" });
    act(() => { vi.advanceTimersByTime(800); });
    expect(viewport.scrollTop).toBe(210);
    expect(navLockUntilRef.current).toBe(0);
  });

  it("does not move on a hidden or filtered target and handles a live tail", () => {
    const { result, isPinnedRef, setLocateTargetId } = setup();
    expect(result.current.jump("not-in-filter")).toBe(false);
    expect(isPinnedRef.current).toBe(true);
    expect(setLocateTargetId).not.toHaveBeenCalled();
    expect(paintIndexAtY([0, 91, 91, 240], 92, 4)).toBe(2);
    expect(paintIndexAtY([0, 91, 91, 240], 240, 4)).toBe(3);
    expect(paintIndexAtY([0, 91, 91, 240], 245, 3)).toBe(2);
  });
});
