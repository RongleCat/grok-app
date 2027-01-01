/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import { useRef, useState } from "react";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import * as api from "@/lib/api";
import type { AppDialog } from "@/lib/app/appDialogTypes";
import { useComposerPermission } from "@/hooks/useComposerPermission";
import { AgentConfigEditPanel } from "./AgentConfigEditPanel";

vi.mock("@/lib/api", () => ({
  isTauri: () => true,
  listen: async () => () => {},
  agentConfigEditGet: vi.fn(),
  agentConfigEditSet: vi.fn(),
  composerPrefsResolve: vi.fn(),
}));

const tr = createT("en");
const config = {
  path: "", grokHome: "", mode: "independent", writable: true, fileExists: true,
  permissionMode: "default", yolo: false, redactedPreview: "",
};
const currentViewFocus = () => ({ sessionId: "viewed", epoch: 1 });

function Settings() {
  const [dialog, setAppDialog] = useState<AppDialog>(null);
  const permission = useComposerPermission({
    activeProject: null, shellSessionId: "viewed", currentViewFocus,
    prefsScope: "global", setPrefsScope: vi.fn(), effortApplyRef: useRef(Promise.resolve()),
    setAppDialog, tr, showToastRef: useRef(vi.fn()),
  });
  return (
    <>
      <output>{permission.policy}</output>
      <AgentConfigEditPanel locale="en" confirmYolo={permission.confirmYolo} onSaved={permission.refreshPolicy} />
      {dialog?.kind === "confirm" && (
        <button onClick={() => { setAppDialog(null); void dialog.onConfirm(); }}>{dialog.message}</button>
      )}
    </>
  );
}

afterEach(() => {
  cleanup();
  vi.resetAllMocks();
});

const save = () => fireEvent.click(screen.getByRole("button", { name: tr("settings.configTomlEdit.save") }));
const toggle = async () => fireEvent.click(await screen.findByRole("checkbox", { name: tr("settings.configTomlEdit.uiYolo") }));

it.each(["checkbox", "permission mode"])("confirms enabling YOLO twice via the advanced %s", async (via) => {
  vi.mocked(api.agentConfigEditGet).mockResolvedValue(config);
  vi.mocked(api.agentConfigEditSet).mockResolvedValue({ ...config, yolo: true, permissionMode: "always-approve" });
  vi.mocked(api.composerPrefsResolve).mockResolvedValue({
    mode: "agent", providerId: null, modelId: "", effort: "", source: "session",
    permissionPolicy: "accept_edits", scope: "session",
  });
  render(<Settings />);
  if (via === "checkbox") {
    await toggle();
  } else {
    fireEvent.click(await screen.findByRole("button", { name: tr("settings.configTomlEdit.permissionMode.default") }));
    fireEvent.click(await screen.findByRole("button", { name: tr("settings.configTomlEdit.permissionMode.always-approve") }));
  }
  save();
  fireEvent.click(screen.getByRole("button", { name: tr("policy.yoloConfirm") }));
  expect(api.agentConfigEditSet).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: tr("policy.yoloConfirm2") }));
  await screen.findByText("accept_edits");
  expect(api.agentConfigEditSet).toHaveBeenCalledOnce();
  expect(api.composerPrefsResolve).toHaveBeenCalledWith({ sessionId: "viewed", projectId: null });
});

it("re-reads the effective session policy immediately after unchecking YOLO", async () => {
  vi.mocked(api.agentConfigEditGet).mockResolvedValue({ ...config, yolo: true, permissionMode: "always-approve" });
  vi.mocked(api.agentConfigEditSet).mockResolvedValue(config);
  vi.mocked(api.composerPrefsResolve).mockResolvedValue({
    mode: "agent", modelId: "", effort: "", source: "global", permissionPolicy: "ask", scope: "global",
  });
  render(<Settings />);
  await toggle();
  save();
  await waitFor(() => expect(api.composerPrefsResolve).toHaveBeenCalledOnce());
  expect(api.agentConfigEditSet).toHaveBeenCalledWith(expect.objectContaining({ yolo: false, permissionMode: null }));
});
