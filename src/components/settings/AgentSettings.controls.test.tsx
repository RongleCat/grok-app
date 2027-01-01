/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import "@testing-library/jest-dom/vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import * as api from "@/lib/api";
import { SettingsModelProvider } from "@/providers/SettingsModelContext";
import { GeneralSection } from "./GeneralSection";
import type { SettingsViewModel } from "./types";
import { WorkflowSettingsRow } from "./WorkflowSettingsRow";

vi.mock("@/components/MemoryBrowserPanel", () => ({ MemoryBrowserPanel: () => null }));
vi.mock("@/components/MemoryEmbedPanel", () => ({ MemoryEmbedPanel: () => null }));
vi.mock("@/components/CodebaseSearchPanel", () => ({ CodebaseSearchPanel: () => null }));
vi.mock("@/components/AgentConfigTomlPanel", () => ({ AgentConfigTomlPanel: () => null }));
vi.mock("@/lib/api", () => ({
  isTauri: () => true,
  secretsGetMasked: async () => ({}),
  listen: async () => () => {},
  agentConfigEditGet: vi.fn(),
  codebaseIndexingGet: vi.fn(),
  codebaseIndexingSet: vi.fn(),
  workflowsList: vi.fn(),
  workflowsRun: vi.fn(),
}));

const t = createT("en");
function settings(model: Partial<SettingsViewModel>) {
  const value = {
    t, locale: "en", rowHighlight: () => "", cliInfo: { version: "2.0.31" },
    ...model,
  } as SettingsViewModel;
  return (
    <SettingsModelProvider value={value}>
      {model.activeTab === "agent" ? <GeneralSection /> : <WorkflowSettingsRow />}
    </SettingsModelProvider>
  );
}

afterEach(() => {
  cleanup();
  vi.resetAllMocks();
});

it("keeps workflow discovery and execution in shared mode without an inert switch", async () => {
  const user = userEvent.setup();
  const onWorkflowsEnabled = vi.fn();
  vi.mocked(api.workflowsList).mockResolvedValue({
    javascript: false,
    workflows: [{ name: "review", path: "/repo/.grok/workflows/review.rhai", scope: "project" }],
  });
  vi.mocked(api.workflowsRun).mockResolvedValue({
    workflowName: "review", mode: "launch", ok: true, reason: "ok", log: "done",
  });
  render(settings({
    sessionDataMode: "shared", onWorkflowsEnabled, projectPath: "/repo",
    cliInfo: { version: "1.0.116" } as SettingsViewModel["cliInfo"],
  }));
  expect(document.getElementById("settings-anchor-workflows")).toHaveTextContent(t("settings.workflowsHonesty"));
  expect(screen.queryByRole("checkbox", { name: t("settings.workflows") })).toBeNull();
  await user.click(await screen.findByRole("button", { name: t("settings.workflows.run.launch") }));
  await waitFor(() => expect(api.workflowsRun).toHaveBeenCalledWith(
    expect.objectContaining({ name: "review", mode: "launch", projectPath: "/repo" }),
  ));
  expect(onWorkflowsEnabled).not.toHaveBeenCalled();
});

it("waits for the saved value, reports errors and allows keyboard retry in independent mode", async () => {
  const user = userEvent.setup();
  const showSettingsToast = vi.fn();
  let reject!: (error: Error) => void;
  const onWorkflowsEnabled = vi.fn().mockImplementationOnce(
    () => new Promise<void>((_, fail) => { reject = fail; }),
  );
  vi.mocked(api.workflowsList).mockResolvedValue({ workflows: [] });
  const model = { sessionDataMode: "independent", onWorkflowsEnabled, showSettingsToast };
  const { rerender } = render(settings({ ...model, workflowsEnabled: false }));
  const control = screen.getByRole("checkbox", { name: t("settings.workflows") });
  await user.click(control);
  expect(control).toBeDisabled();
  expect(control).not.toBeChecked();
  await user.click(control);
  expect(onWorkflowsEnabled).toHaveBeenCalledExactlyOnceWith(true);
  reject(new Error("save failed"));
  await waitFor(() => expect(control).toBeEnabled());
  expect(control).not.toBeChecked();
  expect(showSettingsToast).toHaveBeenCalledWith(
    t("settings.agentSaveFailed", { setting: t("settings.workflows") }), 4500,
  );
  control.focus();
  await user.keyboard(" ");
  expect(onWorkflowsEnabled).toHaveBeenCalledTimes(2);
  rerender(settings({ ...model, workflowsEnabled: true }));
  expect(control).toBeChecked();
  rerender(settings({ ...model, sessionDataMode: "shared" }));
  expect(control).not.toBeInTheDocument();
});

it("keeps one control per Agent preference, preserves custom indexing and links to workflows", async () => {
  const user = userEvent.setup();
  const snap = {
    mode: "independent", writable: true, fileExists: true, path: "", grokHome: "", redactedPreview: "",
  };
  vi.mocked(api.agentConfigEditGet).mockResolvedValue(snap);
  vi.mocked(api.codebaseIndexingGet).mockResolvedValue({
    ...snap, kind: "custom", customRaw: '["app/**"]', cliDefault: true,
    effectiveEnabled: true, inventsEmbeddings: false,
  });
  const navigateTo = vi.fn();
  const model = {
    onAutoWakeEnabled: vi.fn(), onSubagentsEnabled: vi.fn(),
    onExperimentalMemory: vi.fn(), onTwoPassCompactionEnabled: vi.fn(),
  };
  render(settings({ ...model, navigateTo, activeTab: "agent", sessionDataMode: "independent" }));
  const index = await screen.findByRole("checkbox", { name: t("settings.codebaseIndexing.enable") });
  expect(index).toBeDisabled();
  await user.click(index);
  expect(api.codebaseIndexingSet).not.toHaveBeenCalled();
  for (const [label, handler] of [
    ["settings.autoWake", model.onAutoWakeEnabled],
    ["settings.subagentsEnabled", model.onSubagentsEnabled],
    ["settings.experimentalMemory", model.onExperimentalMemory],
    ["settings.twoPassCompaction", model.onTwoPassCompactionEnabled],
  ] as const) {
    await user.click(screen.getByRole("checkbox", { name: t(label) }));
    expect(handler).toHaveBeenCalledExactlyOnceWith(true);
  }
  expect(document.getElementById("settings-anchor-configTomlEdit")).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: t("settings.workflows") }));
  expect(navigateTo).toHaveBeenCalledExactlyOnceWith("runtime", "tools", "settings-anchor-workflows");
});
