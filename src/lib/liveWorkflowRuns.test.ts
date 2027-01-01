import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { backgroundFleetEvents, pushFleetEvent, settleFleetTasks } from "./backgroundTasksStore";
import { liveWorkflowRuns } from "./liveWorkflowRuns";
import { presentFleet } from "./workflowRunView";

function emit(sid: string, runId: string, revision: number, running: boolean) {
  pushFleetEvent(sid, "workflow_updated", {
    revision,
    run: {
      runId, name: "local-check", status: running ? "active" : "complete", running,
      elapsedMs: 141, currentPhase: "Inspect",
      phases: [{ title: "Inspect", state: running ? "active" : "done" }],
      agents: [{
        agentId: "agent-1", label: "reader", phase: "Inspect", running,
        state: running ? "running" : "completed", durationMs: 0, tokensUsed: 0,
      }],
    },
  });
}

describe("JS workflow fleet revisions", () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => {
    settleFleetTasks();
    vi.runAllTimers();
    vi.useRealTimers();
  });

  it("scopes placeholder agent clocks, revisions, and disconnection to the owning chat", () => {
    emit("a", "wf_same", 10, true);
    const first = liveWorkflowRuns("a");
    vi.advanceTimersByTime(5_000);
    emit("b", "wf_same", 1, true);
    const second = liveWorkflowRuns("b");
    expect(liveWorkflowRuns("a")).toBe(first);
    expect(first[0].agents[0].startedAtMs).toBe(Date.now() - 5_000);
    expect(second[0].agents[0].startedAtMs).toBe(Date.now());
    expect(presentFleet([], second, Date.now()).rows[0].startedAtMs).toBe(Date.now() - 141);
    settleFleetTasks("a");
    expect(liveWorkflowRuns("a")[0]).toMatchObject({ status: "interrupted", running: false });
    expect(liveWorkflowRuns("a")[0].agents[0]).toMatchObject({
      state: "interrupted", running: false, durationMs: 5_000,
    });
    expect(liveWorkflowRuns("b")).toBe(second);
    emit("a", "wf_same", 11, true);
    expect(liveWorkflowRuns("a")[0].running).toBe(false);
    emit("a", "wf_same", 12, false);
    expect(liveWorkflowRuns("a")[0].status).toBe("complete");
    settleFleetTasks();
    expect(liveWorkflowRuns("b")[0].running).toBe(false);
  });

  it("drops duplicates, late frames and malformed payloads without touching the shell queue", () => {
    pushFleetEvent("a", "task_backgrounded", { task_id: "shell" });
    const shell = backgroundFleetEvents("a");
    emit("a", "wf_1", 13, false);
    const terminal = liveWorkflowRuns("a");
    emit("a", "wf_1", 13, false);
    emit("a", "wf_1", 11, true);
    pushFleetEvent("a", "workflow_updated", { revision: 14, run: { runId: "wf_1" } });
    pushFleetEvent("a", "workflow_updated", null);
    expect(backgroundFleetEvents("a")).toBe(shell);
    expect(liveWorkflowRuns("a")).toBe(terminal);
    expect(terminal).toHaveLength(1);
    expect(terminal[0].status).toBe("complete");
  });

  it("bounds history across chats and expires only terminal runs, even after 24h of silence", () => {
    emit("active", "wf_1", 1, true);
    for (let i = 0; i < 100; i++) emit("history", `wf_${i}`, 1, false);
    expect(liveWorkflowRuns("history")).toHaveLength(63);
    expect(liveWorkflowRuns("history").at(-1)?.runId).toBe("wf_99");
    vi.advanceTimersByTime(24 * 60 * 60_000);
    expect(liveWorkflowRuns("history")).toHaveLength(0);
    expect(liveWorkflowRuns("active")[0].running).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
    settleFleetTasks("active");
    expect(liveWorkflowRuns("active")[0].status).toBe("interrupted");
    vi.advanceTimersByTime(2 * 60 * 60_000);
    expect(liveWorkflowRuns("active")).toHaveLength(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("does not retain extra private fields in otherwise valid revisions", () => {
    pushFleetEvent("privacy", "workflow_updated", { revision: 1, run: {
      runId: "wf_1", name: "check", status: "complete", running: false,
      objective: "PRIVATE", resultSummary: "PRIVATE", phases: [{ title: "Review", detail: "PRIVATE" }],
      agents: [{ agentId: "a", label: "reviewer", state: "done", running: false, prompt: "PRIVATE" }],
    } });
    expect(liveWorkflowRuns("privacy")).toHaveLength(1);
    expect(JSON.stringify(liveWorkflowRuns("privacy"))).not.toContain("PRIVATE");
  });
});
