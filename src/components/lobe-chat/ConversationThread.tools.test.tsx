/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { weaveToolsIntoAssistantSegments, type ChatMessage } from "@/lib/session";
import { mapStoredMessagesToChat } from "@/lib/mapStoredMessages";
import {
  saveTranscriptFilterPref,
  TRANSCRIPT_FILTER_STORAGE_KEY,
} from "@/lib/transcriptFilterPref";
import { ConversationThread } from "./ConversationThread";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  localStorage.removeItem(TRANSCRIPT_FILTER_STORAGE_KEY);
});

const user: ChatMessage = { id: "u", role: "user", content: "first" };
const next: ChatMessage = { ...user, id: "next", content: "next" };
const tool: ChatMessage = {
  id: "tool-read", role: "tool", content: "Read", toolKind: "read_file",
  toolStatus: "completed", toolInput: "/tmp/first.txt", marker: "tool_step",
};

function thread(messages: ChatMessage[], projectPath?: string) {
  return (
    <ConversationThread
      locale="en"
      sessionKey="tools"
      sessionState="ready"
      messages={messages}
      projectPath={projectPath}
      attachLabels={{ open: "", reveal: "", copyPath: "", copyImage: "", addToComposer: "", remove: "" }}
    />
  );
}

function replay(status: string, input = "target.txt", kind = "write") {
  return weaveToolsIntoAssistantSegments(mapStoredMessagesToChat([
    user,
    { id: "tool-read", role: "tool", content: "tool_step|completed|read|Read src/editor.ts\ninput:src/editor.ts" },
    { id: "tool-2", role: "tool", content: "tool_step|" + status + "|" + kind + "|Tool\ninput:" + input },
    { id: "a", role: "assistant", content: "I wrote the file." },
  ]));
}

it.each([
  ["denied", "Write denied"], ["rejected", "Write denied"], ["failed", "Write failed"],
  ["cancelled", "Write cancelled"], ["unknown", "Write unconfirmed"], ["in_progress", "Write unconfirmed"],
])("reports a %s write in the finished turn even when the model claims success", (status, label) => {
  const ui = render(thread(replay(status)));
  expect(ui.getByTestId("turn-tail").textContent).toContain(label);
  expect(ui.queryByTestId("turn-changed-files")).toBeNull();
  expect(ui.container.textContent).toContain("I wrote the file.");
});

it("does not infer writes from model prose, file names or commands", () => {
  const ui = render(thread(replay("completed", "echo write > editor.ts", "execute")));
  expect(ui.getByTestId("turn-tail").textContent).toBe("Ran 2 tools");
  expect(ui.queryByTestId("turn-changed-files")).toBeNull();
  fireEvent.click(ui.container.querySelector(".grok-act__header")!);
  expect(ui.container.textContent).not.toContain("Edit file");
});

it("distinguishes a refusal in a collapsed standalone group from an execution failure", () => {
  saveTranscriptFilterPref("all");
  const ui = render(thread([user, { id: "tool-x", role: "tool", marker: "tool_step",
    content: "tool_step|denied|write|Write\ninput:target.txt", isError: true }]));
  const group = ui.getByTestId("timeline-tool-group");
  expect(group.textContent).toContain("Write denied");
  fireEvent.click(group.querySelector("button")!);
  expect(ui.getByTestId("timeline-tool").textContent).toContain("Write denied · target.txt");
});

it("reveals the full external location only when the user opens the file card", () => {
  const path = "C:/Other/" + "nested/".repeat(15) + "新建 文件.md";
  const ui = render(thread(replay("completed", path), "C:/Project"));
  const card = ui.getByTestId("turn-changed-file");
  const head = card.querySelector("button")!;
  expect(head.textContent).toContain("Outside project");
  expect(head.getAttribute("aria-label")).toContain("Outside project");
  expect(card.textContent).not.toContain("C:/Other");
  fireEvent.click(head);
  expect(card.textContent).toContain(path);
  fireEvent.click(head);
  expect(card.textContent).not.toContain(path);
  ui.rerender(thread(replay("completed", "C:/PROJECT/新建 文件.md"), "C:/Project"));
  expect(ui.getByTestId("turn-changed-file").textContent).not.toContain("Outside project");
});

it("keeps standalone groups separate when a later turn reuses the tool id", () => {
  saveTranscriptFilterPref("all");
  const rows = [user, tool, next, { ...tool, toolInput: "/tmp/second.txt" }];
  const { getAllByTestId, queryByTestId, rerender } = render(thread(rows));
  const expand = (group: HTMLElement) => {
    const toggle = group.querySelector("button")!;
    if (toggle.getAttribute("aria-expanded") !== "true") fireEvent.click(toggle);
    return group.querySelector('[data-testid="timeline-tool"]')?.getAttribute("title");
  };
  const groups = getAllByTestId("timeline-tool-group");
  expect(groups.map(expand)).toEqual(["/tmp/first.txt", "/tmp/second.txt"]);
  const reply: ChatMessage = { id: "a", role: "assistant", content: "first reply" };
  rerender(thread([user, tool, reply, ...rows.slice(2)]));
  expect(getAllByTestId("timeline-tool-group").map(expand)).toEqual(["/tmp/second.txt"]);
  act(() => saveTranscriptFilterPref("conversation"));
  expect(queryByTestId("timeline-tool-group")).toBeNull();
  act(() => saveTranscriptFilterPref("all"));
  expect(getAllByTestId("timeline-tool-group").map(expand)).toEqual(["/tmp/second.txt"]);
});

it("recomputes grouping when an intervening user separates otherwise identical rows", () => {
  saveTranscriptFilterPref("all");
  const other = { ...tool, id: "tool-another" };
  const ui = render(thread([user, tool, other]));
  expect(ui.getByTestId("timeline-tool-group").dataset.toolCount).toBe("2");
  ui.rerender(thread([user, tool, next, other]));
  expect(ui.getAllByTestId("timeline-tool-group").map((el) => el.dataset.toolCount))
    .toEqual(["1", "1"]);
});

it("windows a large group, retains expanded output across keyboard jumps and collapses it", () => {
  vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(700);
  saveTranscriptFilterPref("all");
  const tools = Array.from({ length: 500 }, (_, i) => ({
    ...tool, id: `tool-${i}`, toolOutput: `reply ${i}`,
  }));
  const ui = render(thread([user, ...tools]));
  const group = ui.getByTestId("timeline-tool-group");
  expect(group.dataset.toolCount).toBe("500");
  expect(ui.container.querySelectorAll("[data-virt-index]")).toHaveLength(2);
  const toggle = group.querySelector("button")!;
  fireEvent.click(toggle);
  const list = group.querySelector<HTMLElement>('[role="list"]')!;
  const rows = () => ui.getAllByTestId("timeline-tool");
  expect(rows().length).toBeLessThan(200);
  const first = rows()[0]!.querySelector("button")!;
  fireEvent.click(first);
  expect(list.textContent).toContain("reply 0");
  fireEvent.keyDown(first, { key: "End" });
  const last = rows().at(-1)!;
  expect(last.dataset.toolId).toBe("499");
  expect(last.contains(document.activeElement)).toBe(true);
  expect(list.contains(first)).toBe(false);
  fireEvent.keyDown(document.activeElement!, { key: "ArrowUp" });
  expect(document.activeElement?.closest("[data-tool-id]")?.getAttribute("data-tool-id")).toBe("498");
  fireEvent.keyDown(document.activeElement!, { key: "Home" });
  expect(rows()[0]!.textContent).toContain("reply 0");
  expect(rows()[0]!.contains(document.activeElement)).toBe(true);
  fireEvent.click(toggle);
  expect(ui.queryByTestId("timeline-tool")).toBeNull();
});

it("matches echoed files to their own prompt after earlier tool rows are filtered out", () => {
  const attachments = [{ path: "/tmp/notes.txt", name: "notes.txt", isDir: false }];
  const reply: ChatMessage = { id: "answer", role: "assistant", content: "Done", attachments };
  const rows = [user, tool, { ...next, attachments }, reply];
  const ui = render(thread(rows));
  const fileStrip = () => ui.container.querySelector('[data-message-id="answer"] .lobe-chat-atts');
  expect(fileStrip()).toBeNull();
  ui.rerender(thread([user, tool, next, reply]));
  expect(fileStrip()?.textContent).toContain("notes.txt");
});
