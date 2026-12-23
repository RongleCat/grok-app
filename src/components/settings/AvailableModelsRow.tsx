import { useEffect, useRef, useState } from "react";
import { IconChevronDown, IconChevronRight } from "@/components/icons";
import { useSettingsModel } from "@/providers/SettingsModelContext";

/** Keep large catalogs out of the main settings flow until requested. */
export function AvailableModelsRow() {
  const { t, availableModels = [], rowHighlight } = useSettingsModel();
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
        <span>{availableModels.length}</span>
      </summary>
      {open && (
        <div className="settings-row settings-row--stack">
          <div className="settings-row__desc">{t("settings.availableModelsDesc")}</div>
          {availableModels.length === 0 ? (
            <span className="settings-row__desc">{t("settings.availableModelsEmpty")}</span>
          ) : (
            <div className="settings-models-list" role="list">
              {availableModels.map((model) => (
                <div key={model.id} className="settings-models-list__item" role="listitem">
                  <span className="settings-models-list__name">{model.label}</span>
                  <span className="settings-models-list__id">{model.id}</span>
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </details>
  );
}
