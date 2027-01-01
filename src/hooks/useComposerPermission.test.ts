/** @vitest-environment jsdom */
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import * as api from "@/lib/api";
import type { AppDialog } from "@/lib/app/appDialogTypes";
import type { Project } from "@/lib/app/sidebarModels";
import type { ComposerPrefsScope } from "@/lib/grokCatalog";
import type { ViewFocus } from "@/lib/viewFocus";
import { useComposerPermission } from "./useComposerPermission";

vi.mock("@/lib/api", () => ({
  sessionSetPolicy: vi.fn(),
  composerPrefsResolve: vi.fn(),
  composerPrefsScopeSet: vi.fn(),
  listen: vi.fn(),
  isTauri: vi.fn(),
}));

const tr = createT("en");
const prefs = (permissionPolicy: string, source = "session"): api.ComposerPrefs => ({
  permissionPolicy, scope: "session", source, mode: "agent", modelId: "grok", effort: "high",
});
const project = (id: string, trusted = true): Project => ({
  id, name: id, path: "/" + id, pathOk: true, trusted,
});
const deferred = () => {
  let finish!: (result: api.ComposerPrefs) => void;
  const promise = new Promise<api.ComposerPrefs>((resolve) => { finish = resolve; });
  return { promise, finish };
};

function setup(id: string | null = null) {
  let view: ViewFocus = { sessionId: id, epoch: 1 };
  let dialog: AppDialog = null;
  const effortApplyRef = { current: Promise.resolve() };
  const showToastRef = { current: vi.fn() };
  const setPrefsScope = vi.fn();
  const currentViewFocus = () => view;
  const setAppDialog = (d: AppDialog) => { dialog = d; };
  const refreshProjects = vi.fn(async () => {});
  const { result, rerender, unmount } = renderHook(
    ({ activeProject, scope }: { activeProject: Project | null; scope: ComposerPrefsScope }) =>
      useComposerPermission({
        currentViewFocus, shellSessionId: view.sessionId, activeProject,
        prefsScope: scope, setPrefsScope, refreshProjects, effortApplyRef, setAppDialog, showToastRef, tr,
      }),
    { initialProps: { activeProject: project("a"), scope: "session" as ComposerPrefsScope } },
  );
  return {
    result, setPrefsScope, refreshProjects, unmount, toast: showToastRef.current, effortApplyRef,
    draft: (pid = "a") => result.current.draftPermission(view, pid),
    confirm() {
      if (dialog?.kind !== "confirm") throw new Error("expected confirmation");
      const d = dialog;
      dialog = null;
      act(() => { void d.onConfirm(); });
    },
    getDialog: () => dialog,
    switchTo(sessionId: string | null, pid = "a") {
      view = { sessionId, epoch: view.epoch + 1 };
      rerender({ activeProject: project(pid), scope: "session" });
    },
    changeProject(pid: string, trusted = true) {
      rerender({ activeProject: project(pid, trusted), scope: "session" });
    },
    changeScope(scope: ComposerPrefsScope) {
      rerender({ activeProject: project("a"), scope });
    },
    flush: () => act(async () => { await effortApplyRef.current; }),
    read: () => act(async () => { await result.current.resolvePrefs(); }),
  };
}

beforeEach(() => {
  vi.mocked(api.isTauri).mockReturnValue(true);
  vi.mocked(api.listen).mockResolvedValue(() => {});
  vi.mocked(api.composerPrefsResolve).mockResolvedValue(prefs("ask"));
});

afterEach(() => {
  cleanup();
  vi.resetAllMocks();
});

it("preserves an explicit draft across provider refreshes, never across workspaces or new drafts", async () => {
  const ui = setup();
  vi.mocked(api.sessionSetPolicy).mockResolvedValue(prefs("accept_edits", "draft"));
  act(() => ui.result.current.applyPermissionPolicy("accept_edits"));
  await ui.flush();
  expect(api.sessionSetPolicy).toHaveBeenCalledWith("accept_edits", { sessionId: null, projectId: "a", expectedScope: "session" });
  await ui.read();
  expect(ui.result.current.policy).toBe("accept_edits");
  expect(ui.draft()).toBe("accept_edits");
  expect(ui.draft("b")).toBeUndefined();
  const guard = ui.result.current.permissionGuard();
  ui.changeProject("b");
  expect(await guard()).toBe(false);
  expect(ui.result.current.policy).toBe("ask");
  ui.changeProject("a");
  expect(ui.draft()).toBeUndefined();
  act(() => ui.result.current.applyPermissionPolicy("accept_edits"));
  await ui.flush();
  ui.switchTo(null);
  expect(ui.draft()).toBeUndefined();
  expect(ui.result.current.policy).toBe("ask");
});

it("stamps only a host-designated draft, including a project override under global scope", async () => {
  const ui = setup();
  ui.changeScope("global");
  vi.mocked(api.sessionSetPolicy)
    .mockResolvedValueOnce({ ...prefs("auto", "global"), scope: "global" })
    .mockResolvedValueOnce({ ...prefs("ask", "draft"), scope: "global" });
  act(() => ui.result.current.applyPermissionPolicy("auto"));
  await ui.flush();
  expect(ui.result.current.policy).toBe("auto");
  expect(ui.draft()).toBeUndefined();
  act(() => ui.result.current.applyPermissionPolicy("ask"));
  await ui.flush();
  expect(ui.draft()).toBe("ask");
  ui.changeScope("project");
  expect(ui.draft()).toBe("ask");
});

it("ignores late preferences and honors only the host's effective value", async () => {
  const ui = setup("existing");
  const late = deferred();
  vi.mocked(api.composerPrefsResolve).mockReturnValueOnce(late.promise);
  const read = ui.result.current.resolvePrefs();
  vi.mocked(api.sessionSetPolicy).mockResolvedValueOnce(prefs("accept_edits"));
  act(() => ui.result.current.applyPermissionPolicy("auto"));
  expect(ui.result.current.policy).toBe("ask");
  await ui.flush();
  expect(api.sessionSetPolicy).toHaveBeenCalledWith("auto", { sessionId: "existing", projectId: "a", expectedScope: "session" });
  expect(ui.result.current.policy).toBe("accept_edits");
  late.finish(prefs("always_approve"));
  expect(await read).toBeNull();
  expect(ui.result.current.policy).toBe("accept_edits");
  expect(ui.draft()).toBeUndefined();
});

it("does not paint a previous chat's response onto another chat", async () => {
  const ui = setup("old");
  const late = deferred();
  vi.mocked(api.sessionSetPolicy).mockReturnValueOnce(late.promise);
  act(() => ui.result.current.applyPermissionPolicy("auto"));
  await act(async () => { await Promise.resolve(); });
  ui.switchTo("new", "b");
  late.finish(prefs("auto"));
  await ui.flush();
  expect(ui.result.current.policy).toBe("ask");
  expect(ui.toast).not.toHaveBeenCalled();
  await ui.read();
  expect(api.composerPrefsResolve).toHaveBeenLastCalledWith({ sessionId: "new", projectId: "b" });
});

it("waits for the preceding write and prevents a send if the narrower choice fails", async () => {
  const ui = setup("existing");
  const first = deferred();
  vi.mocked(api.sessionSetPolicy)
    .mockReturnValueOnce(first.promise)
    .mockRejectedValueOnce(new Error("permission write rejected"));
  vi.mocked(api.composerPrefsResolve).mockResolvedValue(prefs("auto"));
  act(() => {
    ui.result.current.applyPermissionPolicy("auto");
    ui.result.current.applyPermissionPolicy("ask");
  });
  const canSend = ui.result.current.permissionGuard();
  await act(async () => { await Promise.resolve(); });
  expect(api.sessionSetPolicy).toHaveBeenCalledTimes(1);
  first.finish(prefs("auto"));
  await ui.flush();
  expect(await canSend()).toBe(false);
  expect(ui.toast).toHaveBeenCalledWith("Error: permission write rejected", 4000);
  expect(ui.result.current.policy).toBe("auto");
});

it("keeps a send in its draft when another policy write starts during the send barrier", async () => {
  const ui = setup("existing");
  const canSend = ui.result.current.permissionGuard();
  vi.mocked(api.sessionSetPolicy).mockResolvedValueOnce(prefs("ask"));
  act(() => ui.result.current.applyPermissionPolicy("ask"));
  await ui.flush();
  expect(await canSend()).toBe(false);
  expect(await ui.result.current.permissionGuard()()).toBe(true);
});

it("uses the saved scope and does not change it if persistence fails", async () => {
  const ui = setup();
  vi.mocked(api.composerPrefsScopeSet)
    .mockResolvedValueOnce("project")
    .mockRejectedValueOnce(new Error("cannot write"));
  act(() => ui.result.current.applyPrefsScope("global"));
  expect(ui.setPrefsScope).not.toHaveBeenCalled();
  await ui.flush();
  expect(api.composerPrefsScopeSet).toHaveBeenCalledWith("global");
  expect(ui.setPrefsScope).toHaveBeenCalledWith("project");
  act(() => ui.result.current.applyPrefsScope("session"));
  await ui.flush();
  expect(ui.setPrefsScope).toHaveBeenCalledOnce();
  expect(ui.toast).toHaveBeenCalledWith("Error: cannot write", 4000);
});

it("requires both YOLO confirmations in one view and ignores cancelled draft writes", async () => {
  const ui = setup();
  const open = () => act(() => ui.result.current.applyPermissionPolicy("always_approve"));
  open();
  expect(ui.getDialog()).toMatchObject({ message: tr("policy.yoloConfirm"), danger: true });
  ui.confirm();
  expect(ui.getDialog()).toMatchObject({ message: tr("policy.yoloConfirm2"), danger: true });
  ui.switchTo(null);
  ui.confirm();
  await ui.flush();
  expect(api.sessionSetPolicy).not.toHaveBeenCalled();

  const late = deferred();
  vi.mocked(api.sessionSetPolicy).mockReturnValueOnce(late.promise);
  open();
  ui.confirm();
  ui.confirm();
  const canSend = ui.result.current.permissionGuard();
  await act(async () => { await Promise.resolve(); });
  expect(api.sessionSetPolicy).toHaveBeenCalledOnce();
  act(() => ui.result.current.cancelDraftPolicy());
  late.finish(prefs("always_approve", "draft"));
  await ui.flush();
  expect(await canSend()).toBe(false);
  expect(ui.draft()).toBeUndefined();
  expect(ui.result.current.policy).toBe("ask");
});

it("clears a confirmed draft on cancellation and keeps untrusted and mirror views read-only", async () => {
  const ui = setup();
  vi.mocked(api.sessionSetPolicy).mockResolvedValueOnce(prefs("auto", "draft"));
  act(() => ui.result.current.applyPermissionPolicy("auto"));
  await ui.flush();
  expect(ui.draft()).toBe("auto");
  await act(async () => { ui.result.current.cancelDraftPolicy(); });
  expect(ui.draft()).toBeUndefined();
  ui.changeProject("b", false);
  act(() => ui.result.current.applyPermissionPolicy("always_approve"));
  expect(ui.getDialog()).toBeNull();
  expect(ui.result.current.policy).toBe("ask");
  vi.mocked(api.isTauri).mockReturnValue(false);
  ui.changeProject("a");
  act(() => ui.result.current.applyPermissionPolicy("auto"));
  expect(api.sessionSetPolicy).toHaveBeenCalledOnce();
  expect(ui.toast).toHaveBeenLastCalledWith(tr("mirror.unsupported"), 4000);
});

function changed() {
  const call = vi.mocked(api.listen).mock.calls.find(([event]) => event === "session://permission-policy-changed");
  if (!call) throw new Error("missing permission subscription");
  call[1](undefined);
}

it.each(["global", "project"] as const)("edits the %s default without overwriting the current session", async (scope) => {
  const ui = setup("edited-before");
  ui.changeScope(scope);
  vi.mocked(api.composerPrefsResolve).mockResolvedValue({
    ...prefs("accept_edits"), scope, scopePermissionPolicy: "always_approve",
  });
  await ui.read();
  expect(ui.result.current.settingsPolicy).toBe("always_approve");
  expect(ui.result.current.policy).toBe("accept_edits");
  vi.mocked(api.sessionSetPolicy).mockResolvedValue({ ...prefs("ask", scope), scope });
  vi.mocked(api.composerPrefsResolve).mockResolvedValue({
    ...prefs("accept_edits"), scope, scopePermissionPolicy: "ask",
  });
  act(() => ui.result.current.applySettingsPermission("ask"));
  await ui.flush();
  expect(api.sessionSetPolicy).toHaveBeenCalledWith("ask", {
    projectId: scope === "global" ? null : "a", sessionId: null, expectedScope: scope,
  });
  expect(ui.result.current.settingsPolicy).toBe("ask");
  expect(ui.result.current.policy).toBe("accept_edits");
});

it("refreshes a detached window and its project checks, preserving an explicit draft", async () => {
  const ui = setup();
  vi.mocked(api.sessionSetPolicy).mockResolvedValue(prefs("ask", "draft"));
  act(() => ui.result.current.applyPermissionPolicy("ask"));
  await ui.flush();
  vi.mocked(api.composerPrefsResolve).mockResolvedValue({
    ...prefs("always_approve"), scope: "global", scopePermissionPolicy: "always_approve",
  });
  await act(async () => changed());
  expect(ui.refreshProjects).toHaveBeenCalledOnce();
  expect(ui.setPrefsScope).toHaveBeenCalledWith("global");
  ui.changeScope("global");
  expect(ui.result.current.policy).toBe("ask");
  expect(ui.result.current.settingsPolicy).toBe("always_approve");
  expect(ui.draft()).toBe("ask");
});

it("blocks a send during a remote permission change and ignores the old view after navigation", async () => {
  const ui = setup("other");
  await ui.read();
  const gate = deferred();
  vi.mocked(api.composerPrefsResolve).mockReturnValueOnce(gate.promise);
  act(changed);
  const allowed = ui.result.current.permissionGuard()();
  await act(async () => { gate.finish(prefs("auto")); });
  expect(await allowed).toBe(false);
  expect(ui.result.current.policy).toBe("auto");
  const prior = deferred();
  vi.mocked(api.composerPrefsResolve).mockReturnValueOnce(prior.promise);
  act(changed);
  ui.switchTo("new");
  await act(async () => { prior.finish(prefs("always_approve")); });
  expect(ui.result.current.policy).toBe("ask");
  expect(await ui.result.current.permissionGuard()()).toBe(true);
});

it("reports a rejected stale scope, reads the current choice and does not retry the write", async () => {
  const ui = setup("chat");
  vi.mocked(api.sessionSetPolicy).mockRejectedValueOnce("composer_scope_changed");
  vi.mocked(api.composerPrefsResolve).mockResolvedValue({ ...prefs("ask"), scope: "project" });
  act(() => ui.result.current.applyPermissionPolicy("accept_edits"));
  const guard = ui.result.current.permissionGuard();
  await ui.flush();
  expect(await guard()).toBe(false);
  expect(api.sessionSetPolicy).toHaveBeenCalledOnce();
  expect(ui.toast).toHaveBeenCalledWith(tr("settings.prefsScopeChanged"), 4000);
  expect(ui.setPrefsScope).toHaveBeenCalledWith("project");
});

it("releases a late permission listener and ignores any already dispatched events on unmount", async () => {
  const stop = vi.fn();
  let ready!: (fn: () => void) => void;
  vi.mocked(api.listen).mockReturnValueOnce(new Promise((resolve) => { ready = resolve; }));
  const ui = setup("chat");
  ui.unmount();
  await act(async () => { changed(); ready(stop); });
  expect(stop).toHaveBeenCalledOnce();
  expect(ui.refreshProjects).not.toHaveBeenCalled();
  expect(api.composerPrefsResolve).not.toHaveBeenCalled();
});

it("keeps text in the composer if another window changed policy while the provider was switching", async () => {
  const ui = setup("other");
  await ui.read();
  const afterProviderSwitch = ui.result.current.permissionGuard();
  vi.mocked(api.composerPrefsResolve).mockResolvedValue(prefs("always_approve"));
  await act(async () => changed());
  expect(await afterProviderSwitch()).toBe(false);
  expect(ui.result.current.policy).toBe("always_approve");
  expect(await ui.result.current.permissionGuard()()).toBe(true);
});
