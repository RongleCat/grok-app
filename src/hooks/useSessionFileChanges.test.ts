/**
 * @vitest-environment jsdom
 */
import { act, renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { useSessionFileChanges } from "./useSessionFileChanges";
import { MAX_IDLE_JOURNALS, sessionTranscriptStore as store } from "@/lib/sessionTranscriptStore";
import type { ChatMessage } from "@/lib/session";
import type { SessionFileChange } from "@/lib/sessionChanges";

function change(path: string): SessionFileChange {
  return {
    toolCallId: "tc",
    toolKind: "write",
    status: "completed",
    path,
    name: path,
    before: undefined,
    after: "x",
    updatedAt: "2026-09-10T00:00:00Z",
  };
}

describe("useSessionFileChanges", () => {
  it("returns an empty list for unknown sessions", () => {
    const { result } = renderHook(() => useSessionFileChanges());
    expect(result.current.changesFor("nope")).toEqual([]);
  });

  it("returns an empty list for null / empty session ids", () => {
    const { result } = renderHook(() => useSessionFileChanges());
    expect(result.current.changesFor(null)).toEqual([]);
    expect(result.current.changesFor("")).toEqual([]);
  });

  it("keeps failed and pending proposals out of Review and the dirty count", () => {
    const { result } = renderHook(() => useSessionFileChanges());
    act(() => {
      result.current.setSessionChangesById({
        s1: [change("ok.ts"), { ...change("pending.ts"), status: "pending" },
          { ...change("no.ts"), status: "denied" }],
      });
    });
    const rows = result.current.changesFor("s1");
    expect(rows.map((item) => item.path)).toEqual(["ok.ts"]);
    expect(result.current.changesFor("s1")).toBe(rows);
  });

  it("returns recorded changes per session id", () => {
    const { result } = renderHook(() => useSessionFileChanges());
    act(() => {
      result.current.setSessionChangesById((prev) => ({
        ...prev,
        "s1": [change("a.ts")],
        "s2": [change("b.ts"), change("c.ts")],
      }));
    });
    expect(result.current.changesFor("s1")).toHaveLength(1);
    expect(result.current.changesFor("s2")).toHaveLength(2);
    expect(result.current.changesFor("s3")).toEqual([]);
  });

  it("keeps other sessions intact when one is updated", () => {
    const { result } = renderHook(() => useSessionFileChanges());
    act(() => {
      result.current.setSessionChangesById(() => ({ s1: [change("a.ts")] }));
    });
    act(() => {
      result.current.setSessionChangesById((prev) => ({
        ...prev,
        s2: [change("b.ts")],
      }));
    });
    expect(result.current.changesFor("s1")).toHaveLength(1);
    expect(result.current.changesFor("s2")).toHaveLength(1);
  });
});

describe("projecting changes from the current transcript", () => {
  const tool = (id: string, status: string, path = "a.ts"): ChatMessage => ({
    id: "tool-" + id, role: "tool", marker: "tool_step", content: "write",
    toolKind: "write", toolPath: path, toolStatus: status, toolCallId: id,
  });

  it("keeps patch text only for its matching path and successful call", () => {
    const { result } = renderHook(useSessionFileChanges);
    const patch = { ...change("a.ts"), before: "old", after: "new" };
    act(() => result.current.setSessionChangesById({ a: [patch], b: [change("b.ts")] }));
    act(() => result.current.restoreChanges("a", [tool("tc", "completed")]));
    expect(result.current.changesFor("a")).toMatchObject([{ before: "old", after: "new" }]);
    act(() => result.current.restoreChanges("a", [
      tool("tc", "completed", "other.ts"), tool("new", "completed"),
    ]));
    expect(result.current.changesFor("a")).toHaveLength(2);
    for (const row of result.current.changesFor("a")) expect(row.after).toBeUndefined();
    act(() => result.current.restoreChanges("a", [tool("new", "denied")]));
    expect(result.current.changesFor("a")).toEqual([]);
    expect(result.current.changesFor("b")).toEqual([change("b.ts")]);
  });

  it("drops rewound calls and never revives an unidentifiable snapshot", () => {
    const { result } = renderHook(useSessionFileChanges);
    act(() => result.current.setSessionChangesById({ a: [{ ...change("a.ts"), toolCallId: undefined }] }));
    act(() => result.current.restoreChanges("a", [tool("x", "completed")]));
    expect(result.current.changesFor("a")[0]?.after).toBeUndefined();
    act(() => result.current.restoreChanges("a", []));
    expect(result.current.changesFor("a")).toEqual([]);
  });

  it("preserves a concurrent pending patch until that call is confirmed", () => {
    const { result } = renderHook(useSessionFileChanges);
    const pending = (toolCallId: string) => ({
      ...change("a.ts"), status: "pending", toolCallId, after: toolCallId,
    });
    act(() => result.current.setSessionChangesById({
      a: [{ ...change("a.ts"), pendingEdits: [pending("first"), pending("second")] }],
    }));
    act(() => result.current.restoreChanges("a", [
      tool("tc", "completed"), tool("first", "denied"), tool("second", "pending"),
    ]));
    expect(result.current.changesFor("a")).toMatchObject([{ after: "x" }]);
    expect(result.current.sessionChangesById.a?.[0]?.pendingEdits).toEqual([pending("second")]);
    act(() => result.current.restoreChanges("a", [tool("second", "completed")]));
    expect(result.current.changesFor("a")).toMatchObject([{ after: "second" }]);
    expect(result.current.changesFor("a")[0]).not.toHaveProperty("pendingEdits");
  });

  it("releases idle patches when their journals are evicted and leaves live changes alone", () => {
    store.resetForTests();
    const { result, unmount } = renderHook(useSessionFileChanges);
    try {
      act(() => result.current.setSessionChangesById({ s0: [change("old.ts")], live: [change("live.ts")] }));
      act(() => {
        store.setViewingSessionId("live");
        for (let i = 0; i <= MAX_IDLE_JOURNALS; i++) {
          const id = "s" + i;
          const rows = [tool(id, "completed")];
          store.cacheSession(id, rows);
          store.rememberDiskSnapshot(id, undefined, rows);
        }
      });
      expect(store.getCached("s0")).toBeUndefined();
      expect(result.current.sessionChangesById).not.toHaveProperty("s0");
      expect(result.current.changesFor("live")).toEqual([change("live.ts")]);
    } finally {
      unmount();
      store.resetForTests();
    }
  });
});
