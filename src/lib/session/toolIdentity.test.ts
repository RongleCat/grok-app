import { describe, expect, it } from "vitest";
import { applyToolEvent, weaveToolsIntoAssistantSegments } from "./tools";
import { buildBackgroundFleet } from "../backgroundFleet";
import { mapStoredMessagesToChat } from "../mapStoredMessages";
import { sessionChangesFromMessages } from "../sessionChanges";
import type { ChatMessage } from "./types";
import { providerToolId } from "./toolIdentity";

const first = "ad725f6a-a3fc-49dd-9b57-aea20212d4eb";
const second = "687e4ac3-a229-460f-a22b-f809088dc29e";
const one = "call_3::turn:" + first;
const two = "call_3::turn:" + second;

function turn(id: string): ChatMessage[] {
  return [{ id, role: "user", content: "write" }, { id: "a-" + id, role: "assistant", content: "ok" }];
}

describe("tool identities across user turns", () => {
  it("drops a late result after rewind, while accepting a pending local or unloaded prompt", () => {
    const event = { toolCallId: one, kind: "write", path: "old.txt", status: "completed" };
    const remaining = turn(second);
    expect(applyToolEvent(remaining, event)).toBe(remaining);
    expect(applyToolEvent([], event)).toHaveLength(1);
    expect(applyToolEvent([...remaining, ...turn("u-123")], event)).toHaveLength(5);
  });

  it.each(["denied", "failed", "rejected", "cancelled", "canceled", "error"])(
    "keeps %s authoritative when a longer late success arrives in another turn",
    (status) => {
      const event = { toolCallId: one, kind: "write", path: "test.txt" };
      const failed = applyToolEvent(turn(first), { ...event, status });
      const messages = [...failed, ...turn(second)];
      for (const late of ["completed", "in_progress"]) {
        expect(applyToolEvent(messages, { ...event, status: late, output: "saved" })).toBe(messages);
      }
      expect(sessionChangesFromMessages(messages)).toEqual([]);
    },
  );

  it("keeps a completed call settled on late progress", () => {
    const event = { toolCallId: one, kind: "write", path: "test.txt" };
    const done = applyToolEvent(turn(first), { ...event, status: "completed" });
    expect(applyToolEvent(done, { ...event, status: "running" })).toBe(done);
  });

  it("drops stale success text from the row and inline output on a definitive refusal", () => {
    const event = { toolCallId: one, kind: "write", path: "test.txt" };
    const done = applyToolEvent(turn(first), {
      ...event, status: "completed", output: "pretend success", detail: "saved successfully",
    });
    const refused = applyToolEvent(done, { ...event, status: "denied", detail: "no" });
    expect(refused[2]).toMatchObject({ toolStatus: "denied", toolDetail: "no", toolOutput: undefined });
    expect(refused[1]?.segments?.find((s) => s.kind === "tool")).toMatchObject({
      status: "denied", detail: "no", output: undefined,
    });
  });

  it.each([[one, two], ["call_3", "call_3"]])("keeps completed and refused writes separate (%s)", (a, b) => {
    const old = applyToolEvent(turn(first), {
      toolCallId: a, kind: "write", status: "completed", path: "A.txt", output: "A saved",
    });
    let next = applyToolEvent([...old, ...turn(second)], {
      toolCallId: b, kind: "write", status: "in_progress", path: "B.txt",
    });
    next = applyToolEvent(next, { toolCallId: b, status: "failed", output: "denied" });
    expect(next.slice(0, old.length)).toEqual(old);
    const tools = next.filter((row) => row.role === "tool");
    expect(tools.map((row) => [row.toolPath, row.toolStatus])).toEqual([
      ["A.txt", "completed"], ["B.txt", "failed"],
    ]);
    expect(new Set(tools.map((row) => row.id)).size).toBe(2);
    const woven = weaveToolsIntoAssistantSegments(next);
    expect(woven.flatMap((row) => row.segments?.filter((s) => s.kind === "tool")
      .map((s) => [s.path, s.status, s.output]) ?? [])).toEqual([
      ["A.txt", "completed", "A saved"], ["B.txt", "failed", "denied"],
    ]);
    expect(sessionChangesFromMessages(woven).map((c) => c.path)).toEqual(["A.txt"]);
  });

  it("routes late completions by matching the prompt or the existing tool, including optimistic user ids", () => {
    for (const user of [first, "optimistic"]) {
      const old = applyToolEvent(turn(user), {
        toolCallId: one, kind: "write", status: "in_progress", path: "A.txt",
      });
      const current = applyToolEvent(turn(second), {
        toolCallId: two, kind: "write", status: "completed", path: "B.txt",
      });
      const result = applyToolEvent([...old, ...current], { toolCallId: one, status: "failed" });
      expect(result.slice(old.length)).toEqual(current);
      expect(result[2]).toMatchObject({ toolStatus: "failed", toolPath: "A.txt" });
    }
    const delayed = applyToolEvent([...turn(first), ...turn(second)], {
      toolCallId: one, kind: "write", status: "failed", path: "A.txt",
    });
    expect(delayed[2]?.id).toBe("tool-" + one);
    expect(delayed.slice(3)).toEqual(turn(second));
  });

  it("finishes pre-steer tools on their own assistant and starts new tools below the steer", () => {
    const start = applyToolEvent(turn(first), { toolCallId: one, kind: "write", status: "in_progress" });
    const steer: ChatMessage[] = [
      { id: "steer", role: "user", marker: "interjection", content: "also check B.txt" },
      { id: "continued", role: "assistant", content: "ok" },
    ];
    const result = applyToolEvent([...start, ...steer], { toolCallId: one, status: "denied" });
    expect(result[2]).toMatchObject({ toolStatus: "denied", isError: true });
    expect(result.slice(-2)).toEqual(steer);
    const next = applyToolEvent(result, { toolCallId: "read::turn:" + first, kind: "read", path: "B.txt" });
    expect(next[4]?.segments?.some((s) => s.kind === "tool" && s.path === "B.txt")).toBe(true);
  });

  it("leaves distinct keys on a third legacy reuse", () => {
    let messages: ChatMessage[] = [];
    for (const id of ["a", "b", "c"]) {
      messages = applyToolEvent([...messages, ...turn(id)], { toolCallId: "r", kind: "read", path: id });
      messages = applyToolEvent(messages, { toolCallId: "r", status: "completed" });
    }
    const tools = messages.filter((row) => row.role === "tool");
    expect(tools.map((row) => row.toolPath)).toEqual(["a", "b", "c"]);
    expect(new Set(tools.map((row) => row.id)).size).toBe(3);
  });

  it("does not remove older standalone host-family rows", () => {
    const prev = applyToolEvent(turn(first).slice(0, 1), {
      toolCallId: "host-x-1", title: "X", status: "completed", kind: "search",
    });
    expect(prev).toHaveLength(2);
    const next = applyToolEvent([...prev, ...turn(second)], {
      toolCallId: "host-x-2", title: "X", status: "completed", kind: "search",
    });
    expect(next.slice(0, 2)).toEqual(prev);
  });

  it("matches a single scoped shell with raw wire events after replay and keeps its transcript link", () => {
    expect(providerToolId("call::turn:token")).toBe("call::turn:token");
    const messages = mapStoredMessagesToChat([
      { id: "tool-" + one, role: "tool", content: "tool_step|in_progress|bash|[bg] build" },
    ]);
    const { rows } = buildBackgroundFleet({ messages, events: [
      { kind: "task_backgrounded", body: { tool_call_id: "call_3", task_id: "job" } },
      { kind: "task_completed", body: { toolCallId: "call_3", output: "ok" } },
    ] });
    expect(rows).toMatchObject([{ id: "job", toolCallId: one, running: false, lastLine: "ok" }]);
  });

  it("does not bind an ambiguous raw completion to either running shell", () => {
    const { rows } = buildBackgroundFleet({
      tools: [one, two].map((id) => ({ id, name: "bash", title: "[bg] test", status: "in_progress" })),
      events: [{ kind: "task_completed", body: { tool_call_id: "call_3" } }],
    });
    expect(rows.map((r) => [r.id, r.running])).toEqual([[one, true], [two, true]]);
  });
});
