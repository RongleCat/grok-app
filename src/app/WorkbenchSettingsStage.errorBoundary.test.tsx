/**
 * @vitest-environment jsdom
 *
 * Settings render errors must stay inside the Settings stage (#1006), not
 * blank the whole React root the way an uncaught SettingsPage throw would.
 */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@testing-library/jest-dom/vitest";
import type { SettingsPageProps } from "@/components/settings/types";
import * as api from "@/lib/api";

let throwOnRender = true;
let renderCount = 0;
let settingsProps: SettingsPageProps;

vi.mock("@/components/SettingsPage", () => ({
  SettingsPage: (props: SettingsPageProps) => {
    settingsProps = props;
    renderCount += 1;
    if (throwOnRender) {
      throw new Error("boom-settings-render");
    }
    return <div data-testid="settings-page-ok">settings ok</div>;
  },
}));

import { WorkbenchSettingsStage } from "./WorkbenchSettingsStage";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  throwOnRender = true;
  renderCount = 0;
});

it("awaits profile writes before reading settings for JSON, and propagates failures without blocking retry", async () => {
  throwOnRender = false;
  let settings = { theme: "dark", agentProfilePath: "old.md" } as api.AppSettings;
  const get = vi.spyOn(api, "settingsGet").mockImplementation(async () => settings);
  let finish!: () => void;
  const blocked = new Promise<void>((resolve) => { finish = resolve; });
  const set = vi.spyOn(api, "settingsSet").mockImplementation(async (next) => {
    await blocked;
    settings = { ...settings, ...next };
    return settings;
  });
  render(<WorkbenchSettingsStage {...(stageProps() as any)} />);
  const profile = settingsProps.onAgentProfilePathCommit!;
  const json = settingsProps.onAgentsJsonCommit!;
  const first = profile(" next.md ");
  const second = json("{}");
  await vi.waitFor(() => expect(set).toHaveBeenCalledTimes(1));
  expect(get).toHaveBeenCalledTimes(1);
  finish();
  await Promise.all([first, second]);
  expect(settings).toEqual({ theme: "dark", agentProfilePath: "next.md", agentsJson: "{}" });
  get.mockRejectedValueOnce(new Error("read failed"));
  await expect(profile("another.md")).rejects.toThrow("read failed");
  expect(set).toHaveBeenCalledTimes(2);
  set.mockRejectedValueOnce(new Error("write failed"));
  await expect(profile("another.md")).rejects.toThrow("write failed");
  await profile("another.md");
  expect(settings.agentProfilePath).toBe("another.md");
});

it("commits Agent switches in order and keeps the UI unchanged on a failed or stale write", async () => {
  throwOnRender = false;
  let settings = { sessionDataMode: "independent", subagentsEnabled: true } as api.AppSettings;
  vi.spyOn(api, "settingsGet").mockImplementation(async () => settings);
  const set = vi.spyOn(api, "settingsSet").mockImplementation(async (next) => {
    settings = { ...settings, ...next };
    return settings;
  });
  const flags = {
    setSubagentsEnabled: vi.fn(), setExperimentalMemory: vi.fn(), setAutoWakeEnabled: vi.fn(),
    setTwoPassCompactionEnabled: vi.fn(), setWorkflowsEnabled: vi.fn(),
  };
  render(<WorkbenchSettingsStage {...(stageProps(flags) as any)} />);
  const first = settingsProps.onSubagentsEnabled!(false);
  expect(flags.setSubagentsEnabled).not.toHaveBeenCalled();
  await Promise.all([
    first, settingsProps.onExperimentalMemory!(true), settingsProps.onAutoWakeEnabled!(true),
    settingsProps.onTwoPassCompactionEnabled!(true), settingsProps.onWorkflowsEnabled!(false),
  ]);
  expect(settings).toEqual({
    sessionDataMode: "independent", subagentsEnabled: false, experimentalMemory: true,
    autoWakeEnabled: true, twoPassCompactionEnabled: true, workflowsEnabled: false,
  });
  for (const setter of Object.values(flags)) expect(setter).toHaveBeenCalledOnce();

  set.mockRejectedValueOnce(new Error("write failed"));
  await expect(settingsProps.onAutoWakeEnabled!(false)).rejects.toThrow("write failed");
  expect(flags.setAutoWakeEnabled).toHaveBeenCalledOnce();
  await settingsProps.onAutoWakeEnabled!(false);
  expect(flags.setAutoWakeEnabled).toHaveBeenLastCalledWith(false);
  settings.sessionDataMode = "shared";
  set.mockClear();
  await expect(settingsProps.onWorkflowsEnabled!(true)).rejects.toThrow();
  expect(set).not.toHaveBeenCalled();
  expect(flags.setWorkflowsEnabled).toHaveBeenCalledOnce();
});

beforeEach(() => {
  // React 18 logs boundary errors to console.error; keep the suite quiet.
  vi.spyOn(console, "error").mockImplementation(() => {});
});

function stageProps(overrides: Record<string, unknown> = {}) {
  const tr = (key: string) => key;
  // WorkbenchSettingsStage evaluates SettingsPage props eagerly (e.g. .size /
  // .map) before the child renders, so those values must be real even when
  // SettingsPage itself is mocked to throw.
  return new Proxy(
    {
      tr,
      settingsSection: "general",
      settingsTab: "main",
      navigateSettings: vi.fn(),
      navigateWorkbench: vi.fn(),
      mutedSessionIds: new Set<string>(),
      unreadSessionIds: new Set<string>(),
      archivedGroups: [],
      projects: [],
      sessions: [],
      availableModels: [],
      savedAccounts: [],
      wallpaperRecord: { width: 0, height: 0 },
      cliInfo: { path: "" },
      session: { sessionId: null },
      activeProject: null,
      account: null,
      ...overrides,
    } as Record<string, unknown>,
    {
      get(target, prop, receiver) {
        if (typeof prop === "symbol") return Reflect.get(target, prop, receiver);
        if (prop in target) return target[prop];
        // Most SettingsPage handlers are unused when SettingsPage is mocked.
        return vi.fn();
      },
    },
  );
}

describe("WorkbenchSettingsStage error boundary", () => {
  it("contains a SettingsPage render throw and offers Retry", () => {
    render(<WorkbenchSettingsStage {...(stageProps() as any)} />);

    expect(screen.getByTestId("settings-stage")).toBeInTheDocument();
    expect(screen.getByRole("alert")).toBeInTheDocument();
    expect(screen.getByText("ui.errorBoundary.title")).toBeInTheDocument();
    expect(
      screen.getByText("ui.errorBoundary.settingsBody"),
    ).toBeInTheDocument();
    expect(screen.getByText(/boom-settings-render/)).toBeInTheDocument();
    expect(screen.queryByTestId("settings-page-ok")).toBeNull();
  });

  it("Retry remounts Settings after a transient fault", () => {
    render(<WorkbenchSettingsStage {...(stageProps() as any)} />);
    expect(screen.getByRole("alert")).toBeInTheDocument();

    throwOnRender = false;
    fireEvent.click(screen.getByRole("button", { name: "ui.errorBoundary.retry" }));

    expect(screen.getByTestId("settings-page-ok")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(renderCount).toBeGreaterThan(1);
  });

  it("navigating to another Settings route resets the boundary", () => {
    const { rerender } = render(
      <WorkbenchSettingsStage
        {...(stageProps({ settingsSection: "general", settingsTab: "main" }) as any)}
      />,
    );
    expect(screen.getByRole("alert")).toBeInTheDocument();

    throwOnRender = false;
    rerender(
      <WorkbenchSettingsStage
        {...(stageProps({
          settingsSection: "account",
          settingsTab: "providers",
        }) as any)}
      />,
    );

    expect(screen.getByTestId("settings-page-ok")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
