import { afterEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("./host", () => ({ invoke, isTauri: vi.fn(), isMirrorClient: vi.fn() }));
import { pollSessionJournal, sessionMessages } from "./session";

afterEach(() => vi.resetAllMocks());

describe("session_messages transport", () => {
  it("keeps ordinary reads as arrays and requests revisions only for repair", async () => {
    invoke.mockResolvedValueOnce([]);
    expect(await sessionMessages("s")).toEqual([]);
    expect(invoke).toHaveBeenCalledExactlyOnceWith("session_messages", {
      id: "s", reconcile: true,
    });
    const unchanged = { revision: "v1", messages: null };
    invoke.mockResolvedValueOnce(unchanged);
    expect(await pollSessionJournal("s", "v1")).toEqual(unchanged);
    expect(invoke).toHaveBeenLastCalledWith("session_messages", {
      id: "s", reconcile: false, knownRevision: "v1",
    });
  });

  it("opts into a delta only for an available disk snapshot", async () => {
    const delta = { revision: "v2", appendedTo: "v1", messages: [] };
    invoke.mockResolvedValueOnce(delta);
    expect(await pollSessionJournal("s", "", "v1")).toEqual(delta);
    expect(invoke).toHaveBeenCalledExactlyOnceWith("session_messages", {
      id: "s", reconcile: false, knownRevision: "", appendAfter: "v1",
    });
  });

  it("accepts an array when a mirror is still connected to an older host", async () => {
    const rows = [{ id: "a", role: "assistant", content: "answer" }];
    invoke.mockResolvedValueOnce(rows);
    expect(await pollSessionJournal("s", "")).toEqual({ revision: "", messages: rows });
  });
});
