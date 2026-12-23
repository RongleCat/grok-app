import { getCurrentWindow, PhysicalPosition } from "@tauri-apps/api/window";
import { detectAppPlatform, type AppPlatform } from "./appPlatform";

const interactive = [
  "a", "button", "input", "textarea", "label", "summary", "select",
  "[contenteditable]:not([contenteditable='false'])", "[tabindex]:not([tabindex='-1'])",
  ...["button", "link", "menuitem", "tab", "checkbox", "radio", "switch", "option"]
    .map((role) => `[role="${role}"]`),
].join(",");

function isCaption(e: MouseEvent): boolean {
  for (const node of e.composedPath()) {
    if (!(node instanceof Element)) continue;
    const region = node.getAttribute("data-tauri-drag-region");
    if (region === "false" || node.matches(interactive)) return false;
    if (region === "deep") return true;
    if (region != null) return node === e.target;
  }
  return false;
}

/** Accessibility drags can deliver the down, move and up in one WebKit
 * batch. At that point AppKit no longer has a mouse-down event to drag.
 * Use the measured displacement once, on release, for this case only. */
async function applyDisplacement(dx: number, dy: number): Promise<void> {
  const win = getCurrentWindow();
  const [origin, scale, fullscreen] = await Promise.all([
    win.outerPosition(), win.scaleFactor(), win.isFullscreen(),
  ]);
  if (fullscreen) return;
  await win.setPosition(new PhysicalPosition(
    Math.round(origin.x + dx * scale),
    Math.round(origin.y + dy * scale),
  ));
}

/**
 * macOS Overlay: Tauri normally asks AppKit to drag on the very first down.
 * After a Dock restore, AppKit's current event can still be the expose event.
 * Wait for a real left-button move, and leave double-clicks to Tauri (#1416).
 */
export function installMacTitlebarDrag(
  doc = document,
  platform: AppPlatform = detectAppPlatform(),
  start = () => getCurrentWindow().startDragging(),
  displace = applyDisplacement,
): () => void {
  if (platform !== "mac") return () => {};
  let pending: { x: number; y: number; hasButtonMask: boolean } | null = null;
  const clear = () => { pending = null; };
  const down = (e: MouseEvent) => {
    clear();
    if (e.button !== 0 || e.detail !== 1 || !isCaption(e)) return;
    // Intercept only the native drag listener at document bubble time.
    e.stopPropagation();
    e.preventDefault();
    pending = { x: e.screenX, y: e.screenY, hasButtonMask: !!(e.buttons & 1) };
  };
  const move = (e: MouseEvent) => {
    if (!pending) return;
    // WKWebView can expose a zero buttons mask throughout a native
    // accessibility drag, including on the initial left mousedown.
    if (!pending.hasButtonMask && e.buttons === 0) return;
    if (!(e.buttons & 1)) return clear();
    if (Math.hypot(e.screenX - pending.x, e.screenY - pending.y) < 4) return;
    clear();
    void start().catch(() => {});
  };
  const up = (e: MouseEvent) => {
    const press = pending;
    clear();
    if (!press || press.hasButtonMask || e.button !== 0) return;
    const dx = e.screenX - press.x;
    const dy = e.screenY - press.y;
    if (Math.hypot(dx, dy) >= 4) void displace(dx, dy).catch(() => {});
  };
  doc.addEventListener("mousedown", down, true);
  doc.addEventListener("mousemove", move, true);
  doc.addEventListener("mouseup", up, true);
  doc.addEventListener("pointercancel", clear, true);
  doc.defaultView?.addEventListener("blur", clear);
  return () => {
    clear();
    doc.removeEventListener("mousedown", down, true);
    doc.removeEventListener("mousemove", move, true);
    doc.removeEventListener("mouseup", up, true);
    doc.removeEventListener("pointercancel", clear, true);
    doc.defaultView?.removeEventListener("blur", clear);
  };
}
