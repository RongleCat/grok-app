import { providersRefreshModels, type ProvidersListResult } from "@/lib/api";

export const PROVIDER_MODELS_REFRESH_REQUESTED = "grok:provider-models-refresh-requested";
export const PROVIDER_MODELS_REFRESHED = "grok:provider-models-refreshed";

/** Keep settings and the composer on the same saved catalog. */
export interface ProviderModelsRefreshed {
  providerId: string;
  providers: ProvidersListResult;
}

export async function refreshProviderModels(force = false, providerId?: string) {
  const result = await providersRefreshModels(force, providerId);
  window.dispatchEvent(new CustomEvent<ProviderModelsRefreshed>(PROVIDER_MODELS_REFRESHED, {
    detail: { providerId: providerId ?? result.providers.activeProviderId ?? "", providers: result.providers },
  }));
  return result;
}

export function requestProviderModelsRefresh(providerId?: string) {
  window.dispatchEvent(new CustomEvent(PROVIDER_MODELS_REFRESH_REQUESTED, { detail: providerId }));
}
