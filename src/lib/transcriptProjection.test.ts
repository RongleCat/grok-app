import { describe, expect, it } from "vitest";
import {
  applyStreamChunk,
  applyToolEvent,
  compactMessageSegments,
  mergeToolsIntoAssistantSegments,
  upsertToolInSegments,
  weaveToolsIntoAssistantSegments,
  type ChatMessage,
  type MessageSegment,
  type MessageToolSegment,
} from "./session";
import { buildSessionMessageNodes } from "./sessionMessageNodes";
import { createTranscriptProjection } from "./transcriptProjection";

function full(rows: ChatMessage[]) {
  return {
    wovenMessages: weaveToolsIntoAssistantSegments(rows),
    messageNodes: buildSessionMessageNodes(rows),
  };
}

const first = "82fb3d27-3055-4e82-9334-63c6a71366a0";
const call = "write::turn:" + first;
const history: ChatMessage[] = [
  { id: first, role: "user", content: "change" },
  { id: "a1", role: "assistant", content: "ok" },
  {
    role: "tool", id: "tool-" + call, toolCallId: call, marker: "tool_step",
    content: "Write", toolStatus: "completed", toolOutput: "saved", toolInput: "A",
  },
];
const live: ChatMessage[] = [
  { role: "user", id: "u2", content: "next" },
  { role: "assistant", id: "a2", content: "starting", streaming: true },
];

describe("transcript projection", () => {
  it("reuses settled tools and rail nodes while streaming the current turn", () => {
    const project = createTranscriptProjection();
    const rows = [...history, ...live];
    const before = project(rows);
    const next = applyStreamChunk(rows, { sessionId: "s", messageId: "a2", text: " now", done: false });
    const after = project(next);
    expect(after).toEqual(full(next));
    expect(after.wovenMessages[1]).toBe(before.wovenMessages[1]);
    expect(after.wovenMessages[2]).toBe(before.wovenMessages[2]);
    expect(after.messageNodes[1]).toBe(before.messageNodes[1]);
    expect(after.messageNodes.at(-1)?.preview).toBe("starting now");
    expect(before.messageNodes.at(-1)?.preview).toBe("starting");
  });

  it("rechecks earlier rows on late tool corrections, rewind and session replacement", () => {
    const project = createTranscriptProjection();
    const rows = [...history, ...live];
    const before = project(rows);
    const denied = applyToolEvent(rows, {
      toolCallId: call, status: "denied", kind: "write", title: "Write",
    });
    const after = project(denied);
    expect(after).toEqual(full(denied));
    expect(after.wovenMessages[1]).not.toBe(before.wovenMessages[1]);
    expect(after.wovenMessages[1]?.segments).toContainEqual(expect.objectContaining({
      status: "denied", input: "A", output: undefined,
    }));
    const replaced = rows.map((row) => ({ ...row, content: "another session" }));
    for (const snapshot of [rows.slice(0, 2), replaced, [], rows]) {
      expect(project(snapshot)).toEqual(full(snapshot));
    }
    project([]);
    expect(project(rows).wovenMessages[1]).not.toBe(before.wovenMessages[1]);
  });

  it("keeps raw rail offsets across folded fragments, orphan rows and interjections", () => {
    const project = createTranscriptProjection();
    const rows: ChatMessage[] = [
      { role: "assistant", id: "orphan", content: "prior" },
      ...history,
      { role: "assistant", id: "fragment", content: "finished" },
      { role: "user", id: "s1", marker: "interjection", content: "adjust" },
      { role: "assistant", id: "err", content: "retry", isError: true },
      ...live,
      { role: "user", id: "s2", marker: "interjection", content: "wait" },
      { role: "assistant", id: "a3", content: "", streaming: true },
    ];
    expect(project(rows)).toEqual(full(rows));
    const more = applyStreamChunk(rows, { sessionId: "s", messageId: "a3", text: "ok", done: false });
    expect(project(more)).toEqual(full(more));
    expect(project(more).messageNodes.at(-1)).toMatchObject({ id: "a3", messageIndex: 10 });
  });

  it("rebuilds unfinished earlier turns after a dropped completion is repaired", () => {
    const project = createTranscriptProjection();
    const pending = { ...history[2]!, streaming: true, toolStatus: "in_progress", toolOutput: undefined };
    const before = [history[0]!, pending, history[1]!, ...live];
    expect(project(before)).toEqual(full(before));
    const repaired = [history[0]!, history[2]!, history[1]!, ...live];
    expect(project(repaired)).toEqual(full(repaired));
    expect(project(repaired).wovenMessages[2]?.segments).toContainEqual(
      expect.objectContaining({ output: "saved", status: "completed" }),
    );
  });
});

describe("batch tool timeline updates", () => {
  it("matches sequential upserts for sparse, repeated, rejected and host-family calls", () => {
    const tool = (toolCallId: string, extra: Partial<MessageToolSegment> = {}): MessageToolSegment =>
      ({ kind: "tool", toolCallId, title: "Read", status: "completed", ...extra });
    const initial: MessageSegment[] = [
      { kind: "thought", text: "plan" },
      tool("read", { input: "path", output: "contents" }),
      { kind: "content", text: "working" },
      tool("host-vision-live", { status: "in_progress", streaming: true }),
      tool("read", { detail: "duplicate" }),
    ];
    const updates = [
      tool("read", { status: "denied" }),
      tool("host-vision-disk", { title: "Recognize image", output: "caption" }),
      tool("new", { input: "arg", status: "pending" }),
      tool("new", { output: "result" }),
      tool("host-vision-live", { status: "completed" }),
    ];
    const before = structuredClone(initial);
    const expected = compactMessageSegments(updates.reduce(upsertToolInSegments, initial));
    expect(mergeToolsIntoAssistantSegments(initial, updates)).toEqual(expected);
    expect(initial).toEqual(before);
  });
});
