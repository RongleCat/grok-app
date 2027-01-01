import { describe, expect, it } from "vitest";
import { mapStoredMessagesToChat } from "../mapStoredMessages";
import { sessionChangesFromMessages } from "../sessionChanges";
import { upgradeMessagesFromJournal } from "./rewind";
import { applyToolEvent, filterTranscriptMessages, weaveToolsIntoAssistantSegments } from "./tools";
import type { ChatMessage, MessageToolSegment } from "./types";

const one = "82fb3d27-3055-4e82-9334-63c6a71366a0";
const two = "c481f6aa-9b8d-4d38-beba-e4ace2118008";
const id = (name: string, owner = one) => name + "::turn:" + owner;
function turn(owner = one): ChatMessage[] {
  return [{ id: owner, role: "user", content: "edit" }, { id: "a" + owner, role: "assistant", content: "ok" }];
}
function result(name: string, status = "completed", owner = one): ChatMessage {
  return {
    id: "tool-" + id(name, owner), role: "tool", content: "Write",
    toolCallId: id(name, owner), marker: "tool_step", toolKind: "write", toolStatus: status,
    toolPath: name + ".txt", toolOutput: "saved", streaming: false,
  };
}
function live(name: string, ui = turn(), status = "in_progress") {
  return applyToolEvent(ui, {
    toolCallId: id(name), status, kind: "write", title: "Write " + name, path: name + ".txt",
    input: "retained", detail: "real live detail", fleetHint: { model: "live" },
  });
}
function tools(rows: ChatMessage[]) {
  return rows.flatMap((r) => r.segments?.filter((s) => s.kind === "tool") ?? []);
}

describe("post-turn journal repair of scoped results", () => {
  it("uses woven output after a dropped completion, preserving live data and cached row identities", () => {
    const running = live("A");
    const ui = [...running, ...turn(two)];
    const disk = weaveToolsIntoAssistantSegments([
      ...turn(), { ...result("A"), toolDetail: "ok", fleetHint: { durationMs: 12 } },
    ]);
    const fixed: MessageToolSegment[] = [];
    const out = upgradeMessagesFromJournal(ui, disk, fixed);
    expect(out[2]).toMatchObject({ toolStatus: "completed", streaming: false, toolOutput: undefined });
    expect(tools(out)).toEqual(fixed);
    expect(fixed).toMatchObject([{
      title: "Write A", output: "saved", detail: "real live detail", input: "retained",
      path: "A.txt", fleetHint: { model: "live", durationMs: 12 }, streaming: false, status: "completed",
    }]);
    expect(sessionChangesFromMessages(out).map(c => c.path)).toEqual(["A.txt"]);
    expect(ui[2]?.toolStatus).toBe("in_progress");
    for (const i of [0, 3, 4]) expect(out[i]).toBe(ui[i]);
    expect(upgradeMessagesFromJournal(out, disk, fixed)).toBe(out);
    expect(fixed).toHaveLength(1);
  });

  it("inserts missed calls in disk order without rearranging live text and adjacent turns", () => {
    const ui = live("C", live("A"));
    ui[1]!.segments!.splice(2, 0, { kind: "thought", text: "wait" });
    const later = turn(two);
    const disk = weaveToolsIntoAssistantSegments([
      ...turn(), ...["0", "A", "B", "C", "D"].map((k) => result(k)),
      ...later, result("A", "denied", two),
    ]);
    const out = upgradeMessagesFromJournal([...ui, ...later], disk);
    expect(out[1]!.segments?.map(s => s.kind === "tool" ? s.path : s.text))
      .toEqual(["ok", "0.txt", "A.txt", "wait", "B.txt", "C.txt", "D.txt"]);
    expect(out.filter(r => r.role === "tool").map(r => r.toolPath))
      .toEqual(["0.txt", "A.txt", "B.txt", "C.txt", "D.txt", "A.txt"]);
    expect(filterTranscriptMessages(out).map(r => r.id)).toEqual([...turn(), ...later].map(r => r.id));
    expect(tools(out).at(-1)).toMatchObject({ toolCallId: id("A", two), status: "denied" });
    expect(upgradeMessagesFromJournal(out, disk)).toBe(out);
  });

  it.each(["failed", "denied", "rejected", "cancelled", "canceled", "error"])(
    "prioritizes %s over an optimistic completion in either order", (status) => {
      const ok = live("A", turn(), "completed");
      const failed = upgradeMessagesFromJournal(ok, [...turn(), result("A", status)]);
      expect(failed[2]!.toolStatus).toBe(status);
      expect(tools(failed)[0]!.status).toBe(status);
      expect(sessionChangesFromMessages(failed)).toEqual([]);
      expect(upgradeMessagesFromJournal(failed, [...turn(), result("A")])).toBe(failed);
    },
  );

  it("does not guess across repeats, optimistic ids, rewinds, orphan rows, legacy calls or pending results", () => {
    const ui = turn();
    const old = { ...result("A"), id: "tool-A", toolCallId: "A" };
    for (const disk of [
      [result("A")], [...turn(two), result("A", "completed", two)],
      [...turn(), result("A", "completed", two)], [...turn(two), result("A")],
      [...turn(), old], [...turn(), result("A", "in_progress")],
    ]) {
      expect(upgradeMessagesFromJournal(ui, disk)).toBe(ui);
    }
    const pending = turn("u-local");
    expect(upgradeMessagesFromJournal(pending, [...turn(), result("A")])).toBe(pending);
  });

  it("respects an earlier tool's position across a steer, even if the host persisted it later", () => {
    const steer: ChatMessage[] = [
      { role: "user", marker: "interjection", id: "s", content: "wait" },
      { role: "assistant", id: "b", content: "noted" },
    ];
    const ui = [...live("A"), ...steer];
    const disk = weaveToolsIntoAssistantSegments([...turn(), ...steer, result("A"), result("B")]);
    const out = upgradeMessagesFromJournal(ui, disk);
    expect(tools(out.slice(0, 3)).map(t => t.path)).toEqual(["A.txt"]);
    expect(tools(out.slice(3)).map(t => t.path)).toEqual(["B.txt"]);
    expect(upgradeMessagesFromJournal(out, disk)).toBe(out);
  });

  it("restores a missing standalone tool before the turn marker without inventing an assistant", () => {
    const ui: ChatMessage[] = [
      turn()[0]!, { id: "end", role: "tool", marker: "turn_end", content: "turn_end|stop" }, ...turn(two),
    ];
    const disk = mapStoredMessagesToChat([
      ui[0]!, { id: "tool-" + id("A"), role: "tool", content: "tool_step|completed|read_file|Read" },
    ]);
    const out = upgradeMessagesFromJournal(ui, disk);
    expect(out.map(r => r.id)).toEqual([one, disk[1]!.id, "end", two, "a" + two]);
    expect(upgradeMessagesFromJournal(out, disk)).toBe(out);
  });

  it("does not duplicate a scoped id that is already present under a different prompt", () => {
    const ui = [...turn(), ...turn(two), result("A", "in_progress")];
    expect(upgradeMessagesFromJournal(ui, [...turn(), result("A")])).toBe(ui);
  });

  it("removes a false success message when the confirmed result is a refusal", () => {
    const ui = applyToolEvent(turn(), {
      toolCallId: id("A"), kind: "write", status: "completed", output: "optimistic result: saved",
    });
    const refused = { ...result("A", "denied"), toolOutput: "refused" };
    const fixed = upgradeMessagesFromJournal(ui, [...turn(), refused]);
    expect(tools(fixed)).toMatchObject([{ output: "refused", status: "denied", isError: true }]);
  });

  it("keeps one compact copy when the terminal frame arrived after a large streaming result", () => {
    const ui = applyToolEvent(turn(), {
      toolCallId: id("A"), kind: "other", status: "in_progress", output: "a".repeat(20000) + "end",
    });
    const fixed = upgradeMessagesFromJournal(ui, [...turn(), result("A")]);
    expect(fixed[2]?.toolOutput).toBeUndefined();
    const [segment] = tools(fixed);
    expect(segment!.toolKind).toBe("write");
    expect(segment!.output?.length).toBeLessThanOrEqual(8000);
    expect(segment!.output).toMatch(/end$/);
  });

  it("repairs a long group in order in one pass and ignores the next identical poll", () => {
    const ids = Array.from({ length: 2_000 }, (_, i) => String(i));
    const disk = weaveToolsIntoAssistantSegments([...turn(), ...ids.map(k => result(k))]);
    const out = upgradeMessagesFromJournal(turn(), disk);
    expect(tools(out).map(t => t.toolCallId)).toEqual(ids.map(k => id(k)));
    expect(out).toHaveLength(ids.length + 2);
    expect(upgradeMessagesFromJournal(out, disk)).toBe(out);
  });
});
