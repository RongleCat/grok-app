/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@/test/jsdomStubs";
import { ComposerModelMenu, type ComposerModelMenuProps } from "./ComposerModelMenu";

afterEach(cleanup);

const labels: ComposerModelMenuProps["labels"] = {
  model: "Model", effort: "Effort", effortHigh: "High", effortMedium: "Medium", effortLow: "Low",
  modelSearchPlaceholder: "Search models", modelSearchEmpty: "No models match", modelGroupOfficial: "Official",
  contextWindow: "Context window", contextWindowOfficial: "official", contextWindowCustom: "custom",
  contextWindowPlaceholder: "tokens", contextWindowSave: "Save", contextWindowOfficialHint: "unknown",
  advanced: "Advanced",
};

function openModels(verifiedModelIds?: string[]) {
  const onModelPick = vi.fn();
  render(<ComposerModelMenu modelId="grok-4.5" effort="high" labels={labels} locale="zh" activeSource="custom" activeProviderId="current" providers={[
    { id: "current", name: "Current", model: "grok-4.5", models: [{ id: "grok-4.5", name: "Retired" }, { id: "grok-4.7", name: "Working" }], verifiedModelIds },
    { id: "other", name: "Other", model: "other-model", verifiedModelIds: ["other-model"] },
  ]} onModelPick={onModelPick} onEffort={vi.fn()} />);
  fireEvent.click(screen.getByRole("button", { name: "Model" }));
  fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
  fireEvent.click(screen.getByRole("button", { name: /Model.*Retired/ }));
  return onModelPick;
}

describe("verified provider model menu", () => {
  it("shows only current-provider successes and an exact short explanation", () => {
    const onModelPick = openModels(["grok-4.7"]);
    expect(screen.queryByRole("button", { name: "Retired" })).toBeNull();
    expect(screen.queryByRole("button", { name: "other-model" })).toBeNull();
    const working = screen.getByRole("button", { name: "Working" });
    fireEvent.click(screen.getByRole("button", { name: "模型可用性" }));
    expect(screen.getByRole("note").textContent).toBe("只显示可用模型");
    fireEvent.click(working);
    expect(onModelPick).toHaveBeenCalledWith({ kind: "custom", providerId: "current", modelId: "grok-4.7" });
  });

  it("shows checking without exposing unverified fallback choices", () => {
    openModels();
    expect(screen.getByRole("status").textContent).toBe("正在检测模型…");
    expect(screen.queryByRole("button", { name: "Working" })).toBeNull();
  });

  it("shows empty availability after all checks fail", () => {
    openModels([]);
    expect(screen.getByRole("status").textContent).toBe("暂无可用模型");
    expect(screen.queryByRole("button", { name: "Working" })).toBeNull();
  });
});
