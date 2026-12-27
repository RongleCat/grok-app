/**
 * Session connect + live map subscription.
 * Host fills {@link SessionConnectHost} in place; connect logic lives here.
 */
import {
  claimIsStale,
  claimReleasableBy,
  newConnectClaim,
  rebindConnectClaim,
  type ConnectClaim,
} from "@/lib/sessionConnectClaim";
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type Dispatch,
  type MutableRefObject,
  type SetStateAction,
} from "react";
import { createT } from "@/i18n";
import * as api from "@/lib/api";
import {
  isGeneralProject,
  projectDisplayName,
  type Project,
} from "@/lib/app/sidebarModels";
import { isActiveJsonSchema } from "@/lib/jsonSchema";
import { canLiveParticipate } from "@/lib/multiWindow";
import { isProjectFolderMissing } from "@/lib/projectPath";
import { resolveSessionWorktreeBadge } from "@/lib/gitWorktree";
import type { DraftWorktreeBinding } from "@/lib/newSessionWorktree";
import { isViewedSessionConnecting } from "@/lib/connStatus";
import {
  classifyModelEffortError,
  modelEffortErrorMessageKey,
} from "@/lib/modelEffortApply";
import { migrateDraftSendClaim, queueSessionKey } from "@/lib/sendQueue";
import { IDLE_SNAPSHOT, type ChatMessage, type SessionSnapshot } from "@/lib/session";
import {
  runWithTransientRetry,
} from "@/lib/session/errorRecovery";
import {
  projectHostIntoLiveMap,
  type SessionLiveMap,
} from "@/lib/sessionLiveStore";
import { reconcileSessionState } from "@/lib/sessionPhase";
import { migrateDraftTurnClock } from "@/lib/turnClock";
import { isSameView, shouldAdoptView, type ViewFocus } from "@/lib/viewFocus";
import { useLiveMapWhen } from "@/hooks/useSessionLiveMap";
import { SESSION_CONNECT_CLAIM_WAIT_MS } from "@/lib/sessionConnectTimeout";
import {
  saveCurrentDraftComposerRoute,
  type DraftComposerRoute,
} from "@/lib/draftComposerRoute";

type TFn = ReturnType<typeof createT>;

/** `sessionConnect` 快照带的是占位标题而本次 provision 已生成正式标题时，以新标题为准。 */
function isStaleConnectTitle(snapTitle: string | undefined): boolean {
  if (!snapTitle || !snapTitle.trim()) return true;
  const trimmed = snapTitle.trim().toLowerCase();
  return ["new chat", "chat", "untitled", "新会话", "新对话", "新對話", "未命名"].includes(trimmed);
}

export type SessionConnectHost = {
  tr: TFn;
  session: SessionSnapshot;
  connecting: boolean;
  activeProject: Project | null;
  generalWorkspacePath: string | null;
  gitWorktrees: api.GitWorktreeEntry[];
  isSecondaryWindowRef: MutableRefObject<boolean>;
  liveHostRef: MutableRefObject<SessionSnapshot>;
  viewingSessionIdRef: MutableRefObject<string | null>;
  messagesBySessionRef: MutableRefObject<Map<string, ChatMessage[]>>;
  turnStartedAtBySessionRef: MutableRefObject<Map<string, number>>;
  sendInFlightRef: MutableRefObject<boolean>;
  sendInFlightBySessionRef: MutableRefObject<Set<string>>;
  sendEpochBySessionRef: MutableRefObject<Map<string, number>>;
  sessionJsonSchemaRef: MutableRefObject<string | null>;
  draftComposerRouteRef: MutableRefObject<DraftComposerRoute | null>;
  currentViewFocus: () => ViewFocus;
  syncViewedTurnClock: (sessionId: string) => void;
  setLocalError: (msg: string | null) => void;
  setSession: Dispatch<SetStateAction<SessionSnapshot>>;
  setLiveHost: Dispatch<SetStateAction<SessionSnapshot>>;
  setLiveMap: (
    next: SessionLiveMap | ((prev: SessionLiveMap) => SessionLiveMap),
  ) => void;
  setSessionJsonSchema: Dispatch<SetStateAction<string | null>>;
  setActiveProject: Dispatch<SetStateAction<Project | null>>;
  setExpandedProjects: Dispatch<SetStateAction<Record<string, boolean>>>;
  refreshSessions: () => void | Promise<void>;
  /**
   * A draft chat got its session row on first send. Lets app-level resources
   * (side terminals) move from the draft scope onto the new chat.
   */
  onDraftMaterialized?: (info: {
    sessionId: string;
    projectPath: string | null;
  }) => void;
};

function emptyHost(): SessionConnectHost {
  const noop = () => {};
  return {
    tr: ((k: string) => k) as TFn,
    session: IDLE_SNAPSHOT,
    connecting: false,
    activeProject: null,
    generalWorkspacePath: null,
    gitWorktrees: [],
    isSecondaryWindowRef: { current: false },
    liveHostRef: { current: IDLE_SNAPSHOT },
    viewingSessionIdRef: { current: null },
    messagesBySessionRef: { current: new Map() },
    turnStartedAtBySessionRef: { current: new Map() },
    sendInFlightRef: { current: false },
    sendInFlightBySessionRef: { current: new Set() },
    sendEpochBySessionRef: { current: new Map() },
    sessionJsonSchemaRef: { current: null },
    draftComposerRouteRef: { current: null },
    currentViewFocus: () => ({ sessionId: null, epoch: 0 }),
    syncViewedTurnClock: noop,
    setLocalError: noop,
    setSession: noop,
    setLiveHost: noop,
    setLiveMap: noop,
    setSessionJsonSchema: noop,
    setActiveProject: noop,
    setExpandedProjects: noop,
    refreshSessions: noop,
    onDraftMaterialized: noop,
  };
}

export function useSessionConnect(opts: {
  hostRef: MutableRefObject<SessionConnectHost>;
  liveMapEnabled: boolean;
  viewedSessionId: string | null | undefined;
}) {
  const [connecting, setConnecting] = useState(false);
  const connectingRef = useRef(false);
  const connectingBySessionRef = useRef<Set<string>>(new Set());
  /** Owner token per claimed key, so a stale owner's late `finally` cannot drop a newer claim. */
  const claimOwnerRef = useRef<Map<string, ConnectClaim>>(new Map());
  const ensureConnectCountRef = useRef(0);

  const liveMap = useLiveMapWhen(opts.liveMapEnabled);

  const claimSessionConnection = useCallback(
    (sessionId: string | null | undefined) => {
      const key = queueSessionKey(sessionId);
      const set = connectingBySessionRef.current;
      if (set.has(key)) return false;
      set.add(key);
      claimOwnerRef.current.set(key, newConnectClaim());
      return true;
    },
    [],
  );
  const releaseSessionConnection = useCallback(
    (keys: Iterable<string>, owner?: ConnectClaim) => {
      const set = connectingBySessionRef.current;
      for (const key of keys) {
        if (!claimReleasableBy(claimOwnerRef.current.get(key), owner)) continue;
        set.delete(key);
        claimOwnerRef.current.delete(key);
      }
    },
    [],
  );
  const syncEnsureConnectingUi = useCallback(() => {
    const h = opts.hostRef.current;
    const viewedActive = isViewedSessionConnecting(
      h.viewingSessionIdRef.current ?? h.session.sessionId,
      connectingBySessionRef.current,
    );
    connectingRef.current = viewedActive;
    setConnecting(viewedActive);
  }, [opts.hostRef]);

  useEffect(() => {
    syncEnsureConnectingUi();
  }, [opts.viewedSessionId, syncEnsureConnectingUi]);

  const ensureConnected = useCallback(
    async (
      forceOrOpts:
        | boolean
        | {
            force?: boolean;
            sessionId?: string | null;
            firstMessage?: string;
            /** 用户为这个新会话开启了 worktree 选项时才创建。 */
            createWorktree?: boolean;
            /** 草稿已绑定的 workspace worktree（不新建，只绑定）。 */
            draftWorktree?: DraftWorktreeBinding | null;
            /**
             * 本次调用确定了要发送到的真实会话（新建物化或复用上次失败
             * 留下的待复用会话）。发送方据此跟踪目标，在后续失败时回滚。
             */
            onSessionMaterialized?: (sessionId: string) => void;
            /**
             * 新建的会话已完成配置并会保留在列表里。发送失败重排时，调用方
             * 据此复用同一个会话，而不是再建一个会话和 worktree。
             */
            onSessionRetained?: (sessionId: string) => void;
            /**
             * 会话由上一次失败的草稿发送物化出来，调用方想在重试时复用。
             * 仍然存在、未归档且属于当前项目时才会复用，否则照常新建。
             */
            pendingSessionId?: string | null;
          } = false,
    ): Promise<string | null> => {
      const h = opts.hostRef.current;
      if (!canLiveParticipate(h.isSecondaryWindowRef.current)) {
        return null;
      }
      const connectOpts =
        typeof forceOrOpts === "boolean"
          ? {
              force: forceOrOpts,
              sessionId: undefined as string | null | undefined,
              createWorktree: false,
              draftWorktree: null as DraftWorktreeBinding | null,
              pendingSessionId: null as string | null,
            }
          : forceOrOpts;
      const force = !!connectOpts.force;
      let preferredId =
        connectOpts.sessionId !== undefined
          ? connectOpts.sessionId
          : h.session.sessionId;
      const connectProject =
        h.activeProject && !isGeneralProject(h.activeProject)
          ? h.activeProject
          : null;
      if (connectProject && !connectProject.trusted) {
        h.setLocalError(
          h.tr("project.trustFirst", {
            name: projectDisplayName(connectProject, h.tr),
          }),
        );
        return null;
      }
      if (connectProject && isProjectFolderMissing(connectProject)) {
        h.setLocalError(
          h.tr("project.pathMissing", {
            name: projectDisplayName(connectProject, h.tr),
          }),
        );
        return null;
      }
      // 复用上一次失败发送留下的会话前先核对它：会话被删、被归档，或不再属于
      // 当前项目时，发送不能落进一个用户看不到的聊天里。
      if (!connectOpts.sessionId && connectOpts.pendingSessionId) {
        const pendingId = connectOpts.pendingSessionId;
        let reusable = false;
        try {
          const rows = await api.sessionsList();
          const row = rows.find((candidate) => candidate.id === pendingId);
          reusable =
            !!row &&
            !row.archived &&
            (row.projectId ?? null) === (connectProject?.id ?? null);
        } catch {
          /* 列表读不到：按不可复用处理，走正常新建路径 */
        }
        if (reusable) {
          preferredId = pendingId;
          connectOpts.onSessionMaterialized?.(pendingId);
        } else {
          console.warn("[session] pending_session_not_reusable", { pendingId });
        }
      }
      if (
        !force &&
        preferredId &&
        h.session.sessionId === preferredId &&
        h.session.state === "ready" &&
        !h.session.lastError
      ) {
        return preferredId;
      }
      if (!force && preferredId) {
        const live = h.liveHostRef.current;
        if (
          live.sessionId === preferredId &&
          live.state === "ready" &&
          !live.lastError
        ) {
          return preferredId;
        }
      }
      const connectKey = queueSessionKey(preferredId);
      const heldConnectKeys = new Set<string>([connectKey]);
      if (connectingBySessionRef.current.has(connectKey)) {
        const waitStart = Date.now();
        while (
          connectingBySessionRef.current.has(connectKey) &&
          Date.now() - waitStart < SESSION_CONNECT_CLAIM_WAIT_MS
        ) {
          await new Promise((r) => setTimeout(r, 50));
          const live = h.liveHostRef.current;
          if (
            preferredId &&
            live.sessionId === preferredId &&
            live.state === "ready" &&
            !live.lastError
          ) {
            return preferredId;
          }
        }
        if (connectingBySessionRef.current.has(connectKey)) {
          // The previous attempt never settled (a Host call that never
          // returned). Its claim is stale: take it over instead of leaving the
          // chat on "Connecting" until restart. Its late finally is ignored.
          const prev = claimOwnerRef.current.get(connectKey);
          if (claimIsStale(prev, Date.now(), SESSION_CONNECT_CLAIM_WAIT_MS)) {
            console.warn("[session] connect_claim_stale_takeover", {
              sessionId: preferredId,
              budgetMs: SESSION_CONNECT_CLAIM_WAIT_MS,
            });
            connectingBySessionRef.current.delete(connectKey);
            claimOwnerRef.current.delete(connectKey);
          } else {
            console.warn("[session] connect_claim_timeout", {
              sessionId: preferredId,
              budgetMs: SESSION_CONNECT_CLAIM_WAIT_MS,
            });
            if (h.viewingSessionIdRef.current === preferredId) {
              h.setLocalError(h.tr("session.connectClaimTimedOut"));
            }
            return null;
          }
        }
      }
      if (!claimSessionConnection(preferredId)) return null;
      const myClaim = claimOwnerRef.current.get(connectKey);
      ensureConnectCountRef.current += 1;
      syncEnsureConnectingUi();
      const originView = h.currentViewFocus();
      try {
        let sessionId = preferredId ?? null;
        if (!sessionId && api.hasHost()) {
          const meta = (await api.sessionCreate(
            connectProject?.id,
            h.tr("session.new"),
          )) as { id: string; title?: string };
          sessionId = meta.id;
          const materializedKey = queueSessionKey(sessionId);
          if (!heldConnectKeys.has(materializedKey)) {
            // sessionCreate can outlive the claim budget. A newer connect then
            // owns `__draft__`. Moving that claim, or the draft text, onto the
            // session this attempt just created opens an empty second chat.
            if (
              !myClaim ||
              !rebindConnectClaim(
                connectingBySessionRef.current,
                claimOwnerRef.current,
                connectKey,
                materializedKey,
                myClaim,
              )
            ) {
              try {
                await api.sessionDelete(meta.id);
              } catch {
                /* empty shell must not stay in the sidebar */
              }
              return null;
            }
            heldConnectKeys.delete(connectKey);
            heldConnectKeys.add(materializedKey);
          }
          const cleanupUnconfiguredSession = async (reason: string) => {
            try {
              await api.sessionDelete(meta.id);
            } catch (error) {
              console.warn("failed to remove unconfigured session", {
                sessionId: meta.id,
                reason,
                error,
              });
            }
            try {
              await h.refreshSessions();
            } catch (error) {
              console.warn("failed to refresh sessions after setup failure", {
                sessionId: meta.id,
                reason,
                error,
              });
            }
          };
          const pendingRoute = h.draftComposerRouteRef.current;
          if (pendingRoute && api.isTauri()) {
            const result = await saveCurrentDraftComposerRoute({
              currentRoute: () => h.draftComposerRouteRef.current,
              save: (route) =>
                runWithTransientRetry({
                  operation: () =>
                    api.composerPrefsSet({
                      sessionId: meta.id,
                      projectId: connectProject?.id ?? null,
                      providerId: route.providerId,
                      modelId: route.modelId,
                      effort: route.effort,
                    }),
                }),
            });
            if (result.status === "saved" && result.routeIsCurrent) {
              h.draftComposerRouteRef.current = null;
            }
            if (result.status === "failed") {
              console.warn("draft composer route save failed", {
                sessionId: meta.id,
                error: result.error,
              });
              if (result.routeIsCurrent) {
                h.setLocalError(
                  h.tr(
                    modelEffortErrorMessageKey(
                      classifyModelEffortError(result.error),
                    ),
                  ),
                );
                await cleanupUnconfiguredSession("draft composer route save");
                return null;
              }
            }
          }
          if (
            migrateDraftSendClaim(
              h.sendInFlightBySessionRef.current,
              h.sendEpochBySessionRef.current,
              sessionId,
            )
          ) {
            h.sendInFlightRef.current =
              h.sendInFlightBySessionRef.current.size > 0;
          }
          // The session now exists and owns the draft's in-flight claim. Tell
          // the sender immediately so a later setup or connect failure rolls
          // back the materialized session instead of leaking the migrated
          // claim or leaving rows the empty journal can never rewind.
          connectOpts.onSessionMaterialized?.(meta.id);
          const pendingSchema = h.sessionJsonSchemaRef.current?.trim() || "";
          if (
            pendingSchema &&
            isActiveJsonSchema(pendingSchema) &&
            api.isTauri()
          ) {
            try {
              const saved = await api.sessionSetJsonSchema(
                meta.id,
                pendingSchema,
              );
              const next =
                typeof saved.jsonSchema === "string" && saved.jsonSchema.trim()
                  ? saved.jsonSchema
                  : pendingSchema;
              h.setSessionJsonSchema(next);
            } catch {
              /* best-effort */
            }
          }
          const draftMsgs = h.messagesBySessionRef.current.get("__draft__");
          if (draftMsgs?.length) {
            h.messagesBySessionRef.current.set(meta.id, draftMsgs);
            h.messagesBySessionRef.current.delete("__draft__");
          }
          if (
            migrateDraftTurnClock(h.turnStartedAtBySessionRef.current, meta.id)
          ) {
            h.syncViewedTurnClock(meta.id);
          }
          h.onDraftMaterialized?.({
            sessionId: meta.id,
            // Match the draft's effective cwd (selected worktree first) so
            // draft-scope terminals move onto the new chat scope.
            projectPath:
              connectOpts.draftWorktree?.path ||
              connectProject?.path ||
              h.generalWorkspacePath ||
              null,
          });
          if (api.isTauri() && connectProject?.path) {
            // 用户在草稿上选定的 workspace worktree 优先；否则沿用「项目路径本身
            // 是某个链接 worktree」的既有识别。
            const chosen = connectOpts.draftWorktree ?? null;
            const linked = chosen
              ? { path: chosen.path, branch: chosen.branch }
              : resolveSessionWorktreeBadge(
                  null,
                  connectProject.path,
                  h.gitWorktrees,
                );
            if (linked?.path) {
              try {
                await api.sessionSetWorktree(meta.id, {
                  worktreePath: linked.path,
                  worktreeBranch: linked.branch ?? null,
                });
              } catch (error) {
                if (chosen) {
                  // 用户明确选了 worktree：绑定不上就不能在别处连接，否则会话
                  // 实际目录与持久化绑定不一致。
                  console.warn("draft worktree bind failed", {
                    sessionId: meta.id,
                    error,
                  });
                  h.setLocalError(String(error));
                  await cleanupUnconfiguredSession("draft worktree bind failed");
                  return null;
                }
                /* soft-fail：项目路径识别出的 worktree 只是徽标元数据 */
              }
            }
            // 草稿绑定在提示被接受之后才清掉（useComposerSend）：发送失败并
            // 重新排队时，重试仍然落在用户选定的 worktree 上。
          }
          if (shouldAdoptView(originView, h.currentViewFocus(), meta.id)) {
            h.viewingSessionIdRef.current = meta.id;
            h.setSession((prev) => ({
              ...prev,
              sessionId: meta.id,
              title: meta.title || h.tr("session.new"),
            }));
            if (connectProject) {
              h.setActiveProject((prev) => prev ?? connectProject);
              h.setExpandedProjects((e) => ({
                ...e,
                [connectProject.id]: true,
              }));
            }
          }
          await h.refreshSessions();
          // Session setup is complete and the row stays in the list even if
          // provisioning/connect fails next; only now is it safe to retry on.
          connectOpts.onSessionRetained?.(meta.id);
        }
        // 只有用户为这个新会话开启了 worktree 选项，宿主才会创建并绑定
        // worktree；宿主按已落盘的提示数判断是否首条（乐观消息此时已在内存里，
        // 不能作为依据）。
        let provisionedPath: string | null = null;
        let provisionedTitle: string | null = null;
        if (
          sessionId &&
          connectOpts.createWorktree === true &&
          // 草稿已经绑定到某个现成 worktree：只绑定，不再新建。
          !connectOpts.draftWorktree &&
          connectOpts.firstMessage?.trim() &&
          api.isTauri()
        ) {
          try {
            const provision = await runWithTransientRetry({
              operation: () =>
                api.worktreeProvisionForSession(
                  sessionId,
                  connectOpts.firstMessage!,
                  true,
                ),
            });
            provisionedPath = provision.path;
            // 绑定信息写进会话索引后要让侧栏行立刻带上 worktreePath，
            // 否则同一帧里的 composer 分支条 / 终端仍会沿用工作区根目录。
            if (provision.path || provision.title) await h.refreshSessions();
            // provision.title 只在原会话仍是占位标题时由宿主返回；留到 sessionConnect
            // 返回后再应用，避免 warm session 的旧快照标题把它盖回去。
            provisionedTitle = provision.title;
          } catch (error) {
            // 会话保留：发送会重排，重试通过 `onSessionMaterialized` 复用这个
            // 会话并在它上面重新尝试创建 worktree。删掉会话会让视图停在一个
            // 已删除的会话上，用户只能另开新会话。
            h.setLocalError(String(error));
            return null;
          }
        }
        const snap = await api.sessionConnect({
          projectPath:
            provisionedPath ||
            connectOpts.draftWorktree?.path ||
            connectProject?.path ||
            h.generalWorkspacePath ||
            undefined,
          sessionId: sessionId ?? undefined,
          sshAlias: connectProject?.sshAlias ?? null,
        });
        const resolvedSnap =
          provisionedTitle && isStaleConnectTitle(snap.title)
            ? { ...snap, title: provisionedTitle }
            : snap;
        h.setLiveHost(resolvedSnap);
        h.liveHostRef.current = resolvedSnap;
        if (
          resolvedSnap.sessionId &&
          shouldAdoptView(originView, h.currentViewFocus(), resolvedSnap.sessionId)
        ) {
          h.viewingSessionIdRef.current = resolvedSnap.sessionId;
          // Mid-send connect paints Host Ready before sessionSend. Keep the
          // optimistic streaming busy so Stop stays up with no Send flash.
          const sendKey = queueSessionKey(resolvedSnap.sessionId);
          const draftKey = queueSessionKey(null);
          const preserveStreaming =
            h.sendInFlightBySessionRef.current.has(sendKey) ||
            h.sendInFlightBySessionRef.current.has(draftKey);
          h.setSession((prev) => {
            const state = reconcileSessionState(resolvedSnap.state, prev.state, {
              preserveStreaming,
            });
            return { ...resolvedSnap, state };
          });
          const mapState =
            preserveStreaming && snap.state === "ready"
              ? ("streaming" as const)
              : snap.state;
          h.setLiveMap((prev) =>
            projectHostIntoLiveMap(prev, {
              sessionId: snap.sessionId,
              state: mapState,
              streamingMessageId:
                mapState === "streaming" ? snap.streamingMessageId : null,
            }),
          );
          if (mapState === "streaming" && snap.state !== "streaming") {
            const held = { ...resolvedSnap, state: "streaming" as const };
            h.setLiveHost(held);
            h.liveHostRef.current = held;
          }
        }
        if (snap.lastError || snap.state !== "ready") {
          const code = snap.lastError?.code ?? "AGENT_CRASHED";
          const msg = snap.lastError?.message ?? "connect failed";
          if (h.viewingSessionIdRef.current === (snap.sessionId || sessionId)) {
            h.setLocalError(`${code}: ${msg}`);
          }
          return null;
        }
        if (h.viewingSessionIdRef.current === (snap.sessionId || sessionId)) {
          h.setLocalError(null);
        }
        return snap.sessionId || sessionId || null;
      } catch (e) {
        if (
          (preferredId != null &&
            h.viewingSessionIdRef.current === preferredId) ||
          isSameView(originView, h.currentViewFocus())
        ) {
          const errorMessage = String(e);
          h.setLocalError(
            errorMessage.includes("PENDING_SESSION_SETTINGS")
              ? h.tr("session.pendingSettingsRetry")
              : errorMessage,
          );
        }
        return null;
      } finally {
        releaseSessionConnection(heldConnectKeys, myClaim);
        ensureConnectCountRef.current = Math.max(
          0,
          ensureConnectCountRef.current - 1,
        );
        syncEnsureConnectingUi();
      }
    },
    [
      claimSessionConnection,
      opts.hostRef,
      releaseSessionConnection,
      syncEnsureConnectingUi,
    ],
  );

  const retryAgentConnect = useCallback(() => {
    const h = opts.hostRef.current;
    const sid = h.viewingSessionIdRef.current ?? h.session.sessionId;
    h.setLocalError(null);
    void (async () => {
      if (h.session.state === "connecting" || h.connecting) {
        try {
          await api.sessionStop(sid);
        } catch {
          /* Stop timed out or Host not bound — still force-connect below. */
        }
      }
      const next = await ensureConnected({ force: true, sessionId: sid });
      if (next) h.setLocalError(null);
    })();
  }, [ensureConnected, opts.hostRef]);

  return {
    connecting,
    connectingRef,
    connectingBySessionRef,
    ensureConnectCountRef,
    liveMap,
    claimSessionConnection,
    releaseSessionConnection,
    syncEnsureConnectingUi,
    ensureConnected,
    retryAgentConnect,
  };
}

export function createSessionConnectHost(): SessionConnectHost {
  return emptyHost();
}
