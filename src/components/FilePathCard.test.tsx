/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import * as api from "@/lib/api";
import {
  getCachedFileResolve,
  resetFilePathResolveCacheForTests,
  setCachedFileResolve,
} from "@/lib/filePathResolveCache";
import { FilePathCard, type FilePathCardProps } from "./FilePathCard";

vi.mock("@/lib/api", () => ({
  isTauri: () => true,
  fsResolvePath: vi.fn(),
  pathsClassify: vi.fn(),
  sshListDir: vi.fn(),
}));

const path = "src/main.ts";
const open = vi.fn();
const card = (props: Partial<FilePathCardProps> = {}) => (
  <FilePathCard
    path={path}
    projectPath="/repo"
    labels={{ open: "Open", reveal: "Reveal", copyPath: "Copy" }}
    onOpenInPanel={open}
    {...props}
  />
);
const file = (absolutePath: string) => ({
  absolutePath, name: "main.ts", isDir: false, size: 100,
});

afterEach(() => {
  cleanup();
  resetFilePathResolveCacheForTests();
  vi.resetAllMocks();
});

it("drops the previous project's target immediately and refreshes a cached miss when the path changes", async () => {
  setCachedFileResolve(path, "/repo", "/repo/src/main.ts");
  setCachedFileResolve(path, "/other", null);
  const { rerender, getByRole, queryByRole, findByRole } = render(card());
  fireEvent.click(getByRole("button"));
  expect(open).toHaveBeenCalledWith(expect.objectContaining({ path: "/repo/src/main.ts" }));
  rerender(card({ projectPath: "/other" }));
  expect(queryByRole("button")).toBeNull();
  expect(api.fsResolvePath).not.toHaveBeenCalled();

  vi.mocked(api.fsResolvePath).mockResolvedValue(file("/other/src/index.ts"));
  rerender(card({ projectPath: "/other", path: "src/index.ts" }));
  expect(queryByRole("button")).toBeNull();
  const button = await findByRole("button");
  rerender(card({ projectPath: "/other", path: "src/index.ts", line: 8, column: 2 }));
  fireEvent.click(button);
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({
    path: "/other/src/index.ts", line: 8, column: 2,
  }));
  expect(api.fsResolvePath).toHaveBeenCalledTimes(1);
  expect(api.fsResolvePath).toHaveBeenCalledWith("src/index.ts", "/other");
});

it.each(["hit", "miss"])("does not apply a late %s to the new project or a later revisit", async (result) => {
  let finish!: (hit: ReturnType<typeof file>) => void;
  const pending = new Promise<ReturnType<typeof file>>((resolve) => { finish = resolve; });
  vi.mocked(api.fsResolvePath)
    .mockReturnValueOnce(pending)
    .mockResolvedValueOnce(file("/other/src/main.ts"))
    .mockResolvedValueOnce(file("/repo/current/main.ts"));
  const { rerender, getByRole, findByRole } = render(card());
  rerender(card({ projectPath: "/other" }));
  fireEvent.click(await findByRole("button"));
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({ path: "/other/src/main.ts" }));
  rerender(card());
  await findByRole("button");
  await act(async () => {
    finish(file(result === "hit" ? "/repo/stale/main.ts" : ""));
    await pending;
  });
  fireEvent.click(getByRole("button"));
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({ path: "/repo/current/main.ts" }));
  expect(getCachedFileResolve(path, "/repo")).toBe("/repo/current/main.ts");
  expect(api.fsResolvePath).toHaveBeenCalledTimes(3);
});

it("separates remote hosts, local targets and missing roots without extra probes", async () => {
  setCachedFileResolve(path, "/repo", "/local/src/main.ts");
  vi.mocked(api.sshListDir).mockImplementation(async (alias, target) => ({
    ok: alias === "first" && target === "/repo/src",
    alias, path: target ?? "", entries: [{ name: "main.ts", isDir: false }],
  }));
  const { rerender, getByRole, findByRole, queryByRole } = render(card({ sshAlias: "first" }));
  fireEvent.click(await findByRole("button"));
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({ path: "/repo/src/main.ts" }));
  expect(getCachedFileResolve(path, "/repo", "first")).toBe("/repo/src/main.ts");
  await act(async () => rerender(card({ sshAlias: "second" })));
  expect(queryByRole("button")).toBeNull();
  expect(getCachedFileResolve(path, "/repo", "second")).toBeNull();
  rerender(card({ sshAlias: " first " }));
  expect(getByRole("button")).toBeTruthy();
  rerender(card({ sshAlias: "first", projectPath: null }));
  expect(queryByRole("button")).toBeNull();
  rerender(card());
  fireEvent.click(getByRole("button"));
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({ path: "/local/src/main.ts" }));
  expect(api.sshListDir).toHaveBeenCalledTimes(4);
  expect(api.fsResolvePath).not.toHaveBeenCalled();
  expect(api.pathsClassify).not.toHaveBeenCalled();
});

it("checks an absolute hint on the new SSH host and stops a stale lookup before its parent probe", async () => {
  const absolutePath = "/repo/src/main.ts";
  let finish!: (value: Awaited<ReturnType<typeof api.sshListDir>>) => void;
  vi.mocked(api.sshListDir).mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  const { rerender, getByRole, queryByRole } = render(card({ absolutePath }));
  expect(getByRole("button")).toBeTruthy();
  rerender(card({ absolutePath, sshAlias: "remote" }));
  expect(queryByRole("button")).toBeNull();
  expect(api.sshListDir).toHaveBeenCalledWith("remote", absolutePath);
  rerender(card({ absolutePath }));
  await act(async () => {
    finish({ alias: "remote", path: absolutePath, ok: false, entries: [] });
  });
  expect(api.sshListDir).toHaveBeenCalledTimes(1);
  expect(getCachedFileResolve(absolutePath, "/repo", "remote")).toBeUndefined();
  fireEvent.click(getByRole("button"));
  expect(open).toHaveBeenCalledWith(expect.objectContaining({ path: absolutePath }));
});

it("replaces an absolute hint and URL without retaining the previous local file", () => {
  const { rerender, getByRole } = render(card({ absolutePath: "/tmp/a/main.ts" }));
  rerender(card({ absolutePath: "/tmp/b/main.ts" }));
  fireEvent.click(getByRole("button"));
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({ path: "/tmp/b/main.ts" }));
  rerender(card({ path: "https://example.com/file", kind: "url" }));
  fireEvent.click(getByRole("button"));
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({
    type: "url", url: "https://example.com/file",
  }));
  expect(api.fsResolvePath).not.toHaveBeenCalled();
  expect(api.pathsClassify).not.toHaveBeenCalled();
});
