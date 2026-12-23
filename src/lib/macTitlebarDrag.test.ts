// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { installMacTitlebarDrag } from "./macTitlebarDrag";

const start = vi.fn(async () => {});
const native = vi.fn();
const displace = vi.fn(async () => {});
let dispose = () => {};
function setup(platform: "mac" | "win" = "mac") {
  document.body.innerHTML = '<header data-tauri-drag-region="deep"><h1>Chat</h1><button><i></i></button><span data-tauri-drag-region="false"></span></header>';
  document.addEventListener("mousedown", native);
  dispose = installMacTitlebarDrag(document, platform, start, displace);
}
function mouse(type: string, screenX = 100, selector = "h1", detail = 1, buttons = 1) {
  document.querySelector(selector)!.dispatchEvent(new MouseEvent(type, {
    bubbles: true, cancelable: true, detail, buttons, screenX, screenY: 80,
  }));
}
afterEach(() => {
  dispose();
  document.removeEventListener("mousedown", native);
  document.body.replaceChildren();
  vi.clearAllMocks();
});
describe("macOS Dock restore (#1416)", () => {
  it("does not hand a stationary click or small tremor to AppKit", () => {
    setup();
    mouse("mousedown");
    mouse("mousemove", 102);
    mouse("mouseup");
    mouse("mousemove", 410);
    expect(start).not.toHaveBeenCalled();
    expect(native).not.toHaveBeenCalled();
  });
  it("starts one native drag after movement and preserves double-click", () => {
    setup();
    mouse("mousedown");
    mouse("mousemove", 105);
    mouse("mousemove", 160);
    mouse("mouseup");
    mouse("mousedown", 100, "h1", 2);
    expect(start).toHaveBeenCalledTimes(1);
    expect(native).toHaveBeenCalledTimes(1);
  });
  it("ignores controls, lost buttons, blur and disabled regions", () => {
    setup();
    for (const selector of ["i", "span"]) {
      mouse("mousedown", 100, selector);
      mouse("mousemove", 120);
    }
    mouse("mousedown");
    window.dispatchEvent(new Event("blur"));
    mouse("mousemove", 120);
    mouse("mousedown");
    mouse("mousemove", 120, "h1", 1, 0);
    mouse("mousemove", 140);
    expect(start).not.toHaveBeenCalled();
    expect(native).toHaveBeenCalledTimes(2);
  });
  it("uses the actual displacement for batched WebKit accessibility events only", () => {
    setup();
    mouse("mousedown", 100, "h1", 1, 0);
    mouse("mouseup", 101, "h1", 1, 0);
    expect(displace).not.toHaveBeenCalled();
    mouse("mousedown", 100, "h1", 1, 0);
    mouse("mousemove", 121, "h1", 1, 0);
    mouse("mouseup", 146, "h1", 1, 0);
    expect(displace).toHaveBeenCalledExactlyOnceWith(46, 0);
    expect(start).not.toHaveBeenCalled();
  });
  it("leaves Windows caption input alone", () => {
    setup("win");
    mouse("mousedown");
    mouse("mousemove", 125);
    expect(native).toHaveBeenCalledOnce();
    expect(start).not.toHaveBeenCalled();
  });
});
