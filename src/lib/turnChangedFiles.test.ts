import { describe, expect, it } from "vitest";
import type { SessionFileChange } from "./sessionChanges";
import type { TimelineUnit } from "./timelinePhases";
import {
  buildTurnChangedFileCards,
  collectTurnModifiedPaths,
  changesForTurn,
  editOutsideProject,
  splitTurnChangedFiles,
  turnChangedFileItems,
  TURN_CHANGED_FILES_VISIBLE_MAX,
} from "./turnChangedFiles";

it.each([
  ["C:/Project", "C:\\Other\\test.txt", true],
  ["C:/Project", "c:\\project\\test.txt", false],
  ["C:/Project", "C:/Project-B/test.txt", true],
  ["C:/Project", "C:/Project/../Other/test.txt", true],
  ["C:/Project", "\\\\?\\C:\\Project\\test.txt", false],
  ["\\\\SERVER\\share", "//server/SHARE/文件.txt", false],
  ["\\\\SERVER\\share", "//server/other/文件.txt", true],
  ["/repo", "/Repo/other.ts", true],
  ["/repo", "../other.ts", true],
  ["/repo", "src/../README", false],
  ["/repo", "~/foo.ts", false],
  ["", "/project/file", false],
] as const)("marks external edit targets relative to %s (%s)", (root, path, external) => {
  expect(editOutsideProject(path, root)).toBe(external);
});

function toolUnit(
  id: string,
  toolKind: string,
  path?: string,
): TimelineUnit {
  return {
    kind: "tool",
    si: 0,
    tool: {
      kind: "tool",
      toolCallId: id,
      title: toolKind,
      toolKind,
      status: "completed",
      path,
    },
  };
}

describe("collectTurnModifiedPaths", () => {
  it("excludes non-successes and resolves completed target input (#1401)", () => {
    const units = ["failed", "denied", "cancelled", "rejected", "in_progress", "completed"]
      .map((status, i): TimelineUnit => ({
        kind: "tool", si: i,
        tool: {
          kind: "tool", toolCallId: String(i), toolKind: "write",
          status, input: status + ".txt", title: "Write",
        },
      }));
    expect(collectTurnModifiedPaths(units)).toEqual(["completed.txt"]);
  });

  it("collects unique edit paths in encounter order", () => {
    const units: TimelineUnit[] = [
      toolUnit("r1", "read_file", "/p/a.ts"),
      toolUnit("e1", "search_replace", "/p/a.ts"),
      toolUnit("e2", "write", "/p/b.ts"),
      toolUnit("e3", "search_replace", "/p/a.ts"),
      toolUnit("b1", "bash", "/tmp/out.log"),
    ];
    expect(collectTurnModifiedPaths(units)).toEqual([
      "/p/a.ts",
      "/p/b.ts",
    ]);
  });

  it("reads paths from phase tools", () => {
    const units: TimelineUnit[] = [
      {
        kind: "phase",
        id: "p0",
        items: [],
        thoughts: [],
        tools: [
          {
            kind: "tool",
            toolCallId: "e1",
            title: "Edit",
            toolKind: "str_replace",
            status: "completed",
            path: "/proj/src/App.tsx",
          },
        ],
        startSi: 0,
        endSi: 0,
        live: false,
        errorCount: 0,
        runningCount: 0,
      },
    ];
    expect(collectTurnModifiedPaths(units)).toEqual(["/proj/src/App.tsx"]);
  });

  it("returns empty when no edit tools have paths", () => {
    expect(
      collectTurnModifiedPaths([
        toolUnit("r1", "read_file", "/p/a.ts"),
        toolUnit("e1", "search_replace"),
      ]),
    ).toEqual([]);
  });
});

describe("turnChangedFileItems", () => {
  it("maps paths to basenames", () => {
    expect(turnChangedFileItems(["/a/b/c.ts", "plain.md"])).toEqual([
      { path: "/a/b/c.ts", name: "c.ts" },
      { path: "plain.md", name: "plain.md" },
    ]);
  });
});

describe("splitTurnChangedFiles", () => {
  it("keeps all items when under the visible max", () => {
    const items = turnChangedFileItems(["/a.ts", "/b.ts"]);
    expect(splitTurnChangedFiles(items)).toEqual({
      visible: items,
      hiddenCount: 0,
    });
  });

  it("hides overflow past the visible max", () => {
    const paths = Array.from(
      { length: TURN_CHANGED_FILES_VISIBLE_MAX + 3 },
      (_, i) => `/f${i}.ts`,
    );
    const items = turnChangedFileItems(paths);
    const split = splitTurnChangedFiles(items);
    expect(split.visible).toHaveLength(TURN_CHANGED_FILES_VISIBLE_MAX);
    expect(split.hiddenCount).toBe(3);
  });
});

function change(
  partial: Partial<SessionFileChange> & Pick<SessionFileChange, "path">,
): SessionFileChange {
  const path = partial.path;
  return {
    name: partial.name ?? path.split("/").pop() ?? path,
    toolKind: partial.toolKind ?? "search_replace",
    status: partial.status ?? "completed",
    updatedAt: partial.updatedAt ?? "2026-01-01T00:00:00.000Z",
    ...partial,
    path,
  };
}

describe("buildTurnChangedFileCards", () => {
  it("links to the file without borrowing a newer turn’s replacement patch", () => {
    const path = "/proj/main.ts";
    const tools = [{ kind: "tool" as const, toolKind: "write", title: "write", path,
      toolCallId: "call::turn:1", status: "completed" }];
    const edits = [change({ path, before: "old", after: "new", toolCallId: "call::turn:2" })];
    expect(buildTurnChangedFileCards([path], changesForTurn(tools, edits))[0]).toMatchObject({
      path, patch: null, hasSnippet: false,
    });
    tools[0]!.toolCallId = "call::turn:2";
    expect(buildTurnChangedFileCards([path], changesForTurn(tools, edits))[0]?.patch).toContain("+new");
  });

  it("prefers exact case over a folded match and rejects ambiguous aliases", () => {
    const edits = [change({ path: "/proj/A.ts", before: "", after: "upper" }),
      change({ path: "/proj/a.ts", before: "", after: "lower" })];
    const cards = buildTurnChangedFileCards(["./a.ts", "./A.TS"], edits, "/proj");
    expect(cards[0]?.patch).toContain("+lower");
    expect(cards[1]?.patch).toBeNull();
  });

  it("does not borrow failed proposals or unrelated same-name patches", () => {
    const cards = buildTurnChangedFileCards(["a.ts", "src/a.ts", "src/b.ts"], [
      change({ path: "lib/a.ts", after: "one" }),
      change({ path: "test/a.ts", after: "two" }),
      change({ path: "src/b.ts", status: "denied", after: "proposal" }),
    ]);
    expect(cards.every((card) => !card.hasSnippet)).toBe(true);
  });

  it("attaches unified patch and deltas when before/after exist", () => {
    const cards = buildTurnChangedFileCards(
      ["/proj/a.ts", "/proj/b.ts"],
      [
        change({
          path: "/proj/a.ts",
          before: "one\n",
          after: "one\ntwo\n",
        }),
        change({
          path: "/proj/b.ts",
          before: "keep\ngone\n",
          after: "keep\n",
        }),
      ],
      "/proj",
    );
    expect(cards).toHaveLength(2);
    expect(cards[0]).toMatchObject({
      path: "/proj/a.ts",
      name: "a.ts",
      hasSnippet: true,
      added: 1,
      removed: 0,
    });
    expect(cards[0]!.patch).toContain("+++ b/a.ts");
    expect(cards[0]!.patch).toContain("+two");
    expect(cards[1]).toMatchObject({
      path: "/proj/b.ts",
      name: "b.ts",
      hasSnippet: true,
      added: 0,
      removed: 1,
    });
  });

  it("does not assume overwrites with an unknown previous version are additions", () => {
    const [card] = buildTurnChangedFileCards(["/proj/existing.ts"], [
      change({ path: "/proj/existing.ts", toolKind: "write", after: "same\ncontent" }),
    ]);
    expect(card).toMatchObject({ patch: null, hasSnippet: false, added: 0, removed: 0 });
  });

  it("keeps after-only snippets for explicit file creation", () => {
    const cards = buildTurnChangedFileCards(
      ["/proj/new.ts"],
      [change({ path: "/proj/new.ts", toolKind: "create_file", after: "hello\nworld\n" })],
      "/proj",
    );
    expect(cards[0]).toMatchObject({
      hasSnippet: true,
      added: 2,
      removed: 0,
    });
    expect(cards[0]!.patch).toContain("+hello");
  });

  it("returns empty snippet cards when sessionChanges miss the path", () => {
    const cards = buildTurnChangedFileCards(
      ["/proj/orphan.ts"],
      [change({ path: "/proj/other.ts", before: "a", after: "b" })],
    );
    expect(cards).toEqual([
      {
        path: "/proj/orphan.ts",
        name: "orphan.ts",
        added: 0,
        removed: 0,
        patch: null,
        hasSnippet: false,
      },
    ]);
  });

  it("preserves path order and matches by project-relative path", () => {
    const cards = buildTurnChangedFileCards(
      ["src/b.ts", "src/a.ts"],
      [
        change({
          path: "/work/src/a.ts",
          before: "x\n",
          after: "y\n",
        }),
        change({
          path: "/work/src/b.ts",
          before: "1\n",
          after: "1\n2\n",
        }),
      ],
      "/work",
    );
    expect(cards.map((c) => c.name)).toEqual(["b.ts", "a.ts"]);
    expect(cards[0]!.hasSnippet).toBe(true);
    expect(cards[1]!.hasSnippet).toBe(true);
  });
});
