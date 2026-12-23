import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  SUBAGENT_STORE_MAX_RUNS,
  SUBAGENT_STORE_MAX_SESSIONS,
  subagentStore,
} from "./subagentStore";
import type { SubagentEventPayload } from "./session/subagents";

function spawned(sessionId: string, subagentId: string): SubagentEventPayload {
  return { sessionId, phase: "spawned", subagentId };
}

describe("subagentStore", () => {
  beforeEach(() => {
    subagentStore.resetForTests();
  });

  it("keeps sessions isolated and reads are reference-stable", () => {
    // Arrange
    subagentStore.apply(spawned("s1", "a1"));
    subagentStore.apply(spawned("s2", "b1"));

    // Act
    const first = subagentStore.list("s1");
    const again = subagentStore.list("s1");

    // Assert
    expect(first.map((r) => r.subagentId)).toEqual(["a1"]);
    expect(subagentStore.list("s2").map((r) => r.subagentId)).toEqual(["b1"]);
    // Same reference while unchanged — useSyncExternalStore needs this.
    expect(again).toBe(first);
    // Unknown / missing session reads return the shared empty list.
    expect(subagentStore.list("nope")).toBe(subagentStore.list(null));
  });

  it("ignores payloads with no session or a blank id", () => {
    // Act
    subagentStore.apply({ phase: "spawned", subagentId: "a1" });
    subagentStore.apply({ sessionId: "   ", phase: "spawned", subagentId: "a1" });

    // Assert
    expect(subagentStore.list("")).toHaveLength(0);
    expect(subagentStore.list("   ")).toHaveLength(0);
  });

  it("notifies subscribers on change and stops after unsubscribe", () => {
    // Arrange
    const listener = vi.fn();
    const unsubscribe = subagentStore.subscribe(listener);

    // Act
    subagentStore.apply(spawned("s1", "a1"));
    subagentStore.apply({ sessionId: "s1", phase: "progress" });

    // Assert
    expect(listener).toHaveBeenCalledTimes(1);

    // Act
    unsubscribe();
    subagentStore.apply(spawned("s1", "a2"));

    // Assert
    expect(listener).toHaveBeenCalledTimes(1);
  });

  it("bounds runs per session and evicts the least recently touched session", () => {
    // Arrange / Act — overflow one session's run list
    for (let i = 0; i < SUBAGENT_STORE_MAX_RUNS + 5; i += 1) {
      subagentStore.apply(spawned("s1", `a${i}`));
    }

    // Assert
    const runs = subagentStore.list("s1");
    expect(runs).toHaveLength(SUBAGENT_STORE_MAX_RUNS);
    expect(runs[runs.length - 1]!.subagentId).toBe(
      `a${SUBAGENT_STORE_MAX_RUNS + 4}`,
    );

    // Arrange / Act — overflow the session map; s1 is touched last so it stays
    for (let i = 0; i < SUBAGENT_STORE_MAX_SESSIONS; i += 1) {
      subagentStore.apply(spawned(`sess-${i}`, "x"));
    }
    subagentStore.apply(spawned("s1", "a-keep"));

    // Assert
    expect(subagentStore.list("s1").length).toBeGreaterThan(0);
    expect(subagentStore.list("sess-0")).toHaveLength(0);
  });

  it("drops a finished run before a live one when the run list is full", () => {
    // Arrange — the live run is the oldest row
    subagentStore.apply(spawned("s1", "live"));
    for (let i = 0; i < SUBAGENT_STORE_MAX_RUNS; i += 1) {
      subagentStore.apply({
        sessionId: "s1",
        phase: "finished",
        subagentId: `f${i}`,
        status: "completed",
      });
    }

    // Act
    const runs = subagentStore.list("s1");

    // Assert
    expect(runs).toHaveLength(SUBAGENT_STORE_MAX_RUNS);
    expect(runs[0]!.subagentId).toBe("live");
    expect(runs[0]!.finished).toBe(false);
    expect(runs.some((r) => r.subagentId === "f0")).toBe(false);
    expect(runs[runs.length - 1]!.subagentId).toBe(
      `f${SUBAGENT_STORE_MAX_RUNS - 1}`,
    );
  });
});

describe("parent and child lifetime", () => {
  beforeEach(() => subagentStore.resetForTests());

  it("settles only interrupted children of that parent, preserving completed rows", () => {
    subagentStore.apply(spawned("a", "open"));
    subagentStore.apply({ sessionId: "a", subagentId: "done", phase: "finished", status: "completed" });
    subagentStore.apply(spawned("b", "open"));
    const peer = subagentStore.list("b");
    subagentStore.settle("a", true);
    expect(subagentStore.list("a").map((run) => run.status)).toEqual(["cancelled", "completed"]);
    expect(subagentStore.list("b")).toBe(peer);
    subagentStore.apply({ sessionId: "b", phase: "parent_closed" });
    expect(subagentStore.list("b")[0]).toMatchObject({ finished: true, status: null });
    subagentStore.apply({ sessionId: "b", subagentId: "open", phase: "finished", status: "failed" });
    expect(subagentStore.list("b")[0]?.status).toBe("failed");
  });

  it("ignores stale progress and duplicate notifications after terminal usage", () => {
    const done = { sessionId: "a", subagentId: "one", phase: "finished", status: "completed", tokensUsed: 700 };
    subagentStore.apply(done);
    const runs = subagentStore.list("a");
    subagentStore.apply(done);
    subagentStore.apply({ ...done, phase: "progress", status: "running", tokensUsed: 3 });
    subagentStore.settleAll();
    expect(subagentStore.list("a")).toBe(runs);
  });

  it("evicts completed chats ahead of a quiet running child", () => {
    subagentStore.apply(spawned("first", "live"));
    for (let i = 0; i < SUBAGENT_STORE_MAX_SESSIONS; i += 1) {
      subagentStore.apply({ sessionId: String(i), subagentId: "done", phase: "finished" });
    }
    expect(subagentStore.list("first")[0]?.subagentId).toBe("live");
    expect(subagentStore.list("0")).toHaveLength(0);
    subagentStore.settleAll();
    expect(subagentStore.list("first")[0]?.finished).toBe(true);
  });
});
