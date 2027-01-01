/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import type { SessionFileChange } from "@/lib/sessionChanges";
import { ReviewTab } from "./ReviewTab";

const host = vi.hoisted(() => ({
  isTauri: () => true,
  gitFileDiff: vi.fn(),
  gitReviewBundle: vi.fn(),
  fsReadAbsolute: vi.fn(),
  fsReadFile: vi.fn(),
}));
vi.mock("@/lib/api", () => host);

const props = { locale: "en", projectPath: "C:/项目", isGitProject: true };
function change(path: string, data?: Partial<SessionFileChange>): SessionFileChange {
  return {
    path,
    name: path.split("/").pop()!,
    toolKind: "write",
    status: "completed",
    updatedAt: "2027-01-01",
    ...data,
  };
}
function workspace(path: string, kind = "modified") {
  return { path, absolutePath: props.projectPath + "/" + path, kind, added: 0, removed: 0 };
}
function selected() {
  return document.querySelector(".sw-review-file.is-selected");
}
function selectedPath() {
  return selected()?.querySelector(".sw-review-file__head")?.getAttribute("title");
}

beforeEach(() => {
  vi.resetAllMocks();
  host.gitReviewBundle.mockResolvedValue({ available: true, files: [] });
  host.gitFileDiff.mockResolvedValue({ available: false, diff: null, reason: "no diff" });
  host.fsReadAbsolute.mockResolvedValue({ text: "first\nsecond" });
  host.fsReadFile.mockResolvedValue({ text: "first\nsecond" });
});
afterEach(cleanup);

describe("ReviewTab turn focus", () => {
  it("uses the actual workspace patch by default and keeps tool snapshots in Session", async () => {
    const path = "index.ts";
    const saved = change(path, { before: "old", after: "proposal\nsecond" });
    host.gitReviewBundle.mockResolvedValue({
      available: true,
      files: [{ ...workspace(path), added: 1, removed: 1, diff: "@@ -1 +1 @@\n-old\n+actual" }],
    });
    const view = render(<ReviewTab {...props} focusPath={path} sessionChanges={[saved]} />);
    await waitFor(() => expect(selected()?.textContent).toContain("actual"));
    expect(selected()?.textContent).not.toContain("proposal");
    expect(selected()?.querySelector(".sw-review__add")?.textContent).toBe("+1");
    fireEvent.click(view.getByTestId("review-scope-btn"));
    fireEvent.click(view.getByRole("option", { name: createT("en")("side.review.scopeSession") }));
    await waitFor(() => expect(selected()?.textContent).toContain("proposal"));
    expect(selected()?.querySelector(".sw-review__add")?.textContent).toBe("+2");
    expect(selected()?.textContent).not.toContain("actual");
    expect(host.gitFileDiff).not.toHaveBeenCalled();
  });

  it("does not resurrect a reverted snippet when the workspace is clean", async () => {
    const saved = change("clean.ts", { before: "old", after: "proposal" });
    render(<ReviewTab {...props} focusPath="clean.ts" sessionChanges={[saved]} />);
    await waitFor(() => expect(host.gitFileDiff).toHaveBeenCalledWith("C:/项目", "clean.ts"));
    await waitFor(() => expect(selected()?.textContent).toContain(createT("en")("changes.noDiff")));
    expect(selected()?.textContent).not.toContain("proposal");
    expect(selected()?.querySelector(".sw-review__add")?.textContent).toBe("+0");
    expect(selected()?.querySelector(".sw-review__del")?.textContent).toBe("-0");
    expect(document.querySelector('[data-testid="review-file-copy-diff"]')).toBeNull();
  });

  it("never shows pending or rejected proposals as session edits", async () => {
    const proposals = ["denied", "pending", "failed", "unknown"].map(status =>
      change(status + ".ts", { status, before: "old", after: "proposal" }));
    const view = render(<ReviewTab {...props} sessionChanges={proposals} />);
    fireEvent.click(view.getByTestId("review-scope-btn"));
    fireEvent.click(view.getByRole("option", { name: createT("en")("side.review.scopeSession") }));
    await act(async () => { await host.gitReviewBundle.mock.results[0]?.value; });
    expect(document.querySelector(".sw-review-file")).toBeNull();
    expect(document.body.textContent).not.toContain("proposal");
  });

  it("does not turn a clean tracked file or an after-only write into a full-file addition", async () => {
    render(<ReviewTab {...props} focusPath="目录/index.ts"
      sessionChanges={[change("C:/项目/目录/index.ts", { after: "first\nsecond" })]} />);
    await waitFor(() => expect(host.gitFileDiff).toHaveBeenCalledWith("C:/项目", "目录/index.ts"));
    await waitFor(() => expect(selected()?.textContent).toContain(createT("en")("changes.noDiff")));
    expect(selected()?.querySelector(".sw-review__add")?.textContent).toBe("+0");
    expect(document.querySelector(".sw-review-line--add")).toBeNull();
    expect(host.fsReadAbsolute).not.toHaveBeenCalled();
    expect(host.fsReadFile).not.toHaveBeenCalled();
  });

  it.each(["untracked", "added"])("keeps a disk preview for a confirmed %s file", async (kind) => {
    const path = "目录/新增.ts";
    host.gitReviewBundle.mockResolvedValue({ available: true, files: [workspace(path, kind)] });
    if (kind === "added") host.gitFileDiff.mockRejectedValue(new Error("no patch available"));
    render(<ReviewTab {...props} focusPath={path} />);
    await waitFor(() => expect(selected()?.textContent).toContain("second"));
    expect(host.fsReadAbsolute).toHaveBeenCalledWith("C:/项目/目录/新增.ts");
    expect(selected()?.querySelector(".sw-review__add")?.textContent).toBe("+2");
    expect(host.gitFileDiff).toHaveBeenCalledTimes(1);
  });

  it("keeps a non-git preview when no workspace diff source exists", async () => {
    host.gitReviewBundle.mockResolvedValue({ available: false, reason: "not a git repository" });
    render(<ReviewTab {...props} isGitProject={false} focusPath="目录/新增.ts" />);
    await waitFor(() => expect(selected()?.textContent).toContain("first"));
    expect(selected()?.querySelector(".sw-review__add")?.textContent).toBe("+0");
    expect(selected()?.querySelector(".sw-review-line--ctx")).not.toBeNull();
    expect(selected()?.querySelector(".sw-review-line--add")).toBeNull();
    expect(document.querySelector('[data-testid="review-file-copy-diff"]')).toBeNull();
    expect(host.fsReadFile).toHaveBeenCalledWith("C:/项目", "目录/新增.ts");
    expect(host.gitFileDiff).not.toHaveBeenCalled();
  });

  it("selects the matching relative path and leaves an ambiguous basename unselected", async () => {
    const changes = ["a/index.ts", "z/index.ts", "z/Index.ts"].map((path) =>
      change("C:/项目/" + path, { before: "old", after: path }));
    const { rerender } = render(<ReviewTab {...props} focusPath=".\\z\\Index.ts" sessionChanges={changes} />);
    await waitFor(() => expect(selectedPath()).toBe("z/Index.ts"));
    await waitFor(() => expect(host.gitFileDiff).toHaveBeenCalledWith("C:/项目", "z/Index.ts"));
    rerender(<ReviewTab {...props} focusPath="c:\\项目\\z\\index.ts" sessionChanges={changes} />);
    await waitFor(() => expect(selectedPath()).toBe("z/index.ts"));
    await waitFor(() => expect(host.gitFileDiff).toHaveBeenCalledWith("C:/项目", "z/index.ts"));
    host.gitFileDiff.mockClear();
    rerender(<ReviewTab {...props} focusPath="index.ts"
      sessionChanges={[change("index.ts"), ...changes]} pinnedFocusPaths={["index.ts"]} />);
    await waitFor(() => expect(selected()).toBeNull());
    expect(document.querySelectorAll(".sw-review-file")).toHaveLength(3);
    expect(host.gitFileDiff).not.toHaveBeenCalled();
    expect(host.gitReviewBundle).toHaveBeenCalledTimes(1);
  });

  it("waits for both sources before resolving a bare basename", async () => {
    let finish!: (value: unknown) => void;
    host.gitReviewBundle.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
    render(<ReviewTab {...props} focusPath="首页.ts"
      sessionChanges={[change("甲/首页.ts", { before: "old", after: "new" })]} />);
    expect(selected()).toBeNull();
    await act(async () => {
      finish({ available: true, files: [workspace("乙/首页.ts")] });
    });
    await waitFor(() => expect(document.querySelectorAll(".sw-review-file")).toHaveLength(2));
    expect(selected()).toBeNull();
    expect(host.gitFileDiff).not.toHaveBeenCalled();
  });

  it("never invents a root file when only two qualified pins remain", async () => {
    render(<ReviewTab {...props} focusPath="index.ts"
      pinnedFocusPaths={["index.ts", "甲/index.ts", "乙/index.ts"]} />);
    await act(async () => { await host.gitReviewBundle.mock.results[0]?.value; });
    expect(document.querySelectorAll(".sw-review-file")).toHaveLength(2);
    expect(selected()).toBeNull();
    expect(host.gitFileDiff).not.toHaveBeenCalled();
  });

  it("uses Git's canonical path for unique case-insensitive Windows matches", async () => {
    host.gitReviewBundle.mockResolvedValue({
      available: true, files: [workspace("源码/Index.ts")],
    });
    render(<ReviewTab {...props} focusPath="源码/index.ts"
      sessionChanges={[change("c:/项目/源码/INDEX.TS", { after: "unchanged" })]} />);
    await waitFor(() => expect(host.gitFileDiff).toHaveBeenCalledWith("C:/项目", "源码/Index.ts"));
    expect(document.querySelectorAll(".sw-review-file")).toHaveLength(1);
    expect(selectedPath()).toBe("源码/Index.ts");
  });

  it("does not reuse the previous project's added-file status after a bundle error", async () => {
    host.gitReviewBundle.mockResolvedValueOnce({
      available: true, files: [workspace("index.ts", "added")],
    }).mockRejectedValueOnce(new Error("load error"));
    const { rerender } = render(<ReviewTab {...props} focusPath="index.ts" />);
    await waitFor(() => expect(selected()?.textContent).toContain("first"));
    rerender(<ReviewTab {...props} isGitProject={false} projectPath="C:/新目录" focusPath="index.ts" />);
    await waitFor(() => expect(selected()?.textContent).toContain(createT("en")("changes.noDiff")));
    expect(host.gitReviewBundle).toHaveBeenCalledTimes(2);
    expect(host.gitFileDiff).toHaveBeenCalledTimes(1);
    expect(host.fsReadAbsolute).toHaveBeenCalledTimes(1);
    expect(host.fsReadFile).not.toHaveBeenCalled();
  });

  it("requests only the resolved path and ignores stale previews after switching", async () => {
    let finish!: (value: unknown) => void;
    host.gitFileDiff.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
    host.gitFileDiff.mockResolvedValueOnce({ available: true, diff: "@@ -0,0 +1 @@\n+current" });
    host.gitReviewBundle.mockResolvedValue({
      available: true, files: [workspace("甲/首页.ts"), workspace("乙/工具.ts")],
    });
    const { rerender } = render(<ReviewTab {...props} focusPath="首页.ts" />);
    await waitFor(() => expect(host.gitFileDiff).toHaveBeenCalledWith("C:/项目", "甲/首页.ts"));
    rerender(<ReviewTab {...props} focusPath="乙/工具.ts" />);
    await waitFor(() => expect(selected()?.textContent).toContain("current"));
    await act(async () => { finish({ available: true, diff: "@@ -0,0 +1 @@\n+stale" }); });
    expect(selected()?.textContent).toContain("current");
    expect(document.body.textContent).not.toContain("stale");
    expect(host.gitFileDiff).toHaveBeenCalledTimes(2);
  });
});
