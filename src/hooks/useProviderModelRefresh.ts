import { useCallback, useEffect, useRef } from "react";
import * as api from "@/lib/api";
import {
  PROVIDER_MODELS_REFRESHED,
  PROVIDER_MODELS_REFRESH_REQUESTED,
  refreshProviderModels,
  type ProviderModelsRefreshed,
} from "@/lib/providerModelRefresh";

type Route = { source: string; providerId: string | null };

/** Show saved data immediately, then verify only the selected provider. */
export function useProviderModelRefresh(
  onList: (list: api.ProvidersListResult | null) => void,
  route: Route,
) {
  const onListRef = useRef(onList);
  onListRef.current = onList;
  const routeRef = useRef(route);
  routeRef.current = route;
  const mountedRef = useRef(false);
  const loadedRef = useRef(false);
  const revisionRef = useRef(0);
  const inFlightRef = useRef(new Set<string>());

  const refreshRemote = useCallback(async (providerId?: string) => {
    const current = routeRef.current;
    const id = providerId ?? (current.source === "custom" ? current.providerId : null);
    if (!api.isTauri() || !id || inFlightRef.current.has(id)) return;
    if (providerId && (current.source !== "custom" || current.providerId !== id)) return;
    inFlightRef.current.add(id);
    try {
      await refreshProviderModels(false, id);
    } catch {
      // Failed checks keep the last saved catalog and never change a chat's model.
    } finally {
      inFlightRef.current.delete(id);
    }
  }, []);

  const refresh = useCallback(async () => {
    const revision = ++revisionRef.current;
    if (!api.isTauri()) { onListRef.current(null); return; }
    try {
      const list = await api.providersList();
      if (!mountedRef.current || revision !== revisionRef.current) return;
      if (!loadedRef.current) {
        // Resolve the startup placeholder only; explicit official/custom routes win.
        if (routeRef.current.source === "unresolved") {
          routeRef.current = { source: list.activeSource, providerId: list.activeProviderId };
        }
        loadedRef.current = true;
      }
      onListRef.current(list);
      void refreshRemote();
    } catch {
      // Keep previous data; focus/menu open may retry later.
    }
  }, [refreshRemote]);

  useEffect(() => {
    mountedRef.current = true;
    const onRefreshed = (event: Event) => {
      const detail = (event as CustomEvent<ProviderModelsRefreshed>).detail;
      const current = routeRef.current;
      if (current.source !== "custom" || detail.providerId !== current.providerId) return;
      ++revisionRef.current;
      onListRef.current(detail.providers);
    };
    const onRefreshRequested = (event: Event) => { void refreshRemote((event as CustomEvent<string | undefined>).detail); };
    const onWake = () => { void refreshRemote(); };
    window.addEventListener(PROVIDER_MODELS_REFRESHED, onRefreshed);
    window.addEventListener(PROVIDER_MODELS_REFRESH_REQUESTED, onRefreshRequested);
    window.addEventListener("focus", onWake);
    window.addEventListener("online", onWake);
    void refresh();
    return () => {
      mountedRef.current = false;
      ++revisionRef.current;
      window.removeEventListener(PROVIDER_MODELS_REFRESHED, onRefreshed);
      window.removeEventListener(PROVIDER_MODELS_REFRESH_REQUESTED, onRefreshRequested);
      window.removeEventListener("focus", onWake);
      window.removeEventListener("online", onWake);
    };
  }, [refresh, refreshRemote]);

  useEffect(() => {
    if (loadedRef.current) void refreshRemote();
  }, [route.source, route.providerId, refreshRemote]);

  return refresh;
}
