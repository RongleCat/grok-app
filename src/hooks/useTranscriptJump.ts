import { useCallback, useLayoutEffect, useRef, type RefObject } from "react";
import type { UseChatMessageVirtualizerResult } from "./chatMessageVirtualizerShared";

type JumpOptions = Pick<UseChatMessageVirtualizerResult, "getRowOffsets" | "onViewportScroll"> & {
  sessionKey?: string;
  rows: readonly { id: string }[];
  scrollRef: RefObject<HTMLElement | null>;
  isPinnedRef: RefObject<boolean>;
  navLockUntilRef: RefObject<number>;
  setLocateTargetId: (id: string | null) => void;
};

/**
 * Position the virtual window before looking for the DOM node. Re-estimating
 * from text alone misses measured heights, folded tools, and media, and can
 * leave the target hundreds of rows outside the mount window.
 */
export function useTranscriptJump({
  sessionKey, rows, scrollRef, isPinnedRef, navLockUntilRef,
  getRowOffsets, onViewportScroll, setLocateTargetId,
}: JumpOptions) {
  const frame = useRef<number | null>(null);
  const release = useRef<ReturnType<typeof setTimeout> | null>(null);
  const cancel = useCallback(() => {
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
    isPinnedRef.current = false;
    navLockUntilRef.current = performance.now() + 1200;
    setLocateTargetId(id);

    const inset = Math.min(48, viewport.clientHeight * 0.1);
    const top = getRowOffsets?.()[index];
    if (top != null) {
      const prev = viewport.style.scrollBehavior;
      viewport.style.scrollBehavior = "auto";
      viewport.scrollTop = Math.max(0, top - inset);
      viewport.style.scrollBehavior = prev;
      // The browser can suppress a scroll event at the same position.
      onViewportScroll();
    }

    // One owner for both the initial mount and the first height correction.
    // No recursive scrollIntoView through ancestor panels.
    let attempts = 0;
    let aligned = false;
    const align = () => {
      frame.current = null;
      if (scrollRef.current !== viewport) return;
      const root = viewport.querySelector<HTMLElement>(
        `[data-message-id="${CSS.escape(id)}"]`,
      );
      if (root) {
        const mark = find ? root.querySelector('[data-find-mark="current"]') : null;
        const rect = (mark ?? root).getBoundingClientRect();
        const target = find ? (viewport.clientHeight - rect.height) / 2 : inset;
        const delta = rect.top - viewport.getBoundingClientRect().top - target;
        if (Math.abs(delta) > 2) viewport.scrollTop += delta;
        if (aligned) return;
        aligned = true;
      }
      if (++attempts < 8) frame.current = requestAnimationFrame(align);
    };
    frame.current = requestAnimationFrame(align);
    // A hidden or missing row must never leave force-mount stuck.
    release.current = setTimeout(() => {
      cancel();
      setLocateTargetId(null);
      navLockUntilRef.current = performance.now() + 120;
    }, 700);
    return true;
  }, [cancel, rows, scrollRef, isPinnedRef, setLocateTargetId, getRowOffsets, onViewportScroll, navLockUntilRef]);
}
