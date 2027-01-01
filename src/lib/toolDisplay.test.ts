import { describe, expect, it } from "vitest";
import {
  classifyToolKind,
  humanizeToolKind,
  isBrowseToolKind,
  isContextToolKind,
  resolveToolPrimaryLabel,
  summarizeToolDisplay,
  toolDetailTail,
  toolExpandBody,
  toolExpandHasBody,
  toolFullOutput,
  toolInputDisplay,
  toolOutputBody,
} from "./toolDisplay";

const enTr = (key: string, params?: Record<string, string | number>) => {
  const table: Record<string, string> = {
    "chat.tool.bash": "Run command",
    "chat.tool.read": "Read file",
    "chat.tool.edit": "Edit file",
    "chat.tool.search": "Search",
    "chat.tool.browse": "Browse",
    "chat.tool.agent": "Subagent",
    "chat.tool.generic": "Tool",
    "chat.tool.list": "List directory",
    "chat.ranSearch": "Ran 1 search",
    "chat.browsed": `Browsed ${params?.url ?? ""}`,
  };
  return table[key] ?? key;
};

describe("toolDisplay", () => {
  it.each([
    ["read", "Read src/editor.ts", "write", "read"],
    ["read_file", "Read web_fetch.ts", "ws_search", "read"],
    ["mcp__fs__read_file", "Read shell.ts", "tool_write", "read"],
    ["write", "Edit terminal.ts", "ws_search", "edit"],
    ["apply_patch", "Patch web_fetch.ts", "run_terminal", "edit"],
    ["grep", "edit API", "command", "search"],
    ["execute", "Fetch: https://example.com", "write", "bash"],
    ["open_editor", "Open", "call_1", "fallback"],
    ["clipboard_write_image", "Copy", "call_2", "fallback"],
  ])("prefers %s over misleading %s and %s", (kind, title, id, expected) => {
    expect(classifyToolKind(kind, title, id)).toBe(expected);
    expect(isBrowseToolKind(kind, title, id)).toBe(false);
  });

  it("classifies bash / read / edit / search / browse", () => {
    expect(classifyToolKind("run_terminal_command")).toBe("bash");
    expect(classifyToolKind("read_file")).toBe("read");
    expect(classifyToolKind("search_replace")).toBe("edit");
    expect(classifyToolKind("grep")).toBe("search");
    expect(classifyToolKind("web_search")).toBe("search");
    expect(classifyToolKind("web_fetch")).toBe("browse");
    expect(classifyToolKind("open_page")).toBe("browse");
    // Host journal titles with empty kind
    expect(classifyToolKind("", "Web search:")).toBe("search");
    expect(classifyToolKind("", "X search:")).toBe("search");
    // Call-id recovery when kind+title lost (session 3971c6e8…)
    expect(
      classifyToolKind(
        "",
        "tool",
        "ws_b31d81a4-4de4-90db-b8d4-8d6165b7ea31_call-xxx-0",
      ),
    ).toBe("search");
    expect(isContextToolKind("read_file")).toBe(true);
    expect(isContextToolKind("web_fetch")).toBe(true);
    expect(isContextToolKind("search_replace")).toBe(false);
    // Host vision must not collapse into "Ran 1 search"
    expect(classifyToolKind("vision", "识别图片内容", "host-vision-abc")).toBe(
      "read",
    );
    expect(
      classifyToolKind("", "识别图片内容", "host-vision-xyz"),
    ).toBe("read");
  });

  it("summarizes path basename", () => {
    const d = summarizeToolDisplay({
      kind: "read_file",
      path: "/Users/me/proj/src/lib/session.ts",
    });
    expect(d.summary).toBe("session.ts");
    expect(d.isContext).toBe(true);
  });

  it("toolDetailTail keeps last N lines", () => {
    const detail = Array.from({ length: 12 }, (_, i) => `line${i}`).join("\n");
    const tail = toolDetailTail(detail, 3);
    expect(tail).toBe("line9\nline10\nline11");
  });

  it("resolveToolPrimaryLabel includes concrete args and never stdout", () => {
    const bash = resolveToolPrimaryLabel(
      {
        toolKind: "run_terminal_command",
        title: "run_terminal_command",
        input: "ls -la src/lib",
        detail: "total 12\nfile.ts\nmore stdout that must not appear",
      },
      enTr,
    );
    expect(bash).toContain("Run command");
    expect(bash).toContain("ls -la");
    expect(bash).not.toContain("total 12");
    expect(bash).not.toContain("stdout");

    const read = resolveToolPrimaryLabel(
      {
        toolKind: "read_file",
        title: "read_file",
        input: "/Users/me/proj/docs/SKILL.md",
      },
      enTr,
    );
    expect(read).toContain("Read file");
    expect(read).toContain("SKILL.md");

    const mcpish = resolveToolPrimaryLabel(
      {
        toolKind: "mcp_call",
        title: "tool",
        input: "query: weather Beijing",
      },
      enTr,
    );
    // Fallback bucket still surfaces the call argument.
    expect(mcpish).toMatch(/weather|query/i);
  });

  it("resolveToolPrimaryLabel recovers bash args from Execute `…` title when input missing", () => {
    const label = resolveToolPrimaryLabel(
      {
        toolKind: "execute",
        title: "Execute `curl -s http://localhost:3456/info`",
        detail: "exit: 0\n{ok:true}",
      },
      enTr,
    );
    expect(label).toContain("Run command");
    expect(label).toContain("curl -s");
    expect(label).not.toContain("exit: 0");
  });

  it("toolInputDisplay prefers non-comment lines in multi-line shell scripts", () => {
    const bucket = classifyToolKind("execute");
    const shown = toolInputDisplay(
      "# scroll more\ncurl -s http://localhost:3456/scroll\nsleep 1",
      bucket,
    );
    expect(shown).toContain("curl");
    expect(shown).not.toMatch(/^#/);
  });

  it("toolExpandBody surfaces detail tail when present", () => {
    const body = toolExpandBody(
      {
        toolCallId: "t1",
        detail: "lineA\nlineB\nlineC",
        path: undefined,
      },
      false,
    );
    expect(body.hasBody).toBe(true);
    expect(body.detailTail).toContain("lineC");
    expect(body.failHintShort).toBe("");

    const failed = toolExpandBody(
      {
        toolCallId: "t2",
        detail: "permission denied on /tmp/x",
        path: "/tmp/x",
      },
      true,
    );
    expect(failed.hasBody).toBe(true);
    expect(failed.failHintShort.length).toBeGreaterThan(0);
  });

  it("toolExpandBody shows real output and echoes the bash command", () => {
    const body = toolExpandBody(
      {
        toolCallId: "t3",
        toolKind: "run_terminal_command",
        title: "Execute `ls -la`",
        input: "ls -la",
        output: "total 0\ndrwxr-xr-x 2 user staff 64 Jan 1 00:00 .",
      },
      false,
    );
    expect(body.hasBody).toBe(true);
    expect(body.outputBody).toContain("total 0");
    expect(body.command).toBe("ls -la");
    expect(body.outputFull).toContain("total 0");
    // When output is present, the legacy detail tail is suppressed.
    expect(body.detailTail).toBe("");
  });

  it("toolExpandBody shows a bash command even without stdout", () => {
    const body = toolExpandBody(
      {
        toolCallId: "t3b",
        toolKind: "run_terminal_command",
        input: "pwd",
      },
      false,
    );
    expect(body.hasBody).toBe(true);
    expect(body.command).toBe("pwd");
    expect(body.outputBody).toBe("");
    expect(body.outputFull).toBe("");
  });

  it("toolExpandBody is expandable for read-only tools once output is captured", () => {
    // read_file used to be non-expandable (no command/query in rawInput →
    // detail empty → hasBody false). With real output it must open.
    const body = toolExpandBody(
      {
        toolCallId: "t4",
        toolKind: "read_file",
        title: "Read `README.md`",
        input: "README.md",
        output: "# Title\nsome body",
      },
      false,
    );
    expect(body.hasBody).toBe(true);
    expect(body.outputBody).toContain("# Title");
    expect(body.command).toBe(""); // not a bash tool
  });

  it("toolOutputBody strips leftover ANSI from CLI dumps", () => {
    expect(toolOutputBody("[39mBuild complete in [32m42169ms[39m")).toBe(
      "Build complete in 42169ms",
    );
  });

  it("toolOutputBody elides the middle of very long output", () => {
    const long = Array.from({ length: 1000 }, (_, i) => `line ${i}`).join("\n");
    const body = toolOutputBody(long, 100);
    expect(body).toContain("line 0");
    expect(body).toContain("line 999");
    expect(body).toMatch(/… \d+ more lines …/);
    const full = toolFullOutput(long);
    expect(full).toContain("line 500");
    expect(full).not.toMatch(/more lines/);
    expect(toolExpandBody({ output: long, toolKind: "read_file" }, false).outputFull).toBe(
      full,
    );
  });
});

describe("humanizeToolKind", () => {
  it("turns a machine tool name into readable words", () => {
    expect(humanizeToolKind("enter_plan_mode")).toBe("Enter Plan Mode");
    expect(humanizeToolKind("exit_plan_mode")).toBe("Exit Plan Mode");
    expect(humanizeToolKind("run_terminal_command")).toBe("Run Terminal Command");
  });

  it("returns undefined for empty / bare tool", () => {
    expect(humanizeToolKind("")).toBeUndefined();
    expect(humanizeToolKind("tool")).toBeUndefined();
    expect(humanizeToolKind(undefined)).toBeUndefined();
  });
});

describe("resolveToolPrimaryLabel fallback", () => {
  it("uses the humanized machine name instead of bare 工具 for unknown tools", () => {
    const label = resolveToolPrimaryLabel(
      { toolKind: "enter_plan_mode", toolCallId: "call_x" },
      enTr,
    );
    expect(label).toBe("Enter Plan Mode");
    expect(label).not.toBe("Tool");
  });

  it("falls back to the generic label only when nothing is known", () => {
    const label = resolveToolPrimaryLabel({ toolCallId: "call_x" }, enTr);
    expect(label).toBe("Tool");
  });
});

describe("toolExpandHasBody", () => {
  // The cheap predicate must agree with the full builder — collapsed rows
  // decide the expand caret from it without building body strings.
  const cases: Array<{
    name: string;
    seg: Parameters<typeof toolExpandBody>[0];
    failed: boolean;
  }> = [
    { name: "empty tool", seg: { toolKind: "read_file" }, failed: false },
    {
      name: "plain output",
      seg: { toolKind: "run_terminal_command", output: "hello\nworld" },
      failed: false,
    },
    {
      name: "bash command without output",
      seg: { toolKind: "run_terminal_command", input: "pwd" },
      failed: false,
    },
    {
      name: "whitespace-only output, no detail",
      seg: { toolKind: "read_file", output: "   \n \n" },
      failed: false,
    },
    {
      name: "whitespace output but detail fallback",
      seg: { toolKind: "read_file", output: "", detail: "src/app.ts" },
      failed: false,
    },
    {
      name: "failed with path hint",
      seg: { toolKind: "edit_file", path: "src/x.ts" },
      failed: true,
    },
    {
      name: "failed with nothing at all",
      seg: { toolKind: "edit_file" },
      failed: true,
    },
    {
      name: "host side-channel detail",
      seg: {
        toolCallId: "host-vision-1",
        toolKind: "",
        detail: "line1\nline2",
      },
      failed: false,
    },
    {
      name: "long output (head sample path)",
      seg: {
        toolKind: "run_terminal_command",
        output: `${" ".repeat(3000)}\ntail content`,
      },
      failed: false,
    },
  ];
  for (const c of cases) {
    it(`matches toolExpandBody().hasBody: ${c.name}`, () => {
      expect(toolExpandHasBody(c.seg, c.failed)).toBe(
        toolExpandBody(c.seg, c.failed).hasBody,
      );
    });
  }
});
