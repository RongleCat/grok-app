import { useCallback, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import type { createT } from "@/i18n";
import * as api from "@/lib/api";
import type { AppDialog } from "@/lib/app/appDialogTypes";
import { isGeneralProject, type Project } from "@/lib/app/sidebarModels";
import { queueComposerPreferenceApply } from "@/lib/composerPrefsBarrier";
import {
  isValidPolicy,
  isValidPrefsScope,
  type ComposerPrefsScope,
  type PermissionPolicyId,
} from "@/lib/grokCatalog";
import type { ViewFocus } from "@/lib/viewFocus";

type PermissionTarget = ViewFocus & {
  projectId: string | null;
  scope: ComposerPrefsScope;
  trusted: boolean;
};

type Choice = { target: PermissionTarget; policy: PermissionPolicyId };

type Options = {
  activeProject: Project | null;
  shellSessionId: string | null;
  currentViewFocus: () => ViewFocus;
  prefsScope: ComposerPrefsScope;
  setPrefsScope: (scope: ComposerPrefsScope) => void;
  effortApplyRef: RefObject<Promise<void>>;
  setAppDialog: (dialog: AppDialog) => void;
  tr: ReturnType<typeof createT>;
  showToastRef: RefObject<(message: string, ms?: number) => void>;
};

/** The viewed chat owns permission changes. A draft has an epoch but no host id. */
export function useComposerPermission({
  activeProject, shellSessionId, currentViewFocus, prefsScope, setPrefsScope,
  effortApplyRef, setAppDialog, tr, showToastRef,
}: Options) {
  const { sessionId: viewing, epoch } = currentViewFocus();
  const sessionId = viewing ?? shellSessionId;
  const project = isGeneralProject(activeProject) ? null : activeProject;
  const projectId = project?.id ?? null;
  const trusted = project?.trusted !== false;
  const target = useMemo<PermissionTarget>(
    () => ({ sessionId, epoch, projectId, scope: prefsScope, trusted }),
    [sessionId, epoch, projectId, prefsScope, trusted],
  );
  const current = useRef<PermissionTarget | null>(target);
  const draft = useRef<Choice | null>(null);
  const [confirmed, setConfirmed] = useState<Choice | null>(null);
  const read = useRef(0);
  const writeVersion = useRef(0);
  const cancellation = useRef(0);
  const pending = useRef<Promise<boolean> | null>(null);

  useLayoutEffect(() => {
    current.current = target;
    return () => {
      current.current = null;
      draft.current = null;
      cancellation.current++;
    };
  }, [target]);

  const stillHere = useCallback(() => {
    const view = currentViewFocus();
    return current.current === target && view.epoch === target.epoch && view.sessionId === target.sessionId;
  }, [currentViewFocus, target]);

  // Share the existing context read with the model selector. A provider
  // refresh can finish after either a policy write or a change of view.
  const resolvePrefs = useCallback(async () => {
    if (!stillHere()) return null;
    const request = ++read.current;
    if (pending.current) await pending.current;
    if (!stillHere() || request !== read.current) return null;
    const prefs = await api.composerPrefsResolve({ projectId, sessionId });
    if (!stillHere() || request !== read.current) return null;
    const policy = isValidPolicy(prefs.permissionPolicy) ? prefs.permissionPolicy : "ask";
    if (!draft.current) setConfirmed({ target, policy });
    return prefs;
  }, [projectId, sessionId, stillHere, target]);

  // Order writes with provider and effort changes. A send already waiting
  // on a failed permission change must not proceed with the previous policy.
  const queueWrite = useCallback((write: () => Promise<void>) => {
    read.current++;
    writeVersion.current++;
    let ok = true;
    const applied = queueComposerPreferenceApply(effortApplyRef.current, write, (error) => {
      ok = false;
      if (stillHere()) showToastRef.current(String(error), 4000);
    });
    effortApplyRef.current = applied;
    const result = applied.then(() => ok);
    pending.current = result;
    void result.then(() => {
      if (pending.current !== result) return;
      pending.current = null;
      if (!ok && stillHere()) void resolvePrefs().catch(() => {});
    });
  }, [effortApplyRef, resolvePrefs, showToastRef, stillHere]);

  // Advanced config can finish saving after the user opened another chat.
  // Re-read that view's effective policy, including narrower overrides.
  const latestResolve = useRef(resolvePrefs);
  useLayoutEffect(() => { latestResolve.current = resolvePrefs; }, [resolvePrefs]);
  const refreshPolicy = useCallback(() => {
    void latestResolve.current().catch((error) => showToastRef.current(String(error), 4000));
  }, [showToastRef]);

  const confirmYolo = useCallback((commit: () => void, valid: () => boolean = () => true) => {
    setAppDialog({
      kind: "confirm", danger: true, title: tr("policy.always_approve"),
      message: tr("policy.yoloConfirm"), confirmLabel: tr("common.confirm"),
      onConfirm: () => {
        if (!valid()) return;
        setAppDialog({
          kind: "confirm", danger: true, title: tr("policy.always_approve"),
          message: tr("policy.yoloConfirm2"), confirmLabel: tr("policy.short.always_approve"),
          onConfirm: () => { if (valid()) commit(); },
        });
      },
    });
  }, [setAppDialog, tr]);

  const applyPermissionPolicy = useCallback((next: PermissionPolicyId) => {
    if (!isValidPolicy(next) || !stillHere()) return;
    if (!api.isTauri()) {
      showToastRef.current(tr("mirror.unsupported"), 4000);
      return;
    }
    if (!target.trusted && next !== "ask") {
      showToastRef.current(tr("project.trustFirst", { name: activeProject?.name ?? "" }), 4000);
      return;
    }
    const token = cancellation.current;
    const relevant = () => stillHere() && token === cancellation.current;
    const commit = () => {
      if (!relevant()) return;
      queueWrite(async () => {
        if (!relevant()) return;
        const prefs = await api.sessionSetPolicy(next, { projectId, sessionId });
        if (!relevant()) return;
        if (!prefs || !isValidPolicy(prefs.permissionPolicy)) throw new Error(tr("session.promptError.host"));
        const choice = { target, policy: prefs.permissionPolicy };
        draft.current = !sessionId && prefs.source === "draft" ? choice : null;
        setConfirmed(choice);
      });
    };
    if (next === "always_approve") confirmYolo(commit, relevant);
    else commit();
  }, [activeProject?.name, confirmYolo, projectId, queueWrite, sessionId, showToastRef, stillHere, target, tr]);

  const applyPrefsScope = useCallback((scope: ComposerPrefsScope) => {
    if (!isValidPrefsScope(scope)) return;
    queueWrite(async () => {
      const settings = await api.settingsGet();
      const saved = await api.settingsSet({ ...settings, composerPrefsScope: scope });
      const effective = saved.composerPrefsScope ?? scope;
      if (isValidPrefsScope(effective)) setPrefsScope(effective);
    });
  }, [queueWrite, setPrefsScope]);

  const cancelDraftPolicy = useCallback(() => {
    if (sessionId || !stillHere()) return;
    cancellation.current++;
    if (!draft.current) return;
    draft.current = null;
    setConfirmed(null);
    void resolvePrefs().catch(() => {});
  }, [resolvePrefs, sessionId, stillHere]);

  return {
    policy: trusted && confirmed?.target === target ? confirmed.policy : "ask",
    applyPermissionPolicy,
    confirmYolo,
    refreshPolicy,
    applyPrefsScope,
    resolvePrefs,
    cancelDraftPolicy,
    // A workspace change on an unsent draft can keep both the id and epoch.
    permissionGuard() {
      const token = cancellation.current;
      const version = writeVersion.current;
      const result = pending.current;
      // A new permission choice can arrive while the send waits on a
      // provider switch. Leave that text in the draft for the user to retry.
      return async () => (!result || await result) && version === writeVersion.current &&
        token === cancellation.current && stillHere();
    },
    draftPermission(view: ViewFocus, project: string | null) {
      const choice = draft.current;
      if (!choice || choice.target !== target || !stillHere() || view.sessionId ||
          view.epoch !== epoch || project !== projectId) return undefined;
      return choice.policy;
    },
  };
}
