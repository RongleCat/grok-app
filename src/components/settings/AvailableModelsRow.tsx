import { useEffect, useRef, useState } from "react";
import { IconChevronDown, IconChevronRight } from "@/components/icons";
import { isOfficialCatalogModel, useOfficialModelVisibility } from "@/hooks/useOfficialModelVisibility";
import type { ModelOption } from "@/lib/grokCatalog";
import { useSettingsModel } from "@/providers/SettingsModelContext";
import { UiSwitch } from "./shared";

function ModelList({ availableModels }: { availableModels: ModelOption[] }) {
  const { t, account } = useSettingsModel();
  const visibility = useOfficialModelVisibility(availableModels, account?.profile);
  const [query, setQuery] = useState("");
  const [failedKey, setFailedKey] = useState<string | null>(null);
  const q = query.trim().toLowerCase();
  const matches = q
    ? availableModels.filter((m) => m.label.toLowerCase().includes(q) || m.id.toLowerCase().includes(q))
    : availableModels;
  const visibleCount = availableModels.filter((m) => !visibility.hidden.has(m.id)).length;
  const editable = !!visibility.key && !visibility.readFailed;
  const showRestore = editable && (availableModels.length > 1 || visibility.canRestore);
  const searchable = availableModels.length > 8 || !!query;
  const save = (ok: boolean) => setFailedKey(ok ? null : visibility.key);

  return (
    <div className="settings-row settings-row--stack">
      <div className="settings-row__desc">
        {t(visibility.key ? "settings.availableModelsDesc" : "settings.modelVisibilityNeedsAccount")}
      </div>
      {(searchable || showRestore) && (
        <div className="settings-models-list__tools">
          {searchable && (
            <input
              className="settings-input"
              aria-label={t("composer.modelSearchPlaceholder")}
              placeholder={t("composer.modelSearchPlaceholder")}
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              onKeyDown={(event) => {
                if (event.nativeEvent.isComposing || event.keyCode === 229) return;
                if (event.key === "Escape" && query) {
                  event.preventDefault();
                  event.stopPropagation();
                  setQuery("");
                }
              }}
            />
          )}
          {showRestore && (
            <button
              type="button"
              className="btn btn--sm btn--ghost"
              disabled={!visibility.canRestore}
              onClick={() => save(visibility.restoreAll())}
            >
              {t("settings.restoreAllModels")}
            </button>
          )}
        </div>
      )}
      {(visibility.readFailed || (failedKey && failedKey === visibility.key)) && (
        <div className="settings-row__desc is-danger" role="alert">{t("settings.modelVisibilitySaveFailed")}</div>
      )}
      {editable && visibleCount === 1 && (
        <div className="settings-row__desc" role="status">{t("settings.keepOneModel")}</div>
      )}
      {!matches.length ? (
        <span className="settings-row__desc">
          {t(availableModels.length ? "composer.modelSearchEmpty" : "settings.availableModelsEmpty")}
        </span>
      ) : (
        <div className="settings-models-list" role="list">
          {matches.map((model) => {
            const shown = !visibility.hidden.has(model.id);
            const distinct = model.label && model.label !== model.id;
            return (
              <div key={model.id} className="settings-models-list__item" role="listitem">
                <div className="settings-models-list__details">
                  <span className="settings-models-list__name">{model.label || model.id}</span>
                  {distinct && <span className="settings-models-list__id">{model.id}</span>}
                </div>
                {editable && (
                  <UiSwitch
                    checked={shown}
                    disabled={shown && visibleCount === 1}
                    label={t("settings.showModelInMenu", {
                      name: distinct ? `${model.label} ${model.id}` : model.id,
                    })}
                    onChange={(next) => save(visibility.setVisible(model, next))}
                  />
                )}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

/** Keep large catalogs out of the main settings flow until requested. */
export function AvailableModelsRow() {
  const { t, availableModels = [], rowHighlight } = useSettingsModel();
  const models = availableModels.filter(isOfficialCatalogModel);
  const details = useRef<HTMLDetailsElement>(null);
  const [open, setOpen] = useState(false);
  const highlight = rowHighlight("settings-anchor-availableModels");
  useEffect(() => {
    if (highlight && details.current) details.current.open = true;
  }, [highlight]);

  return (
    <details ref={details} onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary
        id="settings-anchor-availableModels"
        className={"settings-row fold__summary" + highlight}
      >
        <span className="settings-row__label">
          {open ? <IconChevronDown size={16} /> : <IconChevronRight size={16} />}
          {t("settings.availableModels")}
        </span>
        <span>{models.length}</span>
      </summary>
      {open && <ModelList availableModels={models} />}
    </details>
  );
}
