import { describe, expect, it } from "vitest";
import {
  buildUnifiedDiff,
  changeListKey,
  countLineDelta,
  completedSessionChanges,
  isEditToolKind,
  EMPTY_SESSION_FILE_CHANGES,
  mergeSessionChange,
  nextChangeListKey,
  normalizePath,
  parseChangeListKey,
  pathBaseName,
  pathRelativeToProject,
  resolveSessionChangePath,
  sessionChangesFromMessages,
  sessionFileLineDelta,
  summarizeSessionChanges,
  type SessionFileChange,
} from "./sessionChanges";
import {
  isFailedToolStepMessage,
  syncTurnToolsIntoAssistant,
  weaveToolsIntoAssistantSegments,
  type ChatMessage,
} from "./session";

describe("normalizePath", () => {
  it("unifies separators and strips trailing slash", () => {
    expect(normalizePath("a\\b\\c\\")).toBe("a/b/c");
    expect(normalizePath("/tmp/foo/")).toBe("/tmp/foo");
    expect(normalizePath("/")).toBe("/");
  });

  it("collapses duplicate slashes", () => {
    expect(normalizePath("/tmp//foo///bar")).toBe("/tmp/foo/bar");
    expect(normalizePath("///tmp/foo")).toBe("/tmp/foo");
  });

  it("keeps a Windows network path pointed at that share", () => {
    expect(normalizePath("\\\\server\\share\\a.ts")).toBe("//server/share/a.ts");
    expect(normalizePath("//server/share//a")).toBe("//server/share/a");
    expect(normalizePath("\\\\?\\C:\\Users\\a\\a.ts")).toBe(
      "//?/C:/Users/a/a.ts",
    );
    expect(normalizePath("\\\\server\\share\\a.ts\\")).toBe(
      "//server/share/a.ts",
    );
    expect(pathBaseName("\\\\server\\share\\a.ts")).toBe("a.ts");
    expect(
      resolveSessionChangePath({ path: "\\\\server\\share\\a.ts" }),
    ).toBe("//server/share/a.ts");
  });

  it("trims whitespace", () => {
    expect(normalizePath("  /x/y  ")).toBe("/x/y");
  });
});

describe("pathBaseName / relative", () => {
  it("basename", () => {
    expect(pathBaseName("/a/b/c.ts")).toBe("c.ts");
    expect(pathBaseName("c.ts")).toBe("c.ts");
  });

  it("relative under project", () => {
    expect(
      pathRelativeToProject("/Users/me/proj/src/a.ts", "/Users/me/proj"),
    ).toBe("src/a.ts");
    expect(pathRelativeToProject("/other/x", "/Users/me/proj")).toBe(
      "/other/x",
    );
  });
});

describe("isEditToolKind", () => {
  it("recognizes write / replace / edit family", () => {
    expect(isEditToolKind("write")).toBe(true);
    expect(isEditToolKind("search_replace")).toBe(true);
    expect(isEditToolKind("str_replace")).toBe(true);
    expect(isEditToolKind("apply_patch")).toBe(true);
    expect(isEditToolKind("create_file")).toBe(true);
    expect(isEditToolKind("delete_file")).toBe(true);
    expect(isEditToolKind("Write")).toBe(true);
  });

  it("rejects read / search / shell", () => {
    expect(isEditToolKind("read")).toBe(false);
    expect(isEditToolKind("bash")).toBe(false);
    expect(isEditToolKind("grep")).toBe(false);
    expect(isEditToolKind("")).toBe(false);
  });

  it.each(["write_file", "WriteFile", "str_replace", "multi-edit", "EditNotebook",
    "apply_file_patch", "ssh_write_file", "server__write", "mcp__fs__edit_file"])(
    "keeps file tool alias %s", (kind) => expect(isEditToolKind(kind)).toBe(true),
  );

  it.each(["dispatch_agent", "preview_patch", "open_in_editor", "clipboard_write_image",
    "get_pull_request_patch", "read_write", "file_write_preview", "mcp__edit__read_file"])(
    "does not convert a successful %s into an edit", (kind) => {
      expect(mergeSessionChange([], { kind, path: "A.txt", status: "completed" })).toEqual([]);
    },
  );
});

describe("resolveSessionChangePath", () => {
  it.each(["新建 文件.md", "Copy of example.ts", "Dockerfile", "src/无后缀", ".env.local", "dir/a+b [1].ts", "原稿.备份"])(
    "preserves a journal-only edit target %s", input => {
      expect(resolveSessionChangePath({ input })).toBe(input);
      expect(sessionChangesFromMessages([{
        id: "tool-chat", role: "tool", marker: "tool_step",
        content: "tool_step|completed|write|Write\ninput:" + input,
      }]).map(row => row.path)).toEqual([input]);
    },
  );
  it("retains an explicit path even when it looks like a command or a description", () => {
    expect(resolveSessionChangePath({ path: "说明 旧稿", input: "file1" })).toBe("说明 旧稿");
    expect(resolveSessionChangePath({ path: "ls -a", input: "file2" })).toBe("ls -a");
  });
  it.each(["*** Begin Patch", "echo x > file.txt", '{"path":"x.ts"}', "text\nfile.md", "{}", "[ ]",
    "ls -la && echo hi", "https://example.com/x.ts", "make a correction"])(
    "does not promote prose or commands to a write target (%s)", input => {
      expect(resolveSessionChangePath({ input })).toBe("");
    },
  );

  it("prefers explicit path", () => {
    expect(
      resolveSessionChangePath({ path: "/a/b.ts", input: "/other.ts" }),
    ).toBe("/a/b.ts");
  });

  it("promotes relative and absolute file paths from input (#998)", () => {
    expect(
      resolveSessionChangePath({
        path: "",
        input: ".grok-app-998-mvp-b.txt",
      }),
    ).toBe(".grok-app-998-mvp-b.txt");
    expect(
      resolveSessionChangePath({
        path: null,
        input: "/Users/me/proj/src/a.ts",
      }),
    ).toBe("/Users/me/proj/src/a.ts");
  });

  it("rejects shell-like input", () => {
    expect(
      resolveSessionChangePath({ path: "", input: "ls -la && echo hi" }),
    ).toBe("");
  });
});

describe("EMPTY_SESSION_FILE_CHANGES", () => {
  it("is a stable empty list for memo identity", () => {
    expect(EMPTY_SESSION_FILE_CHANGES).toEqual([]);
    expect(EMPTY_SESSION_FILE_CHANGES).toBe(EMPTY_SESSION_FILE_CHANGES);
    expect(EMPTY_SESSION_FILE_CHANGES ?? []).toBe(EMPTY_SESSION_FILE_CHANGES);
  });
});

describe("mergeSessionChange", () => {
  it("never uses another tool call's old input for an overwrite with no before-image", () => {
    const path = "A.txt", kind = "write", status = "completed";
    const first = mergeSessionChange([], { toolCallId: "1", kind, status, path, before: "v1", after: "v2" });
    const second = mergeSessionChange(first, { toolCallId: "2", kind, status, path, after: "v3" });
    expect(second[0]?.before).toBeUndefined();
    expect(sessionFileLineDelta(second[0]!)).toBeNull();
  });
  it("keeps the newer patch when an earlier write in the same turn is repaired", () => {
    const turn = "ad725f6a-a3fc-49dd-9b57-aea20212d4eb";
    const ids = ["first", "second"].map((name) => name + "::turn:" + turn);
    const messages: ChatMessage[] = [{ role: "user", id: turn, content: "edit twice" }];
    for (const toolCallId of ids) messages.push({
      id: "tool-" + toolCallId, toolCallId, role: "tool", content: "edit",
    });
    const write = { status: "completed", kind: "write", path: "a.txt" };
    const latest = mergeSessionChange([], { ...write, toolCallId: ids[1], after: "new" });
    const pending = mergeSessionChange(latest, {
      ...write, status: "pending", toolCallId: ids[0], after: "old",
    });
    const repaired = mergeSessionChange(pending, { ...write, toolCallId: ids[0] }, messages);
    expect(repaired).toEqual(latest);
    expect(mergeSessionChange(repaired, { ...write, toolCallId: ids[0] }, messages)).toBe(repaired);
  });

  it("keeps proposed text private until the sparse ACP completion tick", () => {
    const pending = mergeSessionChange([], {
      toolCallId: "w1", kind: "write", path: "C:\\repo\\test.txt",
      status: "in_progress", before: "A", after: "B",
    });
    expect(completedSessionChanges(pending)).toEqual([]);
    const done = mergeSessionChange(pending, { toolCallId: "w1", status: "completed" });
    expect(completedSessionChanges(done)).toMatchObject([
      { path: "C:/repo/test.txt", before: "A", after: "B", status: "completed" },
    ]);
  });

  it("recovers a generic terminal event only for a known write and preserves empty text", () => {
    const event = {
      toolCallId: "w1", kind: "tool", path: "test.txt",
      status: "completed", before: "actual", after: "",
    };
    expect(mergeSessionChange([], event)).toEqual([]);
    const pending = mergeSessionChange([], {
      toolCallId: "w1", kind: "write", path: "test.txt",
      status: "pending", before: "old", after: "proposed",
    });
    expect(completedSessionChanges(mergeSessionChange(pending, event))).toMatchObject([
      { path: "test.txt", toolKind: "write", before: "actual", after: "" },
    ]);
  });

  it.each(["w1", "w2"])("keeps %s when concurrent edits to one path finish out of order", (first) => {
    const second = first === "w1" ? "w2" : "w1";
    let list: SessionFileChange[] = [];
    for (const id of ["w1", "w2"]) {
      list = mergeSessionChange(list, {
        toolCallId: id, kind: "write", path: "test.txt", status: "pending", after: id,
      });
    }
    expect(completedSessionChanges(list)).toEqual([]);
    list = mergeSessionChange(list, { toolCallId: first, status: "completed" });
    const visible = completedSessionChanges(list);
    expect(visible).toMatchObject([{ path: "test.txt", after: first }]);
    expect(visible[0]).not.toHaveProperty("pendingEdits");
    expect(mergeSessionChange(list, { toolCallId: second, status: "denied" })).toEqual(visible);
    expect(mergeSessionChange(list, { toolCallId: second, status: "completed" }))
      .toMatchObject([{ path: "test.txt", after: second }]);
  });

  it("never assigns a reused call ID's new path to the earlier file", () => {
    const event = { kind: "edit", toolCallId: "same", status: "completed" };
    let list = mergeSessionChange([], { ...event, path: "a.txt", after: "a" });
    list = mergeSessionChange(list, { ...event, path: "b.txt", after: "b" });
    expect(list).toMatchObject([{ path: "b.txt", after: "b" }, { path: "a.txt", after: "a" }]);
  });

  it.each(["failed", "denied", "cancelled", "rejected", "error"])(
    "does not turn a %s retry into a Review patch",
    (status) => {
      const done = mergeSessionChange([], {
        toolCallId: "w1", kind: "write", path: "test.txt",
        status: "completed", before: "A", after: "B",
      });
      const pending = mergeSessionChange(done, {
        toolCallId: "w2", kind: "write", path: "test.txt",
        status: "pending", before: "B", after: "C",
      });
      expect(completedSessionChanges(pending)).toEqual(done);
      const failed = mergeSessionChange(pending, { toolCallId: "w2", status });
      expect(failed).toEqual(done);
      expect(mergeSessionChange([], {
        toolCallId: "w2", kind: "write", path: "test.txt", status, after: "C",
      })).toEqual([]);
    },
  );

  it("ignores non-edit tools and empty paths", () => {
    expect(
      mergeSessionChange([], {
        kind: "read",
        path: "/a.ts",
        status: "completed",
      }),
    ).toEqual([]);
    expect(
      mergeSessionChange([], {
        kind: "write",
        path: "",
        status: "completed",
      }),
    ).toEqual([]);
  });

  it("accepts write path from input when path is empty", () => {
    const list = mergeSessionChange([], {
      kind: "write",
      path: "",
      input: ".grok-app-998-mvp-b.txt",
      status: "completed",
      after: "hello",
    });
    expect(list).toHaveLength(1);
    expect(list[0]?.path).toBe(".grok-app-998-mvp-b.txt");
    expect(list[0]?.after).toBe("hello");
  });

  it("upserts by normalized path and moves to front", () => {
    let list: SessionFileChange[] = [];
    list = mergeSessionChange(list, {
      toolCallId: "t1",
      kind: "write",
      path: "/proj/a.ts",
      status: "in_progress",
      updatedAt: "2026-01-01T00:00:00.000Z",
    });
    list = mergeSessionChange(list, {
      toolCallId: "t2",
      kind: "search_replace",
      path: "/proj\\b.ts",
      status: "completed",
      after: "hello",
      updatedAt: "2026-01-01T00:01:00.000Z",
    });
    expect(list).toHaveLength(2);
    expect(list[0]?.path).toBe("/proj/b.ts");
    expect(list[0]?.after).toBe("hello");

    // Update a.ts again — should move to front, preserve identity of b
    list = mergeSessionChange(list, {
      toolCallId: "t3",
      kind: "write",
      path: "/proj/a.ts",
      status: "completed",
      after: "new a",
      updatedAt: "2026-01-01T00:02:00.000Z",
    });
    expect(list).toHaveLength(2);
    expect(list[0]?.path).toBe("/proj/a.ts");
    expect(list[0]?.after).toBe("new a");
    expect(list[0]?.status).toBe("completed");
    expect(list[1]?.path).toBe("/proj/b.ts");
  });

  it("keeps earlier before when later event only has after", () => {
    let list = mergeSessionChange([], {
      kind: "str_replace",
      path: "/f.ts",
      status: "completed",
      before: "old",
      after: "mid",
    });
    list = mergeSessionChange(list, {
      kind: "write",
      path: "/f.ts",
      status: "completed",
      after: "new",
    });
    expect(list[0]?.before).toBe("old");
    expect(list[0]?.after).toBe("new");
  });
});

describe("sessionChangesFromMessages", () => {
  it("does not promote assistant prose, empty status, opaque ids or failures to file edits", () => {
    const messages: ChatMessage[] = [
      { id: "u", role: "user", content: "Edit A.txt" },
      { id: "a", role: "assistant", content: "I changed A.txt" },
      { id: "a2", role: "assistant", marker: "tool_step", content: "tool_step|completed|write|Write\ninput:A.txt" },
      { id: "tool-no-result", role: "tool", content: "tool_step||write|Write\ninput:A.txt" },
      { id: "tool-no-status", role: "tool", content: "Edited", toolKind: "write", toolPath: "B.txt" },
      { id: "tool-write-id", role: "tool", content: "tool_step|completed||Called\ninput:C.txt" },
      { id: "tool-err", role: "tool", content: "tool_step|denied|write|Write\ninput:D.txt", toolStatus: "completed" },
    ];
    expect(sessionChangesFromMessages(messages)).toEqual([]);
    expect(sessionChangesFromMessages(weaveToolsIntoAssistantSegments(messages))).toEqual([]);
  });
  it.each(["denied", "rejected", "failed", "cancelled", "in_progress", "completed"])(
    "keeps raw %s writes consistent before and after timeline projection",
    (status) => {
      const row: ChatMessage = {
        id: "tool-w",
        role: "tool",
        content: `tool_step|${status}|write|Write\ninput:C:\\repo\\新建 文件.md`,
      };
      const messages: ChatMessage[] = [
        { id: "u", role: "user", content: "edit" },
        row,
        { id: "a", role: "assistant", content: "done" },
      ];
      const expected = status === "completed" ? ["C:/repo/新建 文件.md"] : [];
      for (const result of [
        weaveToolsIntoAssistantSegments(messages),
        syncTurnToolsIntoAssistant(messages, 2),
      ]) {
        expect(result[2]?.segments).toContainEqual(expect.objectContaining({
          kind: "tool", status, toolKind: "write",
        }));
        expect(sessionChangesFromMessages(result).map((c) => c.path)).toEqual(expected);
      }
      expect(isFailedToolStepMessage(row)).toBe(["denied", "rejected", "failed"].includes(status));
    },
  );

  it("replays completed paths from input but ignores failed attempts", () => {
    expect(sessionChangesFromMessages([
      { id: "tool-1", role: "tool", content: "tool_step|denied|write|Write\ninput:denied.ts" },
      { id: "tool-2", role: "tool", content: "tool_step|completed|write|Write\ninput:accepted.ts" },
      { id: "tool-3", role: "tool", content: "tool_step|completed|edit|Edit\ninput:invalid.ts", isError: true },
    ]).map((c) => c.path)).toEqual(["accepted.ts"]);
  });

  it("builds from tool_step rows with paths", () => {
    const messages: ChatMessage[] = [
      {
        id: "tool-1",
        role: "tool",
        content: "tool_step|completed|write|Write foo\ndetail\n/tmp/foo.ts",
        marker: "tool_step",
        toolKind: "write",
        toolPath: "/tmp/foo.ts",
        toolStatus: "completed",
        createdAt: "2026-01-01T00:00:00.000Z",
      },
      {
        id: "tool-2",
        role: "tool",
        content: "tool_step|completed|read|Read bar\n/tmp/bar.ts",
        marker: "tool_step",
        toolKind: "read",
        toolPath: "/tmp/bar.ts",
        toolStatus: "completed",
      },
    ];
    const changes = sessionChangesFromMessages(messages);
    expect(changes).toHaveLength(1);
    expect(changes[0]?.path).toBe("/tmp/foo.ts");
    expect(changes[0]?.toolKind).toBe("write");
  });

  it("builds from assistant-woven edit tool segments (#998)", () => {
    const messages: ChatMessage[] = [
      {
        id: "a1",
        role: "assistant",
        content: "done",
        segments: [
          {
            kind: "tool",
            toolCallId: "t1",
            title: "Write",
            toolKind: "write",
            status: "completed",
            path: ".grok-app-998-mvp-b.txt",
          },
          {
            kind: "tool",
            toolCallId: "t2",
            title: "Read",
            toolKind: "read",
            status: "completed",
            path: "README.md",
          },
        ],
      },
    ];
    const changes = sessionChangesFromMessages(messages);
    expect(changes).toHaveLength(1);
    expect(changes[0]?.path).toBe(".grok-app-998-mvp-b.txt");
  });
});

describe("buildUnifiedDiff", () => {
  it("produces unified headers and +/- lines", () => {
    const d = buildUnifiedDiff(
      "a.ts",
      "line1\nline2\nline3\n",
      "line1\nline2-changed\nline3\n",
    );
    expect(d).toContain("--- a/a.ts");
    expect(d).toContain("+++ b/a.ts");
    expect(d).toContain("-line2");
    expect(d).toContain("+line2-changed");
  });
});

describe("countLineDelta", () => {
  it("counts replacements as remove + add", () => {
    expect(countLineDelta("a\nb\nc\n", "a\nB\nc\n")).toEqual({
      added: 1,
      removed: 1,
    });
  });

  it("counts pure additions and deletions", () => {
    expect(countLineDelta("a\n", "a\nb\nc\n")).toEqual({
      added: 2,
      removed: 0,
    });
    expect(countLineDelta("a\nb\nc\n", "a\n")).toEqual({
      added: 0,
      removed: 2,
    });
  });

  it("returns zeros when identical", () => {
    expect(countLineDelta("same\n", "same\n")).toEqual({
      added: 0,
      removed: 0,
    });
  });
});

describe("summarizeSessionChanges", () => {
  const base = (
    partial: Partial<SessionFileChange> & Pick<SessionFileChange, "path">,
  ): SessionFileChange => ({
    name: partial.path.split("/").pop() || partial.path,
    toolKind: "write",
    status: "completed",
    updatedAt: "2026-01-01T00:00:00.000Z",
    ...partial,
  });

  it("returns null for empty list (hide chip)", () => {
    expect(summarizeSessionChanges([])).toBeNull();
  });

  it("files mode when no before/after content", () => {
    const s = summarizeSessionChanges([
      base({ path: "/a.ts" }),
      base({ path: "/b.ts" }),
    ]);
    expect(s).toEqual({
      fileCount: 2,
      addedLines: null,
      removedLines: null,
      mode: "files",
    });
  });

  it("diff mode when at least one file has before+after", () => {
    const s = summarizeSessionChanges([
      base({ path: "/a.ts", before: "x\n", after: "x\ny\n" }),
      base({ path: "/b.ts" }), // no snippets — still counted as a file
      base({
        path: "/c.ts",
        before: "old\nline\n",
        after: "new\nline\n",
      }),
    ]);
    expect(s).not.toBeNull();
    expect(s!.fileCount).toBe(3);
    expect(s!.mode).toBe("diff");
    // a: +1; c: −1 +1
    expect(s!.addedLines).toBe(2);
    expect(s!.removedLines).toBe(1);
  });

  it("diff mode with zero line delta still prefers +0 −0", () => {
    const s = summarizeSessionChanges([
      base({ path: "/same.ts", before: "x\n", after: "x\n" }),
    ]);
    expect(s).toEqual({
      fileCount: 1,
      addedLines: 0,
      removedLines: 0,
      mode: "diff",
    });
  });
});

describe("sessionFileLineDelta", () => {
  it("returns null when before or after is missing", () => {
    expect(sessionFileLineDelta({})).toBeNull();
    expect(sessionFileLineDelta({ before: "a\n" })).toBeNull();
    expect(sessionFileLineDelta({ after: "b\n" })).toBeNull();
  });

  it("counts per-file line delta", () => {
    expect(
      sessionFileLineDelta({ before: "a\nb\n", after: "a\nc\nd\n" }),
    ).toEqual({ added: 2, removed: 1 });
  });
});

describe("changeListKey / nextChangeListKey", () => {
  const KEYS = [
    changeListKey("session", "/a.ts"),
    changeListKey("session", "/b.ts"),
    changeListKey("workspace", "src/c.ts"),
  ] as const;

  it("builds and parses stable keys", () => {
    expect(changeListKey("session", "/proj\\x.ts")).toBe("session:/proj/x.ts");
    expect(parseChangeListKey("session:/proj/x.ts")).toEqual({
      source: "session",
      path: "/proj/x.ts",
    });
    expect(parseChangeListKey("workspace:src/c.ts")).toEqual({
      source: "workspace",
      path: "src/c.ts",
    });
    expect(parseChangeListKey("bogus")).toBeNull();
  });

  it("navigates j/k style with clamp at ends", () => {
    expect(nextChangeListKey(KEYS, KEYS[0], "next")).toBe(KEYS[1]);
    expect(nextChangeListKey(KEYS, KEYS[2], "next")).toBe(KEYS[2]);
    expect(nextChangeListKey(KEYS, KEYS[1], "prev")).toBe(KEYS[0]);
    expect(nextChangeListKey(KEYS, KEYS[0], "prev")).toBe(KEYS[0]);
    expect(nextChangeListKey(KEYS, null, "next")).toBe(KEYS[0]);
    expect(nextChangeListKey(KEYS, null, "prev")).toBe(KEYS[2]);
    expect(nextChangeListKey([], "x", "next")).toBeNull();
  });
});
