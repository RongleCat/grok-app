import { useCallback, useRef, type RefObject } from "react";

/** Only the floating button needs to rerender when the follow state changes. */
export function useBackToLatestVisibility(
  viewportRef: RefObject<HTMLDivElement | null>,
  isPinnedRef: RefObject<boolean>,
) {
  const showBackRef = useRef(false);
  const showBackListenersRef = useRef<Set<(val: boolean) => void>>(new Set());

  const subscribeShowBack = useCallback((cb: (val: boolean) => void) => {
    showBackListenersRef.current.add(cb);
    cb(showBackRef.current);
    return () => {
      showBackListenersRef.current.delete(cb);
    };
  }, []);

  const syncShowBack = useCallback(() => {
    const el = viewportRef.current;
    let next = false;
    if (el) {
      const overflow = el.scrollHeight > el.clientHeight + 40;
      next = !isPinnedRef.current && overflow;
    }
    if (next !== showBackRef.current) {
      showBackRef.current = next;
      for (const listener of showBackListenersRef.current) {
        listener(next);
      }
    }
  }, [viewportRef, isPinnedRef]);

  return { showBackRef, subscribeShowBack, syncShowBack };
}
