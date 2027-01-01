/** @vitest-environment jsdom */
import { act, cleanup, fireEvent, render, renderHook, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useVisibleOfficialModels } from "@/hooks/useOfficialModelVisibility";
import { createT, type MessageKey } from "@/i18n";
import { buildComposerModelGroups } from "@/lib/composerModelGroups";
import type { ModelOption } from "@/lib/grokCatalog";
import { searchSettingsEntries } from "@/lib/settingsCatalog";
import { SettingsModelProvider } from "@/providers/SettingsModelContext";
import { AvailableModelsRow } from "./AvailableModelsRow";
import type { SettingsViewModel } from "./types";

const t = createT("en");
const profile = { userId: "user-one", email: "first@example.org", signedIn: true };
const models: ModelOption[] = [
  { id: "a", label: "Same" },
  { id: "b", label: "Same", isDefault: true },
  { id: "c", label: "Other" },
];

function settings(availableModels = models, identity: typeof profile | null = profile) {
  const value: Partial<SettingsViewModel> = {
    t: (key, vars) => t(key as MessageKey, vars),
    availableModels,
    account: identity && ({ profile: identity } as SettingsViewModel["account"]),
    rowHighlight: () => " is-search-hit",
  };
  return (
    <SettingsModelProvider value={value as SettingsViewModel}>
      <AvailableModelsRow />
    </SettingsModelProvider>
  );
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  window.localStorage.clear();
});

describe("available model visibility", () => {
  it("updates the menu immediately, preserves the active row and leaves equal provider IDs alone", async () => {
    const user = userEvent.setup();
    const { result, rerender } = renderHook(
      (selected: string | null) => useVisibleOfficialModels(models, profile, selected),
      { initialProps: "a" as string | null },
    );
    render(settings());
    const first = await screen.findByRole("switch", { name: /Same a/ });
    first.focus();
    await user.keyboard(" ");
    expect(first.getAttribute("aria-checked")).toBe("false");
    expect(result.current).toEqual(models);
    rerender("b");
    expect(result.current).toEqual(models.slice(1));
    rerender(null);
    const groups = buildComposerModelGroups({
      officialModels: result.current,
      providers: [{ id: "relay", name: "Other provider", model: "a" }],
      officialGroupTitle: "Official",
    });
    expect(groups.map((g) => g.entries.map((m) => m.pick.modelId))).toEqual([["b", "c"], ["a"]]);
    await user.click(screen.getByRole("switch", { name: /Same b/ }));
    expect(result.current).toEqual([models[2]]);
    expect((screen.getByRole("switch", { name: /Other/ }) as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByRole("status").textContent).toBe(t("settings.keepOneModel"));
    await user.click(first);
    expect(result.current).toEqual([models[0], models[2]]);
    await user.click(screen.getByRole("button", { name: t("settings.restoreAllModels") }));
    expect(result.current).toBe(models);
    expect(localStorage.length).toBe(0);
  });

  it("keeps separate, local preferences after account changes and remounts", async () => {
    const user = userEvent.setup();
    const { rerender, unmount } = render(settings());
    await user.click(await screen.findByRole("switch", { name: /Same a/ }));
    const stored = localStorage.key(0)!;
    expect(stored).not.toContain(profile.userId);
    expect(stored).not.toContain(profile.email);
    expect(JSON.parse(localStorage.getItem(stored)!)).toEqual(["a"]);
    rerender(settings(models, { ...profile, userId: "user-two" }));
    expect(screen.getByRole("switch", { name: /Same a/ }).getAttribute("aria-checked")).toBe("true");
    rerender(settings(models, { ...profile, signedIn: false }));
    expect(screen.queryByRole("switch")).toBeNull();
    expect(screen.getByText(t("settings.modelVisibilityNeedsAccount"))).toBeTruthy();
    rerender(settings(models, { ...profile, userId: "", email: " FIRST@example.org " }));
    await user.click(screen.getByRole("switch", { name: /Same b/ }));
    unmount();
    render(settings(models, { ...profile, userId: "" }));
    expect((await screen.findByRole("switch", { name: /Same b/ })).getAttribute("aria-checked")).toBe("false");
    const { result } = renderHook(() => useVisibleOfficialModels(models, profile, null));
    expect(result.current).toEqual(models.slice(1));
  });

  it("leaves explicitly custom catalog rows alone even if an ID matches", async () => {
    const custom = { id: "a", label: "Private", source: "custom" };
    const catalog = [...models, custom];
    render(settings(catalog));
    const { result } = renderHook(() => useVisibleOfficialModels(catalog, profile, null));
    await userEvent.setup().click(await screen.findByRole("switch", { name: /Same a/ }));
    expect(screen.queryByText("Private")).toBeNull();
    expect(result.current).toEqual([...models.slice(1), custom]);
  });

  it("keeps one catalog entry if the CLI withdraws every visible model and follows other windows", async () => {
    const user = userEvent.setup();
    render(settings());
    await user.click(await screen.findByRole("switch", { name: /Same a/ }));
    await user.click(screen.getByRole("switch", { name: /Same b/ }));
    const key = localStorage.key(0)!;
    const { result, rerender } = renderHook((catalog: ModelOption[]) =>
      useVisibleOfficialModels(catalog, profile, null), { initialProps: models.slice(0, 2) });
    expect(result.current).toEqual([models[1]]);
    rerender([]);
    expect(result.current).toEqual([]);
    rerender(models);
    expect(result.current).toEqual([models[2]]);
    act(() => {
      localStorage.setItem(key, JSON.stringify(["c"]));
      window.dispatchEvent(new StorageEvent("storage", { key }));
    });
    expect(result.current).toEqual(models.slice(0, 2));
    act(() => {
      localStorage.setItem(key, "[broken");
      window.dispatchEvent(new StorageEvent("storage", { key }));
    });
    expect(result.current).toBe(models);
  });

  it("reports storage failure without claiming an edit was saved and allows retry", async () => {
    const user = userEvent.setup();
    render(settings());
    const first = await screen.findByRole("switch", { name: /Same a/ });
    vi.spyOn(Object.getPrototypeOf(window.localStorage) as Storage, "setItem").mockImplementationOnce(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    await user.click(first);
    expect(screen.getByRole("alert").textContent).toBe(t("settings.modelVisibilitySaveFailed"));
    expect(first.getAttribute("aria-checked")).toBe("true");
    await user.click(first);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(first.getAttribute("aria-checked")).toBe("false");
  });

  it("supports settings search and catalog search without treating filtered results as the full catalog", async () => {
    for (const [query, translate] of [["隐藏模型", createT("zh")], ["hide models", t]] as const) {
      expect(searchSettingsEntries(query, translate)[0]?.entry.anchorId).toBe("settings-anchor-availableModels");
    }
    const user = userEvent.setup();
    const many = Array.from({ length: 60 }, (_, i) => ({ id: "id-" + i, label: "Model " + i }));
    render(settings(many));
    const search = await screen.findByRole("textbox");
    await user.type(search, "ID-42");
    expect(screen.getAllByRole("switch")).toHaveLength(1);
    await user.click(screen.getByRole("switch"));
    expect(screen.getByRole("switch").getAttribute("aria-checked")).toBe("false");
    await user.type(search, "0");
    expect(screen.getByText(t("composer.modelSearchEmpty"))).toBeTruthy();
    fireEvent.keyDown(search, { key: "Escape", isComposing: true });
    expect(screen.queryByRole("switch")).toBeNull();
    await user.keyboard("{Escape}");
    expect(screen.getAllByRole("switch")).toHaveLength(60);
  });
});
