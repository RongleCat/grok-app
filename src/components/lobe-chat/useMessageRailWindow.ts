import { useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import { computeVirtualWindow, scrollTopForIndex } from "@/lib/virtualList";

// Fixed tick geometry in lobe-msg-rail.css. The rail scrolls independently
// of the transcript. Never call scrollIntoView on one of its buttons.
const ROW = 10;
const GAP = 4;
const PAD = 4;
const MAX_HEIGHT = 420;

function reveal(list: HTMLElement, index: number, count: number) {
  const top = scrollTopForIndex(index, {
    itemCount: count,
    rowHeight: ROW,
    gap: GAP,
    viewportHeight: list.clientHeight || MAX_HEIGHT,
    currentScrollTop: list.scrollTop,
    listOffsetTop: PAD,
    margin: PAD,
  });
  if (top !== list.scrollTop) list.scrollTop = top;
  return list.scrollTop;
}

export function useMessageRailWindow(
  count: number,
  activeIndex: number,
  visible: boolean,
  sessionSig: string,
) {
  const listRef = useRef<HTMLDivElement>(null);
  const [top, setTop] = useState(0);
  const [height, setHeight] = useState(MAX_HEIGHT);
  const [focused, setFocused] = useState<number | null>(null);
  const pendingFocus = useRef<number | null>(null);

  // Using the CSS height cap also bounds the first render, before measurement.
  const win = computeVirtualWindow({
    itemCount: count,
    rowHeight: ROW,
    gap: GAP,
    scrollOffset: top - PAD,
    viewportHeight: height,
  });

  // The keyed list element is replaced even when switching between two
  // sessions with identical counts and active positions.
  useLayoutEffect(() => {
    pendingFocus.current = null;
    setFocused(null);
    const list = listRef.current;
    if (!visible || !list) return;
    const measure = () => setHeight(list.clientHeight || MAX_HEIGHT);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(list);
    return () => observer.disconnect();
  }, [sessionSig, visible]);

  useLayoutEffect(() => {
    const list = listRef.current;
    if (visible && list) setTop(reveal(list, activeIndex, count));
  }, [activeIndex, count, height, sessionSig, visible]);

  // Navigation may cross the window boundary. Focus only after the requested
  // button has mounted, without moving focus when the transcript auto-follows.
  useLayoutEffect(() => {
    if (pendingFocus.current == null) return;
    const index = pendingFocus.current;
    pendingFocus.current = null;
    listRef.current?.querySelector<HTMLButtonElement>(
      `[data-node-index="${index}"]`,
    )?.focus({ preventScroll: true });
  });

  const moveFocus = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    const list = listRef.current;
    if (!list || event.metaKey || event.ctrlKey || event.altKey) return;
    const page = Math.max(
      1,
      Math.floor(((list.clientHeight || MAX_HEIGHT) - 2 * PAD) / (ROW + GAP)),
    );
    let target: number;
    switch (event.key) {
      case "ArrowUp": target = index - 1; break;
      case "ArrowDown": target = index + 1; break;
      case "PageUp": target = index - page; break;
      case "PageDown": target = index + page; break;
      case "Home": target = 0; break;
      case "End": target = count - 1; break;
      default: return;
    }
    event.preventDefault();
    event.stopPropagation();
    target = Math.max(0, Math.min(count - 1, target));
    if (target === index) return;
    pendingFocus.current = target;
    setTop(reveal(list, target, count));
    setFocused(target);
  };

  const mounted = (i: number) => i >= win.start && i < win.end;
  const tabStop = focused != null && mounted(focused)
    ? focused
    : mounted(activeIndex)
      ? activeIndex
      : Math.min(win.end - 1, Math.max(win.start, Math.ceil(top / (ROW + GAP))));

  // The flex container already contributes one gap on each spacer edge.
  return {
    start: win.start,
    end: win.end,
    listRef,
    top,
    setTop,
    tabStop,
    setFocused,
    moveFocus,
    before: Math.max(0, win.paddingTop - GAP),
    after: Math.max(0, win.paddingBottom - GAP),
  };
}
