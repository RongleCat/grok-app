/**
 * @vitest-environment jsdom
 */
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import * as api from "@/lib/api";
import type { FleetRow } from "@/lib/backgroundFleet";
import { shouldEscapeStopGeneration } from "@/lib/escapeStop";
import {
  focusFleetRow,
  forgetFleetAutoOpen,
  pushFleetEvent,
  setBackgroundTasksOpen,
  setFleetChatContext,
} from "@/lib/backgroundTasksStore";
import type { WorkflowRunRecord } from "@/lib/workflowRunView";
import { BackgroundFleetList, BackgroundTasksPane } from "./BackgroundTasksDrawer";

const tr = createT("en");

afterEach(() => cleanup());

function list(
  rows: FleetRow[],
  extra?: {
    sessionBillTokens?: number;
    finishedOpen?: boolean;
    onToggleFinished?: () => void;
    focusId?: string;
    detailId?: string | null;
    workflowByRowId?: ReadonlyMap<string, WorkflowRunRecord>;
  },
) {
  return render(
    <BackgroundFleetList
      rows={rows}
      sessionBillTokens={extra?.sessionBillTokens}
      locale="en"
      tr={tr}
      nowMs={1_700_000_000_000}
      finishedOpen={extra?.finishedOpen ?? false}
      onToggleFinished={extra?.onToggleFinished ?? (() => undefined)}
      focusId={extra?.focusId ?? null}
      detailId={extra?.detailId ?? null}
      stopNote={null}
      onView={() => undefined}
      onStop={() => undefined}
      onReveal={() => undefined}
      onCopyPath={() => undefined}
      copiedPath={null}
      workflowByRowId={extra?.workflowByRowId}
    />,
  );
}

function tasks(count: number, running = false): FleetRow[] {
  return Array.from({ length: count }, (_, i) => ({
    id: `${running ? "live" : "done"}-${i}`,
    kind: "agent",
    title: `Task ${i}`,
    toolCallId: `call-${i}`,
    running,
  }));
}

describe("BackgroundFleetList", () => {
  it("pages 376 finished tasks newest first without truncating running work", () => {
    const rows = [...tasks(35, true), ...tasks(376)];
    list(rows, { finishedOpen: true });
    expect(screen.getByText(tr("fleet.finishedCount", { n: 376 }))).toBeTruthy();
    expect(screen.getAllByTestId(/^fleet-row-live-/)).toHaveLength(35);
    const page = screen.getAllByTestId(/^fleet-row-done-/);
    expect(page).toHaveLength(32);
    expect(page[0]).toBe(screen.getByTestId("fleet-row-done-375"));
    expect(page[31]).toBe(screen.getByTestId("fleet-row-done-344"));
    fireEvent.click(screen.getByText(tr("sidebar.showMore")));
    expect(screen.getAllByTestId(/^fleet-row-done-/)).toHaveLength(64);
    fireEvent.click(screen.getByText(tr("sidebar.showMore")));
    expect(screen.getAllByTestId(/^fleet-row-done-/)).toHaveLength(96);
    expect(screen.getAllByTestId(/^fleet-row-live-/)).toHaveLength(35);
  });

  it("uses completion time and keeps older focused and expanded rows without duplicates", () => {
    const rows = tasks(52);
    rows[2]!.endedAtMs = 5000;
    rows[3]!.endedAtMs = 4000;
    list(rows, { finishedOpen: true, focusId: "call-0", detailId: "done-1" });
    const page = screen.getAllByTestId(/^fleet-row-done-/);
    expect(page).toHaveLength(34);
    expect(page[0]).toBe(screen.getByTestId("fleet-row-done-2"));
    expect(screen.getByTestId("fleet-row-done-0").className).toContain("session-row--active");
    expect(screen.getByTestId("fleet-transcript-done-1")).toBeTruthy();
    fireEvent.click(screen.getByText(tr("sidebar.showMore")));
    expect(screen.getAllByTestId(/^fleet-row-done-/)).toHaveLength(52);
    expect(screen.queryByText(tr("sidebar.showMore"))).toBeNull();
  });

  it("shows completed work without claiming the chat has no tasks", () => {
    list([{ id: "done", kind: "agent", running: false, title: "Finished" }]);
    expect(screen.queryByText(tr("fleet.empty"))).toBeNull();
    expect(screen.getByText(tr("fleet.finishedCount", { n: 1 }))).toBeTruthy();
  });

  it("groups sub-second time, model and tool count like workflow stats", () => {
    list([{ id: "one", kind: "agent", running: false, title: "Check",
      durationMs: 211, model: "localtest", toolCount: 0 }], { finishedOpen: true });
    const model = screen.getByTestId("fleet-model-one");
    const stats = model.closest(".chat-fleet__stats");
    expect(stats?.firstElementChild?.textContent).toMatch(/^<1/);
    expect(stats?.lastElementChild).toBe(screen.getByTestId("fleet-tools-one"));
    expect(screen.getByTitle("Check").textContent).toContain("Check");
  });

  it("keeps unknown tokens and phases blank and labels an agent with no model", () => {
    list([
      { id: "agent-1", kind: "agent", running: true, title: "Audit the decoder" },
      { id: "wf-1", kind: "workflow", running: false, title: "deep-research" },
    ]);
    expect(screen.getByTestId("fleet-row-agent-1")).toBeTruthy();
    expect(screen.queryByTestId("fleet-row-wf-1")).toBeNull();
    expect(screen.queryByTestId("fleet-tokens-agent-1")).toBeNull();
    expect(screen.queryByTestId("fleet-phase-agent-1")).toBeNull();
    expect(screen.getByTestId("fleet-model-agent-1").textContent).toContain("inherits parent");
    expect(screen.queryByTestId("fleet-session-bill")).toBeNull();
  });

  it("shows a session bill and a phase only when those numbers were passed", () => {
    const onToggleFinished = vi.fn();
    list(
      [
        {
          id: "wf-1",
          kind: "workflow",
          running: true,
          title: "deep-research",
          phase: { done: 0, total: 6 },
          agentCount: 2,
          tokens: 40,
        },
      ],
      { sessionBillTokens: 1700, onToggleFinished },
    );
    expect(screen.getByTestId("fleet-session-bill").textContent).toContain("1,700");
    expect(screen.getByTestId("fleet-phase-wf-1").textContent).toContain("0/6");
    expect(screen.getByTestId("fleet-agents-wf-1").textContent).toContain("2");
    expect(screen.getByTestId("fleet-tokens-wf-1").textContent).toContain("40");
    fireEvent.click(screen.getByRole("button", { name: /Finished/ }));
    expect(onToggleFinished).toHaveBeenCalled();
  });

  it("keeps the task transcript closed until View transcript", () => {
    const row: FleetRow = {
      id: "sh-1",
      kind: "shell",
      running: true,
      title: "Count",
      lastLine: "shell-tick 3",
      prompt: "print the ticks",
    };
    const view = list([row]);
    expect(screen.queryByText(/shell-tick 3/)).toBeNull();
    expect(screen.queryByText(/print the ticks/)).toBeNull();
    expect(screen.getByRole("button", { name: "View transcript" })).toBeTruthy();
    view.rerender(
      <BackgroundFleetList
        rows={[row]}
        locale="en"
        tr={tr}
        nowMs={1_700_000_000_000}
        finishedOpen={false}
        onToggleFinished={() => undefined}
        focusId={null}
        detailId="sh-1"
        stopNote={null}
        onView={() => undefined}
        onStop={() => undefined}
        onReveal={() => undefined}
        onCopyPath={() => undefined}
        copiedPath={null}
      />,
    );
    expect(screen.getByTestId("fleet-transcript-sh-1").textContent).toContain("shell-tick 3");
    expect(screen.getByTestId("fleet-transcript-sh-1").textContent).toContain("print the ticks");
  });

  it("draws a later agent under the phase named on the workflow run", () => {
    const run: WorkflowRunRecord = {
      runId: "wf_1",
      name: "deep-research",
      status: "running",
      running: true,
      currentPhase: "Review",
      agentBudget: 8,
      agentsUsed: 2,
      phases: [{ title: "Implement" }, { title: "Review" }],
      agents: [
        {
          agentId: "a1",
          label: "impl:L1",
          phase: "Implement",
          state: "completed",
          running: false,
          durationMs: 4_000,
        },
        {
          agentId: "a2",
          label: "review:late",
          phase: "Review",
          state: "running",
          running: true,
          model: "grok-4.7",
          tokensUsed: 30,
          startedAtMs: 1_700_000_000_000 - 5_000,
        },
      ],
    };
    const view = list([{ id: "wf-1", kind: "workflow", running: true, title: "deep-research" }], {
      workflowByRowId: new Map([["wf-1", run]]),
    });
    const phases = screen.getByTestId("fleet-phases-wf_1");
    expect(phases.textContent).toContain("Implement");
    expect(phases.textContent).toContain("Review");
    expect(phases.textContent).toContain("impl:L1");
    expect(phases.textContent).toContain("review:late");
    expect(phases.textContent).toContain("Budget");
    expect(phases.textContent).toContain("Model");
    expect(phases.textContent).toContain("Tokens");
    expect(phases.textContent).toContain("Time");
    expect(screen.getByTestId("fleet-phase-model-a2").textContent).toBe("grok-4.7");
    expect(screen.getByTestId("fleet-agents-wf-1").textContent).toBe("2 agents");
    expect(screen.getByTestId("fleet-tokens-wf-1").textContent).toBe("30 tokens");
    expect(screen.getByTestId("fleet-phase-tokens-a2").textContent).toBe("30");
    expect(screen.getByTestId("fleet-phase-tokens-a1").textContent).toBe("");
    expect(screen.getByTestId("fleet-phase-model-a1").textContent).toContain("inherits parent");
    expect(screen.getByTestId("fleet-phase-agent-a1").className).toContain("is-settled");
    expect(screen.getByTestId("fleet-phase-agent-a2").className).toContain("is-running");
    expect(phases.querySelector(".chat-fleet__phase.is-settled")?.textContent).toContain(
      "impl:L1",
    );
    const frozen = screen.getByTestId("fleet-phase-time-a1").textContent;
    const ticking = screen.getByTestId("fleet-phase-time-a2").textContent;
    expect(frozen).not.toBe("");
    expect(ticking).not.toBe("");
    view.rerender(
      <BackgroundFleetList
        rows={[{ id: "wf-1", kind: "workflow", running: true, title: "deep-research" }]}
        locale="en"
        tr={tr}
        nowMs={1_700_000_000_000 + 3_000}
        finishedOpen={false}
        onToggleFinished={() => undefined}
        focusId={null}
        detailId={null}
        stopNote={null}
        onView={() => undefined}
        onStop={() => undefined}
        onReveal={() => undefined}
        onCopyPath={() => undefined}
        copiedPath={null}
        workflowByRowId={new Map([["wf-1", run]])}
      />,
    );
    expect(screen.getByTestId("fleet-phase-time-a1").textContent).toBe(frozen);
    expect(screen.getByTestId("fleet-phase-time-a2").textContent).not.toBe(ticking);
    expect(screen.queryByTestId("fleet-transcript-wf-1")).toBeNull();
  });

  it("sums the workflow token total and updates it when an agent count changes", () => {
    const row = {
      id: "wf-1",
      kind: "workflow" as const,
      running: true,
      title: "f55-ipsec-dynamic-terminate-timeout",
      startedAtMs: 1_700_000_000_000 - 4_425_000,
    };
    const agents = [
      {
        agentId: "a1",
        label: "impl:one",
        phase: "Implement",
        state: "done",
        running: false,
        tokensUsed: 858_000,
      },
      {
        agentId: "a2",
        label: "review:late",
        phase: "Review",
        state: "running",
        running: true,
        tokensUsed: 400,
      },
    ];
    const record = (tokens: number): WorkflowRunRecord => ({
      runId: "wf_1",
      name: "f55-ipsec-dynamic-terminate-timeout",
      status: "running",
      running: true,
      objective: "Confirm, fix, name timeouts",
      phases: [{ title: "Implement" }, { title: "Review" }],
      agents: agents.map((agent) =>
        agent.agentId === "a2" ? { ...agent, tokensUsed: tokens } : agent,
      ),
    });
    const view = list([row], { workflowByRowId: new Map([["wf-1", record(400)]]) });
    expect(screen.getByTestId("fleet-agents-wf-1").textContent).toBe("2 agents");
    expect(screen.getByTestId("fleet-tokens-wf-1").textContent).toBe("858.4K tokens");
    expect(screen.getByTestId("fleet-elapsed-wf-1").textContent).not.toBe("");
    const rowText = screen.getByTestId("fleet-row-wf-1").textContent ?? "";
    const objectiveAt = rowText.indexOf("Confirm, fix, name timeouts");
    expect(objectiveAt).toBeGreaterThan(-1);
    expect(objectiveAt).toBeLessThan(rowText.indexOf("Phases"));
    view.rerender(
      <BackgroundFleetList
        rows={[row]}
        locale="en"
        tr={tr}
        nowMs={1_700_000_000_000}
        finishedOpen={false}
        onToggleFinished={() => undefined}
        focusId={null}
        detailId={null}
        stopNote={null}
        onView={() => undefined}
        onStop={() => undefined}
        onReveal={() => undefined}
        onCopyPath={() => undefined}
        copiedPath={null}
        workflowByRowId={new Map([["wf-1", record(2_400)]])}
      />,
    );
    expect(screen.getByTestId("fleet-tokens-wf-1").textContent).toBe("860.4K tokens");
  });
});

describe("BackgroundTasksPane workflow file poll", () => {
  afterEach(() => {
    forgetFleetAutoOpen();
    setFleetChatContext("pane-poll", false);
    setBackgroundTasksOpen(false);
    setFleetChatContext(null, false);
    vi.restoreAllMocks();
  });

  it("closes the focused task detail without cancelling a different active turn", () => {
    vi.spyOn(api, "isTauri").mockReturnValue(false);
    const sid = "detail-escape";
    setFleetChatContext(sid, false);
    setBackgroundTasksOpen(true);
    pushFleetEvent(sid, "task_backgrounded", { task_id: "running" });
    const view = render(<BackgroundTasksPane locale="en" tr={tr} />);
    const stop = vi.fn();
    const capture = (event: KeyboardEvent) => {
      if (event.key === "Escape" && shouldEscapeStopGeneration({
        streamingOrBusy: true,
        overlayOpen: false,
        permOpen: false,
        askUserOpen: false,
        chatFindOpen: false,
        slashOrMenuOpen: false,
      }, event.target)) {
        event.stopPropagation();
        stop();
      }
    };
    document.addEventListener("keydown", capture, true);
    try {
      const toggle = screen.getByText(tr("fleet.view"));
      for (const target of ["button", "transcript"]) {
        fireEvent.click(toggle);
        expect(document.activeElement).toBe(toggle);
        const detail = screen.getByTestId("fleet-transcript-running");
        if (target === "transcript") detail.focus();
        fireEvent.keyDown(target === "transcript" ? detail : toggle, { key: "Escape" });
        expect(stop).not.toHaveBeenCalled();
        expect(screen.queryByTestId("fleet-transcript-running")).toBeNull();
        expect(document.activeElement).toBe(toggle);
      }
      fireEvent.keyDown(toggle, { key: "Escape" });
      expect(stop).toHaveBeenCalledTimes(1);
      fireEvent.click(toggle);
      fireEvent.keyDown(document.body, { key: "Escape" });
      expect(stop).toHaveBeenCalledTimes(2);
    } finally {
      document.removeEventListener("keydown", capture, true);
      view.unmount();
    }
  });

  it("keeps an open transcript visible when a long-running task finishes", () => {
    vi.spyOn(api, "isTauri").mockReturnValue(false);
    const sid = "detail-follow";
    setFleetChatContext(sid, false);
    setBackgroundTasksOpen(true);
    pushFleetEvent(sid, "task_backgrounded", { task_id: "long" });
    const view = render(<BackgroundTasksPane locale="en" tr={tr} />);
    fireEvent.click(screen.getByText(tr("fleet.view")));
    expect(screen.getByTestId("fleet-transcript-long")).toBeTruthy();
    act(() => {
      for (let i = 0; i < 38; i++) {
        pushFleetEvent(sid, "task_completed", { task_id: `recent-${i}` });
      }
      pushFleetEvent(sid, "task_completed", { task_id: "long", output: "Done" });
    });
    expect(screen.getByTestId("fleet-transcript-long").textContent).toContain("Done");
    expect(screen.getAllByTestId(/^fleet-row-recent-/)).toHaveLength(32);
    const transcript = screen.getByTestId("fleet-transcript-long");
    const toggle = screen.getByText(tr("tasks.collapse"));
    expect(toggle.getAttribute("aria-controls")).toBe(transcript.id);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    transcript.focus();
    fireEvent.keyDown(transcript, { key: "Escape" });
    expect(screen.queryByTestId("fleet-transcript-long")).toBeNull();
    expect(document.activeElement).toBe(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    view.unmount();
  });

  it("resets the page on collapse or chat switch and respects dismissal of a focused task", () => {
    vi.spyOn(window, "requestAnimationFrame").mockReturnValue(1);
    vi.spyOn(api, "isTauri").mockReturnValue(false);
    for (const sid of ["archive-a", "archive-b"]) {
      setFleetChatContext(sid, false);
      setBackgroundTasksOpen(true);
      for (let i = 0; i < 70; i++) {
        pushFleetEvent(sid, "task_completed", { task_id: `${sid}-${i}` });
      }
    }
    setFleetChatContext("archive-a", false);
    const view = render(<BackgroundTasksPane locale="en" tr={tr} />);
    const toggle = () => fireEvent.click(screen.getByText(/^Finished \(/));
    const more = () => fireEvent.click(screen.getByText(tr("sidebar.showMore")));
    const rows = () => screen.queryAllByTestId(/^fleet-row-archive-/);
    toggle();
    more();
    expect(rows()).toHaveLength(64);
    toggle();
    toggle();
    expect(rows()).toHaveLength(32);
    more();
    act(() => setFleetChatContext("archive-b", false));
    expect(rows()).toHaveLength(0);
    toggle();
    expect(rows()).toHaveLength(32);
    toggle();
    act(() => focusFleetRow("archive-b", "archive-b-0"));
    expect(rows()).toHaveLength(33);
    expect(screen.getByTestId("fleet-row-archive-b-0")).toBeTruthy();
    toggle();
    act(() => pushFleetEvent("archive-b", "task_completed", { task_id: "archive-b-70" }));
    expect(rows()).toHaveLength(0);
    act(() => focusFleetRow("archive-b", "archive-b-0"));
    expect(screen.getByTestId("fleet-row-archive-b-0")).toBeTruthy();
    view.unmount();
  });

  it("waits for slow scans and drops completions after switching chat", async () => {
    vi.useFakeTimers();
    try {
      let finish!: (rows: WorkflowRunRecord[]) => void;
      const runs = vi.spyOn(api, "workflowRunsForSession")
        .mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }))
        .mockResolvedValue([]);
      vi.spyOn(api, "isTauri").mockReturnValue(true);
      setFleetChatContext("pane-poll", false);
      setBackgroundTasksOpen(true);
      const view = render(<BackgroundTasksPane locale="en" tr={tr} />);
      await act(() => vi.advanceTimersByTimeAsync(120_000));
      expect(runs).toHaveBeenCalledTimes(1);
      act(() => setFleetChatContext("other", false));
      await act(async () => {
        finish([{ runId: "old", name: "Old task", running: true, status: "running", phases: [], agents: [] }]);
        await vi.advanceTimersByTimeAsync(60_000);
      });
      expect(runs).toHaveBeenCalledTimes(1);
      expect(screen.queryByText("Old task")).toBeNull();
      view.unmount();
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows JS progress after the prompt ends, replacing placeholder agents and stale file scans", async () => {
    vi.useFakeTimers();
    const sid = "js-workflow";
    const runId = "wf_01a2";
    const update = (revision: number, agentId: string, running: boolean) => {
      pushFleetEvent(sid, "workflow_updated", { revision, run: {
        runId, name: "local-check", status: running ? "active" : "complete", running,
        currentPhase: "Inspect", agentsUsed: 1, elapsedMs: running ? 141 : 270,
        phases: [{ title: "Inspect", state: running ? "active" : "done" }],
        agents: [{
          agentId, label: "reader", phase: "Inspect", state: revision < 12 ? "running" : "completed",
          running: revision < 12, tokensUsed: 0, durationMs: revision < 12 ? 0 : 132,
        }],
      } });
    };
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    vi.spyOn(api, "workflowRunsForSession").mockImplementation(async (owner) => owner === sid ? [
      { runId, name: "stale", status: "active", running: true, phases: [], agents: [] },
      { runId: "legacy", name: "older", status: "complete", running: false, phases: [], agents: [] },
    ] : []);
    setFleetChatContext(sid, false);
    const view = render(<BackgroundTasksPane locale="en" tr={tr} />);
    try {
      await act(async () => update(10, "agent-1", true));
      expect(screen.getByTestId("fleet-phase-agent-agent-1")).toBeTruthy();
      expect(screen.queryByText(tr("fleet.view"))).toBeNull();
      expect(screen.getByTestId("fleet-phase-wf_01a2").textContent).toBe("0/1");
      expect(screen.queryByText("stale")).toBeNull();
      act(() => update(11, "child-uuid", true));
      expect(screen.queryByTestId("fleet-phase-agent-agent-1")).toBeNull();
      expect(screen.getByTestId("fleet-phase-agent-child-uuid").textContent).toContain("reader");
      expect(screen.getAllByTestId("fleet-row-wf_01a2")).toHaveLength(1);
      act(() => setBackgroundTasksOpen(false));
      act(() => update(12, "child-uuid", true));
      expect(screen.queryByText("local-check")).toBeNull();
      act(() => setFleetChatContext("other-workflow", false));
      act(() => update(13, "child-uuid", false));
      await act(async () => setBackgroundTasksOpen(true));
      expect(screen.getByText(tr("fleet.empty"))).toBeTruthy();
      await act(async () => {
        setFleetChatContext(sid, false);
        setBackgroundTasksOpen(true);
      });
      fireEvent.click(screen.getByText(tr("fleet.finishedCount", { n: 2 })));
      expect(screen.getByText("older")).toBeTruthy();
      expect(screen.getByTestId("fleet-row-wf_01a2").textContent).toContain(tr("fleet.status.completed"));
      expect(screen.getByTestId("fleet-phase-wf_01a2").textContent).toBe("1/1");
      expect(screen.getByTestId("fleet-tokens-wf_01a2").textContent).toBe("0 tokens");
      expect(screen.getByTestId("fleet-phases-wf_01a2").textContent).toContain("Inspect");
      expect(screen.getByTestId("fleet-phase-agent-child-uuid").className).toContain("is-settled");
      expect(screen.queryByText("stale")).toBeNull();
    } finally {
      view.unmount();
      vi.runAllTimers();
      vi.useRealTimers();
    }
  });

  it("does not scan workflow files on an interval while the pane is closed", async () => {
    const runs = vi.spyOn(api, "workflowRunsForSession").mockResolvedValue([]);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    const interval = vi.spyOn(window, "setTimeout");
    setFleetChatContext("pane-poll", false);
    setBackgroundTasksOpen(false);
    const view = render(<BackgroundTasksPane locale="en" tr={tr} />);
    await act(async () => {
      await Promise.resolve();
    });
    const pollWaits = () => interval.mock.calls.filter((call) => call[1] === 2000);
    expect(runs).not.toHaveBeenCalled();
    expect(pollWaits()).toHaveLength(0);
    await act(async () => {
      setBackgroundTasksOpen(true);
      await Promise.resolve();
    });
    expect(runs).toHaveBeenCalledWith("pane-poll");
    expect(pollWaits()).toHaveLength(1);
    view.unmount();
  });
});
