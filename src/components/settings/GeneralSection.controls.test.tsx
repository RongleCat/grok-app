/** @vitest-environment jsdom */
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import { PERMISSION_POLICIES } from "@/lib/grokCatalog";
import { SettingsModelProvider } from "@/providers/SettingsModelContext";
import { AvailableModelsRow } from "./AvailableModelsRow";
import { BackgroundWaitRow } from "./BackgroundWaitRow";
import { GeneralSection } from "./GeneralSection";
import type { SettingsViewModel } from "./types";

vi.mock("@/lib/api", () => ({
  permissionRulesGet: async () => ({ allow: [], deny: [], ask: [] }),
  secretsGetMasked: async () => ({}),
}));

const t = createT("en");

function section(model: Partial<SettingsViewModel>) {
  const value = {
    t,
    rowHighlight: () => "",
    ...model,
  } as SettingsViewModel;
  return (
    <SettingsModelProvider value={value}>
      {model.availableModels ? <AvailableModelsRow /> : model.activeTab === "permissions" ? <GeneralSection /> : <BackgroundWaitRow />}
    </SettingsModelProvider>
  );
}

afterEach(cleanup);

describe("General settings controls", () => {
  it("keeps a large model reference folded and opens it for a search jump", async () => {
    const availableModels = Array.from({ length: 60 }, (_, i) => ({id: String(i), label: "Model " + i}));
    const { rerender } = render(section({ availableModels }));
    expect(screen.queryByText("Model 59")).toBeNull();
    rerender(section({ availableModels, rowHighlight: () => " is-search-hit" }));
    expect(await screen.findByText("Model 59")).toBeTruthy();
    await userEvent.setup().click(screen.getByText(t("settings.availableModels")));
    expect(document.querySelector("details")?.open).toBe(false);
  });

  it("preserves the session policy and selects every CLI policy from one picker", async () => {
    const user = userEvent.setup();
    const onPolicy = vi.fn();
    const model = {
      activeTab: "permissions",
      onPolicy,
      rowHighlight: (id: string) =>
        id === "settings-anchor-cliPermissionModeAdvanced" ? " is-search-hit" : "",
    } as const;
    const { rerender } = render(section({ ...model, policy: "allow_for_session" }));
    const row = document.getElementById("settings-anchor-permissionPolicy")!;
    expect(row.classList.contains("is-search-hit")).toBe(true);
    expect(row.querySelectorAll('[aria-haspopup="listbox"]')).toHaveLength(1);
    expect(screen.queryByText(t("settings.permissionCliAdvanced"))).toBeNull();
    expect(row.textContent).toContain(t("settings.permissionCliMode", { mode: "default" }));
    expect(row.textContent).toContain(t("settings.permissionCliModeNotOneToOne"));
    expect(onPolicy).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: t("settings.permissionDeep") }));
    expect(screen.getAllByRole("option").map((option) => option.textContent)).toEqual(
      PERMISSION_POLICIES.map(({ id }) => t(`policy.${id}`)),
    );
    expect(screen.queryByText(t("cliPermission.plan"))).toBeNull();
    await user.click(screen.getByRole("button", { name: t("policy.accept_edits") }));
    expect(onPolicy).toHaveBeenCalledExactlyOnceWith("accept_edits");
    rerender(section({ ...model, policy: "accept_edits" }));
    expect(row.textContent).toContain(t("settings.permissionCliMode", { mode: "acceptEdits" }));
    expect(row.textContent).not.toContain(t("settings.permissionCliModeNotOneToOne"));
  });

  it("unfolds a search hit and keeps the saved timeout through a cleared or cancelled edit", async () => {
    const user = userEvent.setup();
    const onBackgroundWaitTimeoutSec = vi.fn();
    const model = {
      backgroundWaitPolicy: "timeout",
      backgroundWaitTimeoutSec: 900,
      onBackgroundWaitPolicy: vi.fn(),
      onBackgroundWaitTimeoutSec,
    };
    const { rerender } = render(section(model));
    const summary = document.getElementById("settings-anchor-backgroundWait")!;
    const details = summary.closest("details")!;
    expect(details.open).toBe(false);
    expect(summary.textContent).toContain(t("settings.backgroundWait.timeout"));
    rerender(section({ ...model, rowHighlight: () => " is-search-hit" }));
    expect(details.open).toBe(true);
    rerender(section(model));
    expect(details.open).toBe(true);
    const input = screen.getByRole<HTMLInputElement>("spinbutton");
    expect(input.value).toBe("900");
    await user.clear(input);
    await user.tab();
    expect(input.value).toBe("900");
    await user.clear(input);
    await user.type(input, "30{Escape}");
    expect(input.value).toBe("900");
    expect(onBackgroundWaitTimeoutSec).not.toHaveBeenCalled();
    await user.clear(input);
    await user.type(input, "4500{Enter}");
    expect(onBackgroundWaitTimeoutSec).toHaveBeenCalledExactlyOnceWith(3600);
    expect(model.onBackgroundWaitPolicy).not.toHaveBeenCalled();
    await user.click(summary);
    expect(details.open).toBe(false);
  });

  it("allows manual expansion and switching modes without changing a saved timeout", async () => {
    const user = userEvent.setup();
    const model = {
      backgroundWaitPolicy: "wait",
      onBackgroundWaitPolicy: vi.fn(),
      onBackgroundWaitTimeoutSec: vi.fn(),
    };
    render(section(model));
    await user.click(document.getElementById("settings-anchor-backgroundWait")!);
    expect(screen.queryByRole("spinbutton")).toBeNull();
    await user.click(screen.getByRole("button", { name: t("settings.backgroundWaitPolicy") }));
    await user.click(screen.getByRole("button", { name: t("settings.backgroundWait.noWait") }));
    expect(model.onBackgroundWaitPolicy).toHaveBeenCalledExactlyOnceWith("no_wait");
    expect(model.onBackgroundWaitTimeoutSec).not.toHaveBeenCalled();
  });
});
