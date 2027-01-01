import { expect, it, vi } from "vitest";
import { sessionResolvePermission } from "./api";
import { gateClockKey } from "./gateClock";
import { IDLE_SNAPSHOT, type PermissionPayload } from "./session";
import { resolveSessionPermission } from "./sessionPermission";

vi.mock("./api", () => ({ sessionResolvePermission: vi.fn() }));

const parent: PermissionPayload = {
  sessionId: "chat", rpcId: 0, toolCallId: "parent", toolName: "write",
  title: "Write", preview: "", scopeKey: "file", options: [{ optionId: "once" }],
};

function setup() {
  const parked = new Map([[parent.sessionId, parent]]);
  const clocks = new Map([[gateClockKey(parent.sessionId, parent.rpcId), 10]]);
  let active: PermissionPayload | null = parent;
  const state: Parameters<typeof resolveSessionPermission>[0] = {
    pendingPermBySessionRef: { current: parked },
    permRaisedAtRef: { current: clocks },
    setPerm: (fn) => { active = typeof fn === "function" ? fn(active) : fn; },
  };
  return {
    state, parked, clocks,
    active: () => active,
    show(request: PermissionPayload) {
      active = request;
      parked.set(request.sessionId, request);
      clocks.set(gateClockKey(request.sessionId, request.rpcId), 20);
    },
  };
}

it.each([
  { sessionId: "chat", rpcId: 1 },
  { sessionId: "other", rpcId: 0 },
])("keeps the new card and its clock when an old response arrives after $sessionId/$rpcId", async (ids) => {
  const ui = setup();
  let finish!: () => void;
  vi.mocked(sessionResolvePermission).mockImplementationOnce(
    () => new Promise((resolve) => { finish = () => resolve(IDLE_SNAPSHOT); }),
  );
  const pending = resolveSessionPermission(ui.state, parent, "allow_once", "once");
  expect(sessionResolvePermission).toHaveBeenCalledWith({
    sessionId: "chat", rpcId: 0, decision: "allow_once", optionId: "once",
    scopeKey: parent.scopeKey, options: parent.options, toolName: parent.toolName,
  });
  const next = { ...parent, ...ids, toolCallId: "child" };
  ui.show(next);
  finish();
  await pending;
  expect(ui.active()).toBe(next);
  expect([...ui.parked.values()]).toEqual([next]);
  expect([...ui.clocks.entries()]).toEqual([[gateClockKey(next.sessionId, next.rpcId), 20]]);
});

it("keeps the same request available for retry until the host accepts the decision", async () => {
  const ui = setup();
  vi.mocked(sessionResolvePermission).mockRejectedValueOnce(new Error("offline"));
  await expect(resolveSessionPermission(ui.state, parent, "deny", "no")).rejects.toThrow("offline");
  expect(ui.active()).toBe(parent);
  expect(ui.parked.get("chat")).toBe(parent);
  expect(ui.clocks.get(gateClockKey("chat", 0))).toBe(10);
  vi.mocked(sessionResolvePermission).mockResolvedValueOnce(IDLE_SNAPSHOT);
  await resolveSessionPermission(ui.state, parent, "deny", "no");
  expect(ui.active()).toBeNull();
  expect(ui.parked.size).toBe(0);
  expect(ui.clocks.size).toBe(0);
});
