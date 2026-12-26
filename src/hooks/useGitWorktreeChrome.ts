/**
 * Git worktree chrome: list, create, GC, ship, switch/remove, session badges.
 * Host fills {@link GitWorktreeChromeHost} in place so bind/open/settings
 * verbs stay late-bound at the composition root.
 */
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type MutableRefObject,
} from "react";
import type { SidebarSessionWorktreeBadgeProp } from "@/components/SidebarSessionRow";
import * as api from "@/lib/api";
import {
  type SessionRow,
} from "@/lib/app/sidebarModels";
import { filterCliWorktreesForProject } from "@/lib/cliWorktrees";
import {
  applyGitStatusBranch,
  canRemoveWorktree,
  mainWorktreePath,
  pathsEqual,
  resolveSessionWorktreeBadge,
  sessionWorktreeTooltip,
  worktreeRemoveErrorSuggestsForce,
  WORKTREE_PROVISIONED_EVENT,
  WORKTREE_COLLECT_EVENT,
  type SessionWorktreeBadge,
  type WorktreeProvisionedEvent,
  type WorktreeCollectEvent,
} from "@/lib/gitWorktree";
import {
  worktreeCollectStore,
} from "@/lib/worktreeCollectStatus";
import {
  PR_HUB_ANCHOR_ID,
  buildPrHubDeepLink,
  parseGithubPrNumber,
} from "@/lib/prHubDeepLink";
import {
  canShipWorktree,
  combineShipOutcome,
  defaultPrTitleFromBranch,
  redactShipOutput,
  sanitizePrBody,
  sanitizePrTitle,
  shipOutcomeSummary,
} from "@/lib/wtShipFlow";
import { useGitBranches } from "./useGitBranches";
import type {
  GitWorktreeChromeHost,
  GitWorktreeChromeOverlay,
} from "./useGitWorktreeChrome.types";

export {
  createGitWorktreeChromeHost,
  type GitWorktreeChromeHost,
  type GitWorktreeChromeOverlay,
  type GitWorktreeGcOverlay,
  type GitWorktreeShipOverlay,
} from "./useGitWorktreeChrome.types";

type GitStatusPatch = {
  available?: boolean | null;
  branch?: string | null;
};

export function useGitWorktreeChrome(opts: {
  hostRef: MutableRefObject<GitWorktreeChromeHost>;
  projectPath: string | null;
}) {
  const hostRef = opts.hostRef;
  const [gitWorktrees, setGitWorktrees] = useState<api.GitWorktreeEntry[]>([]);
  const [gitWorktreesAvailable, setGitWorktreesAvailable] = useState<
    boolean | null
  >(null);
  const [gitWorktreesLoading, setGitWorktreesLoading] = useState(false);
  const [gitWorktreesReason, setGitWorktreesReason] = useState<string | null>(
    null,
  );
  const [cliWorktrees, setCliWorktrees] = useState<api.CliWorktreeEntry[]>([]);
  const [cliWorktreesAvailable, setCliWorktreesAvailable] = useState<
    boolean | null
  >(null);
  const [cliWorktreesLoading, setCliWorktreesLoading] = useState(false);
  const [cliWorktreesReason, setCliWorktreesReason] = useState<string | null>(
    null,
  );
  const [worktreeGcOpen, setWorktreeGcOpen] = useState(false);
  const [worktreeGcForce, setWorktreeGcForce] = useState(false);
  const [worktreeGcBusy, setWorktreeGcBusy] = useState(false);
  const [worktreeGcPreviewBusy, setWorktreeGcPreviewBusy] = useState(false);
  const [worktreeGcError, setWorktreeGcError] = useState<string | null>(null);
  const [worktreeGcPreview, setWorktreeGcPreview] =
    useState<api.GitWorktreeGcResult | null>(null);
  const [shipOpen, setShipOpen] = useState(false);
  const [shipTitle, setShipTitle] = useState("");
  const [shipBody, setShipBody] = useState("");
  const [shipDraft, setShipDraft] = useState(false);
  const [shipCreatePr, setShipCreatePr] = useState(true);
  const [shipBusy, setShipBusy] = useState(false);
  const [shipError, setShipError] = useState<string | null>(null);
  const [shipBranch, setShipBranch] = useState<string | null>(null);
  const [shipStatus, setShipStatus] = useState<string | null>(null);
  const [shipSuccess, setShipSuccess] = useState<{
    prUrl: string;
    prNumber: number | null;
  } | null>(null);

  const gitWorktreesReqRef = useRef(0);
  const gitWorktreesPathRef = useRef<string | null>(null);
  const refreshGitWorktrees = useCallback(async () => {
    const path = opts.projectPath?.trim() || null;
    if (!path || !api.isTauri()) {
      gitWorktreesReqRef.current += 1;
      gitWorktreesPathRef.current = null;
      setGitWorktrees([]);
      setGitWorktreesAvailable(null);
      setGitWorktreesReason(null);
      setGitWorktreesLoading(false);
      return;
    }
    const reqId = ++gitWorktreesReqRef.current;
    // Drop stale rows when the active path changes; same-path refresh keeps
    // the previous list so the menu does not flash empty.
    if (gitWorktreesPathRef.current !== path) {
      gitWorktreesPathRef.current = path;
      setGitWorktrees([]);
      setGitWorktreesAvailable(null);
      setGitWorktreesReason(null);
    }
    setGitWorktreesLoading(true);
    try {
      const res = await api.gitWorktreesList(path);
      if (reqId !== gitWorktreesReqRef.current) return;
      if (!res.available) {
        setGitWorktrees([]);
        setGitWorktreesAvailable(false);
        setGitWorktreesReason(res.reason?.trim() || "unavailable");
      } else {
        setGitWorktrees(res.worktrees ?? []);
        setGitWorktreesAvailable(true);
        setGitWorktreesReason(null);
      }
    } catch (e) {
      if (reqId !== gitWorktreesReqRef.current) return;
      setGitWorktrees([]);
      setGitWorktreesAvailable(false);
      setGitWorktreesReason(String(e));
    } finally {
      if (reqId === gitWorktreesReqRef.current) {
        setGitWorktreesLoading(false);
      }
    }
  }, [opts.projectPath]);

  useEffect(() => {
    void refreshGitWorktrees();
  }, [refreshGitWorktrees]);

  const cliWorktreesReqRef = useRef(0);
  const refreshCliWorktrees = useCallback(async () => {
    const h = hostRef.current;
    if (!api.isTauri()) {
      cliWorktreesReqRef.current += 1;
      setCliWorktrees([]);
      setCliWorktreesAvailable(null);
      setCliWorktreesReason(null);
      setCliWorktreesLoading(false);
      return;
    }
    const reqId = ++cliWorktreesReqRef.current;
    setCliWorktreesLoading(true);
    try {
      const projectPath = h.activeProject?.path?.trim() || null;
      const repoSlug = projectPath
        ? projectPath.replace(/\\/g, "/").split("/").filter(Boolean).pop() ||
          null
        : null;
      const res = await api.cliWorktreesList({
        all: false,
        // CLI --repo matches repo_name, not folder basename. Leave unfiltered;
        // UI filters by source path / worktrees slug.
        repo: null,
      });
      if (reqId !== cliWorktreesReqRef.current) return;
      if (!res.available) {
        setCliWorktrees([]);
        setCliWorktreesAvailable(false);
        setCliWorktreesReason(res.reason?.trim() || "unavailable");
      } else {
        const filtered = filterCliWorktreesForProject(
          res.worktrees ?? [],
          projectPath,
          repoSlug,
        );
        setCliWorktrees(filtered);
        setCliWorktreesAvailable(true);
        setCliWorktreesReason(null);
      }
    } catch (e) {
      if (reqId !== cliWorktreesReqRef.current) return;
      setCliWorktrees([]);
      setCliWorktreesAvailable(false);
      setCliWorktreesReason(String(e));
    } finally {
      if (reqId === cliWorktreesReqRef.current) {
        setCliWorktreesLoading(false);
      }
    }
  }, [hostRef]);

  useEffect(() => {
    if (gitWorktreesAvailable === true) {
      void refreshCliWorktrees();
    } else if (gitWorktreesAvailable === false) {
      cliWorktreesReqRef.current += 1;
      setCliWorktrees([]);
      setCliWorktreesAvailable(null);
      setCliWorktreesReason(null);
      setCliWorktreesLoading(false);
    }
  }, [gitWorktreesAvailable, refreshCliWorktrees]);

  const applyStatusBranch = useCallback(
    (path: string, status: GitStatusPatch | null | undefined) => {
      setGitWorktrees((prev) => applyGitStatusBranch(prev, path, status));
    },
    [],
  );

  // Host collects a bound worktree when its last chat is archived or deleted
  // (`git worktree remove`, never forced). Track `started` immediately for the
  // global status pill; resync sessions / worktree lists on `finished`.
  // Feedback (success / failure / timeout) lives in the always-mounted
  // WorktreeCollectIndicator pill so it never duplicates across hooks.
  useEffect(() => {
    if (!api.isTauri()) return;
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    void api
      .listen<WorktreeCollectEvent>(WORKTREE_COLLECT_EVENT, (ev) => {
        const isFinished = ev?.phase !== "started";
        worktreeCollectStore.handleEvent(ev);
        if (!isFinished) return;
        const h = hostRef.current;
        void h.refreshSessions();
        void refreshGitWorktrees();
      })
      .then((off) => {
        if (cancelled) off();
        else unlisten = off;
      });
    // Reconcile collections already running when this window mounts/reloads.
    const requestedAt = Date.now();
    void api
      .worktreeCollectActiveList()
      .then((active) => {
        if (!cancelled && Array.isArray(active)) {
          worktreeCollectStore.applyActiveSnapshot(active, Date.now(), requestedAt);
        }
      })
      .catch((err) => {
        console.warn("[worktree-collect] active list query failed", err);
      });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [hostRef, refreshGitWorktrees]);

  // 会话被命名后，宿主在绑定的 worktree 里检出 / 改名分支。徽标与列表都要跟上。
  useEffect(() => {
    if (!api.isTauri()) return;
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    void api
      .listen<WorktreeProvisionedEvent>(WORKTREE_PROVISIONED_EVENT, () => {
        const h = hostRef.current;
        void h.refreshSessions();
        void refreshGitWorktrees();
      })
      .then((off) => {
        if (cancelled) off();
        else unlisten = off;
      });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [hostRef, refreshGitWorktrees]);

  const openWorktreeGc = useCallback(() => {
    setWorktreeGcForce(false);
    setWorktreeGcError(null);
    setWorktreeGcBusy(false);
    setWorktreeGcPreview(null);
    setWorktreeGcOpen(true);
  }, []);

  const cwdPath = opts.projectPath?.trim() || null;

  const openShipFlow = useCallback(() => {
    const h = hostRef.current;
    if (worktreeCollectStore.isPathCollecting(cwdPath)) {
      h.showToast(h.tr("worktreeCollect.actionBusy"), 3000);
      return;
    }
    if (!api.isTauri() || !cwdPath || !h.activeProject) {
      h.showToast(h.tr("composer.worktreeShipNeedProject"), 3500);
      return;
    }
    const current =
      gitWorktrees.find((w) => pathsEqual(w.path, cwdPath)) ?? null;
    const branch =
      current?.branch?.trim() ||
      (h.session.sessionId
        ? h.sessions.find((s) => s.id === h.session.sessionId)?.worktreeBranch
        : null) ||
      null;
    if (
      !canShipWorktree({
        branch,
        detached: current?.detached ?? !branch,
        available: gitWorktreesAvailable,
      })
    ) {
      if (current?.detached) {
        h.showToast(h.tr("composer.worktreeShipDetached"), 4000);
        return;
      }
    }
    setShipBranch(branch);
    setShipTitle(defaultPrTitleFromBranch(branch));
    setShipBody("");
    setShipDraft(false);
    setShipCreatePr(true);
    setShipError(null);
    setShipStatus(null);
    setShipSuccess(null);
    setShipBusy(false);
    setShipOpen(true);
  }, [cwdPath, gitWorktrees, gitWorktreesAvailable, hostRef]);

  const closeShipFlow = useCallback(() => {
    if (shipBusy) return;
    setShipOpen(false);
    setShipError(null);
    setShipStatus(null);
    setShipSuccess(null);
  }, [shipBusy]);

  const openPrHubFromShip = useCallback(
    (prNumber: number | null) => {
      const h = hostRef.current;
      try {
        if (!h.activeProject?.path?.trim()) {
          h.showToast(h.tr("composer.worktreeShipOpenHubFailed"), 4000);
          return;
        }
        h.setPrHubHighlightPr(prNumber);
        h.setSettingsFocusAnchor(PR_HUB_ANCHOR_ID);
        h.navigateSettings("runtime", "tools");
        if (typeof window !== "undefined") {
          const hash = buildPrHubDeepLink({ prNumber });
          if (window.location.hash !== hash) {
            window.location.hash = hash;
          }
        }
        setShipOpen(false);
        setShipSuccess(null);
        setShipError(null);
        setShipStatus(null);
      } catch {
        h.showToast(h.tr("composer.worktreeShipOpenHubFailed"), 4000);
      }
    },
    [hostRef],
  );

  const submitShipFlow = useCallback(async () => {
    const h = hostRef.current;
    if (!api.isTauri() || !cwdPath) return;
    let title: string;
    let body: string;
    try {
      title = sanitizePrTitle(shipTitle);
      body = sanitizePrBody(shipBody);
    } catch (e) {
      setShipError(String(e));
      return;
    }
    setShipBusy(true);
    setShipError(null);
    setShipSuccess(null);
    setShipStatus(h.tr("composer.worktreeShipPushing"));
    try {
      const push = await api.gitPushBranch(cwdPath);
      let pr: api.GhPrCreateResult | null = null;
      if (shipCreatePr) {
        setShipStatus(h.tr("composer.worktreeShipCreatingPr"));
        pr = await api.ghPrCreate({
          projectPath: cwdPath,
          title,
          body,
          draft: shipDraft,
          base: "main",
        });
      }
      const outcome = combineShipOutcome(push, pr, {
        createPr: shipCreatePr,
      });
      const summary = shipOutcomeSummary(outcome);
      if (outcome.ok) {
        setShipStatus(null);
        if (outcome.prUrl) {
          const prNumber = parseGithubPrNumber(outcome.prUrl);
          setShipSuccess({ prUrl: outcome.prUrl, prNumber });
        } else {
          setShipOpen(false);
          setShipSuccess(null);
        }
      } else {
        const detail = redactShipOutput(
          outcome.failReason ||
            pr?.reason ||
            push.reason ||
            summary ||
            "ship failed",
          600,
        );
        setShipError(detail);
        setShipStatus(null);
        h.showToast(
          shipCreatePr
            ? h.tr("composer.worktreeShipFailed", { reason: detail })
            : h.tr("composer.worktreeShipPushFailed", { reason: detail }),
          6000,
        );
      }
    } catch (e) {
      const msg = redactShipOutput(String(e), 600);
      setShipError(msg);
      setShipStatus(null);
      h.showToast(h.tr("composer.worktreeShipFailed", { reason: msg }), 6000);
    } finally {
      setShipBusy(false);
    }
  }, [cwdPath, hostRef, shipBody, shipCreatePr, shipDraft, shipTitle]);

  const refreshWorktreeGcPreview = useCallback(async () => {
    const h = hostRef.current;
    if (!api.isTauri() || !h.activeProject?.path || !worktreeGcOpen) return;
    setWorktreeGcPreviewBusy(true);
    setWorktreeGcError(null);
    try {
      // Object form — positional (path, force, dryRun) is easy to invert.
      const res = await api.gitWorktreeGc({
        projectPath: h.activeProject.path,
        dryRun: true,
        force: worktreeGcForce,
      });
      setWorktreeGcPreview(res);
    } catch (e) {
      setWorktreeGcPreview(null);
      setWorktreeGcError(String(e));
    } finally {
      setWorktreeGcPreviewBusy(false);
    }
  }, [hostRef, worktreeGcForce, worktreeGcOpen]);

  useEffect(() => {
    if (!worktreeGcOpen) return;
    void refreshWorktreeGcPreview();
  }, [worktreeGcOpen, refreshWorktreeGcPreview]);

  const submitWorktreeGc = useCallback(async () => {
    const h = hostRef.current;
    if (!api.isTauri() || !h.activeProject?.path) return;
    setWorktreeGcBusy(true);
    setWorktreeGcError(null);
    try {
      const res = await api.gitWorktreeGc({
        projectPath: h.activeProject.path,
        dryRun: false,
        force: worktreeGcForce,
      });
      const pruned = res.prunedCount ?? res.pruned ?? 0;
      h.showToast(
        pruned > 0
          ? h.tr("composer.worktreeGcDone", { n: String(pruned) })
          : h.tr("composer.worktreeGcDoneNone"),
        4000,
      );
      setWorktreeGcOpen(false);
      setWorktreeGcPreview(null);
      setWorktreeGcForce(false);
      await refreshGitWorktrees();
    } catch (e) {
      setWorktreeGcError(String(e));
    } finally {
      setWorktreeGcBusy(false);
    }
  }, [hostRef, refreshGitWorktrees, worktreeGcForce]);

  const switchToWorktree = useCallback(
    async (wt: api.GitWorktreeEntry) => {
      const h = hostRef.current;
      if (worktreeCollectStore.isPathCollecting(wt.path)) {
        h.showToast(h.tr("worktreeCollect.actionBusy"), 3000);
        return;
      }
      if (!api.isTauri()) return;
      const path = wt.path?.trim();
      if (!path) return;
      // worktree 归 workspace 后台管理：路径永远不变成侧边栏项目，只绑定
      // 当前会话（或尚未发送的草稿）。workspace 本身保持不变。
      const branch = (wt.branch || "").trim() || null;
      const liveId = h.viewingSessionIdRef.current || h.session.sessionId || null;
      const isWorkspaceRoot = pathsEqual(path, h.activeProject?.path);
      try {
        if (liveId) {
          await api.sessionSetWorktree(liveId, {
            worktreePath: isWorkspaceRoot ? null : path,
            worktreeBranch: isWorkspaceRoot ? null : branch,
          });
          await h.refreshSessions();
          if (!isWorkspaceRoot) {
            h.showToast(
              h.tr("session.worktreeBound", {
                branch: branch || h.tr("composer.worktreeDetached"),
              }),
              3200,
            );
          }
        } else if (isWorkspaceRoot) {
          h.clearDraftWorktree();
        } else {
          h.setDraftWorktree(path, branch);
        }
        await refreshGitWorktrees();
      } catch (e) {
        h.showToast(String(e), 4500);
      }
    },
    [hostRef, refreshGitWorktrees],
  );

  const executeWorktreeRemove = useCallback(
    async (wt: api.GitWorktreeEntry, force: boolean) => {
      const h = hostRef.current;
      if (!api.isTauri() || !canRemoveWorktree(wt)) return;
      if (worktreeCollectStore.isPathCollecting(wt.path)) {
        h.showToast(h.tr("worktreeCollect.actionBusy"), 3000);
        return;
      }
      const mainPath =
        mainWorktreePath(gitWorktrees) || h.activeProject?.path?.trim() || "";
      if (!mainPath) {
        h.showToast(h.tr("composer.worktreeRemoveFailed"), 4000);
        return;
      }
      try {
        await api.gitWorktreeRemove({
          projectPath: mainPath,
          worktreePath: wt.path,
          force,
        });
        try {
          const linked = h.sessions.filter(
            (s) =>
              s.isWorktreeSession || pathsEqual(s.worktreePath, wt.path),
          );
          for (const s of linked) {
            if (
              pathsEqual(s.worktreePath, wt.path) ||
              (!s.worktreePath &&
                pathsEqual(
                  h.projects.find((p) => p.id === s.projectId)?.path,
                  wt.path,
                ))
            ) {
              await api.sessionSetWorktree(s.id, {
                worktreePath: null,
                worktreeBranch: null,
              });
            }
          }
          if (linked.length) await h.refreshSessions();
        } catch {
          /* soft-fail */
        }
        // worktree 不再是侧边栏项目，移除后只需要刷新列表；会话绑定已在上面清掉。
        h.clearDraftWorktree(wt.path);
        await refreshGitWorktrees();
      } catch (e) {
        const err = String(e);
        if (!force && worktreeRemoveErrorSuggestsForce(err)) {
          h.setAppDialog({
            kind: "confirm",
            title: h.tr("composer.worktreeRemoveTitle"),
            message: `${h.tr("composer.worktreeRemoveForce")}\n\n${err}`,
            confirmLabel: h.tr("composer.worktreeRemove"),
            danger: true,
            onConfirm: () => {
              void executeWorktreeRemove(wt, true);
            },
          });
          return;
        }
        h.showToast(`${h.tr("composer.worktreeRemoveFailed")}: ${err}`, 5000);
      }
    },
    [gitWorktrees, hostRef, refreshGitWorktrees],
  );

  const confirmRemoveWorktree = useCallback(
    (wt: api.GitWorktreeEntry) => {
      const h = hostRef.current;
      if (!canRemoveWorktree(wt)) return;
      if (worktreeCollectStore.isPathCollecting(wt.path)) {
        h.showToast(h.tr("worktreeCollect.actionBusy"), 3000);
        return;
      }
      const branch = wt.branch?.trim() || h.tr("composer.worktreeDetached");
      const isCurrent = pathsEqual(wt.path, h.activeProject?.path);
      const parts = [
        h.tr("composer.worktreeRemoveHint"),
        h.tr("composer.worktreeRemoveConfirm", {
          branch,
          path: wt.path,
        }),
      ];
      if (isCurrent) {
        parts.push(h.tr("composer.worktreeRemoveCurrentWarn"));
      }
      h.setAppDialog({
        kind: "confirm",
        title: h.tr("composer.worktreeRemoveTitle"),
        message: parts.join("\n\n"),
        confirmLabel: h.tr("composer.worktreeRemove"),
        danger: true,
        onConfirm: () => {
          void executeWorktreeRemove(wt, false);
        },
      });
    },
    [executeWorktreeRemove, hostRef],
  );

  const markSessionWorktree = useCallback(
    async (
      sessionId: string | null | undefined,
      path: string,
      branch: string | null | undefined,
    ) => {
      const h = hostRef.current;
      if (!sessionId || !api.isTauri()) return;
      const p = path.trim();
      if (!p) return;
      try {
        await api.sessionSetWorktree(sessionId, {
          worktreePath: p,
          worktreeBranch: (branch || "").trim() || null,
        });
        await h.refreshSessions();
      } catch {
        /* soft-fail */
      }
    },
    [hostRef],
  );

  const {
    gitBranches,
    gitBranchesAvailable,
    gitBranchesLoading,
    gitBranchesReason,
    gitBranchesBusy,
    refreshGitBranches,
    switchToBranch,
  } = useGitBranches({
    hostRef,
    projectPath: opts.projectPath,
    gitWorktrees,
    switchToWorktree,
    applyStatusBranch,
    markSessionWorktree,
    refreshGitWorktrees,
  });

  const sessionWorktreeBadgeFor = useCallback(
    (s: SessionRow): SessionWorktreeBadge | null => {
      const h = hostRef.current;
      const proj = s.projectId
        ? (h.projects.find((p) => p.id === s.projectId) ?? null)
        : null;
      return resolveSessionWorktreeBadge(
        {
          worktreePath: s.worktreePath,
          worktreeBranch: s.worktreeBranch,
          isWorktreeSession: s.isWorktreeSession,
        },
        proj?.path ?? s.worktreePath,
        gitWorktrees,
      );
    },
    [gitWorktrees, hostRef],
  );

  const buildSidebarWorktreeBadge = useCallback(
    (s: SessionRow): SidebarSessionWorktreeBadgeProp | null => {
      const h = hostRef.current;
      const wtBadge = sessionWorktreeBadgeFor(s);
      if (!wtBadge) return null;
      const title = sessionWorktreeTooltip(wtBadge, {
        worktreeLabel: h.tr("session.worktreeBadge"),
        detachedLabel: h.tr("composer.worktreeDetached"),
      });
      return {
        title,
        ariaLabel: h.tr("session.worktreeBadgeAria", {
          branch: wtBadge.branch || h.tr("composer.worktreeDetached"),
        }),
      };
    },
    [hostRef, sessionWorktreeBadgeFor],
  );

  const worktreeChrome: GitWorktreeChromeOverlay = {
    gc: {
      open: worktreeGcOpen,
      busy: worktreeGcBusy,
      previewBusy: worktreeGcPreviewBusy,
      force: worktreeGcForce,
      preview: worktreeGcPreview,
      error: worktreeGcError,
      close: () => {
        setWorktreeGcOpen(false);
        setWorktreeGcError(null);
        setWorktreeGcPreview(null);
        setWorktreeGcForce(false);
      },
      submit: () => {
        void submitWorktreeGc();
      },
      setForce: setWorktreeGcForce,
    },
    ship: {
      open: shipOpen,
      busy: shipBusy,
      success: shipSuccess,
      title: shipTitle,
      body: shipBody,
      createPr: shipCreatePr,
      draft: shipDraft,
      branch: shipBranch,
      status: shipStatus,
      error: shipError,
      close: closeShipFlow,
      submit: () => {
        void submitShipFlow();
      },
      setTitle: (value) => {
        setShipTitle(value);
        setShipError(null);
      },
      setBody: (value) => {
        setShipBody(value);
        setShipError(null);
      },
      setCreatePr: setShipCreatePr,
      setDraft: setShipDraft,
      openPrHub: openPrHubFromShip,
    },
  };

  return {
    gitWorktrees,
    gitWorktreesAvailable,
    gitWorktreesLoading,
    gitWorktreesReason,
    gitBranches,
    gitBranchesAvailable,
    gitBranchesLoading,
    gitBranchesReason,
    gitBranchesBusy,
    cliWorktrees,
    cliWorktreesAvailable,
    cliWorktreesLoading,
    cliWorktreesReason,
    openWorktreeGc,
    openShipFlow,
    confirmRemoveWorktree,
    switchToWorktree,
    switchToBranch,
    markSessionWorktree,
    sessionWorktreeBadgeFor,
    buildSidebarWorktreeBadge,
    refreshGitWorktrees,
    refreshCliWorktrees,
    refreshGitBranches,
    applyStatusBranch,
    worktreeChrome,
  };
}
