import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { officialModelAccount } from "./useOfficialModelVisibility";
import type { AccountProfile } from "@/lib/api/account";
import type { ModelOption } from "@/lib/grokCatalog";
import type { ViewFocus } from "@/lib/viewFocus";

export type SpeedTarget = {
  modelId: string;
  models: ModelOption[];
  source: string;
  profile?: Pick<AccountProfile, "userId" | "email" | "signedIn">;
};

export type FastModeControl = {
  enabled: boolean;
  disabled: boolean;
  onChange: (enabled: boolean) => void;
};

type Choice = { modelId: string; enabled: boolean };
type Preferences = { account: string; chats: Map<string, Choice> };

/**
 * Fast can change the cost of a turn. Opt in per chat and model, in memory
 * only. A new draft never inherits another draft's speed, even in one project.
 */
export function useComposerFastMode(
  target: SpeedTarget | undefined,
  view: ViewFocus,
  connecting: boolean,
) {
  const account = officialModelAccount(target?.profile) ?? "";
  const currentAccount = useRef(account);
  useLayoutEffect(() => {
    currentAccount.current = account;
  }, [account]);
  const [prefs, setPrefs] = useState<Preferences>(() => ({ account, chats: new Map() }));
  const key = view.sessionId ?? "draft:" + view.epoch;
  const modelId = account && target?.source === "official"
    && target.models.some((m) => m.id === target.modelId && m.supportsFast)
    ? target.modelId : null;
  const saved = prefs.account === account ? prefs.chats.get(key) : undefined;
  const choice = modelId ? { modelId, enabled: saved?.modelId === modelId && saved.enabled } : undefined;

  useEffect(() => {
    if (prefs.account !== account) {
      setPrefs({ account, chats: new Map() });
    } else if (saved && saved.modelId !== modelId) {
      setPrefs((prev) => {
        if (prev.chats.get(key) !== saved) return prev;
        const chats = new Map(prev.chats);
        chats.delete(key);
        return { ...prev, chats };
      });
    }
  }, [account, key, modelId, prefs.account, saved]);

  const control: FastModeControl | undefined = choice && {
    enabled: choice.enabled,
    disabled: connecting,
    onChange(enabled) {
      if (connecting) return;
      setPrefs((prev) => {
        const chats = new Map(prev.account === account ? prev.chats : []);
        chats.delete(key);
        chats.set(key, { modelId: choice.modelId, enabled });
        // Bound lifetime even in windows that never close.
        if (chats.size > 256) chats.delete(chats.keys().next().value!);
        return { account, chats };
      });
    },
  };

  return {
    control,
    // A cold connection can finish after the user changes accounts.
    isCurrentAccount: () => !!account && currentAccount.current === account,
    forSend(id: string | null) {
      if (id === view.sessionId) return choice;
      // Never take the foreground model for a queue draining in another chat.
      if (id && prefs.account === account) return prefs.chats.get(id);
    },
    materialize(id: string) {
      if (view.sessionId || !saved || saved.modelId !== modelId) return;
      setPrefs((prev) => {
        if (prev.account !== account || prev.chats.get(key) !== saved) return prev;
        const chats = new Map(prev.chats);
        chats.delete(key);
        chats.set(id, saved);
        return { account, chats };
      });
    },
  };
}
