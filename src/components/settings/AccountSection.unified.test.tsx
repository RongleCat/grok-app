/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import { SettingsModelProvider } from "@/providers/SettingsModelContext";
import { AccountSection } from "./AccountSection";
import type { SettingsViewModel } from "./types";

const t = createT("en");
afterEach(cleanup);

it("keeps live login, quota and logout but hides the snapshot manager for unified CLI", () => {
  const onAccountLogout = vi.fn();
  const onAccountLoginOauth = vi.fn();
  const onAccountRefresh = vi.fn();
  function section(signedIn: boolean, authMode: string | null, source: string) {
    const value = {
      activeTab: "official",
      t,
      locale: "en",
      account: {
        profile: { signedIn, authMode, displayName: signedIn ? "Live" : null },
        billing: { source, available: signedIn, remainingPercent: 72, products: [] },
        channel: "official_oauth",
        heatmap: [],
        callLogs: [],
      },
      savedAccounts: [{ id: "old", label: "Old account", updatedAt: "" }],
      activeAccountId: "old",
      onAccountLoginOauth,
      onAccountLogout,
      onAccountRefresh,
      onSwitchAccount: vi.fn(),
      onSaveAccount: vi.fn(),
      onAddAccount: vi.fn(),
      onRemoveAccount: vi.fn(),
    } as unknown as SettingsViewModel;
    return (
      <SettingsModelProvider value={value}>
        <AccountSection />
      </SettingsModelProvider>
    );
  }
  const { rerender } = render(section(true, "oauth", "legacy"));
  fireEvent.click(screen.getByText(t("account.manageAccounts")));
  expect(screen.getByText("Old account")).toBeTruthy();
  rerender(section(true, "unified", "unified"));
  expect(screen.queryByText(t("account.manageAccounts"))).toBeNull();
  expect(screen.queryByText(t("account.profileSave"))).toBeNull();
  expect(screen.queryByText("Old account")).toBeNull();
  expect(screen.getByText("Live")).toBeTruthy();
  expect(screen.getByText(/72%/)).toBeTruthy();
  fireEvent.click(screen.getByText(t("account.refresh")));
  fireEvent.click(screen.getByText(t("account.logout")));
  expect(onAccountRefresh).toHaveBeenCalledOnce();
  expect(onAccountLogout).toHaveBeenCalledOnce();
  rerender(section(false, null, "unified"));
  expect(screen.queryByText(t("account.manageAccounts"))).toBeNull();
  fireEvent.click(screen.getByText(t("account.loginOauth")));
  expect(onAccountLoginOauth).toHaveBeenCalledOnce();
  rerender(section(true, "oauth", "legacy"));
  expect(screen.getByText(t("account.manageAccounts"))).toBeTruthy();
  expect(screen.queryByText("Old account")).toBeNull();
});
