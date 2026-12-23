/** @vitest-environment jsdom */
import { renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { useStartupSessionRestore } from "./useStartupSessionRestore";

const options = () => ({
  workbenchReady: true, windowRoleReady: true, desktop: true, hydrated: false,
  secondary: false, focusId: null as string | null, sessions: [] as { id: string; archived?: boolean }[],
  enabled: false, lastSessionId: null as string | null, hasUserSelection: () => false,
  open: vi.fn(), missing: vi.fn(), restoreDraft: vi.fn(),
});

describe("startup session restoration", () => {
  it("does not consume the only restore when the shell beats list and settings IPC", () => {
    const early = options();
    const { rerender } = renderHook((props) => useStartupSessionRestore(props), { initialProps: early });
    const ready = { ...early, sessions: [{ id: "old" }] };
    rerender(ready);
    expect(early.restoreDraft).not.toHaveBeenCalled();
    rerender({ ...ready, hydrated: true, enabled: true, lastSessionId: "old" });
    rerender({ ...ready, hydrated: true, enabled: false });
    expect(early.open).toHaveBeenCalledExactlyOnceWith({ id: "old" });
    expect(early.restoreDraft).not.toHaveBeenCalled();
  });

  it("keeps a composer edit or explicit session selection made while waiting", () => {
    const early = options();
    const { rerender } = renderHook((props) => useStartupSessionRestore(props), { initialProps: early });
    const ready = { ...early, hydrated: true, enabled: true, lastSessionId: "old", sessions: [{ id: "old" }] };
    rerender({ ...ready, hasUserSelection: () => true });
    rerender(ready);
    expect(early.open).not.toHaveBeenCalled();
    expect(early.restoreDraft).not.toHaveBeenCalled();
  });

  it("prefers an explicit window target and resolves a genuinely empty list", () => {
    const base = { ...options(), hydrated: true, secondary: true, focusId: "linked", enabled: true, lastSessionId: "old" };
    renderHook(() => useStartupSessionRestore({ ...base, sessions: [{ id: "linked" }, { id: "old" }] }));
    expect(base.open).toHaveBeenCalledExactlyOnceWith({ id: "linked" });
    renderHook(() => useStartupSessionRestore(base));
    expect(base.missing).toHaveBeenCalledOnce();
    expect(base.restoreDraft).not.toHaveBeenCalled();
  });

  it("restores only the draft when opted out, archived, or in browser preview", () => {
    const base = options();
    renderHook(() => useStartupSessionRestore({ ...base, hydrated: true }));
    renderHook(() => useStartupSessionRestore({ ...base, hydrated: true, enabled: true,
      lastSessionId: "old", sessions: [{ id: "old", archived: true }] }));
    renderHook(() => useStartupSessionRestore({ ...base, desktop: false }));
    expect(base.open).not.toHaveBeenCalled();
    expect(base.restoreDraft).toHaveBeenCalledTimes(3);
  });
});
