import { useEffect, useRef, type Dispatch, type SetStateAction } from "react";
import * as api from "@/lib/api";
import { positiveContextWindows } from "@/lib/contextWindowCommand";
import { GROK_BUILD_MODELS, type ModelOption } from "@/lib/grokCatalog";

/** An authoritative ACP result supersedes all prior account capabilities.
 * Only 1.x file-cache refreshes may need to retain a live window override. */
export function catalogOptions(
  result: api.AvailableModelsResult | null,
  previous: ModelOption[] = [],
): ModelOption[] {
  if (!result) return GROK_BUILD_MODELS;
  const unified = result.origin?.startsWith("unified-") ?? false;
  const prior = new Map((unified ? [] : previous).map((m) => [m.id, m]));
  return result.models.map((model) => {
    const last = prior.get(model.id);
    const efforts = model.reasoningEfforts;
    return {
      id: model.id,
      label: model.label || model.id,
      source: model.source,
      isDefault: model.isDefault,
      supportsEffort: unified ? !!efforts?.length : undefined,
      supportsFast: result.origin === "unified-acp" && model.source === "official"
        && model.id !== "default" && model.supportsFast === true,
      reasoningEfforts: efforts?.length ? efforts : last?.reasoningEfforts,
      contextWindow: model.contextWindow && model.contextWindow > 0
        ? model.contextWindow : last?.contextWindow ?? null,
      contextWindows: positiveContextWindows(model.contextWindows) ?? last?.contextWindows,
    };
  });
}

export function useLiveModelCatalog(
  sessionId: string | null,
  ready: boolean,
  profile: api.AccountProfile | undefined,
  setModels: Dispatch<SetStateAction<ModelOption[]>>,
) {
  const identity = profile?.authMode === "unified"
    ? profile.userId || profile.email || String(profile.signedIn)
    : null;
  const last = useRef<string | null>(null);
  useEffect(() => {
    if ((!ready || !sessionId) && !identity) return;
    const key = JSON.stringify([identity, sessionId]);
    if (key === last.current) return;
    let active = true;
    void api.modelsListAvailable().then((result) => {
      if (active && result?.models) {
        last.current = key;
        setModels((prev) => catalogOptions(result, prev));
      }
    }).catch(() => {});
    return () => { active = false; };
  }, [identity, ready, sessionId, setModels]);
}
