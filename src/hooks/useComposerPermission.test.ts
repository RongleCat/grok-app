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
  settingsGet: vi.fn(),
  settingsSet: vi.fn(),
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
  const { result, rerender } = renderHook(
    ({ activeProject, scope }: { activeProject: Project | null; scope: ComposerPrefsScope }) =>
      useComposerPermission({
        currentViewFocus, shellSessionId: view.sessionId, activeProject,
        prefsScope: scope, setPrefsScope, effortApplyRef, setAppDialog, showToastRef, tr,
      }),
    { initialProps: { activeProject: project("a"), scope: "session" as ComposerPrefsScope } },
  );
  return {
    result, setPrefsScope, toast: showToastRef.current, effortApplyRef,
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
  expect(api.sessionSetPolicy).toHaveBeenCalledWith("accept_edits", { sessionId: null, projectId: "a" });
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
  expect(ui.draft()).toBeUndefined();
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
  expect(api.sessionSetPolicy).toHaveBeenCalledWith("auto", { sessionId: "existing", projectId: "a" });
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
  const settings = { composerPrefsScope: "session" } as api.AppSettings;
  vi.mocked(api.settingsGet).mockResolvedValue(settings);
  vi.mocked(api.settingsSet)
    .mockResolvedValueOnce({ ...settings, composerPrefsScope: "project" })
    .mockRejectedValueOnce(new Error("cannot write"));
  act(() => ui.result.current.applyPrefsScope("global"));
  expect(ui.setPrefsScope).not.toHaveBeenCalled();
  await ui.flush();
  expect(api.settingsSet).toHaveBeenCalledWith({ composerPrefsScope: "global" });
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
