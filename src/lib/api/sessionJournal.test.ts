import { afterEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("./host", () => ({ invoke, isTauri: vi.fn(), isMirrorClient: vi.fn() }));
import { pollSessionJournal, sessionCreate, sessionMessages } from "./session";

afterEach(() => vi.resetAllMocks());

it("sends a selected provider, model and effort in the same call as draft creation", async () => {
  const draftRoute = { providerId: "local", modelId: "chosen", effort: "high" };
  await sessionCreate("app", "draft", { permissionPolicy: "ask", draftRoute });
  expect(invoke).toHaveBeenCalledExactlyOnceWith("session_create", {
    projectId: "app", title: "draft", scheduled: false, permissionPolicy: "ask", draftRoute,
  });
});

it("supplies a permission only for a draft that explicitly picked it", async () => {
  await sessionCreate("a", "draft", { permissionPolicy: "ask" });
  expect(invoke).toHaveBeenLastCalledWith("session_create", {
    projectId: "a", title: "draft", scheduled: false, permissionPolicy: "ask",
  });
  await sessionCreate("a", "later", { scheduled: true });
  expect(invoke).toHaveBeenLastCalledWith("session_create", {
    projectId: "a", title: "later", scheduled: true, permissionPolicy: null,
  });
});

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
