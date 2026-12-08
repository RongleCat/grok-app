/** @vitest-environment jsdom */
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ProviderModelsRefreshResult, ProvidersListResult } from "@/lib/api";
import { requestProviderModelsRefresh, refreshProviderModels } from "@/lib/providerModelRefresh";
import { useProviderModelRefresh } from "./useProviderModelRefresh";

const api = vi.hoisted(() => ({
  isTauri: vi.fn(() => true),
  providersList: vi.fn(),
  providersRefreshModels: vi.fn(),
}));
vi.mock("@/lib/api", () => api);
const official = { source: "official", providerId: null };
const relay = { source: "custom", providerId: "relay" };
const saved: ProvidersListResult = {
  providers: [], defaultModel: "relay", activeSource: "custom", activeProviderId: "relay",
  configPath: "", agentHome: "",
};
const updated: ProvidersListResult = {
  ...saved,
  providers: [{
    id: "relay", name: "Relay", model: "grok-4.7", baseUrl: "https://example.test/v1",
    hasApiKey: true, apiBackend: "responses", providerMode: "generic", isDefault: true,
    models: [{ id: "grok-4.7", name: "Grok 4.7" }], verifiedModelIds: ["grok-4.7"],
  }],
};
const refreshed: ProviderModelsRefreshResult = { providers: updated, updated: 1, failed: 0 };

beforeEach(() => {
  vi.clearAllMocks();
  api.isTauri.mockReturnValue(true);
  api.providersList.mockResolvedValue(saved);
  api.providersRefreshModels.mockResolvedValue(refreshed);
});
afterEach(cleanup);

describe("useProviderModelRefresh", () => {
  it("loads the saved route at startup before checking only that provider", async () => {
    let resolve!: (value: ProviderModelsRefreshResult) => void;
    api.providersRefreshModels.mockReturnValue(new Promise<ProviderModelsRefreshResult>((done) => { resolve = done; }));
    const onList = vi.fn();
    renderHook(() => useProviderModelRefresh(onList, { source: "unresolved", providerId: null }));
    await waitFor(() => expect(onList).toHaveBeenCalledWith(saved));
    expect(api.providersRefreshModels).toHaveBeenCalledWith(false, "relay");
    expect(onList).not.toHaveBeenCalledWith(updated);
    await act(async () => resolve(refreshed));
    expect(onList).toHaveBeenLastCalledWith(updated);
  });

  it("checks the selected provider on focus and menu open without overlap", async () => {
    const onList = vi.fn();
    renderHook(() => useProviderModelRefresh(onList, relay));
    await waitFor(() => expect(onList).toHaveBeenLastCalledWith(updated));
    let resolve!: (value: ProviderModelsRefreshResult) => void;
    api.providersRefreshModels.mockReturnValue(new Promise<ProviderModelsRefreshResult>((done) => { resolve = done; }));
    act(() => {
      window.dispatchEvent(new FocusEvent("focus"));
      requestProviderModelsRefresh("relay");
      requestProviderModelsRefresh("other");
    });
    expect(api.providersRefreshModels).toHaveBeenCalledTimes(2);
    expect(api.providersRefreshModels).toHaveBeenLastCalledWith(false, "relay");
    await act(async () => resolve(refreshed));
  });

  it("checks the new provider after a switch and ignores an old response", async () => {
    let finishA!: (value: ProviderModelsRefreshResult) => void;
    let finishB!: (value: ProviderModelsRefreshResult) => void;
    api.providersRefreshModels.mockImplementation((_force: boolean, id: string) => new Promise((done) => {
      if (id === "relay") finishA = done; else finishB = done;
    }));
    const onList = vi.fn();
    const { rerender } = renderHook(({ providerId }) => useProviderModelRefresh(onList, { source: "custom", providerId }), { initialProps: { providerId: "relay" } });
    await waitFor(() => expect(finishA).toBeDefined());
    rerender({ providerId: "other" });
    await waitFor(() => expect(api.providersRefreshModels).toHaveBeenCalledWith(false, "other"));
    onList.mockClear();
    await act(async () => finishA(refreshed));
    expect(onList).not.toHaveBeenCalled();
    const next = { ...updated, activeProviderId: "other" };
    await act(async () => finishB({ ...refreshed, providers: next }));
    expect(onList).toHaveBeenLastCalledWith(next);
  });

  it("does not replace a restored custom route with the global default during first load", async () => {
    const onList = vi.fn();
    renderHook(() => useProviderModelRefresh(onList, { source: "custom", providerId: "restored" }));
    await waitFor(() => expect(api.providersRefreshModels).toHaveBeenCalledWith(false, "restored"));
    expect(api.providersRefreshModels).not.toHaveBeenCalledWith(false, "relay");
  });

  it("does not call a custom provider while the official route is selected", async () => {
    const onList = vi.fn();
    renderHook(() => useProviderModelRefresh(onList, official));
    await waitFor(() => expect(onList).toHaveBeenCalledTimes(1));
    act(() => { window.dispatchEvent(new Event("online")); requestProviderModelsRefresh(); });
    expect(api.providersRefreshModels).not.toHaveBeenCalled();
  });

  it("preserves the saved snapshot when checks fail", async () => {
    api.providersRefreshModels.mockRejectedValue(new Error("offline"));
    const onList = vi.fn();
    renderHook(() => useProviderModelRefresh(onList, relay));
    await waitFor(() => expect(api.providersRefreshModels).toHaveBeenCalledTimes(1));
    expect(onList).toHaveBeenCalledTimes(1);
    expect(onList).toHaveBeenLastCalledWith(saved);
  });

  it("removes event listeners on unmount", async () => {
    const onList = vi.fn();
    const { unmount } = renderHook(() => useProviderModelRefresh(onList, relay));
    await waitFor(() => expect(onList).toHaveBeenLastCalledWith(updated));
    unmount(); onList.mockClear();
    act(() => { window.dispatchEvent(new Event("focus")); requestProviderModelsRefresh("relay"); });
    await refreshProviderModels(true, "relay");
    expect(onList).not.toHaveBeenCalled();
    expect(api.providersRefreshModels).toHaveBeenCalledTimes(2);
  });

  it("skips native refresh in a browser preview", async () => {
    api.isTauri.mockReturnValue(false);
    const onList = vi.fn();
    renderHook(() => useProviderModelRefresh(onList, relay));
    await waitFor(() => expect(onList).toHaveBeenCalledWith(null));
    expect(api.providersList).not.toHaveBeenCalled();
    expect(api.providersRefreshModels).not.toHaveBeenCalled();
  });
});
