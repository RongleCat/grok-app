import { describe, expect, it, vi } from "vitest";
import { renderToString } from "react-dom/server";
import React from "react";
import { ComposerWorktreeMenu } from "@/components/ComposerWorktreeMenu";
import {
  applyGitStatusBranch,
  parseWorktreePorcelain,
} from "@/lib/gitWorktree";

const LABELS = {
  worktrees: "Git worktrees",
  worktreesEmpty: "No linked worktrees",
  worktreesUnavailable: "Worktrees unavailable",
  worktreeCurrent: "current",
  worktreeMain: "main",
  worktreeDetached: "detached",
  worktreeTip: "Switch git worktree / branch",
  worktreeGc: "Clean stale worktrees",
};

const PORCELAIN = `worktree /Users/me/typebooks
HEAD abcdef0123456789
branch refs/heads/master
`;

function renderChip(
  worktrees: ReturnType<typeof parseWorktreePorcelain>,
  extra: Record<string, unknown> = {},
) {
  return renderToString(
    React.createElement(ComposerWorktreeMenu, {
      activePath: "/Users/me/typebooks",
      worktrees,
      worktreesAvailable: true,
      labels: LABELS,
      variant: "context",
      onSwitch: vi.fn(),
      onGc: vi.fn(),
      ...extra,
    }),
  );
}

describe("ComposerWorktreeMenu branch chip", () => {
  it("shows the cached worktree branch on the trigger", () => {
    const html = renderChip(parseWorktreePorcelain(PORCELAIN));
    expect(html).toContain("composer__context-item--branch");
    expect(html).toContain("master");
  });

  it("shows the session worktree branch when activePath is a linked worktree", () => {
    const worktrees = parseWorktreePorcelain(`worktree /Users/me/app
HEAD aaaaaaaaaaaaaaaa
branch refs/heads/main

worktree /Users/me/app-fix-ci
HEAD bbbbbbbbbbbbbbbb
branch refs/heads/fix-ci-error
`);
    const html = renderChip(worktrees, {
      activePath: "/Users/me/app-fix-ci",
    });
    expect(html).toContain("fix-ci-error");
    expect(html).not.toContain("main");
  });

  it("uses the worktree fork icon on linked worktrees and the branch icon on main", () => {
    // Tabler git-fork draws 4 paths; git-branch draws 6 paths.
    const worktrees = parseWorktreePorcelain(`worktree /Users/me/app
HEAD aaaaaaaaaaaaaaaa
branch refs/heads/main

worktree /Users/me/app-fix-ci
HEAD bbbbbbbbbbbbbbbb
branch refs/heads/fix-ci-error
`);
    const linkedHtml = renderChip(worktrees, {
      activePath: "/Users/me/app-fix-ci",
    });
    expect(linkedHtml).toContain('d="M12 12l0 4"');
    expect(linkedHtml).not.toContain('d="M7 8l0 8"');

    const mainHtml = renderChip(worktrees, {
      activePath: "/Users/me/app",
    });
    expect(mainHtml).toContain('d="M7 8l0 8"');
    expect(mainHtml).not.toContain('d="M12 12l0 4"');
  });

  it("updates the trigger after an in-place checkout without opening the menu", () => {
    const cached = parseWorktreePorcelain(PORCELAIN);
    expect(renderChip(cached)).toContain("master");
    expect(renderChip(cached)).not.toContain("feat/session-branch");

    const next = applyGitStatusBranch(cached, "/Users/me/typebooks", {
      available: true,
      branch: "feat/session-branch",
    });
    const html = renderChip(next);
    expect(html).toContain("feat/session-branch");
    expect(html).not.toContain("master");
  });
});
