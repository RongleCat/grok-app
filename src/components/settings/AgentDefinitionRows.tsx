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
  const revision = useRef(0);
  const [saving, setSaving] = useState(false);
  const [failure, setFailure] = useState<{ message: string; retryPath?: string } | null>(null);
  if (!onAgentProfilePath) return null;

  const commit = async (path: string) => {
    const write = ++revision.current;
    const next = path.trim();
    setSaving(true);
    setFailure(null);
    try {
      await onAgentProfilePathCommit?.(next);
      // A Clear click can follow blur before the first write completes.
      if (write !== revision.current) return;
      beforeEdit.current = next;
      onAgentProfilePath(next);
    } catch (error) {
      if (write === revision.current) {
        setFailure({ message: String(error || t("error.deck.generic.problem")), retryPath: next });
      }
    } finally {
      if (write === revision.current) setSaving(false);
    }
  };
  const browse = async () => {
    try {
      const path = await api.pickAgentProfile();
      if (!path) return;
      // Keep the selected file visible for correction if persisting it fails.
      onAgentProfilePath(path);
      await commit(path);
    } catch (error) {
      setFailure({ message: String(error || t("error.deck.generic.problem")) });
    }
  };
  const retryPath = failure?.retryPath;
  const summary = saving ? t("resources.saving")
    : retryPath !== undefined ? t("resources.unsaved")
    : agentProfilePath.trim().split(/[\\/]/).pop();
  return (
    <AgentDefinitionRow
      id="settings-anchor-agentProfilePath"
      label={t("settings.agentProfilePath")}
      description={t("settings.agentProfilePathDesc")}
      summary={summary}
      error={failure?.message}
    >
      <input
        className="settings-input"
        value={agentProfilePath}
        readOnly={saving}
        placeholder={t("settings.agentProfilePathPlaceholder")}
        onChange={(e) => {
          setFailure(null);
          onAgentProfilePath(e.target.value);
        }}
        onFocus={(e) => { beforeEdit.current = e.currentTarget.value; }}
        onBlur={(e) => {
          if (e.currentTarget.value !== beforeEdit.current) void commit(e.currentTarget.value);
        }}
        spellCheck={false}
        autoComplete="off"
        aria-label={t("settings.agentProfilePath")}
        aria-describedby={failure ? "agent-profile-error" : undefined}
      />
      {failure && (
        <div className="settings-row__hint is-danger" role="alert" id="agent-profile-error">
          {failure.message}
        </div>
      )}
      <div className="settings-row__actions">
        {retryPath !== undefined && (
          <button type="button" className="btn btn--ghost btn--sm" onClick={() => void commit(retryPath)}>
            {t("error.action.retry")}
          </button>
        )}
        <button
          type="button"
          className="btn btn--ghost btn--sm"
          onClick={() => void browse()}
        >
          {t("settings.agentProfilePathBrowse")}
        </button>
        {agentProfilePath && (
          <button type="button" className="btn btn--ghost btn--sm" onClick={() => void commit("")}>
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
      setAgentsJsonError(String(error || t("error.deck.generic.problem")));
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
        aria-describedby={agentsJsonError ? "agents-json-error" : undefined}
      />
      {agentsJsonError && (
        <div className="settings-row__hint is-danger" role="alert" id="agents-json-error">{agentsJsonError}</div>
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
