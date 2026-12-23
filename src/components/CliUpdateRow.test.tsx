/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@testing-library/jest-dom/vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as api from "@/lib/api";
import { createT } from "@/i18n";
import { CliUpdateRow } from "./CliUpdateRow";

const t = createT("en");
const legacy = { currentVersion: "1.0.116", channel: "stable" };
const unified = { currentVersion: "2.0.25" };

beforeEach(() => {
  vi.spyOn(api, "isTauri").mockReturnValue(true);
  vi.spyOn(api, "cliUpdateCheck").mockResolvedValue(unified);
  vi.spyOn(api, "cliUpdateInstall").mockResolvedValue({ ok: true, version: "2.0.25" });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("CliUpdateRow", () => {
  it.each(["wsl", "wsl_exe_missing"])("keeps native update controls out of %s", (source) => {
    const { rerender } = render(<CliUpdateRow t={t} cliSource={source} cliFound autoCheck />);
    expect(screen.getByText(t("settings.wsl.manageCli"))).toBeInTheDocument();
    expect(screen.queryByRole("button")).toBeNull();
    expect(api.cliUpdateCheck).not.toHaveBeenCalled();
    rerender(<CliUpdateRow t={t} cliSource="PATH" cliFound autoCheck />);
    expect(api.cliUpdateCheck).toHaveBeenCalledOnce();
  });

  it("shows the exact 2.x command, confirms the switch, refreshes and offers a restart", async () => {
    vi.mocked(api.cliUpdateCheck).mockResolvedValueOnce(legacy);
    const recycle = vi.spyOn(api, "agentsRecycleAll").mockResolvedValue(undefined);
    render(<CliUpdateRow t={t} cliFound autoCheck />);
    await userEvent.click(await screen.findByRole("button", { name: "Switch to Grok Build 2.0" }));
    expect(screen.getByText("grok update --channel unified")).toBeInTheDocument();
    expect(api.cliUpdateInstall).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(api.cliUpdateInstall).toHaveBeenCalledWith(expect.objectContaining({ channel: "unified" }));
    expect(await screen.findByRole("button", { name: "Switch to Grok Build 1.x" })).toBeEnabled();
    await userEvent.click(screen.getByRole("button", { name: "Restart sessions" }));
    expect(recycle).toHaveBeenCalledOnce();
    await waitFor(() => expect(screen.queryByRole("button", { name: "Restart sessions" })).toBeNull());
  });

  it("allows cancelling a downgrade and keeps explicit legacy intent through the App warning", async () => {
    vi.mocked(api.cliUpdateCheck).mockResolvedValueOnce({ ...unified, appBehind: true });
    vi.mocked(api.cliUpdateInstall).mockRejectedValueOnce(new Error("offline"));
    render(<CliUpdateRow t={t} cliFound autoCheck />);
    const downgrade = await screen.findByRole("button", { name: "Switch to Grok Build 1.x" });
    await userEvent.click(downgrade);
    expect(screen.getByText("grok update --legacy-stable")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(api.cliUpdateInstall).not.toHaveBeenCalled();
    await userEvent.click(downgrade);
    await userEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(api.cliUpdateInstall).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Continue anyway" }));
    expect(api.cliUpdateInstall).toHaveBeenCalledWith({ channel: "legacy-stable", acknowledgeAppBehind: true });
    expect(await screen.findByRole("alert")).toHaveTextContent("Update failed: Error: offline");
    expect(downgrade).toBeEnabled();
  });

  it("reveals advanced options through search and keeps version pins keyboard accessible", async () => {
    const { rerender } = render(<CliUpdateRow t={t} cliFound />);
    expect(screen.queryByRole("textbox")).toBeNull();
    const toggle = screen.getByRole("button", { name: "Advanced" });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    rerender(<CliUpdateRow t={t} cliFound searchHit />);
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByRole("button", { name: "Switch to alpha" })).toBeEnabled();
    const input = screen.getByRole("textbox");
    await userEvent.type(input, "--help{Enter}");
    expect(api.cliUpdateInstall).not.toHaveBeenCalled();
    expect(screen.getByRole("alert")).toHaveTextContent("Enter a valid version");
    await userEvent.clear(input);
    await userEvent.type(input, "2.0.25{Enter}");
    await userEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(api.cliUpdateInstall).toHaveBeenCalledWith(expect.objectContaining({ version: "2.0.25" }));
    await userEvent.click(toggle);
    expect(screen.queryByRole("textbox")).toBeNull();
  });
});
