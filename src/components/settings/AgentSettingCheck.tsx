import { useState } from "react";
import { useSettingsModel } from "@/providers/SettingsModelContext";
import { UiCheck } from "./shared";

/** Display only committed values and prevent double clicks during a host write. */
export function AgentSettingCheck({ checked, ariaLabel, onChange }: {
  checked: boolean;
  ariaLabel: string;
  onChange: (next: boolean) => void | Promise<void>;
}) {
  const { t, showSettingsToast } = useSettingsModel();
  const [saving, setSaving] = useState(false);
  return (
    <UiCheck
      checked={checked}
      ariaLabel={ariaLabel}
      disabled={saving}
      onChange={async (next) => {
        setSaving(true);
        try {
          await onChange(next);
        } catch {
          showSettingsToast(t("settings.agentSaveFailed", { setting: ariaLabel }), 4500);
        } finally {
          setSaving(false);
        }
      }}
    />
  );
}
