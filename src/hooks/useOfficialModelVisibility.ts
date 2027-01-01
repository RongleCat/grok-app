import { useMemo, useSyncExternalStore } from "react";
import type { AccountProfile } from "@/lib/api/account";
import type { ModelOption } from "@/lib/grokCatalog";

type Profile = Pick<AccountProfile, "signedIn" | "userId" | "email"> | null | undefined;

/** Legacy catalog entries may not carry a source. Provider rows are separate. */
export function isOfficialCatalogModel(model: ModelOption) {
  return !model.source || model.source === "official";
}

// Avoid putting a raw email or user ID in local storage. This is a local
// namespace, not an authentication credential. Never share an anonymous key.
function preferenceKey(id: string | null): string | null {
  if (!id) return null;
  let hash = 0xcbf29ce484222325n;
  for (let i = 0; i < id.length; i++) {
    hash = BigInt.asUintN(64, (hash ^ BigInt(id.charCodeAt(i))) * 0x100000001b3n);
  }
  return "grok-app.hidden-official-models.v1." + hash.toString(36);
}

function read(key: string | null) {
  if (key === null) return null;
  try {
    return window.localStorage.getItem(key);
  } catch {
    return undefined;
  }
}

// Storage events only fire in other windows. Subscribe to same-window saves
// too, keeping the snapshot in memory while the composer is streaming.
function visibilityStore(key: string | null) {
  let snapshot = read(key);
  return {
    getSnapshot: () => snapshot,
    subscribe(notify: () => void) {
      if (!key) return () => {};
      const refresh = () => {
        snapshot = read(key);
        notify();
      };
      const onStorage = (event: StorageEvent) => {
        if (event.key === null || event.key === key) refresh();
      };
      window.addEventListener("storage", onStorage);
      window.addEventListener(key, refresh);
      snapshot = read(key);
      return () => {
        window.removeEventListener("storage", onStorage);
        window.removeEventListener(key, refresh);
      };
    },
  };
}

function parseHidden(raw: string | null | undefined) {
  if (raw) {
    try {
      const ids: unknown = JSON.parse(raw);
      if (Array.isArray(ids)) {
        return new Set<string>(ids.filter((id) => typeof id === "string" && id));
      }
    } catch {
      // A damaged preference must never make the catalog disappear.
    }
  }
  return new Set<string>();
}

function effectiveHidden(models: ModelOption[], raw: string | null | undefined) {
  const hidden = parseHidden(raw);
  // The CLI may withdraw models between refreshes. Keep an actual catalog
  // entry selectable without forgetting preferences for the full catalog.
  if (models.length && models.every((m) => hidden.has(m.id))) {
    hidden.delete((models.find((m) => m.isDefault) ?? models[0]).id);
  }
  return hidden;
}

export function officialModelAccount(profile: Profile) {
  const id = profile?.userId?.trim();
  const email = profile?.email?.trim().toLowerCase();
  return !profile?.signedIn ? null : id ? "id:" + id : email ? "mail:" + email : null;
}

export function useOfficialModelVisibility(models: ModelOption[], profile: Profile) {
  const identity = officialModelAccount(profile);
  const key = useMemo(() => preferenceKey(identity), [identity]);
  const store = useMemo(() => visibilityStore(key), [key]);
  const raw = useSyncExternalStore(store.subscribe, store.getSnapshot, () => null);
  const hidden = useMemo(() => effectiveHidden(models, raw), [models, raw]);

  function save(model?: ModelOption, show?: boolean): boolean {
    if (!key) return false;
    // Re-read on edit so a pending cross-window event cannot undo other edits.
    const latest = read(key);
    if (latest === undefined) return false;
    const next = effectiveHidden(models, latest);
    if (!model) next.clear();
    else {
      if (!show && !models.some((m) => m.id !== model.id && !next.has(m.id))) return false;
      if (show) next.delete(model.id);
      else next.add(model.id);
    }
    try {
      if (next.size) window.localStorage.setItem(key, JSON.stringify([...next]));
      else window.localStorage.removeItem(key);
      window.dispatchEvent(new Event(key));
      return true;
    } catch {
      return false;
    }
  }

  return {
    key,
    hidden,
    canRestore: !!raw,
    readFailed: raw === undefined,
    setVisible: (model: ModelOption, show: boolean) => save(model, show),
    restoreAll: () => save(),
  };
}

/** For the official composer group only. Other consumers keep the full catalog. */
export function useVisibleOfficialModels(
  models: ModelOption[],
  profile: Profile,
  selectedOfficialId: string | null,
): ModelOption[] {
  const official = useMemo(() => models.filter(isOfficialCatalogModel), [models]);
  const { hidden } = useOfficialModelVisibility(official, profile);
  return useMemo(() => {
    if (!hidden.size) return models;
    return models.filter((m) =>
      !isOfficialCatalogModel(m) || m.id === selectedOfficialId || !hidden.has(m.id),
    );
  }, [models, selectedOfficialId, hidden]);
}
