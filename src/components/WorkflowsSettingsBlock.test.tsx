/** @vitest-environment jsdom */
import "@/test/jsdomStubs";
import "@testing-library/jest-dom/vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import * as api from "@/lib/api";
import { getDraft, setDraft } from "@/lib/composerDraftStore";
import { WorkflowsDiscoveryBlock } from "./WorkflowsSettingsBlock";

vi.mock("@/lib/api", () => ({
  isTauri: () => true,
  workflowsList: vi.fn(),
  workflowsRun: vi.fn(),
  workflowsCreate: vi.fn(),
  openInEditor: vi.fn(),
  listen: vi.fn(),
}));

const t = createT("zh");
const directory = "/tmp/工作区/agent-home/workflows";
const path = directory + "/review.js";
const files = {
  javascript: true,
  userDir: directory,
  projectDir: "/app/.grok/workflows",
  workflows: [
    { name: "review", scope: "user", path },
    { name: "older", scope: "project", path: "/app/.grok/workflows/older.rhai" },
  ],
};

function mount() {
  const onBack = vi.fn();
  const showToast = vi.fn();
  render(<WorkflowsDiscoveryBlock locale="zh" projectPath="/app" onBack={onBack} showToast={showToast} />);
  return { onBack, showToast };
}

beforeEach(() => {
  vi.mocked(api.workflowsList).mockResolvedValue(files);
});

afterEach(() => {
  cleanup();
  vi.resetAllMocks();
  setDraft("");
});

it("checks JS headers locally, retries errors, and prepares an unsent session command", async () => {
  const user = userEvent.setup();
  const { onBack } = mount();
  const check = await screen.findByRole("button", { name: t("settings.workflows.checkHeader") });
  const prepare = screen.getByRole("button", { name: t("settings.workflows.useInChat") });
  expect(screen.getByText(t("settings.workflows.legacyHint"))).toBeVisible();
  expect(screen.queryByRole("button", { name: t("settings.workflows.run.launch") })).toBeNull();
  const result = { workflowName: "review", mode: "validate", invokePath: "local_metadata" } as const;
  vi.mocked(api.workflowsRun)
    .mockRejectedValueOnce(new Error("missing"))
    .mockResolvedValueOnce({ ...result, reason: "invalid_metadata", ok: false })
    .mockResolvedValueOnce({ ...result, reason: "ok", ok: true });
  await user.click(check);
  expect(await screen.findByRole("status")).toHaveTextContent(t("settings.workflows.scanSoftFail"));
  await user.click(check);
  expect(await screen.findByRole("status")).toHaveTextContent(t("settings.workflows.headerInvalid"));
  expect(prepare).toBeDisabled();
  await user.click(check);
  expect(await screen.findByRole("status")).toHaveTextContent(t("settings.workflows.headerOk"));
  expect(getDraft()).toBe("");
  expect(onBack).not.toHaveBeenCalled();
  await user.click(prepare);
  expect(getDraft()).toBe("/workflow review");
  expect(onBack).toHaveBeenCalledTimes(1);
  expect(vi.mocked(api.workflowsRun).mock.calls).toEqual(
    Array(3).fill([{ name: "review", mode: "metadata", projectPath: "/app" }]),
  );
  expect(api.listen).not.toHaveBeenCalled();
});

it("keeps an existing draft and copies the command, even when CLI version is unknown", async () => {
  const user = userEvent.setup();
  setDraft("这条消息先不发");
  vi.mocked(api.workflowsList).mockResolvedValueOnce({ ...files, javascript: undefined });
  const { onBack } = mount();
  await user.click(await screen.findByRole("button", { name: t("chat.tool.copyCommand") }));
  expect(await navigator.clipboard.readText()).toBe("/workflow review");
  expect(getDraft()).toBe("这条消息先不发");
  expect(onBack).not.toHaveBeenCalled();
  expect(api.workflowsRun).not.toHaveBeenCalled();
});

it("previews the actual independent directory and pins overwrite confirmation to the preview", async () => {
  const user = userEvent.setup();
  vi.mocked(api.workflowsCreate)
    .mockRejectedValueOnce(new Error("workflow already exists"))
    .mockResolvedValueOnce({ name: "review", path, scope: "user", created: false, overwritten: true });
  mount();
  await screen.findByRole("button", { name: t("settings.workflows.checkHeader") });
  await user.click(screen.getByRole("button", { name: t("settings.workflows.create") }));
  const field = await screen.findByPlaceholderText(t("settings.workflows.create.namePlaceholder"));
  await user.type(field, "Review.js");
  expect(await screen.findByText(t("settings.workflows.create.pathPreview", {path}))).toBeVisible();
  await user.keyboard("{Enter}");
  const confirm = await screen.findByRole("button", { name: t("settings.workflows.create.overwrite") });
  const args = { name: "review", scope: "user", projectPath: "/app", expectedPath: path };
  expect(api.workflowsCreate).toHaveBeenCalledExactlyOnceWith({ ...args, force: false });
  await user.click(confirm);
  await waitFor(() => expect(api.workflowsCreate).toHaveBeenLastCalledWith({ ...args, force: true }));
  expect(api.openInEditor).toHaveBeenCalledWith({ path });
  expect(api.workflowsRun).not.toHaveBeenCalled();
});
