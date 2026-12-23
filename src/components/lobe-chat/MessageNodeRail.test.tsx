/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { SessionMessageNode } from "@/lib/sessionMessageNodes";
import { MSG_RAIL_SIDE_CHANGE_EVENT, MSG_RAIL_SIDE_ATTR } from "@/lib/msgRailSidePref";
import { MessageNodeRail } from "./MessageNodeRail";

function railProps(count = 1001, session = "s") {
  const nodes = Array.from({ length: count }, (_, i): SessionMessageNode => ({
    id: session + i,
    messageIndex: i,
    nodeIndex: i,
    role: i % 2 ? "assistant" : "user",
    preview: `Preview ${i}`,
    status: "done",
    promptIndex: i % 2 ? null : i / 2,
  }));
  return {
    nodes,
    activeId: nodes[0]?.id ?? null,
    onSelect: vi.fn(),
    onPrev: vi.fn(),
    onNext: vi.fn(),
    labels: {
      aria: "Messages", prev: "Previous", next: "Next",
      userRole: "User", assistantRole: "Assistant",
      count: (i: number, total: number) => `${i} / ${total}`,
    },
  };
}

function tick(index: number) {
  return screen.getByRole("list").querySelector<HTMLButtonElement>(
    `[data-node-index="${index}"]`,
  );
}

function checkWindow() {
  const list = screen.getByRole("list");
  const buttons = within(list).getAllByRole("button");
  expect(buttons.length).toBeLessThanOrEqual(43);
  expect(buttons.filter((b) => b.tabIndex === 0)).toHaveLength(1);
  const spacers = Array.from(list.querySelectorAll<HTMLElement>("[aria-hidden=true]"));
  const padding = spacers.reduce((px, el) => px + Number.parseInt(el.style.height, 10) + 4, 0);
  expect(padding + buttons.length * 14 - 4).toBe(1001 * 14 - 4);
}

afterEach(() => {
  cleanup();
  document.documentElement.removeAttribute(MSG_RAIL_SIDE_ATTR);
  vi.restoreAllMocks();
});

describe("MessageNodeRail", () => {
  it("bounds 1,001 ticks on first paint, idle, wheel scroll and programmatic navigation", () => {
    const props = railProps();
    const { rerender } = render(<MessageNodeRail {...props} />);
    const list = screen.getByRole("list");
    checkWindow();
    expect(tick(0)?.getAttribute("aria-current")).toBe("true");
    expect(tick(500)).toBeNull();
    fireEvent.mouseEnter(tick(0)!);
    expect(screen.getByRole("tooltip").textContent).toContain("1 / 1001");
    fireEvent.scroll(list, { target: { scrollTop: 14 * 500 } });
    checkWindow();
    expect(screen.queryByRole("tooltip")).toBeNull();
    expect(tick(0)).toBeNull();
    const middle = tick(500)!;
    expect(middle.parentElement?.getAttribute("aria-posinset")).toBe("501");
    expect(middle.parentElement?.getAttribute("aria-setsize")).toBe("1001");
    fireEvent.click(middle);
    expect(props.onSelect).toHaveBeenCalledExactlyOnceWith(props.nodes[500]);
    fireEvent.mouseEnter(middle);
    expect(screen.getByRole("tooltip").textContent).toContain("501 / 1001");
    rerender(<MessageNodeRail {...props} activeId="s1000" />);
    expect(screen.queryByRole("tooltip")).toBeNull();
    expect(tick(1000)?.getAttribute("aria-current")).toBe("true");
    expect(list.scrollTop).toBeGreaterThan(13000);
    expect(document.activeElement).toBe(document.body);
    checkWindow();
  });

  it("uses one Tab stop and moves focus across distant windows without selecting until Enter", async () => {
    const props = railProps();
    const user = userEvent.setup();
    render(<><MessageNodeRail {...props} /><button>After</button></>);
    const list = screen.getByRole("list");
    Object.defineProperty(list, "clientHeight", { value: 148 });
    await user.tab();
    expect(document.activeElement).toBe(tick(0));
    await user.keyboard("{End}");
    expect(document.activeElement).toBe(tick(1000));
    expect(screen.getByRole("tooltip").textContent).toContain("1001 / 1001");
    checkWindow();
    await user.keyboard("{ArrowUp}{PageUp}");
    expect(document.activeElement).toBe(tick(989));
    await user.keyboard("{PageDown}{ArrowDown}{Home}{ArrowDown}");
    expect(document.activeElement).toBe(tick(1));
    expect(props.onSelect).not.toHaveBeenCalled();
    await user.keyboard("{Enter}");
    expect(props.onSelect).toHaveBeenCalledExactlyOnceWith(props.nodes[1]);
    expect(screen.queryByRole("tooltip")).toBeNull();
    expect(document.activeElement).toBe(tick(1));
    await user.tab();
    expect(document.activeElement).toBe(screen.getByText("After"));
    expect(screen.queryByRole("tooltip")).toBeNull();
  });

  it("dismisses a clicked preview without losing focus or the next hover", async () => {
    const user = userEvent.setup();
    const props = railProps(4);
    render(<MessageNodeRail {...props} />);
    await user.hover(tick(1)!);
    expect(screen.getByRole("tooltip").textContent).toContain("2 / 4");
    await user.click(tick(1)!);
    expect(props.onSelect).toHaveBeenCalledExactlyOnceWith(props.nodes[1]);
    expect(screen.queryByRole("tooltip")).toBeNull();
    expect(document.activeElement).toBe(tick(1));
    await user.hover(tick(2)!);
    expect(screen.getByRole("tooltip").textContent).toContain("3 / 4");
  });

  it("keeps the focused preview when the virtual list moves under a stationary mouse", async () => {
    const user = userEvent.setup();
    const props = railProps();
    render(<MessageNodeRail {...props} activeId="s998" />);
    await user.click(tick(998)!);
    const cursor = { clientX: 18, clientY: 410 };
    fireEvent.mouseMove(tick(998)!, cursor);
    await user.keyboard("{Home}");
    expect(document.activeElement).toBe(tick(0));
    const underMouse = tick(29)!;
    fireEvent.mouseEnter(underMouse, cursor);
    fireEvent.mouseMove(underMouse, cursor);
    expect(screen.getByRole("tooltip").textContent).toContain("1 / 1001");
    await user.keyboard("{ArrowDown}");
    fireEvent.mouseLeave(tick(1)!, cursor);
    fireEvent.mouseEnter(underMouse, cursor);
    expect(document.activeElement).toBe(tick(1));
    expect(screen.getByRole("tooltip").textContent).toContain("2 / 1001");

    // A real move inside the same button need not fire another mouseenter.
    fireEvent.mouseMove(underMouse, { ...cursor, clientY: 411 });
    expect(screen.getByRole("tooltip").textContent).toContain("30 / 1001");
    expect(document.activeElement).toBe(tick(1));
    await user.keyboard("{ArrowUp}");
    expect(screen.getByRole("tooltip").textContent).toContain("1 / 1001");
    fireEvent.pointerLeave(screen.getByRole("list").parentElement!);
    expect(screen.queryByRole("tooltip")).toBeNull();
    fireEvent.mouseEnter(tick(3)!);
    expect(screen.getByRole("tooltip").textContent).toContain("4 / 1001");
    expect(props.onSelect).toHaveBeenCalledTimes(1);
  });

  it("keeps short lists intact with hover previews on both sides and previous/next controls", () => {
    const props = railProps(3);
    render(<MessageNodeRail {...props} activeId="s1" />);
    expect(screen.getAllByRole("listitem")).toHaveLength(3);
    const cluster = screen.getByRole("list").parentElement!;
    fireEvent.pointerEnter(cluster);
    fireEvent.mouseEnter(tick(1)!);
    expect(screen.getByRole("tooltip").style.left).toBe("8px");
    fireEvent.mouseLeave(tick(1)!);
    document.documentElement.setAttribute(MSG_RAIL_SIDE_ATTR, "right");
    fireEvent(window, new Event(MSG_RAIL_SIDE_CHANGE_EVENT));
    fireEvent.mouseEnter(tick(2)!);
    expect(screen.getByRole("tooltip").style.right).not.toBe("");
    fireEvent.click(screen.getByRole("button", { name: "Previous" }));
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
    expect(props.onPrev).toHaveBeenCalledOnce();
    expect(props.onNext).toHaveBeenCalledOnce();
    fireEvent.pointerLeave(cluster);
    expect(screen.queryByRole("tooltip")).toBeNull();
  });

  it("hands previews between Tab focus, boundary navigation and mouse hover", async () => {
    const user = userEvent.setup();
    render(<><MessageNodeRail {...railProps(4)} /><button>After</button></>);
    const cursor = { clientX: 22, clientY: 40 };
    fireEvent.mouseMove(tick(2)!, cursor);
    await user.tab();
    fireEvent.mouseEnter(tick(2)!, cursor);
    expect(document.activeElement).toBe(tick(0));
    expect(screen.getByRole("tooltip").textContent).toContain("1 / 4");
    fireEvent.mouseMove(tick(2)!, { ...cursor, clientX: 23 });
    expect(screen.getByRole("tooltip").textContent).toContain("3 / 4");
    await user.keyboard("{Home}");
    expect(screen.getByRole("tooltip").textContent).toContain("1 / 4");
    await user.tab();
    expect(document.activeElement).toBe(screen.getByText("After"));
    expect(screen.queryByRole("tooltip")).toBeNull();
    fireEvent.mouseEnter(tick(1)!);
    expect(screen.getByRole("tooltip").textContent).toContain("2 / 4");
    await user.click(tick(2)!);
    await user.hover(tick(3)!);
    expect(screen.getByRole("tooltip").textContent).toContain("4 / 4");
  });

  it("resets scroll and stale hover state for a different session of the same length", () => {
    const { rerender } = render(<MessageNodeRail {...railProps()} activeId="s1000" />);
    fireEvent.mouseEnter(tick(1000)!);
    rerender(<MessageNodeRail {...railProps(1001, "b")} activeId={null} />);
    expect(screen.getByRole("list").scrollTop).toBe(0);
    expect(tick(0)?.dataset.nodeId).toBe("b0");
    expect(screen.queryByRole("tooltip")).toBeNull();
    checkWindow();
  });

  it("rebinds sizing and the tab stop on a new session with the same count and cursor", () => {
    const observe = vi.spyOn(ResizeObserver.prototype, "observe");
    const disconnect = vi.spyOn(ResizeObserver.prototype, "disconnect");
    const { rerender } = render(<MessageNodeRail {...railProps()} activeId={null} />);
    const firstList = screen.getByRole("list");
    fireEvent.scroll(firstList, { target: { scrollTop: 7000 } });
    fireEvent.focus(tick(501)!);
    expect(tick(501)?.tabIndex).toBe(0);
    rerender(<MessageNodeRail {...railProps(1001, "b")} activeId={null} />);
    const secondList = screen.getByRole("list");
    expect(secondList).not.toBe(firstList);
    expect(disconnect).toHaveBeenCalled();
    expect(observe).toHaveBeenLastCalledWith(secondList);
    expect(secondList.scrollTop).toBe(0);
    expect(tick(0)?.tabIndex).toBe(0);
    fireEvent.scroll(secondList, { target: { scrollTop: 7000 } });
    expect(tick(500)?.tabIndex).toBe(0);
    expect(tick(501)?.tabIndex).toBe(-1);
    checkWindow();
  });

  it("hides when the conversation has too little gutter", () => {
    const chat = document.createElement("div");
    chat.className = "lobe-chat";
    chat.innerHTML = '<div><div class="lobe-chat__inner"></div></div>';
    const scrollParentRef = { current: chat.firstElementChild as HTMLElement };
    render(<MessageNodeRail {...railProps()} scrollParentRef={scrollParentRef} />);
    expect(screen.queryByRole("navigation")).toBeNull();
  });
});
