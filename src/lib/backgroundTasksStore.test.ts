import { afterEach, describe, expect, it } from "vitest";
import { buildBackgroundFleet } from "./backgroundFleet";
import {
  adoptDraftFleet,
  backgroundFleetEvents,
  focusFleetRow,
  pushFleetEvent,
  clearDraftFleet,
  FLEET_DRAFT_ID,
  forgetFleetAutoOpen,
  getBackgroundTasksSnapshot,
  noteFleetRowsForAutoOpen,
  setBackgroundTasksOpen,
  setFleetChatContext,
  settleFleetTasks,
  toggleBackgroundTasks,
} from "./backgroundTasksStore";

afterEach(() => {
  forgetFleetAutoOpen();
  clearDraftFleet();
  setFleetChatContext("a", false);
  setBackgroundTasksOpen(false);
  setFleetChatContext("b", false);
  setBackgroundTasksOpen(false);
  setFleetChatContext("chat", false);
  setBackgroundTasksOpen(false);
  setFleetChatContext(null, false);
});

describe("backgroundTasksStore", () => {
  it("keeps the pane open state on the chat that set it", () => {
    setFleetChatContext("a", false);
    setBackgroundTasksOpen(true);
    setFleetChatContext("b", true);
    expect(getBackgroundTasksSnapshot().open).toBe(false);
    expect(getBackgroundTasksSnapshot().sessionId).toBe("b");
    setFleetChatContext("a", false);
    expect(getBackgroundTasksSnapshot().open).toBe(true);
    expect(getBackgroundTasksSnapshot().sessionId).toBe("a");
  });

  it("leaves the pane closed for a new chat", () => {
    setFleetChatContext(FLEET_DRAFT_ID, false);
    expect(getBackgroundTasksSnapshot().open).toBe(false);
    expect(getBackgroundTasksSnapshot().sessionId).toBe(FLEET_DRAFT_ID);
    adoptDraftFleet("created-closed");
    setFleetChatContext("created-closed", false);
    expect(getBackgroundTasksSnapshot().open).toBe(false);
    expect(getBackgroundTasksSnapshot().sessionId).toBe("created-closed");
  });

  it("carries a manual open or close onto the session that chat creates", () => {
    setFleetChatContext(FLEET_DRAFT_ID, false);
    expect(getBackgroundTasksSnapshot().open).toBe(false);
    setBackgroundTasksOpen(true);
    expect(getBackgroundTasksSnapshot().open).toBe(true);
    adoptDraftFleet("created");
    setFleetChatContext("created", false);
    expect(getBackgroundTasksSnapshot().open).toBe(true);
    expect(getBackgroundTasksSnapshot().sessionId).toBe("created");
    setFleetChatContext(FLEET_DRAFT_ID, false);
    expect(getBackgroundTasksSnapshot().open).toBe(false);
    setBackgroundTasksOpen(true);
    setBackgroundTasksOpen(false);
    expect(getBackgroundTasksSnapshot().open).toBe(false);
    adoptDraftFleet("created-2");
    setFleetChatContext("created-2", true);
    expect(getBackgroundTasksSnapshot().open).toBe(false);
    expect(getBackgroundTasksSnapshot().sessionId).toBe("created-2");
  });

  it("opens for a task, stays closed after dismiss, and reopens for the next task", () => {
    setFleetChatContext("chat", false);
    expect(noteFleetRowsForAutoOpen("chat", [])).toBe(false);
    expect(noteFleetRowsForAutoOpen("chat", [{ id: "task-1" }])).toBe(false);
    expect(noteFleetRowsForAutoOpen("chat", [{ id: "run-1", running: true }])).toBe(true);
    setBackgroundTasksOpen(true);
    setBackgroundTasksOpen(false);
    expect(noteFleetRowsForAutoOpen("chat", [{ id: "run-1", running: true }])).toBe(false);
    expect(getBackgroundTasksSnapshot().open).toBe(false);
    expect(noteFleetRowsForAutoOpen("chat", [{ id: "task-1", toolCallId: "call-1" }])).toBe(false);
    expect(
      noteFleetRowsForAutoOpen("chat", [
        { id: "bg-1", toolCallId: "call-1", running: true },
      ]),
    ).toBe(false);
    expect(noteFleetRowsForAutoOpen("chat", [{ id: "task-2" }])).toBe(false);
    expect(noteFleetRowsForAutoOpen("chat", [{ id: "run-2", running: true }])).toBe(true);
    setBackgroundTasksOpen(true);
    expect(getBackgroundTasksSnapshot().open).toBe(true);
    toggleBackgroundTasks();
    expect(getBackgroundTasksSnapshot().open).toBe(false);
  });

  it("stays closed for an empty snapshot followed by a finished row", () => {
    forgetFleetAutoOpen();
    expect(noteFleetRowsForAutoOpen("cold", [])).toBe(false);
    expect(
      noteFleetRowsForAutoOpen("cold", [{ id: "done-1", running: false }]),
    ).toBe(false);
    expect(
      noteFleetRowsForAutoOpen("cold", [
        { id: "done-1", running: false },
        { id: "run-1", running: true },
      ]),
    ).toBe(true);
  });

  it("leaves a chat closed when every task is already finished", () => {
    expect(
      noteFleetRowsForAutoOpen("old", [{ id: "done-1", running: false }]),
    ).toBe(false);
    expect(
      noteFleetRowsForAutoOpen("old", [{ id: "done-1", running: false }]),
    ).toBe(false);
    expect(
      noteFleetRowsForAutoOpen("live", [{ id: "run-1", running: true }]),
    ).toBe(true);
    expect(
      noteFleetRowsForAutoOpen("old", [
        { id: "done-1", running: false },
        { id: "run-2", running: true },
      ]),
    ).toBe(true);
  });
});

describe("long-lived task panes", () => {
  it("evicts cold sessions together, protects running sessions and isolates focus and notifications", () => {
    setFleetChatContext("coldest", false);
    setBackgroundTasksOpen(true);
    pushFleetEvent("coldest", "task_completed", { task_id: "old" });
    noteFleetRowsForAutoOpen("coldest", [{ id: "old", running: false }]);
    setFleetChatContext("visible", false);
    focusFleetRow("visible", "focus");
    const before = getBackgroundTasksSnapshot();
    pushFleetEvent("live-wire", "task_backgrounded", { task_id: "keep" });
    noteFleetRowsForAutoOpen("live-ui", [{ id: "agent", running: true }]);
    for (let i = 0; i < 2000; i += 1) {
      pushFleetEvent(`closed-${i}`, "task_completed", { task_id: "done" });
    }
    expect(getBackgroundTasksSnapshot()).toBe(before);
    expect(backgroundFleetEvents("coldest")).toHaveLength(0);
    expect(backgroundFleetEvents("closed-1999")).toHaveLength(1);
    expect(backgroundFleetEvents("live-wire")).toHaveLength(1);
    expect(noteFleetRowsForAutoOpen("live-ui", [{ id: "agent", running: true }])).toBe(false);
    setFleetChatContext("coldest", false);
    expect(getBackgroundTasksSnapshot()).toMatchObject({ open: false, focusId: null });
    expect(noteFleetRowsForAutoOpen("coldest", [{ id: "old", running: true }])).toBe(true);
    pushFleetEvent("live-wire", "task_completed", { task_id: "keep" });
    for (let i = 2000; i < 2100; i += 1) {
      pushFleetEvent(`closed-${i}`, "task_completed", { task_id: "done" });
    }
    expect(backgroundFleetEvents("live-wire")).toHaveLength(0);
  });

  it("caps seen keys, keeps aliases of a still-running row and exposes new tasks", () => {
    const active = { id: "start", toolCallId: "call", childSessionId: "child", running: true };
    expect(noteFleetRowsForAutoOpen("long", [active])).toBe(true);
    const history = Array.from({ length: 10000 }, (_, i) => ({ id: `done-${i}`, running: false }));
    expect(noteFleetRowsForAutoOpen("long", [active, ...history])).toBe(false);
    expect(noteFleetRowsForAutoOpen("long", [{ id: "task", toolCallId: "call", running: true }])).toBe(false);
    expect(noteFleetRowsForAutoOpen("long", [{ id: "new", running: true }])).toBe(true);
    expect(noteFleetRowsForAutoOpen("long", [{ id: "done-0", running: true }])).toBe(true);
  });

  it("does not reopen a dismissed workflow when its tool row arrives later", () => {
    expect(noteFleetRowsForAutoOpen("local", [{ id: "wf_1", running: true }])).toBe(true);
    expect(noteFleetRowsForAutoOpen("local", [{ id: "tool-1", runId: "wf_1", running: true }])).toBe(false);
  });

  it("compacts repeated snapshots and keeps an old task alive until its own completion", () => {
    const id = "long-running";
    const project = () => buildBackgroundFleet({ events: backgroundFleetEvents(id) }).rows;
    pushFleetEvent(id, "task_backgrounded", {
      task_id: "live", tool_call_id: "call", command: "build", output_file: "/tmp/example.log",
    });
    for (let i = 0; i < 4096; i += 1) {
      pushFleetEvent(id, "task_completed", { task_id: `archive-${i}` });
    }
    expect(backgroundFleetEvents(id).length).toBeLessThanOrEqual(32);
    const compact = project();
    expect(compact.length).toBeLessThan(165);
    expect(compact[0]).toMatchObject({
      id: "live", toolCallId: "call", title: "build", outputFile: "/tmp/example.log", running: true,
    });
    expect(compact.at(-1)?.id).toBe("archive-4095");
    pushFleetEvent(id, "task_completed", {
      task_snapshot: { task_id: "live", output: "done", exit_code: 0 },
    });
    for (let i = 0; i < 32; i += 1) pushFleetEvent(id, "background_tasks", { tasks: [] });
    expect(project().find((row) => row.id === "live")).toMatchObject({
      running: false, toolCallId: "call", lastLine: "done", exitCode: 0,
    });
  });

  it("releases orphaned sessions after recycle without reviving old clocks on compaction", () => {
    const sid = "recycle-open";
    setFleetChatContext(sid, false);
    pushFleetEvent(sid, "task_backgrounded", { task_id: "t", tool_call_id: "call" });
    for (let i = 0; i < 150; i += 1) {
      pushFleetEvent(`orphan-${i}`, "task_backgrounded", { task_id: "t" });
    }
    const before = getBackgroundTasksSnapshot();
    settleFleetTasks("orphan-1");
    expect(getBackgroundTasksSnapshot()).toBe(before);
    expect(buildBackgroundFleet({ events: backgroundFleetEvents(sid) }).rows[0]?.running).toBe(true);
    settleFleetTasks();
    const after = getBackgroundTasksSnapshot();
    expect(after.revision).toBe(before.revision + 1);
    expect(backgroundFleetEvents("orphan-1")).toHaveLength(0);
    settleFleetTasks();
    expect(getBackgroundTasksSnapshot()).toBe(after);
    for (let i = 0; i < 65; i += 1) {
      pushFleetEvent(sid, "background_tasks", { tasks: [{ task_id: "t", status: "running" }] });
    }
    const rows = buildBackgroundFleet({ events: backgroundFleetEvents(sid) }).rows;
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ running: false, toolCallId: "call" });
    expect(rows[0]?.exitCode).toBeUndefined();
  });

  it.each([false, true])("keeps a compacted task finished on a tool-only poll (late alias %s)", (lateAlias) => {
    const sid = `late-poll-${lateAlias}`;
    pushFleetEvent(sid, "task_backgrounded", { task_id: "t", tool_call_id: lateAlias ? "t" : "call" });
    pushFleetEvent(sid, "task_completed", { task_id: "t" });
    if (lateAlias) pushFleetEvent(sid, "task_backgrounded", { task_id: "t", tool_call_id: "call" });
    for (let i = 0; i < 32; i += 1) pushFleetEvent(sid, "background_tasks", { tasks: [] });
    pushFleetEvent(sid, "background_tasks", { tasks: [{ tool_call_id: "call", status: "running" }] });
    pushFleetEvent(sid, "task_backgrounded", { task_id: "call", tool_call_id: "call" });
    const rows = buildBackgroundFleet({ events: backgroundFleetEvents(sid) }).rows;
    expect(rows).toMatchObject([{ id: "t", toolCallId: "call", running: false }]);
  });

  it.each(["disconnect", "completion"])("keeps a newly settled task at a full history limit on %s", (reason) => {
    const sid = `full-${reason}`;
    pushFleetEvent(sid, "task_backgrounded", { task_id: "t", tool_call_id: "call" });
    for (let i = 0; i < 128; i += 1) pushFleetEvent(sid, "task_completed", { task_id: `old-${i}` });
    if (reason === "disconnect") {
      settleFleetTasks(sid);
    } else {
      pushFleetEvent(sid, "task_completed", { tool_call_id: "call" });
      for (let i = 0; i < 31; i += 1) pushFleetEvent(sid, "background_tasks", { tasks: [] });
    }
    const rows = buildBackgroundFleet({
      events: backgroundFleetEvents(sid),
      tools: [{ id: "call", name: "bash", title: "[bg] build", status: "running" }],
    }).rows;
    expect(rows.find((row) => row.toolCallId === "call")).toMatchObject({ id: "t", running: false });
    expect(rows).toHaveLength(128);
  });
});
