/**
 * @vitest-environment jsdom
 */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ComposerWorktreeOptionChip } from "@/components/ComposerWorktreeOptionChip";

const labels = {
  option: "Worktree",
  tip: "Give this chat its own git worktree",
  boundTip: "This chat works in worktree feat",
};

afterEach(() => {
  cleanup();
});

describe("ComposerWorktreeOptionChip", () => {
  it("is off by default and toggles on click", () => {
    const onToggle = vi.fn();
    render(
      <ComposerWorktreeOptionChip
        enabled={false}
        labels={labels}
        onToggle={onToggle}
        onClearBound={vi.fn()}
      />,
    );
    const chip = screen.getByRole("button", { name: "Worktree" });
    expect(chip.getAttribute("aria-pressed")).toBe("false");
    expect(chip.className).not.toContain("is-active");
    // 与侧栏 worktree 徽标共用 Tabler git-fork 图标。
    expect(chip.querySelector('path[d="M12 12l0 4"]')).not.toBeNull();
    fireEvent.click(chip);
    expect(onToggle).toHaveBeenCalledWith(true);
  });

  it("turns the option off again when it is on", () => {
    const onToggle = vi.fn();
    render(
      <ComposerWorktreeOptionChip
        enabled
        labels={labels}
        onToggle={onToggle}
        onClearBound={vi.fn()}
      />,
    );
    const chip = screen.getByRole("button", { name: "Worktree" });
    expect(chip.getAttribute("aria-pressed")).toBe("true");
    expect(chip.className).toContain("is-active");
    fireEvent.click(chip);
    expect(onToggle).toHaveBeenCalledWith(false);
  });

  it("shows the bound worktree branch and clears it on click", () => {
    const onToggle = vi.fn();
    const onClearBound = vi.fn();
    render(
      <ComposerWorktreeOptionChip
        enabled={false}
        bound={{ path: "/wt/feat", branch: "feat" }}
        labels={labels}
        onToggle={onToggle}
        onClearBound={onClearBound}
      />,
    );
    const chip = screen.getByRole("button", { name: "feat" });
    expect(chip.getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(chip);
    expect(onClearBound).toHaveBeenCalledOnce();
    expect(onToggle).not.toHaveBeenCalled();
  });

  it("does not toggle while disabled", () => {
    const onToggle = vi.fn();
    render(
      <ComposerWorktreeOptionChip
        enabled={false}
        disabled
        labels={labels}
        onToggle={onToggle}
        onClearBound={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Worktree" }));
    expect(onToggle).not.toHaveBeenCalled();
  });
});
