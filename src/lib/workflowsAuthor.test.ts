import { describe, expect, it, vi } from "vitest";
import {
  WORKFLOW_RUN_HISTORY_MAX,
  clearWorkflowRunHistory,
  defaultWorkflowTemplate,
  filterWorkflowRunHistory,
  loadWorkflowRunHistory,
  parseWorkflowRunHistory,
  parseWorkflowRunHistoryRecord,
  planCreateWorkflow,
  pushWorkflowRunHistory,
  recordWorkflowRunHistory,
  redactWorkflowRunHistoryLog,
  resolveCreateWorkflowSkillPath,
  resolveWorkflowsAuthorEmptyState,
  sanitizeWorkflowName,
  workflowRunResultToHistoryOutcome,
  type WorkflowRunHistoryRecord,
  type WorkflowRunHistoryStorage,
} from "./workflowsAuthor";

function memStorage(seed?: string): WorkflowRunHistoryStorage {
  let val: string | null = seed ?? null;
  return {
    getItem: () => val,
    setItem: (_k, v) => {
      val = v;
    },
  };
}

describe("sanitizeWorkflowName", () => {
  it("canonicalizes JavaScript names, including pasted extensions", () => {
    expect(sanitizeWorkflowName("review-changes")).toBe("review-changes");
    expect(sanitizeWorkflowName("Foo_Bar1")).toBe("foo-bar1");
    expect(sanitizeWorkflowName(" --My..Task.js")).toBeNull();
    expect(sanitizeWorkflowName(" --My. _--Task___99.JS ")).toBe("my-task-99");
    expect(sanitizeWorkflowName("  my workflow  ")).toBe("my-workflow");
    expect(sanitizeWorkflowName("find.flaky.rhai")).toBe("find-flaky");
    expect(sanitizeWorkflowName("a".repeat(64) + ".js")).toBe("a".repeat(64));
    expect(sanitizeWorkflowName("a".repeat(65))).toBeNull();
  });

  it("keeps legacy case, underscores and longer Rhai stems", () => {
    expect(sanitizeWorkflowName("Foo_Bar1", false)).toBe("Foo_Bar1");
    expect(sanitizeWorkflowName("find.flaky.rhai", false)).toBe("find-flaky");
    expect(sanitizeWorkflowName("A".repeat(96), false)).toBe("A".repeat(96));
    expect(sanitizeWorkflowName("A".repeat(97), false)).toBeNull();
    expect(sanitizeWorkflowName("../evil", false)).toBeNull();
    expect(sanitizeWorkflowName("README", false)).toBeNull();
  });

  it.each([
    "review/changes", "review\\changes", "C:review", "abc!", "aK", "审查",
    "README.js", "Deep Research", "workflow", "workflows", "create_workflow",
    "migrate-workflow", "list", "runs", "stop", "resume", "CON", "PRN",
    "aux.js", "nul", "com1", "LPT9.rhai",
  ])("rejects an unsafe or reserved JS name %s", (name) => {
    expect(sanitizeWorkflowName(name)).toBeNull();
  });

  it("rejects empty, path junk, reserved", () => {
    expect(sanitizeWorkflowName("")).toBeNull();
    expect(sanitizeWorkflowName("...")).toBeNull();
    expect(sanitizeWorkflowName("../evil")).toBeNull();
    expect(sanitizeWorkflowName("README")).toBeNull();
    expect(sanitizeWorkflowName(null)).toBeNull();
  });
});

describe("defaultWorkflowTemplate", () => {
  it("emits a loadable JS module with metadata, one read-only agent and failure reporting", async () => {
    const body = defaultWorkflowTemplate("Review_Changes.js");
    expect(body).toMatch(/^\/\*\*\n \* ---\n \* name: review-changes\n \* description: .+\n \* phase: Inspect -- .+\n \* ---\n \*\//);
    const agent = vi.fn().mockReturnValueOnce({
      wait: async () => ({ status: "completed", text: "index.ts" }),
    }).mockReturnValueOnce({
      wait: async () => ({ status: "failed", text: "no files" }),
    });
    vi.stubGlobal("host", { agent });
    try {
      const url = `data:text/javascript,${encodeURIComponent(body)}`;
      const { default: run } = await import(/* @vite-ignore */ url);
      expect(agent).not.toHaveBeenCalled();
      expect(await run(null)).toBe("index.ts");
      expect(agent).toHaveBeenCalledWith(expect.stringContaining("main entry point"), {
        label: "Inspect/reader", readonly: true,
      });
      expect(await run({ query: "README" })).toContain("failed");
      expect(agent).toHaveBeenLastCalledWith(expect.stringContaining("README"), expect.anything());
      expect(agent).toHaveBeenCalledTimes(2);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("emits the old pure-literal Rhai scaffold only on request", () => {
    const body = defaultWorkflowTemplate("review-changes", false);
    expect(body).toContain('name: "review-changes"');
    expect(body).toMatch(/let meta = #\{/);
    expect(body).toContain("create-workflow");
    expect(body).toContain("complete(");
    expect(body).toContain("no visual graph editor");
    // Not a fake multi-agent pipeline.
    expect(body).not.toContain("parallel(");
  });
});

describe("planCreateWorkflow", () => {
  it("uses the host's active home and repository root before fallback paths", () => {
    const opts = {
      name: "Review Changes", userHome: "/Users/me", projectPath: "/repo/packages/app",
      userDir: "D:\\Grok Data\\workflows\\", projectDir: "/repo/.grok/workflows/",
    };
    expect(planCreateWorkflow({ ...opts, scope: "user" })).toMatchObject({
      ok: true, path: "D:\\Grok Data\\workflows\\review-changes.js",
      fileName: "review-changes.js", name: "review-changes",
    });
    expect(planCreateWorkflow({ ...opts, scope: "project" }).path).toBe(
      "/repo/.grok/workflows/review-changes.js",
    );
    expect(planCreateWorkflow({ name: "Read", scope: "user", userDir: "/active/workflows" }).path)
      .toBe("/active/workflows/read.js");
  });

  it("uses JS when no explicit legacy generation is present", () => {
    expect(planCreateWorkflow({
      scope: "user", userHome: "/Users/me", name: "Review_1.rhai",
    }).path).toBe("/Users/me/.grok/workflows/review-1.js");
    expect(planCreateWorkflow({
      scope: "project", projectPath: "/repo/app", name: "Review_1.js",
    }).path).toBe("/repo/app/.grok/workflows/review-1.js");
    expect(planCreateWorkflow({
      scope: "project", projectPath: "\\\\server\\repo", name: "Review",
    }).path).toBe("\\\\server\\repo\\.grok\\workflows\\review.js");
  });

  it("plans legacy user path", () => {
    const p = planCreateWorkflow({
      javascript: false,
      name: "review-changes",
      scope: "user",
      userHome: "/Users/me",
    });
    expect(p.ok).toBe(true);
    expect(p.reason).toBe("ok");
    expect(p.path).toBe("/Users/me/.grok/workflows/review-changes.rhai");
    expect(p.dir).toBe("/Users/me/.grok/workflows");
  });

  it("plans legacy project path", () => {
    const p = planCreateWorkflow({
      javascript: false,
      name: "find-flaky",
      scope: "project",
      projectPath: "/repo/app",
      userHome: "/Users/me",
    });
    expect(p.ok).toBe(true);
    expect(p.path).toBe("/repo/app/.grok/workflows/find-flaky.rhai");
  });

  it("soft-fails invalid_name / no_project / host_only", () => {
    expect(
      planCreateWorkflow({ name: "../x", scope: "user", userHome: "/h" })
        .reason,
    ).toBe("invalid_name");
    expect(
      planCreateWorkflow({ name: "a", scope: "project", projectPath: "" })
        .reason,
    ).toBe("no_project");
    expect(
      planCreateWorkflow({ name: "a", scope: "user", userHome: "" }).reason,
    ).toBe("host_only");
    const browser = planCreateWorkflow({
      javascript: false,
      name: "a",
      scope: "user",
      userHome: "/h",
      isDesktop: false,
    });
    expect(browser.reason).toBe("host_only");
    expect(browser.hostOnly).toBe(true);
    expect(browser.path).toContain("a.rhai");
  });
});

describe("resolveWorkflowsAuthorEmptyState", () => {
  it("list surface", () => {
    expect(
      resolveWorkflowsAuthorEmptyState({ workflowCount: 2 })?.kind,
    ).toBeUndefined();
    expect(
      resolveWorkflowsAuthorEmptyState({ workflowCount: 0 })?.kind,
    ).toBe("no_workflows");
    expect(
      resolveWorkflowsAuthorEmptyState({
        workflowCount: 0,
        scanError: true,
      })?.kind,
    ).toBe("scan_soft_fail");
    expect(
      resolveWorkflowsAuthorEmptyState({
        workflowCount: 0,
        isDesktop: false,
      })?.kind,
    ).toBe("browser_only");
  });

  it("history surface", () => {
    expect(
      resolveWorkflowsAuthorEmptyState({
        surface: "history",
        historyCount: 0,
      })?.kind,
    ).toBe("history_empty");
    expect(
      resolveWorkflowsAuthorEmptyState({
        surface: "history",
        historyCount: 3,
      }),
    ).toBeNull();
  });
});

describe("resolveCreateWorkflowSkillPath", () => {
  it("joins skill segments", () => {
    const p = resolveCreateWorkflowSkillPath("/Users/me");
    expect(p).toContain("create-workflow");
    expect(p?.endsWith("SKILL.md")).toBe(true);
  });
});

const base: WorkflowRunHistoryRecord = {
  id: "wr-1",
  name: "review-changes",
  at: "2026-08-01T12:00:00.000Z",
  mode: "validate",
  outcome: "ok",
  source: "settings",
};

describe("parseWorkflowRunHistoryRecord", () => {
  it("accepts valid records and aliases", () => {
    const e = parseWorkflowRunHistoryRecord({
      id: "x",
      workflowName: "find-flaky",
      at: "2026-01-01T00:00:00.000Z",
      mode: "launch",
      outcome: "soft_fail",
      reason: "timeout",
      log: "fail sk-abcdefghijklmnop",
      source: "settings",
    });
    expect(e).toMatchObject({
      id: "x",
      name: "find-flaky",
      mode: "launch",
      outcome: "soft_fail",
      reason: "timeout",
    });
    expect(e?.logSnippet).toContain("[REDACTED]");
  });

  it("rejects unknown outcomes / missing name", () => {
    expect(
      parseWorkflowRunHistoryRecord({ ...base, outcome: "pending" }),
    ).toBeNull();
    expect(parseWorkflowRunHistoryRecord({ outcome: "ok" })).toBeNull();
  });
});

describe("redactWorkflowRunHistoryLog", () => {
  it("redacts secrets and clamps", () => {
    const long = `fail sk-abcdefghijklmnop ${"x".repeat(400)}`;
    const r = redactWorkflowRunHistoryLog(long);
    expect(r).toBeTruthy();
    expect(r).toContain("[REDACTED]");
    expect((r ?? "").length).toBeLessThanOrEqual(281);
  });
});

describe("push / load / filter history", () => {
  it("rings newest first and caps", () => {
    let list: WorkflowRunHistoryRecord[] = [];
    for (let i = 0; i < WORKFLOW_RUN_HISTORY_MAX + 5; i++) {
      list = pushWorkflowRunHistory(list, {
        ...base,
        id: `wr-${i}`,
        name: `w-${i}`,
      });
    }
    expect(list.length).toBe(WORKFLOW_RUN_HISTORY_MAX);
    expect(list[0].id).toBe(`wr-${WORKFLOW_RUN_HISTORY_MAX + 4}`);
  });

  it("persists via storage", () => {
    const store = memStorage();
    recordWorkflowRunHistory(
      {
        name: "a",
        mode: "validate",
        outcome: "ok",
        log: "done",
      },
      store,
    );
    const loaded = loadWorkflowRunHistory(store);
    expect(loaded).toHaveLength(1);
    expect(loaded[0].name).toBe("a");
    clearWorkflowRunHistory(store);
    expect(loadWorkflowRunHistory(store)).toEqual([]);
  });

  it("filters by outcome and mode", () => {
    const list = parseWorkflowRunHistory([
      { ...base, id: "1", outcome: "ok", mode: "validate" },
      { ...base, id: "2", outcome: "error", mode: "launch" },
      { ...base, id: "3", outcome: "soft_fail", mode: "validate" },
    ]);
    expect(filterWorkflowRunHistory(list, "error")).toHaveLength(1);
    expect(filterWorkflowRunHistory(list, "launch")).toHaveLength(1);
    expect(filterWorkflowRunHistory(list, "all")).toHaveLength(3);
  });
});

describe("workflowRunResultToHistoryOutcome", () => {
  it("maps ok / soft / hard", () => {
    expect(workflowRunResultToHistoryOutcome({ ok: true })).toBe("ok");
    expect(
      workflowRunResultToHistoryOutcome({ ok: false, reason: "timeout" }),
    ).toBe("error");
    expect(
      workflowRunResultToHistoryOutcome({
        ok: false,
        reason: "invalid_name",
      }),
    ).toBe("soft_fail");
  });
});
