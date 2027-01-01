import { useState } from "react";
import { useComposerDraftMeta } from "@/hooks/useComposerDraft";
import { createT, type Locale } from "@/i18n";
import * as api from "@/lib/api";
import { getDraft, setDraft } from "@/lib/composerDraftStore";
import { isValidJavascriptWorkflowName, type WorkflowDefLike } from "@/lib/workflows";

type Props = {
  workflow: WorkflowDefLike;
  projectPath?: string | null;
  locale: Locale;
  disabled: boolean;
  onBack?: () => void;
  showToast?: (message: string, duration: number) => void;
};

/** A header check never imports the module. Only the user can submit a run. */
export function WorkflowFileActions({ workflow, projectPath, locale, disabled, onBack, showToast }: Props) {
  const t = createT(locale);
  const [status, setStatus] = useState<"idle" | "checking" | "valid" | "invalid" | "failed">("idle");
  const draft = useComposerDraftMeta();
  const { name, path } = workflow;
  if (!/\.js$/i.test(path)) {
    return <span className="settings-row__hint">{t("settings.workflows.legacyHint")}</span>;
  }

  const copyOnly = !onBack || draft.length > 0;
  const busy = disabled || status === "checking";
  const check = async () => {
    setStatus("checking");
    try {
      const result = await api.workflowsRun({ name, projectPath, mode: "metadata" });
      if (result.invokePath !== "local_metadata") {
        setStatus("failed");
        return;
      }
      setStatus(result.ok ? "valid" : "invalid");
    } catch {
      setStatus("failed");
    }
  };
  const prepare = async () => {
    const command = `/workflow ${name}`;
    // Recheck at click time. A draft can arrive while settings are open.
    if (!copyOnly && getDraft() === "") {
      setDraft(command);
      onBack();
      return;
    }
    try {
      await navigator.clipboard.writeText(command);
      showToast?.(t("message.copied"), 1800);
    } catch {
      showToast?.(t("smj.copyFailed"), 2800);
    }
  };

  return (
    <>
      <button type="button" className="btn btn--ghost btn--sm"
        disabled={busy} onClick={() => void check()}>
        {status === "checking" ? t("settings.workflows.scanning") : t("settings.workflows.checkHeader")}
      </button>
      <button type="button" className="btn btn--ghost btn--sm"
        disabled={busy || status === "invalid" || !isValidJavascriptWorkflowName(name)}
        title={`/workflow ${name}`} onClick={() => void prepare()}>
        {copyOnly ? t("chat.tool.copyCommand") : t("settings.workflows.useInChat")}
      </button>
      {status !== "idle" && status !== "checking" && (
        <span className="settings-row__hint" role="status">
          {t(status === "valid" ? "settings.workflows.headerOk" :
            status === "invalid" ? "settings.workflows.headerInvalid" : "settings.workflows.scanSoftFail")}
        </span>
      )}
    </>
  );
}
