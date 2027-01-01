import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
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
  trusted: boolean;
};

type Choice = { target: PermissionTarget; policy: PermissionPolicyId; scopePolicy: PermissionPolicyId };

function fromPrefs(target: PermissionTarget, prefs: api.ComposerPrefs): Choice {
  const policy = isValidPolicy(prefs.permissionPolicy) ? prefs.permissionPolicy : "ask";
  const scoped = prefs.scopePermissionPolicy;
  return { target, policy, scopePolicy: scoped && isValidPolicy(scoped) ? scoped : policy };
}

type Options = {
  activeProject: Project | null;
  shellSessionId: string | null;
  currentViewFocus: () => ViewFocus;
  prefsScope: ComposerPrefsScope;
  setPrefsScope: (scope: ComposerPrefsScope) => void;
  refreshProjects?: () => Promise<void>;
  effortApplyRef: RefObject<Promise<void>>;
  setAppDialog: (dialog: AppDialog) => void;
  tr: ReturnType<typeof createT>;
  showToastRef: RefObject<(message: string, ms?: number) => void>;
};

/** The viewed chat owns permission changes. A draft has an epoch but no host id. */
export function useComposerPermission({
  activeProject, shellSessionId, currentViewFocus, prefsScope, setPrefsScope,
  effortApplyRef, setAppDialog, tr, showToastRef, refreshProjects,
}: Options) {
  const { sessionId: viewing, epoch } = currentViewFocus();
  const sessionId = viewing ?? shellSessionId;
  const project = isGeneralProject(activeProject) ? null : activeProject;
  const projectId = project?.id ?? null;
  const trusted = project?.trusted !== false;
  const target = useMemo<PermissionTarget>(
    () => ({ sessionId, epoch, projectId, trusted }),
    [sessionId, epoch, projectId, trusted],
  );
  const current = useRef<PermissionTarget | null>(target);
  const draft = useRef<Choice | null>(null);
  const effective = useRef<Choice | null>(null);
  const [confirmed, setConfirmed] = useState<Choice | null>(null);
  const read = useRef(0);
  const writeVersion = useRef(0);
  const cancellation = useRef(0);
  const pending = useRef<Promise<boolean> | null>(null);
  const scopeRef = useRef(prefsScope);
  const refreshing = useRef<Promise<api.ComposerPrefs | null> | null>(null);

  useLayoutEffect(() => {
    scopeRef.current = prefsScope;
    cancellation.current++;
  }, [prefsScope]);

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
    if (isValidPrefsScope(prefs.scope) && prefs.scope !== scopeRef.current) {
      scopeRef.current = prefs.scope;
      setPrefsScope(prefs.scope);
    }
    // A draft is a choice for this future chat, even if a second window
    // changes where defaults will be stored.
    const next = fromPrefs(target, prefs);
    if (draft.current) {
      next.policy = draft.current.policy;
      if (prefs.scope === "session") next.scopePolicy = next.policy;
    }
    effective.current = next;
    setConfirmed(next);
    return prefs;
  }, [projectId, sessionId, stillHere, target, setPrefsScope]);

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
  const latest = useRef({ resolvePrefs, refreshProjects });
  useLayoutEffect(() => { latest.current = { resolvePrefs, refreshProjects }; });
  const refreshPolicy = useCallback(() => {
    const request = latest.current.resolvePrefs();
    refreshing.current = request;
    void request.catch((error) => showToastRef.current(String(error), 4000)).finally(() => {
      if (refreshing.current === request) refreshing.current = null;
    });
  }, [showToastRef]);

  useEffect(() => {
    if (!api.isTauri()) return;
    let stopped = false;
    const registration = api.listen("session://permission-policy-changed", () => {
      if (stopped) return;
      refreshPolicy();
      void latest.current.refreshProjects?.();
    }).catch((error) => {
      if (!stopped) showToastRef.current(String(error), 4000);
    });
    return () => {
      stopped = true;
      void registration.then((stop) => stop?.()).catch(console.warn);
    };
  }, [refreshPolicy, showToastRef]);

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

  const applyPermissionPolicy = useCallback((next: PermissionPolicyId, settings = false) => {
    if (!isValidPolicy(next) || !stillHere()) return;
    if (!api.isTauri()) {
      showToastRef.current(tr("mirror.unsupported"), 4000);
      return;
    }
    const globalDefault = settings && prefsScope === "global";
    const broaderDefault = settings && prefsScope !== "session";
    if (!globalDefault && !target.trusted && next !== "ask") {
      showToastRef.current(tr("project.trustFirst", { name: activeProject?.name ?? "" }), 4000);
      return;
    }
    const token = cancellation.current;
    const relevant = () => stillHere() && token === cancellation.current && scopeRef.current === prefsScope;
    const commit = () => {
      if (!relevant()) return;
      queueWrite(async () => {
        if (!relevant()) return;
        const prefs = await api.sessionSetPolicy(next, {
          projectId: globalDefault ? null : projectId,
          sessionId: broaderDefault ? null : sessionId,
          expectedScope: prefsScope,
        }).catch((error) => {
          if (String(error) === "composer_scope_changed") throw tr("settings.prefsScopeChanged");
          throw error;
        });
        if (!relevant()) return;
        if (!prefs || !isValidPolicy(prefs.permissionPolicy)) throw new Error(tr("session.promptError.host"));
        if (broaderDefault) {
          // The saved default can differ from the active chat's policy.
          // Read this window's own target after the write queue drains.
          refreshPolicy();
          return;
        }
        const choice = fromPrefs(target, prefs);
        draft.current = !sessionId && prefs.source === "draft" ? choice : null;
        effective.current = choice;
        setConfirmed(choice);
      });
    };
    if (next === "always_approve") confirmYolo(commit, relevant);
    else commit();
  }, [activeProject?.name, confirmYolo, prefsScope, projectId, queueWrite, refreshPolicy, sessionId, showToastRef, stillHere, target, tr]);

  const applyPrefsScope = useCallback((scope: ComposerPrefsScope) => {
    if (!isValidPrefsScope(scope)) return;
    queueWrite(async () => {
      const effective = await api.composerPrefsScopeSet(scope);
      if (isValidPrefsScope(effective)) setPrefsScope(effective);
    });
  }, [queueWrite, setPrefsScope]);

  const cancelDraftPolicy = useCallback(() => {
    if (sessionId || !stillHere()) return;
    cancellation.current++;
    if (!draft.current) return;
    draft.current = null;
    effective.current = null;
    setConfirmed(null);
    void resolvePrefs().catch(() => {});
  }, [resolvePrefs, sessionId, stillHere]);

  return {
    policy: trusted && confirmed?.target === target ? confirmed.policy : "ask",
    settingsPolicy: confirmed?.target === target ? confirmed.scopePolicy : "ask",
    applySettingsPermission: (next: PermissionPolicyId) => applyPermissionPolicy(next, true),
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
      return async () => {
        if (result && !(await result)) return false;
        const sync = refreshing.current;
        if (sync) {
          const prefs = await sync.catch(() => null);
          if (!prefs || (refreshing.current && refreshing.current !== sync)) return false;
        }
        // The change can also have finished while the provider barrier was
        // pending, before the send calls this guard.
        if (!result && effective.current?.target === target && effective.current.policy !== confirmed?.policy) return false;
        return version === writeVersion.current && token === cancellation.current && stillHere();
      };
    },
    draftPermission(view: ViewFocus, project: string | null) {
      const choice = draft.current;
      if (!choice || choice.target !== target || !stillHere() || view.sessionId ||
          view.epoch !== epoch || project !== projectId) return undefined;
      return choice.policy;
    },
  };
}
