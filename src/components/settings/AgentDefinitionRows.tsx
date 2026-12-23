import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { IconChevronDown, IconChevronRight } from "@/components/icons";
import { parseAgentsJson } from "@/lib/agentsJson";
import * as api from "@/lib/api";
import { useSettingsModel } from "@/providers/SettingsModelContext";

function AgentDefinitionRow({
  id, label, summary, description, error, children,
}: {
  id: string;
  label: string;
  summary?: string;
  description: string;
  error?: string | null;
  children: ReactNode;
}) {
  const { rowHighlight } = useSettingsModel();
  const highlight = rowHighlight(id);
  const [open, setOpen] = useState(!!highlight || !!error);
  useEffect(() => {
    // A search hit expires while editing. A failed save may arrive after closing.
    if (highlight || error) setOpen(true);
  }, [highlight, error]);

  return (
    <>
      <button
        id={id}
        type="button"
        className={"settings-row fold__summary settings-agent-definition__toggle" + highlight}
        aria-expanded={open}
        aria-controls={`${id}-editor`}
        onClick={() => setOpen(!open)}
      >
        <span className="settings-row__label">
          {open ? <IconChevronDown size={16} /> : <IconChevronRight size={16} />}
          {label}
        </span>
        {!open && summary && (
          <span className="settings-agent-definition__summary">{summary}</span>
        )}
      </button>
      <div id={`${id}-editor`} hidden={!open}>
        <div className="settings-row settings-row--stack">
          <div className="settings-row__desc">{description}</div>
          {children}
        </div>
      </div>
    </>
  );
}

export function AgentProfileRow() {
  const { t, agentProfilePath = "", onAgentProfilePath, onAgentProfilePathCommit } =
    useSettingsModel();
  const beforeEdit = useRef("");
  if (!onAgentProfilePath) return null;

  const commit = (path: string) => {
    const next = path.trim();
    onAgentProfilePath(next);
    onAgentProfilePathCommit?.(next);
  };
  return (
    <AgentDefinitionRow
      id="settings-anchor-agentProfilePath"
      label={t("settings.agentProfilePath")}
      description={t("settings.agentProfilePathDesc")}
      summary={agentProfilePath.trim().split(/[\\/]/).pop()}
    >
      <input
        className="settings-input"
        value={agentProfilePath}
        placeholder={t("settings.agentProfilePathPlaceholder")}
        onChange={(e) => onAgentProfilePath(e.target.value)}
        onFocus={(e) => { beforeEdit.current = e.currentTarget.value; }}
        onBlur={(e) => {
          if (e.currentTarget.value !== beforeEdit.current) commit(e.currentTarget.value);
        }}
        spellCheck={false}
        autoComplete="off"
        aria-label={t("settings.agentProfilePath")}
      />
      <div className="settings-row__actions">
        <button
          type="button"
          className="btn btn--ghost btn--sm"
          onClick={() => {
            void api.pickAgentProfile().then((path) => { if (path) commit(path); });
          }}
        >
          {t("settings.agentProfilePathBrowse")}
        </button>
        {agentProfilePath && (
          <button type="button" className="btn btn--ghost btn--sm" onClick={() => commit("")}>
            {t("settings.agentProfilePathClear")}
          </button>
        )}
      </div>
    </AgentDefinitionRow>
  );
}

export function AgentsJsonRow() {
  const {
    t, agentsJson = "", agentsJsonError, agentsJsonSaving,
    onAgentsJson, onAgentsJsonCommit, setAgentsJsonError, setAgentsJsonSaving,
  } = useSettingsModel();
  const [dirty, setDirty] = useState(false);
  const parsed = useMemo(() => parseAgentsJson(agentsJson), [agentsJson]);
  if (!onAgentsJson) return null;

  const summary = agentsJsonSaving ? t("resources.saving")
    : dirty || agentsJsonError || !parsed.ok ? t("resources.unsaved")
    : parsed.value ? t("inspect.section.agents", { n: Object.keys(parsed.value).length })
    : undefined;

  const save = async (next: string) => {
    setAgentsJsonError(null);
    setAgentsJsonSaving(true);
    try {
      await onAgentsJsonCommit?.(next);
      onAgentsJson(next);
      setDirty(false);
    } catch (error) {
      // The commit callback can update the parent before persisting to disk.
      onAgentsJson(agentsJson);
      setAgentsJsonError(String(error || t("settings.agentsJsonInvalid")));
    } finally {
      setAgentsJsonSaving(false);
    }
  };

  return (
    <AgentDefinitionRow
      id="settings-anchor-agentsJson"
      label={t("settings.agentsJson")}
      description={t("settings.agentsJsonDesc")}
      summary={summary}
      error={agentsJsonError}
    >
      <textarea
        className="settings-input settings-agents-json__textarea"
        value={agentsJson}
        readOnly={agentsJsonSaving}
        placeholder={t("settings.agentsJsonPlaceholder")}
        onChange={(e) => {
          setAgentsJsonError(null);
          setDirty(true);
          onAgentsJson(e.target.value);
        }}
        rows={6}
        spellCheck={false}
        autoComplete="off"
        autoCorrect="off"
        autoCapitalize="off"
        aria-label={t("settings.agentsJson")}
        aria-invalid={agentsJsonError ? true : undefined}
      />
      {agentsJsonError && (
        <div className="settings-row__hint is-danger" role="alert">{agentsJsonError}</div>
      )}
      <div className="settings-row__actions">
        <button
          type="button"
          className="btn btn--ghost btn--sm"
          disabled={agentsJsonSaving}
          onClick={() => {
            if (parsed.ok) void save(parsed.normalized);
            else setAgentsJsonError(t("settings.agentsJsonInvalid"));
          }}
        >
          {t("settings.agentsJsonApply")}
        </button>
        {agentsJson && (
          <button
            type="button"
            className="btn btn--ghost btn--sm"
            disabled={agentsJsonSaving}
            onClick={() => void save("")}
          >
            {t("settings.agentsJsonClear")}
          </button>
        )}
      </div>
    </AgentDefinitionRow>
  );
}
