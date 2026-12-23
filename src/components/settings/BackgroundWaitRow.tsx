import { useEffect, useRef, useState } from "react";
import { IconChevronDown, IconChevronRight } from "@/components/icons";
import { Select } from "@/components/Select";
import {
  DEFAULT_BACKGROUND_WAIT_TIMEOUT_SEC,
  MAX_BACKGROUND_WAIT_TIMEOUT_SEC,
  MIN_BACKGROUND_WAIT_TIMEOUT_SEC,
  normalizeBackgroundWaitPolicy,
  normalizeBackgroundWaitTimeoutSec,
} from "@/lib/backgroundWaitPolicy";
import { useSettingsModel } from "@/providers/SettingsModelContext";

/** Headless jobs only. Keep the saved mode visible while the details are folded. */
export function BackgroundWaitRow() {
  const {
    t,
    rowHighlight,
    backgroundWaitPolicy,
    backgroundWaitTimeoutSec,
    onBackgroundWaitPolicy,
    onBackgroundWaitTimeoutSec,
  } = useSettingsModel();
  const details = useRef<HTMLDetailsElement>(null);
  const [open, setOpen] = useState(false);
  const highlight = rowHighlight("settings-anchor-backgroundWait");
  useEffect(() => {
    // Search highlights expire. Leave the disclosure open while the user edits.
    if (highlight && details.current) details.current.open = true;
  }, [highlight]);

  if (!onBackgroundWaitPolicy) return null;
  const policy = normalizeBackgroundWaitPolicy(backgroundWaitPolicy);
  const timeout = normalizeBackgroundWaitTimeoutSec(
    backgroundWaitTimeoutSec && backgroundWaitTimeoutSec > 0
      ? backgroundWaitTimeoutSec
      : DEFAULT_BACKGROUND_WAIT_TIMEOUT_SEC,
  );
  const labels = {
    wait: t("settings.backgroundWait.wait"),
    no_wait: t("settings.backgroundWait.noWait"),
    timeout: t("settings.backgroundWait.timeout"),
  };

  return (
    <details
      ref={details}
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary
        id="settings-anchor-backgroundWait"
        className={"settings-row fold__summary" + highlight}
      >
        <span className="settings-row__label">
          {open ? <IconChevronDown size={16} /> : <IconChevronRight size={16} />}
          {t("settings.backgroundWaitPolicy")}
        </span>
        {!open && <span>{labels[policy]}</span>}
      </summary>
      <div className="settings-row settings-row--stack">
        <div className="settings-row__desc">
          {t("settings.backgroundWaitPolicyDesc")}
        </div>
        <Select
          aria-label={t("settings.backgroundWaitPolicy")}
          value={policy}
          onChange={(value) => {
            if (value !== policy) onBackgroundWaitPolicy(value);
          }}
          options={Object.entries(labels).map(([value, label]) => ({
            value,
            label,
          }))}
        />
        {policy === "timeout" && onBackgroundWaitTimeoutSec ? (
          <>
            <div className="settings-row__text">
              <div className="settings-row__label">
                {t("settings.backgroundWaitTimeout")}
              </div>
              <div className="settings-row__desc">
                {t("settings.backgroundWaitTimeoutDesc")}
              </div>
            </div>
            <input
              key={timeout}
              className="settings-input"
              type="number"
              min={MIN_BACKGROUND_WAIT_TIMEOUT_SEC}
              max={MAX_BACKGROUND_WAIT_TIMEOUT_SEC}
              step={1}
              defaultValue={timeout}
              aria-label={t("settings.backgroundWaitTimeout")}
              onBlur={({ currentTarget: input }) => {
                // A write soft-respawns agents. Commit once per edit, never per digit.
                const next =
                  input.value === ""
                    ? timeout
                    : normalizeBackgroundWaitTimeoutSec(input.value);
                input.value = String(next);
                if (next !== timeout) onBackgroundWaitTimeoutSec(next);
              }}
              onKeyDown={(event) => {
                if (event.key !== "Enter" && event.key !== "Escape") return;
                event.preventDefault();
                event.stopPropagation();
                if (event.key === "Escape") {
                  event.currentTarget.value = String(timeout);
                }
                event.currentTarget.blur();
              }}
            />
          </>
        ) : null}
      </div>
    </details>
  );
}
