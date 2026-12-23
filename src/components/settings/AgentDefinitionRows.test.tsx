/** @vitest-environment jsdom */
import { useState } from "react";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import * as api from "@/lib/api";
import { SettingsModelProvider } from "@/providers/SettingsModelContext";
import { AgentProfileRow, AgentsJsonRow } from "./AgentDefinitionRows";
import type { SettingsViewModel } from "./types";

vi.mock("@/lib/api", () => ({ pickAgentProfile: vi.fn() }));

const t = createT("en");
function Rows({ hit, commitProfile, commitJson }: {
  hit?: string;
  commitProfile?: (path: string) => void | Promise<void>;
  commitJson?: (json: string) => Promise<void>;
}) {
  const [agentProfilePath, onAgentProfilePath] = useState("C:\\private\\writer.md");
  const [agentsJson, onAgentsJson] = useState('{"private-name":{}}');
  const [agentsJsonError, setAgentsJsonError] = useState<string | null>(null);
  const [agentsJsonSaving, setAgentsJsonSaving] = useState(false);
  const model = {
    t, agentProfilePath, onAgentProfilePath, onAgentProfilePathCommit: commitProfile,
    agentsJson, onAgentsJson, onAgentsJsonCommit: commitJson,
    agentsJsonError, setAgentsJsonError, agentsJsonSaving, setAgentsJsonSaving,
    rowHighlight: (id: string) => id === hit ? " is-search-hit" : "",
  } as SettingsViewModel;
  return (
    <SettingsModelProvider value={model}>
      <AgentProfileRow />
      <AgentsJsonRow />
    </SettingsModelProvider>
  );
}

afterEach(cleanup);

it("shows only a filename and count, then opens the exact search hit without committing on Tab", async () => {
  const user = userEvent.setup();
  const commitProfile = vi.fn();
  const { rerender } = render(<Rows commitProfile={commitProfile} />);
  const profile = document.getElementById("settings-anchor-agentProfilePath")!;
  const json = document.getElementById("settings-anchor-agentsJson")!;
  expect(profile.textContent).toContain("writer.md");
  expect(json.textContent).toContain(t("inspect.section.agents", { n: 1 }));
  expect(profile.textContent).not.toContain("private");
  expect(json.textContent).not.toContain("private");
  expect(screen.queryByRole("textbox")).toBeNull();
  rerender(<Rows hit={profile.id} commitProfile={commitProfile} />);
  const input = screen.getByRole<HTMLInputElement>("textbox");
  expect(input.value).toContain("writer.md");
  rerender(<Rows commitProfile={commitProfile} />);
  await user.tab();
  expect(document.activeElement).toBe(profile);
  await user.tab();
  expect(document.activeElement).toBe(input);
  await user.tab();
  expect(commitProfile).not.toHaveBeenCalled();
  await user.clear(input);
  await user.type(input, " /private/check.md ");
  await user.tab();
  expect(commitProfile).toHaveBeenCalledExactlyOnceWith("/private/check.md");
  vi.mocked(api.pickAgentProfile).mockResolvedValueOnce("/other/path/test.md");
  await user.keyboard("{Enter}");
  expect(commitProfile).toHaveBeenLastCalledWith("/other/path/test.md");
  await user.click(screen.getByRole("button", { name: t("settings.agentProfilePathClear") }));
  expect(commitProfile).toHaveBeenLastCalledWith("");
  await user.click(profile);
  rerender(<Rows hit={json.id} commitProfile={commitProfile} />);
  expect(screen.getByRole("textbox").getAttribute("aria-label")).toBe(t("settings.agentsJson"));
});

it("handles a rejected picker, then retries a failed Clear by keyboard without losing the path", async () => {
  const user = userEvent.setup();
  const commitProfile = vi.fn().mockRejectedValueOnce(new Error("write refused")).mockResolvedValue(undefined);
  const hit = "settings-anchor-agentProfilePath";
  render(<Rows hit={hit} commitProfile={commitProfile} />);
  const input = screen.getByRole<HTMLInputElement>("textbox");
  vi.mocked(api.pickAgentProfile).mockRejectedValueOnce(new Error("picker unavailable"));
  await user.click(screen.getByText(t("settings.agentProfilePathBrowse")));
  expect(screen.getByRole("alert").textContent).toContain("picker unavailable");
  expect(commitProfile).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: t("settings.agentProfilePathClear") }));
  expect(screen.getByRole("alert").textContent).toContain("write refused");
  expect(input.value).toContain("writer.md");
  expect(input.getAttribute("aria-describedby")).toBe(screen.getByRole("alert").id);
  const retry = screen.getByRole("button", { name: t("error.action.retry") });
  retry.focus();
  await user.keyboard("{Enter}");
  expect(commitProfile.mock.calls).toEqual([[""], [""]]);
  expect(screen.queryByRole("alert")).toBeNull();
  expect(input.value).toBe("");
  vi.mocked(api.pickAgentProfile).mockResolvedValueOnce("/new/worker.md");
  commitProfile.mockRejectedValueOnce(new Error("read failed"));
  await user.click(screen.getByText(t("settings.agentProfilePathBrowse")));
  expect(screen.getByRole("alert").textContent).toContain("read failed");
  expect(input.value).toBe("/new/worker.md");
});

it("keeps an invalid draft on collapse and only submits a validated JSON object", async () => {
  const user = userEvent.setup();
  const commitJson = vi.fn().mockResolvedValue(undefined);
  render(<Rows commitJson={commitJson} />);
  const json = document.getElementById("settings-anchor-agentsJson")!;
  json.focus();
  await user.keyboard("{Enter}");
  const editor = screen.getByRole<HTMLTextAreaElement>("textbox");
  const apply = screen.getByText(t("settings.agentsJsonApply"));
  await user.clear(editor);
  await user.paste("[]");
  await user.click(apply);
  expect(screen.getByRole("alert").textContent).toBe(t("settings.agentsJsonInvalid"));
  expect(commitJson).not.toHaveBeenCalled();
  await user.click(json);
  expect(await screen.findByText(t("resources.unsaved"))).toBeTruthy();
  await user.keyboard(" ");
  expect(screen.getByRole<HTMLTextAreaElement>("textbox").value).toBe("[]");
  await user.clear(editor);
  await user.paste('{ "worker": {}, "reviewer": {} }');
  await user.tab();
  await user.keyboard("{Enter}");
  expect(commitJson).toHaveBeenCalledExactlyOnceWith('{"worker":{},"reviewer":{}}');
  expect(screen.queryByRole("alert")).toBeNull();
  await user.click(json);
  expect(await screen.findByText(t("inspect.section.agents", { n: 2 }))).toBeTruthy();
});

it("reopens the JSON editor on a delayed persistence error and keeps the previous draft", async () => {
  const user = userEvent.setup();
  let reject!: (error: Error) => void;
  const commitJson = () => new Promise<void>((_, fail) => { reject = fail; });
  render(<Rows commitJson={commitJson} />);
  const json = document.getElementById("settings-anchor-agentsJson")!;
  await user.click(json);
  await user.click(screen.getByRole("button", { name: t("settings.agentsJsonClear") }));
  await user.click(json);
  await waitFor(() => expect(json.textContent).toContain(t("resources.saving")));
  await act(() => reject(new Error("write refused")));
  expect(screen.getByRole("alert").textContent).toContain("write refused");
  expect(screen.getByRole<HTMLTextAreaElement>("textbox").value).toContain("private-name");
});
