/**
 * @vitest-environment jsdom
 *
 * Account snapshot / login verbs live here. Host supplies toast, dialog,
 * setup-gate, and focused-session reset.
 */
import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, renderHook, waitFor } from "@testing-library/react";
import { createT } from "@/i18n";
import * as api from "@/lib/api";
import {
  createAccountQuotaChromeHost,
  useAccountQuotaChrome,
} from "./useAccountQuotaChrome";

vi.mock("@/lib/api", async () => {
  const actual = await vi.importActual<typeof import("@/lib/api")>("@/lib/api");
  return {
    ...actual,
    isTauri: vi.fn(() => false),
    accountStatus: vi.fn(),
    accountsList: vi.fn(),
    accountsQuota: vi.fn(),
    accountLogin: vi.fn(),
    accountLogout: vi.fn(),
    accountSwitch: vi.fn(),
    accountRemove: vi.fn(),
    accountSaveCurrent: vi.fn(),
    accountLoginCancel: vi.fn(),
    accountLoginSubmitCode: vi.fn(),
    trayRefresh: vi.fn(async () => {}),
    openExternalUrl: vi.fn(async () => {}),
  };
});

function signedOutStatus(): api.AccountStatus {
  return {
    profile: {
      signedIn: false,
      authMode: null,
      email: null,
      displayName: null,
      userId: null,
      teamId: null,
      principalType: null,
      expiresAt: null,
      expired: false,
      hasRefresh: false,
      oidcIssuer: null,
    },
    hasOfficialKey: false,
    hasRelayKey: false,
    relayBaseUrl: null,
    cliAuthPresent: false,
    cliFound: true,
    cliPath: "/cli",
    channel: "none",
    billing: {
      available: false,
      source: "test",
      message: null,
      subscriptionTier: null,
      creditUsagePercent: null,
      remainingPercent: null,
      monthlyLimit: null,
      includedUsed: null,
      totalUsed: null,
      prepaidBalance: null,
      onDemandEnabled: null,
      onDemandCap: null,
      onDemandUsed: null,
      billingPeriodStart: null,
      billingPeriodEnd: null,
      resetsAt: null,
      isUnifiedBillingUser: null,
      products: [],
      manageUrl: "",
      subscribeUrl: "",
      fetchedAt: null,
    },
    heatmap: [],
    callLogs: [],
    usageManageUrl: "",
    subscribeUrl: "",
  };
}

function unifiedStatus(signedIn = true): api.AccountStatus {
  const status = signedOutStatus();
  status.profile = { ...status.profile, signedIn, authMode: "unified" };
  status.billing = {
    ...status.billing,
    available: signedIn,
    source: "unified",
    remainingPercent: signedIn ? 72 : null,
  };
  return status;
}

function setup() {
  const host = createAccountQuotaChromeHost();
  host.tr = createT("en");
  host.showToast = vi.fn();
  host.setAppDialog = vi.fn();
  host.noteAccountConnected = vi.fn();
  host.resetFocusedSession = vi.fn();
  const hostRef = { current: host };
  const hook = renderHook(() =>
    useAccountQuotaChrome({
      hostRef,
      manualCliPath: null,
      accountSettingsOpen: false,
    }),
  );
  return { ...hook, host };
}

describe("useAccountQuotaChrome", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.isTauri).mockReturnValue(false);
    vi.mocked(api.accountStatus).mockResolvedValue(signedOutStatus());
    vi.mocked(api.accountsList).mockResolvedValue({
      profiles: [],
      activeId: null,
    });
    vi.mocked(api.accountLogin).mockReset();
    vi.mocked(api.trayRefresh).mockClear();
  });

  it("marks host_only errors when not running under Tauri", async () => {
    const { result } = setup();
    await act(async () => {
      await result.current.refreshAccount();
    });
    expect(result.current.accountProbeError).toMatchObject({
      code: "host_only",
    });
    expect(api.accountStatus).not.toHaveBeenCalled();
  });

  it("stores the Host snapshot and notes setup auth", async () => {
    const st = signedOutStatus();
    st.cliFound = true;
    vi.mocked(api.isTauri).mockReturnValue(true);
    vi.mocked(api.accountStatus).mockResolvedValue(st);
    vi.mocked(api.accountsList).mockResolvedValue({
      profiles: [],
      activeId: null,
    });
    const { result, host } = setup();
    await act(async () => {
      await result.current.refreshAccount({ refreshBilling: false });
    });
    await waitFor(() => {
      expect(result.current.account?.cliFound).toBe(true);
    });
    expect(host.noteAccountConnected).toHaveBeenCalledWith({
      auth: false,
      cliFound: true,
    });
  });

  it("resets the focused session after a successful login", async () => {
    vi.mocked(api.isTauri).mockReturnValue(true);
    vi.mocked(api.accountLogin).mockResolvedValue({
      ok: true,
      method: "oauth",
      message: "",
      deviceUrl: null,
      deviceCode: null,
      profile: null,
    });
    vi.mocked(api.accountStatus).mockResolvedValue(signedOutStatus());
    vi.mocked(api.accountsList).mockResolvedValue({
      profiles: [],
      activeId: null,
    });
    const { result, host } = setup();
    let ok = false;
    await act(async () => {
      ok = await result.current.runAccountLogin("oauth");
    });
    expect(ok).toBe(true);
    expect(host.resetFocusedSession).toHaveBeenCalled();
  });

  it("opens a confirm dialog before removing a saved account", async () => {
    vi.mocked(api.isTauri).mockReturnValue(true);
    const { result, host } = setup();
    await waitFor(() => expect(result.current.account).toBeTruthy());
    act(() => {
      result.current.runRemoveAccount("acc-1");
    });
    expect(host.setAppDialog).toHaveBeenCalled();
    const dialog = vi.mocked(host.setAppDialog).mock.calls[0]?.[0];
    expect(dialog).toMatchObject({ kind: "confirm", danger: true });
  });

  it("keeps unified login and live billing independent from legacy snapshots", async () => {
    vi.mocked(api.isTauri).mockReturnValue(true);
    const status = unifiedStatus();
    vi.mocked(api.accountStatus).mockResolvedValue(status);
    const { result, host } = setup();
    await waitFor(() => expect(result.current.account?.billing.remainingPercent).toBe(72));
    await act(async () => {
      await result.current.refreshSavedAccounts();
      await result.current.refreshAccountQuotas();
      await result.current.runSaveAccount();
      await result.current.runAddAccount();
      await result.current.runSwitchAccount("old");
      result.current.runRemoveAccount("old");
    });
    expect(api.accountSaveCurrent).not.toHaveBeenCalled();
    expect(api.accountSwitch).not.toHaveBeenCalled();
    expect(api.accountLogin).not.toHaveBeenCalled();
    expect(host.setAppDialog).not.toHaveBeenCalled();
    expect(api.accountRemove).not.toHaveBeenCalled();

    const signedOut = unifiedStatus(false);
    // A failed whoami can lack the profile marker while billing still carries it.
    signedOut.profile.authMode = null;
    vi.mocked(api.accountStatus).mockResolvedValue(signedOut);
    await act(async () => { await result.current.runAccountLogout(); });
    expect(api.accountLogout).toHaveBeenCalledOnce();
    expect(result.current.account?.profile.signedIn).toBe(false);
    vi.mocked(api.accountStatus).mockResolvedValue(status);
    vi.mocked(api.accountLogin).mockResolvedValue({
      ok: true, method: "oauth", message: "", deviceUrl: null,
      deviceCode: null, profile: status.profile,
    });
    await act(async () => { await result.current.runAccountLogin("oauth"); });
    expect(api.accountLogin).toHaveBeenCalledExactlyOnceWith("oauth");
    expect(result.current.account?.billing.remainingPercent).toBe(72);
    expect(api.accountsList).not.toHaveBeenCalled();
    expect(api.accountsQuota).not.toHaveBeenCalled();
  });

  it("ignores delayed 1.x status after an in-place CLI upgrade", async () => {
    const { result } = setup();
    vi.mocked(api.isTauri).mockReturnValue(true);
    let finishLegacy!: (status: api.AccountStatus) => void;
    vi.mocked(api.accountStatus)
      .mockImplementationOnce(() => new Promise((resolve) => { finishLegacy = resolve; }))
      .mockResolvedValue(unifiedStatus());
    await act(async () => {
      const oldRequest = result.current.refreshAccount();
      await result.current.refreshAccount();
      finishLegacy(signedOutStatus());
      await oldRequest;
      await result.current.runSwitchAccount("old");
    });
    expect(result.current.account?.profile.authMode).toBe("unified");
    expect(api.accountsList).not.toHaveBeenCalled();
    expect(api.accountSwitch).not.toHaveBeenCalled();
  });

  it("revokes pending snapshot reads and confirmations when switching to unified", async () => {
    vi.mocked(api.isTauri).mockReturnValue(true);
    const legacy = signedOutStatus();
    legacy.profile.signedIn = true;
    legacy.profile.authMode = "oauth";
    legacy.billing.isUnifiedBillingUser = true; // 1.x can also report unified billing.
    vi.mocked(api.accountStatus).mockResolvedValue(legacy);
    const list = { activeId: "old", profiles: [{ id: "old", label: "Old", updatedAt: "" }] };
    vi.mocked(api.accountsList).mockResolvedValue(list);
    const { result, host } = setup();
    await waitFor(() => expect(result.current.activeAccountId).toBe("old"));
    await act(async () => {
      await result.current.runSaveAccount();
      await result.current.runSwitchAccount("old");
      result.current.runRemoveAccount("old");
    });
    expect(api.accountSaveCurrent).toHaveBeenCalledOnce();
    expect(api.accountSwitch).toHaveBeenCalledExactlyOnceWith("old");
    const dialog = vi.mocked(host.setAppDialog).mock.calls[0]?.[0];
    if (dialog?.kind !== "confirm") throw new Error("Expected legacy confirmation");

    let finishList!: (value: api.AccountsListResult) => void;
    let finishQuota!: (value: api.AccountsQuotaResult) => void;
    vi.mocked(api.accountsList).mockImplementationOnce(() => new Promise((resolve) => {
      finishList = resolve;
    }));
    vi.mocked(api.accountsQuota).mockImplementationOnce(() => new Promise((resolve) => {
      finishQuota = resolve;
    }));
    const pendingList = result.current.refreshSavedAccounts();
    const pendingQuota = result.current.refreshAccountQuotas();
    await act(async () => {
      result.current.applyAccountSnapshot(unifiedStatus());
      await dialog.onConfirm();
      finishList(list);
      finishQuota({ items: [{ id: "old", available: true, remainingPercent: 1 }] });
      await Promise.all([pendingList, pendingQuota]);
    });
    expect(result.current.account?.billing.remainingPercent).toBe(72);
    expect(result.current.savedAccounts).toEqual([]);
    expect(result.current.activeAccountId).toBeNull();
    expect(result.current.accountQuotas).toEqual({});
    expect(api.accountRemove).not.toHaveBeenCalled();
  });
});
