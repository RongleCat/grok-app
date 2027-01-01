/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { EmbeddedBrowser } from "./EmbeddedBrowser";

const host = vi.hoisted(() => ({
  isTauri: () => true,
  sideBrowserCreate: vi.fn(),
  sideBrowserClose: vi.fn(),
  sideBrowserEval: vi.fn(),
  sideBrowserInstallDownloadHook: vi.fn(),
  sideBrowserNavigate: vi.fn(),
  sideBrowserReload: vi.fn(),
  getByLabel: vi.fn(),
  unlisten: vi.fn(),
}));
vi.mock("@/lib/api", () => host);
vi.mock("@tauri-apps/api/webview", () => ({ Webview: { getByLabel: host.getByLabel } }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ label: "main" }) }));

const child = {
  setPosition: vi.fn(),
  setSize: vi.fn(),
  show: vi.fn(),
  hide: vi.fn(),
};
const props = { instanceId: "test", url: "https://example.invalid" };

function pauseNext(step: ReturnType<typeof vi.fn>, result?: unknown) {
  let release!: () => void;
  step.mockImplementationOnce(() => new Promise((resolve) => {
    release = () => resolve(result);
  }));
  return async () => {
    expect(release).toBeDefined();
    await act(async () => { release(); });
  };
}

async function mount() {
  const view = render(<EmbeddedBrowser {...props} />);
  await act(async () => { await vi.dynamicImportSettled(); });
  return view;
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  vi.resetAllMocks();
  mockIPC((command, args) => {
    if (command === "plugin:event|listen") return (args as { handler: number }).handler;
    if (command === "plugin:event|unlisten") host.unlisten();
  });
  for (const fn of Object.values(child)) fn.mockResolvedValue(undefined);
  host.getByLabel.mockResolvedValue(child);
  host.sideBrowserCreate.mockResolvedValue(undefined);
  host.sideBrowserClose.mockResolvedValue(undefined);
  host.sideBrowserEval.mockResolvedValue("complete");
  host.sideBrowserInstallDownloadHook.mockResolvedValue(undefined);
  host.sideBrowserReload.mockResolvedValue(undefined);
  host.sideBrowserNavigate.mockResolvedValue(undefined);
});

afterEach(() => {
  cleanup();
  vi.runAllTimers();
  vi.useRealTimers();
  clearMocks();
  vi.restoreAllMocks();
});

describe("EmbeddedBrowser child lifetime", () => {
  it.each([
    ["lookup", host.getByLabel, child],
    ["position", child.setPosition, undefined],
    ["size", child.setSize, undefined],
    ["show", child.show, undefined],
    ["readyState", host.sideBrowserEval, "complete"],
  ] as const)("stops setup on close during %s", async (_, step, result) => {
    const resume = pauseNext(step, result);
    const view = await mount();
    const add = vi.spyOn(window, "addEventListener");
    const calls = () => Object.values(child).map((fn) => fn.mock.calls.length);
    const before = calls();
    view.unmount();
    await resume();
    vi.advanceTimersByTime(6000);
    expect(calls()).toEqual(before);
    expect(add.mock.calls.some(([type]) => type === "resize")).toBe(false);
    expect(host.sideBrowserInstallDownloadHook).not.toHaveBeenCalled();
    expect(host.unlisten).toHaveBeenCalledTimes(3);
    expect(host.sideBrowserClose.mock.calls).toEqual([["resource-browser-test"]]);
  });

  it("leaves a reused label open when the previous create resolves", async () => {
    const resume = pauseNext(host.sideBrowserCreate);
    const first = await mount();
    first.unmount();
    const second = await mount();
    await resume();
    act(() => { vi.advanceTimersByTime(250); });
    expect(host.sideBrowserClose).not.toHaveBeenCalled();
    expect(host.getByLabel).toHaveBeenCalledTimes(1);
    expect(second.container.querySelector("[data-ready='1']")).not.toBeNull();
    second.unmount();
    vi.advanceTimersByTime(250);
    expect(host.sideBrowserClose.mock.calls).toEqual([["resource-browser-test"]]);
  });

  it("closes an orphan when creation completes after timeout and unmount", async () => {
    const resume = pauseNext(host.sideBrowserCreate);
    vi.spyOn(console, "error").mockImplementation(() => {});
    const view = await mount();
    await act(async () => { await vi.advanceTimersByTimeAsync(16000); });
    expect(view.getByRole("alert")).toBeTruthy();
    view.unmount();
    vi.advanceTimersByTime(250);
    expect(host.sideBrowserClose).toHaveBeenCalledTimes(1);
    await resume();
    vi.advanceTimersByTime(250);
    expect(host.sideBrowserClose).toHaveBeenCalledTimes(2);
    expect(host.getByLabel).not.toHaveBeenCalled();
  });

  it("cannot restart injection timers from a reload that completed after close", async () => {
    const resume = pauseNext(host.sideBrowserReload);
    const view = await mount();
    fireEvent.click(view.getAllByRole("button")[0]!);
    view.unmount();
    await resume();
    vi.advanceTimersByTime(6000);
    expect(host.sideBrowserInstallDownloadHook).not.toHaveBeenCalled();
  });
});
