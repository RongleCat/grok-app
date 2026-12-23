/**
 * Official account snapshot, quota probe, and multi-account switcher.
 *
 * Owns the Account page / user-menu projection. Host fills
 * {@link AccountQuotaChromeHost} so setup-gate and focused-session reset
 * stay late-bound. Transcript import is not account knowledge — host may
 * call {@link runWithAccountBusy} for the shared spinner.
 */
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type MutableRefObject,
} from "react";
import { createT } from "@/i18n";
import * as api from "@/lib/api";
import type { AppDialog } from "@/lib/app/appDialogTypes";
import {
  canFetchOfficialQuota,
  mergeAccountStatusPreservingLocalUsage,
} from "@/lib/accountQuotaRefresh";
import {
  quotaFromHostItem,
  type SwitcherQuota,
} from "@/lib/accountSwitcherQuota";
import { isAccountConnected, supportsSavedAccounts } from "@/lib/accountUi";
import { useAccountQuotaAutoRefresh } from "@/hooks/useAccountQuotaAutoRefresh";

type TFn = ReturnType<typeof createT>;

export type AccountQuotaChromeHost = {
  tr: TFn;
  showToast: (msg: string, ms?: number) => void;
  setAppDialog: (dialog: AppDialog) => void;
  noteAccountConnected: (next: { auth: boolean; cliFound: boolean }) => void;
  resetFocusedSession: () => void;
};

function emptyHost(): AccountQuotaChromeHost {
  const noop = () => {};
  return {
    tr: ((k: string) => k) as TFn,
    showToast: noop,
    setAppDialog: noop,
    noteAccountConnected: noop,
    resetFocusedSession: noop,
  };
}

export function createAccountQuotaChromeHost(): AccountQuotaChromeHost {
  return emptyHost();
}

export function useAccountQuotaChrome(opts: {
  hostRef: MutableRefObject<AccountQuotaChromeHost>;
  manualCliPath: string | null | undefined;
  accountSettingsOpen: boolean;
}) {
  const hostRef = opts.hostRef;
  const manualCliPath = opts.manualCliPath ?? null;

  const [account, setAccount] = useState<api.AccountStatus | null>(null);
  const [accountLoading, setAccountLoading] = useState(false);
  const [accountBusy, setAccountBusy] = useState(false);
  const [accountHeatmapError, setAccountHeatmapError] = useState<unknown>(null);
  const [accountProbeError, setAccountProbeError] = useState<unknown>(null);
  const [loginHint, setLoginHint] = useState<string | null>(null);
  const [savedAccounts, setSavedAccounts] = useState<api.SavedAccount[]>([]);
  const [activeAccountId, setActiveAccountId] = useState<string | null>(null);
  const [accountQuotas, setAccountQuotas] = useState<
    Record<string, SwitcherQuota>
  >({});

  // Only confirmed 1.x status enables auth.json operations. Async reads and
  // confirmations must still belong to that same CLI when they finish.
  const cli = useRef({ path: manualCliPath, issued: 0, applied: 0 });
  const snapshotAccess = useRef<symbol | null>(null);
  const clearSnapshots = useCallback(() => {
    if (!snapshotAccess.current) return;
    snapshotAccess.current = null;
    setSavedAccounts([]);
    setActiveAccountId(null);
    setAccountQuotas({});
  }, []);

  const applyAccountSnapshot = useCallback(
    (st: api.AccountStatus | null, includeLocalUsage = true) => {
      if (!st) return;
      if (supportsSavedAccounts(st)) {
        snapshotAccess.current ??= Symbol();
      } else {
        clearSnapshots();
      }
      setAccount((prev) =>
        includeLocalUsage ? st : mergeAccountStatusPreservingLocalUsage(prev, st),
      );
    },
    [clearSnapshots],
  );

  const runWithAccountBusy = useCallback(async (fn: () => Promise<void>) => {
    setAccountBusy(true);
    try {
      await fn();
    } finally {
      setAccountBusy(false);
    }
  }, []);

  const refreshSavedAccounts = useCallback(async () => {
    const access = snapshotAccess.current;
    if (!access || !api.isTauri()) return;
    try {
      const list = await api.accountsList();
      if (access !== snapshotAccess.current) return;
      setSavedAccounts(list.profiles ?? []);
      setActiveAccountId(list.activeId ?? null);
    } catch {
      /* ignore */
    }
  }, []);

  const refreshAccount = useCallback(
    async (refreshOpts?: {
      refreshBilling?: boolean;
      quiet?: boolean;
      includeLocalUsage?: boolean;
      isCurrent?: () => boolean;
    }) => {
      if (!api.isTauri()) {
        setAccountHeatmapError({ code: "host_only", message: "need tauri" });
        setAccountProbeError({
          code: "host_only",
          message: "Account requires Tauri desktop runtime",
        });
        return;
      }
      const source = cli.current;
      if (source.path !== manualCliPath) return;
      // In-place CLI updates keep the same path. A slower 1.x status must
      // not re-enable snapshots after a newer unified response has landed.
      const request = ++source.issued;
      const isCurrent = () =>
        cli.current === source && (refreshOpts?.isCurrent?.() ?? true);
      const quiet = refreshOpts?.quiet === true;
      const includeLocalUsage = refreshOpts?.includeLocalUsage ?? true;
      if (!quiet) setAccountLoading(true);
      try {
        const st = await api.accountStatus({
          refreshBilling: refreshOpts?.refreshBilling ?? true,
          includeLocalUsage,
          manualCliPath: manualCliPath || null,
        });
        if (!isCurrent() || request < source.applied) return;
        source.applied = request;
        applyAccountSnapshot(st, includeLocalUsage);
        if (!quiet) setAccountHeatmapError(null);
        setAccountProbeError(null);
        hostRef.current.noteAccountConnected({
          auth: isAccountConnected(st),
          cliFound: !!st?.cliFound,
        });
        if (!quiet) await refreshSavedAccounts();
        void api.trayRefresh();
      } catch (e) {
        if (!isCurrent() || request < source.applied) return;
        console.warn("account status failed", e);
        if (!quiet) {
          setAccountHeatmapError(e);
          setAccountProbeError(e);
        }
      } finally {
        if (!quiet && isCurrent()) setAccountLoading(false);
      }
    },
    [applyAccountSnapshot, hostRef, manualCliPath, refreshSavedAccounts],
  );

  const refreshAccountQuotas = useCallback(async () => {
    const access = snapshotAccess.current;
    if (!access || !api.isTauri()) return;
    try {
      const r = await api.accountsQuota();
      if (access !== snapshotAccess.current) return;
      const map: Record<string, SwitcherQuota> = {};
      for (const item of r.items ?? []) {
        map[item.id] = quotaFromHostItem(item);
      }
      setAccountQuotas(map);
    } catch {
      /* rows stay on live seed / em dash */
    }
  }, []);

  const runAccountLogin = useCallback(
    async (method: "oauth" | "device" = "oauth"): Promise<boolean> => {
      const h = hostRef.current;
      if (!api.isTauri()) {
        h.showToast(h.tr("error.needTauri"));
        return false;
      }
      setAccountBusy(true);
      setLoginHint(null);
      try {
        const res = await api.accountLogin(method);
        if (res.ok) {
          setLoginHint(null);
        } else if (res.timedOut) {
          const msg = `${h.tr("account.loginTimeout")} ${h.tr(
            "account.loginUnreachableHint",
          )}`;
          setLoginHint(msg);
          h.showToast(msg, 10000);
        } else {
          const msg = res.message || h.tr("account.loginFailed");
          setLoginHint(msg);
          h.showToast(msg, 6000);
        }
        if (res.deviceUrl) {
          try {
            await api.openExternalUrl(res.deviceUrl);
          } catch {
            /* host may already open it */
          }
        }
        await refreshAccount({ refreshBilling: true });
        if (res.ok) h.resetFocusedSession();
        return !!res.ok;
      } catch (e) {
        const msg = String(e);
        setLoginHint(msg);
        h.showToast(msg, 4500);
        return false;
      } finally {
        setAccountBusy(false);
      }
    },
    [hostRef, refreshAccount],
  );

  const cancelAccountLogin = useCallback(async () => {
    try {
      await api.accountLoginCancel();
    } catch {
      /* still unlock UI */
    }
    setAccountBusy(false);
  }, []);

  const submitAccountLoginCode = useCallback(
    async (code: string) => {
      const h = hostRef.current;
      if (!api.isTauri()) {
        h.showToast(h.tr("error.needTauri"));
        return;
      }
      try {
        await api.accountLoginSubmitCode(code);
        h.showToast(h.tr("account.loginPasteOk"), 4000);
      } catch (e) {
        const msg = `${h.tr("account.loginPasteFailed")}: ${String(e)}`;
        setLoginHint(msg);
        h.showToast(msg, 5000);
      }
    },
    [hostRef],
  );

  const runSaveAccount = useCallback(async () => {
    if (!snapshotAccess.current || !api.isTauri()) return;
    const h = hostRef.current;
    setAccountBusy(true);
    try {
      await api.accountSaveCurrent();
      await refreshSavedAccounts();
    } catch (e) {
      h.showToast(String(e), 4500);
    } finally {
      setAccountBusy(false);
    }
  }, [hostRef, refreshSavedAccounts]);

  const runAddAccount = useCallback(async () => {
    const access = snapshotAccess.current;
    if (!access) return;
    const h = hostRef.current;
    if (!api.isTauri()) {
      h.showToast(h.tr("error.needTauri"));
      return;
    }
    if (account?.profile?.signedIn) {
      setAccountBusy(true);
      try {
        await api.accountSaveCurrent();
        await refreshSavedAccounts();
      } catch (e) {
        h.showToast(String(e), 3500);
      } finally {
        setAccountBusy(false);
      }
    }
    if (snapshotAccess.current === access) await runAccountLogin("oauth");
  }, [account?.profile?.signedIn, hostRef, refreshSavedAccounts, runAccountLogin]);

  const runSwitchAccount = useCallback(
    async (id: string) => {
      if (!snapshotAccess.current || !api.isTauri()) return;
      const h = hostRef.current;
      setAccountBusy(true);
      try {
        await api.accountSwitch(id);
        await refreshAccount({ refreshBilling: true });
        h.resetFocusedSession();
      } catch (e) {
        h.showToast(String(e), 4500);
      } finally {
        setAccountBusy(false);
      }
    },
    [hostRef, refreshAccount],
  );

  const runRemoveAccount = useCallback(
    (id: string) => {
      const access = snapshotAccess.current;
      if (!access || !api.isTauri()) return;
      const h = hostRef.current;
      h.setAppDialog({
        kind: "confirm",
        title: h.tr("account.profileRemove"),
        message: h.tr("account.profilesHint"),
        confirmLabel: h.tr("account.profileRemove"),
        danger: true,
        onConfirm: async () => {
          if (access !== snapshotAccess.current) return;
          setAccountBusy(true);
          try {
            await api.accountRemove(id);
            await refreshSavedAccounts();
          } catch (e) {
            h.showToast(String(e), 4500);
          } finally {
            setAccountBusy(false);
          }
        },
      });
    },
    [hostRef, refreshSavedAccounts],
  );

  const runAccountLogout = useCallback(async () => {
    if (!api.isTauri()) return;
    const h = hostRef.current;
    setAccountBusy(true);
    try {
      await api.accountLogout();
      await refreshAccount({ refreshBilling: false });
      h.resetFocusedSession();
    } catch (e) {
      h.showToast(String(e), 4500);
    } finally {
      setAccountBusy(false);
    }
  }, [hostRef, refreshAccount]);

  useEffect(() => {
    if (!api.isTauri()) return;
    if (cli.current.path !== manualCliPath) {
      cli.current = { path: manualCliPath, issued: 0, applied: 0 };
      clearSnapshots();
      setAccount(null);
    }
    let cancelled = false;
    void (async () => {
      const isCurrent = () => !cancelled;
      await refreshAccount({ refreshBilling: false, isCurrent });
      if (cancelled) return;
      await refreshAccount({ refreshBilling: true, isCurrent });
    })();
    return () => {
      cancelled = true;
    };
  }, [clearSnapshots, manualCliPath, refreshAccount]);

  useEffect(() => {
    if (!opts.accountSettingsOpen) return;
    void refreshAccount({ refreshBilling: true });
  }, [opts.accountSettingsOpen, refreshAccount]);

  useAccountQuotaAutoRefresh({
    enabled: api.isTauri(),
    canFetch: canFetchOfficialQuota(account),
    refresh: (isCurrent) =>
      refreshAccount({
        refreshBilling: true,
        quiet: true,
        includeLocalUsage: false,
        isCurrent,
      }),
  });

  return {
    account,
    accountLoading,
    accountBusy,
    accountHeatmapError,
    accountProbeError,
    loginHint,
    savedAccounts,
    activeAccountId,
    accountQuotas,
    applyAccountSnapshot,
    runWithAccountBusy,
    refreshAccount,
    refreshSavedAccounts,
    refreshAccountQuotas,
    runAccountLogin,
    cancelAccountLogin,
    submitAccountLoginCode,
    runSaveAccount,
    runAddAccount,
    runSwitchAccount,
    runRemoveAccount,
    runAccountLogout,
  };
}
