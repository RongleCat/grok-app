/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  killTerminalPtySession,
  peekTerminalPtySession,
} from "@/lib/terminalPtySession";
import { TerminalTab } from "./TerminalTab";

const host = vi.hoisted(() => ({
  isTauri: () => true,
  terminalPtySpawn: vi.fn(),
  terminalPtyKill: vi.fn(),
  terminalPtyWrite: vi.fn(),
  terminalPtyResize: vi.fn(),
  listen: vi.fn(),
  disposeInput: vi.fn(),
  write: vi.fn(),
  onInput: vi.fn(),
}));
vi.mock("@/lib/api", () => host);
vi.mock("@/lib/api/host", () => host);
vi.mock("@xterm/addon-fit", () => ({ FitAddon: class { fit() {} } }));
vi.mock("@xterm/addon-webgl", () => ({
  WebglAddon: class { onContextLoss() {} dispose() {} },
}));
vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    cols = 80;
    rows = 24;
    options = {};
    loadAddon() {}
    open() {}
    focus() {}
    dispose() {}
    writeln() {}
    write = host.write;
    onData = host.onInput;
  },
}));

const props = { locale: "en", projectPath: "/a", tabId: "test-terminal" };
const offData = vi.fn();
const offExit = vi.fn();
const spawned = { sessionId: "pty-a", cwd: "/a" };

beforeEach(() => {
  vi.resetAllMocks();
  host.terminalPtySpawn.mockResolvedValue(spawned);
  host.terminalPtyKill.mockResolvedValue(undefined);
  host.terminalPtyWrite.mockResolvedValue(undefined);
  host.terminalPtyResize.mockResolvedValue(undefined);
  host.onInput.mockReturnValue({ dispose: host.disposeInput });
  host.listen.mockImplementation(async (event) =>
    event === "terminal://data" ? offData : offExit,
  );
});
afterEach(cleanup);

describe("TerminalTab PTY lifetime", () => {
  it.each(["terminal://data", "terminal://exit"])(
    "unsubscribes a late %s listener after close without resuming boot",
    async (pendingEvent) => {
      let finish!: () => void;
      host.listen.mockImplementation((event) => {
        const stop = event === "terminal://data" ? offData : offExit;
        if (event !== pendingEvent) return Promise.resolve(stop);
        return new Promise((resolve) => { finish = () => resolve(stop); });
      });
      const view = render(<TerminalTab {...props} />);
      await waitFor(() => expect(finish).toBeDefined());
      view.unmount();
      await act(async () => { finish(); });
      expect(offData).toHaveBeenCalledTimes(1);
      expect(offExit).toHaveBeenCalledTimes(pendingEvent === "terminal://exit" ? 1 : 0);
      expect(host.listen).toHaveBeenCalledTimes(pendingEvent === "terminal://exit" ? 2 : 1);
      expect(host.disposeInput).toHaveBeenCalledTimes(1);
      expect(host.terminalPtyKill.mock.calls).toEqual([["pty-a"]]);
      expect(peekTerminalPtySession(props.tabId)).toBeNull();
    },
  );

  it("kills a late spawn once without attaching any listeners", async () => {
    let finish!: () => void;
    host.terminalPtySpawn.mockImplementationOnce(() =>
      new Promise((resolve) => { finish = () => resolve(spawned); }),
    );
    const view = render(<TerminalTab {...props} />);
    await waitFor(() => expect(finish).toBeDefined());
    view.unmount();
    await act(async () => { finish(); });
    expect(host.terminalPtyKill.mock.calls).toEqual([["pty-a"]]);
    expect(host.listen).not.toHaveBeenCalled();
  });

  it("keeps the replacement PTY wired when an earlier boot resolves after restart", async () => {
    let finish!: () => void;
    const offOld = vi.fn();
    host.listen.mockImplementationOnce(() =>
      new Promise((resolve) => { finish = () => resolve(offOld); }),
    );
    host.terminalPtySpawn.mockResolvedValueOnce(spawned)
      .mockResolvedValueOnce({ sessionId: "pty-b", cwd: "/b" });
    const view = render(<TerminalTab {...props} />);
    await waitFor(() => expect(finish).toBeDefined());
    view.rerender(<TerminalTab {...props} projectPath="/b" />);
    fireEvent.click(view.getByRole("button"));
    await waitFor(() => expect(host.listen).toHaveBeenCalledTimes(3));
    await act(async () => { finish(); });
    expect(offOld).toHaveBeenCalledTimes(1);
    expect(peekTerminalPtySession(props.tabId)).toBe("pty-b");
    host.listen.mock.calls[0]![1]({ sessionId: "pty-a", data: "stale" });
    host.listen.mock.calls[1]![1]({ sessionId: "pty-b", data: "new" });
    host.onInput.mock.calls[1]![0]("typed");
    expect(host.write.mock.calls).toEqual([["new"]]);
    expect(host.terminalPtyWrite.mock.calls).toEqual([["pty-b", "typed"]]);
    // A bottom-terminal close can kill the PTY before React unmounts.
    await killTerminalPtySession(props.tabId);
    view.unmount();
    expect(offData).toHaveBeenCalledTimes(1);
    expect(offExit).toHaveBeenCalledTimes(1);
    expect(host.terminalPtyKill.mock.calls).toEqual([["pty-a"], ["pty-b"]]);
  });

  it("releases a partially wired PTY on listener failure", async () => {
    host.listen.mockResolvedValueOnce(offData).mockRejectedValueOnce(new Error("IPC failed"));
    const view = render(<TerminalTab {...props} />);
    await view.findByRole("alert");
    expect(offData).toHaveBeenCalledTimes(1);
    expect(host.disposeInput).toHaveBeenCalledTimes(1);
    expect(peekTerminalPtySession(props.tabId)).toBeNull();
    view.unmount();
    expect(host.terminalPtyKill.mock.calls).toEqual([["pty-a"]]);
  });

  it("drops both listeners when the shell exits and does not kill an ended PTY", async () => {
    const view = render(<TerminalTab {...props} />);
    await waitFor(() => expect(host.listen).toHaveBeenCalledTimes(2));
    act(() => host.listen.mock.calls[1]![1]({ sessionId: "pty-a", code: 0 }));
    expect(view.getByRole("status").getAttribute("data-kind")).toBe("session_ended");
    expect(offData).toHaveBeenCalledTimes(1);
    expect(offExit).toHaveBeenCalledTimes(1);
    expect(peekTerminalPtySession(props.tabId)).toBeNull();
    view.unmount();
    expect(host.terminalPtyKill).not.toHaveBeenCalled();
  });
});
