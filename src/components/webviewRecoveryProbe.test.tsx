/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { runInNewContext } from "node:vm";
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import script from "../../scripts/check-webview-recovery.js?raw";
import { PaneToggleButton } from "./PaneToggleButton";
import { ProductTutorial } from "./ProductTutorial";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

// Use the desktop probe itself and real rendered controls. Supply layout
// information and the topmost hit target, which jsdom cannot measure.
function setup() {
  const skip = vi.fn();
  const toggle = vi.fn();
  const renderControls = (tour: boolean, open: boolean) => (
    <>
      <ProductTutorial open={tour} locale="en" onSkip={skip} onDone={vi.fn()} onClose={vi.fn()} />
      <PaneToggleButton side="left" controlsId="workbench-sidebar" label="Sidebar"
        unread={false} unreadLabel="" open={open} onToggle={toggle} />
    </>
  );
  const { rerender } = render(renderControls(true, true));
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(new DOMRect(1, 1, 32, 32));
  const hit = vi.fn<() => Element | null>(() => null);
  const probe: (args: number[]) => number[] = runInNewContext(`(${script})`, {
    window: {},
    document: { querySelector: document.querySelector.bind(document),
      querySelectorAll: document.querySelectorAll.bind(document), elementFromPoint: hit },
  });
  function sample(visible = 1) {
    let result = 0;
    act(() => { result = probe([1, 1, visible, 2, 66, 0, 0])[2]!; });
    return result;
  }
  return { sample, hit, skip, toggle, show: (open: boolean) => rerender(renderControls(false, open)) };
}

it("skips only a reachable tour and verifies both sidebar state transitions", () => {
  const ui = setup();
  ui.hit.mockReturnValue(document.body);
  expect(ui.sample()).toBe(-2);
  expect(ui.skip).not.toHaveBeenCalled();
  ui.hit.mockReturnValue(document.querySelector(".product-tutorial__skip"));
  expect(ui.sample()).toBe(-2);
  expect(ui.skip).toHaveBeenCalledOnce();
  expect(ui.toggle).not.toHaveBeenCalled();
  ui.show(true);
  ui.hit.mockReturnValue(document.querySelector(".pane-toggle"));
  expect(ui.sample()).toBe(-5);
  expect(ui.sample()).toBe(-5);
  expect(ui.toggle).toHaveBeenCalledOnce();
  ui.show(false);
  expect(ui.sample()).toBe(-6);
  expect(ui.sample()).toBe(-6);
  expect(ui.toggle).toHaveBeenCalledTimes(2);
  ui.show(true);
  expect(ui.sample()).toBe(1);
});

it("never counts a covered sidebar or an off-screen reply as a working window", () => {
  const ui = setup();
  ui.show(true);
  ui.hit.mockReturnValue(document.body);
  expect(ui.sample()).toBe(-4);
  ui.hit.mockReturnValue(document.querySelector(".pane-toggle"));
  expect(ui.sample(0)).toBe(0);
  expect(ui.toggle).not.toHaveBeenCalled();
});
