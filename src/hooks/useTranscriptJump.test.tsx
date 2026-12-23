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
      pauseForNavigation: () => { isPinnedRef.current = false; },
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
      expect(viewport.scrollTop).toBeCloseTo(Math.max(0, offsets[i]! - 600 * 0.28));
      expect(viewport.style.scrollBehavior).toBe("smooth");
      expect(paintIndexAtY(offsets, offsets[i]! + 1, 2000)).toBe(i);
    }
    act(() => { vi.advanceTimersByTime(800); });
    expect(setLocateTargetId.mock.calls.map(([id]) => id)).toEqual(["r1997", "r1891", "r999", "r0", null]);
  });

  it("recovers a long forward search when spacer replacement clamps the scroll position", () => {
    const { result, viewport } = setup();
    act(() => { result.current.jump("r11"); });
    act(() => { expect(result.current.jump("r1997", true)).toBe(true); });
    const desired = viewport.scrollTop;
    expect(desired).toBeGreaterThan(150000);
    act(() => {
      viewport.scrollTop = 410;
      result.current.window.onViewportScroll();
    });
    expect(result.current.window.end).toBeLessThan(100);
    act(() => { vi.advanceTimersByTime(16); });
    expect(viewport.scrollTop).toBeCloseTo(desired);
    expect(result.current.window.richEnd).toBeGreaterThan(1997);
    viewport.innerHTML = '<div data-message-id="r1997"><mark data-find-mark="current"></mark></div>';
    const mark = viewport.querySelector("mark")!;
    mark.getBoundingClientRect = () => new DOMRect(0, desired + 197 - viewport.scrollTop, 40, 20);
    act(() => { vi.advanceTimersByTime(800); });
    expect(mark.getBoundingClientRect().top).toBeCloseTo(290);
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

  it.each([false, true])("accounts for a late height flush unless the user scrolled (%s)", async (manual) => {
    const { result, viewport, setLocateTargetId } = setup(false);
    viewport.innerHTML = '<div data-message-id="r3"></div>';
    const root = viewport.firstElementChild!;
    let rowTop = 1200;
    root.getBoundingClientRect = () => new DOMRect(0, rowTop - viewport.scrollTop, 40, 72);
    act(() => { result.current.jump("r3"); vi.advanceTimersByTime(64); });
    expect(root.getBoundingClientRect().top).toBeCloseTo(168);
    viewport.dataset.scrolling = "1";
    await Promise.resolve();
    if (manual) viewport.dispatchEvent(new WheelEvent("wheel"));
    rowTop -= 321;
    delete viewport.dataset.scrolling;
    await Promise.resolve();
    act(() => { vi.advanceTimersByTime(50); });
    expect(root.getBoundingClientRect().top).toBeCloseTo(manual ? -153 : 168);
    if (manual) expect(setLocateTargetId).toHaveBeenLastCalledWith(null);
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
