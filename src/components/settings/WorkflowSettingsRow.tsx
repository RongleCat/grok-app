import { WorkflowsDiscoveryBlock } from "@/components/WorkflowsSettingsBlock";
import { resolveLocale } from "@/i18n";
import { normalizeSessionDataMode } from "@/lib/sessionDataMode";
import { useSettingsModel } from "@/providers/SettingsModelContext";
import { AgentSettingCheck } from "./AgentSettingCheck";

export function WorkflowSettingsRow() {
  const {
    locale, projectPath, sessionDataMode, workflowsEnabled, onWorkflowsEnabled,
    rowHighlight, showSettingsToast, onBack, t,
  } = useSettingsModel();
  const mode = normalizeSessionDataMode(sessionDataMode);

  return (
    <div
      className={"settings-card" + rowHighlight("settings-anchor-workflows")}
      id="settings-anchor-workflows"
    >
      <div className="settings-row">
        <div className="settings-row__text">
          <div className="settings-row__label">{t("settings.workflows")}</div>
          <div className="settings-row__desc">
            {t(mode === "shared" ? "settings.workflowsHonesty" : "settings.workflowsDesc")}
          </div>
        </div>
        {mode === "independent" && onWorkflowsEnabled && (
          <AgentSettingCheck
            checked={!!workflowsEnabled}
            onChange={onWorkflowsEnabled}
            ariaLabel={t("settings.workflows")}
          />
        )}
      </div>
      <div className="settings-row settings-row--stack">
        <WorkflowsDiscoveryBlock
          key={JSON.stringify([mode, projectPath])}
          onBack={onBack}
          locale={resolveLocale(locale)}
          projectPath={projectPath}
          sessionDataMode={mode}
          showToast={showSettingsToast}
        />
      </div>
    </div>
  );
}
