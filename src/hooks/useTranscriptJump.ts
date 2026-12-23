import { useCallback, useLayoutEffect, useRef, type RefObject } from "react";
import type { UseChatMessageVirtualizerResult } from "./chatMessageVirtualizerShared";

type JumpOptions = Pick<UseChatMessageVirtualizerResult, "getRowOffsets" | "onViewportScroll"> & {
  sessionKey?: string;
  rows: readonly { id: string }[];
  scrollRef: RefObject<HTMLElement | null>;
  isPinnedRef: RefObject<boolean>;
  pauseForNavigation: () => void;
  navLockUntilRef: RefObject<number>;
  setLocateTargetId: (id: string | null) => void;
};

/**
 * Position the virtual window before looking for the DOM node. Re-estimating
 * from text alone misses measured heights, folded tools, and media, and can
 * leave the target hundreds of rows outside the mount window.
 */
export function useTranscriptJump({
  sessionKey, rows, scrollRef, isPinnedRef, pauseForNavigation, navLockUntilRef,
  getRowOffsets, onViewportScroll, setLocateTargetId,
}: JumpOptions) {
  const frame = useRef<number | null>(null);
  const release = useRef<ReturnType<typeof setTimeout> | null>(null);
  const stopTracking = useRef<(() => void) | null>(null);
  const cancel = useCallback(() => {
    stopTracking.current?.();
    stopTracking.current = null;
    if (frame.current != null) cancelAnimationFrame(frame.current);
    if (release.current != null) clearTimeout(release.current);
    frame.current = null;
    release.current = null;
    navLockUntilRef.current = 0;
  }, [navLockUntilRef]);

  useLayoutEffect(() => cancel, [sessionKey, cancel]);

  return useCallback((id: string, find = false) => {
    const viewport = scrollRef.current;
    const index = rows.findIndex((row) => row.id === id);
    if (!viewport || index < 0) return false;
    cancel();
    pauseForNavigation();
    navLockUntilRef.current = performance.now() + 1200;
    setLocateTargetId(id);

    // Match the reading line used by the rail during free scroll.
    const inset = viewport.clientHeight * 0.28;
    const selector = `[data-message-id="${CSS.escape(id)}"]`;
    const positionWindow = (initial: boolean) => {
      const top = getRowOffsets?.()[index];
      if (top == null) return;
      const desired = Math.max(0, top - inset);
      const before = viewport.scrollTop;
      if (!initial && Math.abs(before - desired) <= 2) return;
      const prev = viewport.style.scrollBehavior;
      viewport.style.scrollBehavior = "auto";
      viewport.scrollTop = desired;
      viewport.style.scrollBehavior = prev;
      // The browser can suppress a scroll event at the same position.
      if (initial || viewport.scrollTop !== before) onViewportScroll();
    };
    if (!viewport.querySelector(selector)) positionWindow(true);

    // A long jump can mount a shell first, then the measured row. The
    // virtualizer also flushes deferred height corrections on scroll idle.
    // Check actual bounds after that flush, unless the user took over.
    const alignRow = () => {
      if (scrollRef.current !== viewport) return false;
      const root = viewport.querySelector<HTMLElement>(selector);
      if (!root) {
        // WebKit can clamp scrollTop between removing the old bottom
        // spacers and inserting the top ones. Recheck on the next paint,
        // within the original cancellable frame budget.
        positionWindow(false);
        return false;
      }
      const mark = find ? root.querySelector('[data-find-mark="current"]') : null;
      const rect = (mark ?? root).getBoundingClientRect();
      const target = find
        ? Math.max(0, (viewport.clientHeight - rect.height) / 2)
        : Math.min(inset, Math.max(0, viewport.clientHeight - rect.height - 16));
      const delta = rect.top - viewport.getBoundingClientRect().top - target;
      if (Math.abs(delta) > 2) viewport.scrollTop += delta;
      return true;
    };
    let attempts = 0;
    let aligned = false;
    const align = () => {
      frame.current = null;
      // A manual send or the back-to-bottom button supersedes this jump.
      if (isPinnedRef.current) {
        interrupt();
        return;
      }
      if (alignRow()) {
        if (aligned) return;
        aligned = true;
      }
      if (++attempts < 8) frame.current = requestAnimationFrame(align);
    };
    const interrupt = () => {
      cancel();
      setLocateTargetId(null);
    };
    const observer = new MutationObserver(() => {
      if (viewport.dataset.scrolling === "1") return;
      observer.disconnect();
      if (frame.current == null) frame.current = requestAnimationFrame(align);
    });
    observer.observe(viewport, { attributeFilter: ["data-scrolling"] });
    const inputs = ["wheel", "pointerdown", "touchstart", "keydown"];
    for (const type of inputs) viewport.addEventListener(type, interrupt, { passive: true });
    stopTracking.current = () => {
      observer.disconnect();
      for (const type of inputs) viewport.removeEventListener(type, interrupt);
    };
    frame.current = requestAnimationFrame(align);
    // A hidden or missing row must never leave force-mount stuck.
    release.current = setTimeout(() => {
      cancel();
      setLocateTargetId(null);
      navLockUntilRef.current = performance.now() + 120;
    }, 700);
    return true;
  }, [cancel, rows, scrollRef, isPinnedRef, pauseForNavigation, setLocateTargetId, getRowOffsets, onViewportScroll, navLockUntilRef]);
}
