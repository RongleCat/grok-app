import { describe, expect, it, vi } from "vitest";
import { buildBackgroundFleet, fleetElapsedMs } from "../backgroundFleet";
import { workTiming } from "../formatWorkDuration";
import { mapStoredMessagesToChat } from "../mapStoredMessages";
import { applyToolEvent, parseToolStepContent, weaveToolsIntoAssistantSegments } from "./tools";
import type { ChatMessage, MessageToolSegment } from "./types";

const spawn = "tool_step|completed|spawn_subagent|Inspect";
const start = "2026-12-23T22:16:01.100Z";
const end = "2026-12-23T22:16:31.271Z";
const result = "<subagent_meta>tool_calls=0, turns=1, duration_ms=30160</subagent_meta>";

function toolsInTurn(messages: ChatMessage[]) {
  return weaveToolsIntoAssistantSegments(messages)
    .find((row) => row.role === "assistant")!
    .segments!.filter((s): s is MessageToolSegment => s.kind === "tool");
}

describe("completed subagents", () => {
  it("keeps results and duration from either side of an assistant row after hydration", () => {
    const old = spawn + "\nfleet:{\"model\":\"test\"}\n\u0001output\n" + "a".repeat(50_000) + result;
    const journal = mapStoredMessagesToChat([
      { id: "prompt", role: "user", content: "run", createdAt: "2026-12-23T20:00:00Z" },
      { id: "tool-first", role: "tool", content: old, createdAt: end },
      { id: "reply", role: "assistant", content: "done", createdAt: end },
      { id: "tool-second", role: "tool", content: spawn + '\nfleet:{"durationMs":30172,"background":true}', createdAt: end },
    ]);
    const tools = toolsInTurn(journal);
    expect(tools.map((tool) => tool.fleetHint)).toEqual([
      { model: "test", durationMs: 30160 },
      { durationMs: 30172, background: true },
    ]);
    expect(workTiming(tools, end).durationSec).toBe(30);
    const fleet = buildBackgroundFleet({ messages: weaveToolsIntoAssistantSegments(journal) });
    expect(fleet.rows).toHaveLength(2);
    expect(fleet.rows.every((row) => !row.running)).toBe(true);
    expect(fleet.rows.map((row) => fleetElapsedMs(row, 0)).sort()).toEqual([30160, 30172]);
  });

  it("keeps the first live start and completion through sparse repeated updates", () => {
    vi.useFakeTimers();
    try {
      const payload = { toolCallId: "child", kind: "spawn_subagent", title: "Inspect" };
      vi.setSystemTime(start);
      let chat = applyToolEvent([{ role: "assistant", content: "", id: "reply", streaming: true }], {
        ...payload, status: "in_progress", fleetHint: { model: "test" },
      });
      vi.setSystemTime(end);
      chat = applyToolEvent(chat, { ...payload, status: "completed", fleetHint: { durationMs: 30160 } });
      vi.setSystemTime("2026-12-23T22:26:31.271Z");
      chat = applyToolEvent(chat, { ...payload, status: "completed" });
      const tools = toolsInTurn(chat);
      expect(tools).toHaveLength(1);
      expect(tools[0]).toMatchObject({
        createdAt: start, completedAt: end, fleetHint: { model: "test", durationMs: 30160 },
      });
      expect(workTiming(tools, end).durationSec).toBe(30);
    } finally {
      vi.useRealTimers();
    }
  });

  it("uses structured timing before legacy output and supports short imported details", () => {
    const content = spawn + '\nfleet:{"durationMs":1234}\n\u0001output\n' + result;
    expect(parseToolStepContent(content)?.fleetHint?.durationMs).toBe(1234);
    expect(parseToolStepContent(spawn + "\n" + result)?.fleetHint?.durationMs).toBe(30160);
  });

  it("rejects unrelated output, incomplete calls, invalid metadata and numeric strings", () => {
    for (const s of [
      "tool_step|completed|bash|Read\n\u0001output\n" + result,
      spawn.replace("completed", "pending") + "\n" + result,
      spawn + "\nduration_ms=12",
      spawn + "\n" + result.replace("30160", "30160.9"),
      spawn + '\nfleet:{"durationMs":"1234"}',
      spawn + '\nfleet:{"durationMs":-1}',
      spawn + '\nfleet:{"durationMs":9007199254740992}',
    ]) expect(parseToolStepContent(s)?.fleetHint?.durationMs).toBeUndefined();
  });
});
