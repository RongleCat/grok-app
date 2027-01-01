/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { ChatMessage } from "@/lib/session";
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

function thread(messages: ChatMessage[]) {
  return (
    <ConversationThread
      locale="en"
      sessionKey="tools"
      sessionState="ready"
      messages={messages}
      attachLabels={{ open: "", reveal: "", copyPath: "", copyImage: "", addToComposer: "", remove: "" }}
    />
  );
}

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
