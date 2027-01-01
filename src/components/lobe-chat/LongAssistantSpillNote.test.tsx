/** @vitest-environment jsdom */
import { StrictMode } from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import { clearSpillPathCache, utf8ToBase64 } from "@/lib/longAssistantSpill";
import { LongAssistantSpillNote } from "./LongAssistantSpillNote";

const save = vi.hoisted(() => vi.fn());

vi.mock("@/lib/api", () => ({
  isTauri: () => true,
  saveTempAttachment: save,
}));

vi.mock("@/components/FilePathCard", () => ({
  FilePathCard: ({ path, projectPath, onOpenInPanel }: {
    path: string;
    projectPath?: string;
    onOpenInPanel: (target: { type: "file"; path: string }) => void;
  }) => (
    <button data-testid="file" data-project={projectPath}
      onClick={() => onOpenInPanel({ type: "file", path })}>
      {path}
    </button>
  ),
}));

afterEach(() => {
  cleanup();
  clearSpillPathCache();
  save.mockReset();
});

function nextWrite() {
  let finish!: (entry: { path: string }) => void;
  const promise = new Promise<{ path: string }>((resolve) => { finish = resolve; });
  save.mockReturnValueOnce(promise);
  return async (path: string) => {
    await act(async () => { finish({ path }); });
  };
}

const edge = "a".repeat(5000);
const first = edge + "甲" + edge;
const second = edge + "乙" + edge;
const props = { messageId: "id", fullText: first, locale: "en", streaming: false } as const;
const download = createT("en")("chat.longReplyDownload");

describe("LongAssistantSpillNote", () => {
  it("shows a safe ending only in the settled, collapsed preview", async () => {
    const finish = nextWrite();
    const onToggleExpanded = vi.fn();
    const lastLine = "<a href='file:///tmp'>完成🎉</a>";
    const fullText = first + "\n```html\n" + lastLine;
    const note = { ...props, fullText, onToggleExpanded };
    const view = render(<LongAssistantSpillNote {...note} streaming />);
    expect(screen.queryByTestId("long-assistant-ending")).toBeNull();
    expect(screen.queryByRole("button")).toBeNull();
    view.rerender(<LongAssistantSpillNote {...note} />);
    await finish("reply.txt");
    const ending = screen.getByTestId("long-assistant-ending");
    expect(ending.textContent).toBe(lastLine);
    expect(ending.childElementCount).toBe(0);
    expect(screen.getByTestId("file").compareDocumentPosition(ending) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { expanded: false }));
    expect(onToggleExpanded).toHaveBeenCalledOnce();
    view.rerender(<LongAssistantSpillNote {...note} expanded />);
    expect(screen.getByRole("button", { expanded: true })).toBeTruthy();
    expect(screen.queryByTestId("long-assistant-ending")).toBeNull();
    view.rerender(<LongAssistantSpillNote {...note} />);
    expect(screen.getByTestId("long-assistant-ending").textContent).toBe(lastLine);
    view.rerender(<LongAssistantSpillNote {...note} streaming />);
    expect(screen.queryByTestId("long-assistant-ending")).toBeNull();
    expect(save).toHaveBeenCalledOnce();
  });

  it("hides the old file immediately on a same-length edit and saves the exact new reply", async () => {
    const finishFirst = nextWrite();
    const finishSecond = nextWrite();
    const view = render(<LongAssistantSpillNote {...props} />);
    await finishFirst("one.txt");
    expect(screen.getByTestId("file").textContent).toBe("one.txt");

    view.rerender(<LongAssistantSpillNote {...props} fullText={second} />);
    expect(screen.queryByTestId("file")).toBeNull();
    expect(screen.getByText(download)).toBeTruthy();
    await finishSecond("two.txt");
    expect(screen.getByTestId("file").textContent).toBe("two.txt");
    expect(save).toHaveBeenNthCalledWith(2, utf8ToBase64(second), "assistant-id.txt", "text/plain");
  });

  it("ignores late writes when switching sessions and reuses them on return", async () => {
    const finishFirst = nextWrite();
    const finishSecond = nextWrite();
    const open = vi.fn();
    const sessionA = <LongAssistantSpillNote {...props} projectPath="A" />;
    const view = render(sessionA);
    view.rerender(
      <LongAssistantSpillNote {...props} messageId="other" projectPath="B" onOpenResource={open} />,
    );
    await finishSecond("B.txt");
    await finishFirst("A.txt");
    const current = screen.getByTestId("file");
    expect(current.dataset.project).toBe("B");
    fireEvent.click(current);
    expect(open).toHaveBeenCalledWith(expect.objectContaining({ path: "B.txt" }));

    view.rerender(sessionA);
    expect(screen.getByTestId("file").textContent).toBe("A.txt");
    expect(save).toHaveBeenCalledTimes(2);
  });

  it("shares one pending write across StrictMode and virtual list remounts", async () => {
    const finish = nextWrite();
    const note = <StrictMode><LongAssistantSpillNote {...props} /></StrictMode>;
    const view = render(note);
    await act(async () => {});
    expect(save).toHaveBeenCalledTimes(1);
    view.unmount();
    const next = render(note);
    await finish("reply.txt");
    expect(screen.getByTestId("file").textContent).toBe("reply.txt");
    next.unmount();
    render(note);
    expect(screen.getByTestId("file").textContent).toBe("reply.txt");
    expect(save).toHaveBeenCalledTimes(1);
  });

  it("suppresses stale cards and writes throughout a resumed stream", async () => {
    const finish = nextWrite();
    const view = render(<LongAssistantSpillNote {...props} />);
    await finish("reply.txt");
    for (const text of [first, second, second + "more"]) {
      view.rerender(<LongAssistantSpillNote {...props} streaming fullText={text} />);
      expect(screen.queryByTestId("file")).toBeNull();
      expect(screen.queryByText(download)).toBeNull();
    }
    await act(async () => {});
    expect(save).toHaveBeenCalledTimes(1);
    view.rerender(<LongAssistantSpillNote {...props} />);
    expect(screen.getByTestId("file").textContent).toBe("reply.txt");
  });

  it("keeps download available after a failed write and retries on remount", async () => {
    save.mockRejectedValueOnce(new Error("failed")).mockResolvedValueOnce({ path: "retry.txt" });
    const note = { ...props, fullText: first + "\n完成🎉", onToggleExpanded: vi.fn() };
    const view = render(<LongAssistantSpillNote {...note} />);
    await act(async () => {});
    expect(screen.getByText(download)).toBeTruthy();
    expect(screen.getByTestId("long-assistant-ending").textContent).toBe("完成🎉");
    fireEvent.click(screen.getByRole("button", { expanded: false }));
    expect(note.onToggleExpanded).toHaveBeenCalledOnce();
    view.unmount();
    render(<LongAssistantSpillNote {...note} />);
    expect((await screen.findByTestId("file")).textContent).toBe("retry.txt");
    expect(save).toHaveBeenCalledTimes(2);
  });
});
