/**
 * @vitest-environment jsdom
 */
import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import * as api from "@/lib/api";
import { IDLE_SNAPSHOT } from "@/lib/session";
import {
  createSessionConnectHost,
  useSessionConnect,
} from "./useSessionConnect";

describe("useSessionConnect", () => {
  it("rejects a second connect claim for the same session", () => {
    const hostRef = { current: createSessionConnectHost() };
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef,
        liveMapEnabled: false,
        viewedSessionId: null,
      }),
    );
    expect(result.current.claimSessionConnection("s1")).toBe(true);
    expect(result.current.claimSessionConnection("s1")).toBe(false);
    result.current.releaseSessionConnection(["s1"]);
    expect(result.current.claimSessionConnection("s1")).toBe(true);
  });

  it("localizes a retryable pending-settings connection error", async () => {
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    vi.spyOn(api, "sessionConnect").mockRejectedValue(
      new Error("PENDING_SESSION_SETTINGS"),
    );
    const host = createSessionConnectHost();
    host.session = { ...IDLE_SNAPSHOT, sessionId: "session-a", state: "idle" };
    host.viewingSessionIdRef.current = "session-a";
    host.currentViewFocus = () => ({ sessionId: "session-a", epoch: 0 });
    host.setLocalError = vi.fn();
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef: { current: host },
        liveMapEnabled: false,
        viewedSessionId: "session-a",
      }),
    );

    await act(async () => {
      await result.current.ensureConnected({ force: true, sessionId: "session-a" });
    });

    expect(host.setLocalError).toHaveBeenCalledWith(
      "session.pendingSettingsRetry",
    );
  });

  it("does not connect a session until its draft route saves and retries creation", async () => {
    const operations: string[] = [];
    const warning = vi.spyOn(console, "warn").mockImplementation(() => {});
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    const create = vi
      .spyOn(api, "sessionCreate")
      .mockResolvedValueOnce({ id: "session-failed", title: "New chat" })
      .mockResolvedValueOnce({ id: "session-new", title: "New chat" });
    const remove = vi.spyOn(api, "sessionDelete").mockResolvedValue(undefined);
    const prefsSave = vi
      .spyOn(api, "composerPrefsSet")
      .mockImplementationOnce(async () => {
        operations.push("prefs");
        throw new Error("disk");
      })
      .mockImplementation(async () => {
        operations.push("prefs");
        return {
          modelId: "raw-model",
          providerId: "custom-provider",
          effort: "medium",
          permissionPolicy: "ask",
        };
      });
    const connect = vi
      .spyOn(api, "sessionConnect")
      .mockResolvedValue({
        ...IDLE_SNAPSHOT,
        sessionId: "session-new",
        state: "ready",
      });

    const host = createSessionConnectHost();
    host.draftComposerRouteRef.current = {
      providerId: "custom-provider",
      modelId: "raw-model",
      effort: "medium",
    };
    host.currentViewFocus = () => ({
      sessionId: host.viewingSessionIdRef.current,
      epoch: 0,
    });
    host.setSession = (update) => {
      operations.push("session");
      host.session =
        typeof update === "function" ? update(host.session) : update;
    };
    host.setLiveHost = (update) => {
      host.liveHostRef.current =
        typeof update === "function" ? update(host.liveHostRef.current) : update;
    };
    host.setLocalError = vi.fn();
    host.refreshSessions = vi.fn();
    const hostRef = { current: host };
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef,
        liveMapEnabled: false,
        viewedSessionId: null,
      }),
    );

    let failedAttempt: string | null = "uninitialized";
    await act(async () => {
      failedAttempt = await result.current.ensureConnected();
    });

    expect(failedAttempt).toBeNull();
    expect(connect).not.toHaveBeenCalled();
    expect(remove).toHaveBeenCalledWith("session-failed");
    expect(host.session.sessionId).toBeNull();
    expect(host.draftComposerRouteRef.current).toEqual({
      providerId: "custom-provider",
      modelId: "raw-model",
      effort: "medium",
    });
    expect(host.setLocalError).toHaveBeenCalledWith(expect.any(String));
    expect(host.refreshSessions).toHaveBeenCalledOnce();
    expect(warning).toHaveBeenCalledWith(
      "draft composer route save failed",
      expect.objectContaining({ sessionId: "session-failed" }),
    );

    let retryResult: string | null = null;
    await act(async () => {
      retryResult = await result.current.ensureConnected();
    });

    expect(create).toHaveBeenCalledTimes(2);
    expect(prefsSave).toHaveBeenCalledTimes(2);
    expect(operations.slice(0, 3)).toEqual(["prefs", "prefs", "session"]);
    expect(prefsSave).toHaveBeenLastCalledWith({
      sessionId: "session-new",
      projectId: null,
      providerId: "custom-provider",
      modelId: "raw-model",
      effort: "medium",
    });
    expect(connect).toHaveBeenCalledOnce();
    expect(retryResult).toBe("session-new");
    expect(host.draftComposerRouteRef.current).toBeNull();
  });

  it("retries a transient draft-route save before connecting", async () => {
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    vi.spyOn(api, "sessionCreate").mockResolvedValue({
      id: "session-retry",
      title: "New chat",
    });
    const save = vi
      .spyOn(api, "composerPrefsSet")
      .mockRejectedValueOnce(new Error("timeout"))
      .mockResolvedValue({
        modelId: "raw-model",
        providerId: "custom-provider",
        effort: "medium",
        permissionPolicy: "ask",
      });
    const connect = vi.spyOn(api, "sessionConnect").mockResolvedValue({
      ...IDLE_SNAPSHOT,
      sessionId: "session-retry",
      state: "ready",
    });
    const host = createSessionConnectHost();
    host.draftComposerRouteRef.current = {
      providerId: "custom-provider",
      modelId: "raw-model",
      effort: "medium",
    };
    host.currentViewFocus = () => ({ sessionId: null, epoch: 0 });
    host.refreshSessions = vi.fn();
    host.setLocalError = vi.fn();
    const { result } = renderHook(() =>
      useSessionConnect({ hostRef: { current: host }, liveMapEnabled: false, viewedSessionId: null }),
    );
    await act(async () => {
      await result.current.ensureConnected();
    });
    expect(save).toHaveBeenCalledTimes(2);
    expect(connect).toHaveBeenCalledOnce();
    expect(host.setLocalError).not.toHaveBeenCalledWith(expect.stringContaining("timeout"));
  });

  it("provisions a session worktree on the first message and connects inside it", async () => {
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    const provision = vi
      .spyOn(api, "worktreeProvisionForSession")
      .mockResolvedValue({
        path: "/Users/me/app-add-login",
        branch: "add-login",
        name: "add-login",
        mode: "independent",
        reused: false,
        title: "Add login",
      });
    const connect = vi.spyOn(api, "sessionConnect").mockResolvedValue({
      ...IDLE_SNAPSHOT,
      sessionId: "session-a",
      state: "ready",
    });

    const host = createSessionConnectHost();
    host.currentViewFocus = () => ({
      sessionId: host.viewingSessionIdRef.current,
      epoch: 0,
    });
    host.refreshSessions = vi.fn();
    host.setLocalError = vi.fn();
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef: { current: host },
        liveMapEnabled: false,
        viewedSessionId: null,
      }),
    );

    let connected: string | null = null;
    await act(async () => {
      connected = await result.current.ensureConnected({
        force: true,
        sessionId: "session-a",
        firstMessage: "add login",
        createWorktree: true,
      });
    });

    expect(provision).toHaveBeenCalledWith("session-a", "add login", true);
    // 宿主创建的 worktree 路径优先于项目路径：会话在 worktree 里连接。
    expect(connect).toHaveBeenCalledWith(
      expect.objectContaining({
        sessionId: "session-a",
        projectPath: "/Users/me/app-add-login",
      }),
    );
    expect(connected).toBe("session-a");
  });

  it("applies the provisioned title to the header and live host for the provisioned session", async () => {
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    vi.spyOn(api, "worktreeProvisionForSession").mockResolvedValue({
      path: "/Users/me/app-worktree-branch-naming",
      branch: "worktree-branch-naming",
      name: "worktree-branch-naming",
      mode: "independent",
      reused: false,
      title: "Worktree branch naming",
    });
    // 模拟 warm session 在 provision rename 之前缓存了旧标题：sessionConnect 仍回旧占位标题。
    vi.spyOn(api, "sessionConnect").mockResolvedValue({
      ...IDLE_SNAPSHOT,
      sessionId: "session-a",
      state: "ready",
      title: "New chat",
    });

    const host = createSessionConnectHost();
    host.session = { ...IDLE_SNAPSHOT, sessionId: "session-a", title: "New chat" };
    host.liveHostRef.current = { ...IDLE_SNAPSHOT, sessionId: "session-a", title: "New chat" };
    host.viewingSessionIdRef.current = "session-a";
    host.currentViewFocus = () => ({
      sessionId: host.viewingSessionIdRef.current,
      epoch: 0,
    });
    host.setSession = vi.fn((updater) => {
      const next = typeof updater === "function" ? updater(host.session) : updater;
      host.session = next;
    });
    host.setLiveHost = vi.fn((updater) => {
      const next =
        typeof updater === "function" ? updater(host.liveHostRef.current) : updater;
      host.liveHostRef.current = next;
    });
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef: { current: host },
        liveMapEnabled: false,
        viewedSessionId: "session-a",
      }),
    );

    await act(async () => {
      await result.current.ensureConnected({
        force: true,
        sessionId: "session-a",
        firstMessage: "- Refactor the naming of worktree and branch",
        createWorktree: true,
      });
    });

    expect(host.session.title).toBe("Worktree branch naming");
    expect(host.liveHostRef.current.title).toBe("Worktree branch naming");
  });

  it("refreshes sessions after provisioning even when no title was applied", async () => {
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    vi.spyOn(api, "worktreeProvisionForSession").mockResolvedValue({
      path: "/Users/me/app-add-login",
      branch: "add-login",
      name: "add-login",
      mode: "independent",
      reused: false,
      title: null,
    });
    vi.spyOn(api, "sessionConnect").mockResolvedValue({
      ...IDLE_SNAPSHOT,
      sessionId: "session-a",
      state: "ready",
    });

    const host = createSessionConnectHost();
    host.currentViewFocus = () => ({
      sessionId: host.viewingSessionIdRef.current,
      epoch: 0,
    });
    host.refreshSessions = vi.fn();
    host.setLocalError = vi.fn();
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef: { current: host },
        liveMapEnabled: false,
        viewedSessionId: null,
      }),
    );

    await act(async () => {
      await result.current.ensureConnected({
        force: true,
        sessionId: "session-a",
        firstMessage: "add login",
        createWorktree: true,
      });
    });

    expect(host.refreshSessions).toHaveBeenCalled();
  });

  it("keeps the materialized session and reports it when worktree provisioning fails", async () => {
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    vi.spyOn(api, "sessionCreate").mockResolvedValue({
      id: "session-new",
      title: "New chat",
    });
    vi.spyOn(api, "worktreeProvisionForSession").mockRejectedValue(
      new Error("Grok Build CLI is required to create a shared worktree"),
    );
    const remove = vi.spyOn(api, "sessionDelete").mockResolvedValue(undefined);
    const connect = vi.spyOn(api, "sessionConnect");
    const materialized = vi.fn();
    const retained = vi.fn();

    const host = createSessionConnectHost();
    host.currentViewFocus = () => ({
      sessionId: host.viewingSessionIdRef.current,
      epoch: 0,
    });
    host.refreshSessions = vi.fn();
    host.setLocalError = vi.fn();
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef: { current: host },
        liveMapEnabled: false,
        viewedSessionId: null,
      }),
    );

    let connected: string | null = "uninitialized";
    await act(async () => {
      connected = await result.current.ensureConnected({
        firstMessage: "add login",
        createWorktree: true,
        onSessionMaterialized: materialized,
        onSessionRetained: retained,
      });
    });

    expect(connected).toBeNull();
    expect(connect).not.toHaveBeenCalled();
    // 会话留着给重试复用：删掉它会让视图停在一个已删除的会话上。
    expect(remove).not.toHaveBeenCalled();
    expect(materialized).toHaveBeenCalledWith("session-new");
    expect(retained).toHaveBeenCalledWith("session-new");
    expect(host.setLocalError).toHaveBeenCalledWith(
      expect.stringContaining("Grok Build CLI"),
    );
  });

  it("reports the materialized session when the first connect fails after provisioning", async () => {
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    vi.spyOn(api, "sessionCreate").mockResolvedValue({
      id: "session-new",
      title: "New chat",
    });
    vi.spyOn(api, "worktreeProvisionForSession").mockResolvedValue({
      path: "/Users/me/app-add-login",
      branch: "add-login",
      name: "add-login",
      mode: "independent",
      reused: false,
      title: "Add login",
    });
    const remove = vi.spyOn(api, "sessionDelete").mockResolvedValue(undefined);
    vi.spyOn(api, "sessionConnect").mockResolvedValue({
      ...IDLE_SNAPSHOT,
      sessionId: "session-new",
      state: "disconnected",
      lastError: { code: "AUTH_FAILED", message: "not signed in" },
    });
    const materialized = vi.fn();

    const host = createSessionConnectHost();
    host.currentViewFocus = () => ({
      sessionId: host.viewingSessionIdRef.current,
      epoch: 0,
    });
    host.refreshSessions = vi.fn();
    host.setLocalError = vi.fn();
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef: { current: host },
        liveMapEnabled: false,
        viewedSessionId: null,
      }),
    );

    let connected: string | null = "uninitialized";
    await act(async () => {
      connected = await result.current.ensureConnected({
        firstMessage: "add login",
        createWorktree: true,
        onSessionMaterialized: materialized,
      });
    });

    expect(connected).toBeNull();
    // 会话与它的 worktree 都保留：重试复用同一个会话，不再建第二个。
    expect(remove).not.toHaveBeenCalled();
    expect(materialized).toHaveBeenCalledWith("session-new");
  });

  it("never provisions a worktree when the new-session option is off", async () => {
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    const provision = vi.spyOn(api, "worktreeProvisionForSession");
    const connect = vi.spyOn(api, "sessionConnect").mockResolvedValue({
      ...IDLE_SNAPSHOT,
      sessionId: "session-a",
      state: "ready",
    });

    const host = createSessionConnectHost();
    host.currentViewFocus = () => ({
      sessionId: host.viewingSessionIdRef.current,
      epoch: 0,
    });
    host.refreshSessions = vi.fn();
    host.setLocalError = vi.fn();
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef: { current: host },
        liveMapEnabled: false,
        viewedSessionId: null,
      }),
    );

    let connected: string | null = null;
    await act(async () => {
      connected = await result.current.ensureConnected({
        force: true,
        sessionId: "session-a",
        firstMessage: "add login",
      });
    });

    expect(provision).not.toHaveBeenCalled();
    expect(connect).toHaveBeenCalledWith(
      expect.objectContaining({ sessionId: "session-a" }),
    );
    expect(connected).toBe("session-a");
  });

  it("binds a draft worktree to the new session without provisioning", async () => {
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    vi.spyOn(api, "sessionCreate").mockResolvedValue({
      id: "session-new",
      title: "New chat",
    });
    const provision = vi.spyOn(api, "worktreeProvisionForSession");
    const setWorktree = vi
      .spyOn(api, "sessionSetWorktree")
      .mockResolvedValue({ id: "session-new", title: "New chat" });
    const connect = vi.spyOn(api, "sessionConnect").mockResolvedValue({
      ...IDLE_SNAPSHOT,
      sessionId: "session-new",
      state: "ready",
    });

    const host = createSessionConnectHost();
    host.activeProject = {
      id: "project-a",
      name: "app",
      path: "/Users/me/app",
      trusted: true,
    } as typeof host.activeProject;
    host.currentViewFocus = () => ({
      sessionId: host.viewingSessionIdRef.current,
      epoch: 0,
    });
    host.refreshSessions = vi.fn();
    host.setLocalError = vi.fn();
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef: { current: host },
        liveMapEnabled: false,
        viewedSessionId: null,
      }),
    );

    let connected: string | null = null;
    await act(async () => {
      connected = await result.current.ensureConnected({
        firstMessage: "add login",
        createWorktree: true,
        draftWorktree: { path: "/Users/me/app-feat", branch: "feat" },
      });
    });

    expect(provision).not.toHaveBeenCalled();
    expect(setWorktree).toHaveBeenCalledWith("session-new", {
      worktreePath: "/Users/me/app-feat",
      worktreeBranch: "feat",
    });
    expect(connect).toHaveBeenCalledWith(
      expect.objectContaining({
        sessionId: "session-new",
        projectPath: "/Users/me/app-feat",
      }),
    );
    expect(connected).toBe("session-new");
  });

  it("aborts the send when a draft worktree cannot be bound", async () => {
    const warning = vi.spyOn(console, "warn").mockImplementation(() => {});
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    vi.spyOn(api, "sessionCreate").mockResolvedValue({
      id: "session-new",
      title: "New chat",
    });
    vi.spyOn(api, "sessionSetWorktree").mockRejectedValue(
      new Error("worktree path is gone"),
    );
    const remove = vi.spyOn(api, "sessionDelete").mockResolvedValue(undefined);
    const connect = vi.spyOn(api, "sessionConnect");
    const materialized = vi.fn();
    const retained = vi.fn();

    const host = createSessionConnectHost();
    host.activeProject = {
      id: "project-a",
      name: "app",
      path: "/Users/me/app",
      trusted: true,
    } as typeof host.activeProject;
    host.currentViewFocus = () => ({
      sessionId: host.viewingSessionIdRef.current,
      epoch: 0,
    });
    host.refreshSessions = vi.fn();
    host.setLocalError = vi.fn();
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef: { current: host },
        liveMapEnabled: false,
        viewedSessionId: null,
      }),
    );

    let connected: string | null = "uninitialized";
    await act(async () => {
      connected = await result.current.ensureConnected({
        firstMessage: "add login",
        draftWorktree: { path: "/Users/me/app-feat", branch: "feat" },
        onSessionMaterialized: materialized,
        onSessionRetained: retained,
      });
    });

    expect(connected).toBeNull();
    expect(connect).not.toHaveBeenCalled();
    expect(remove).toHaveBeenCalledWith("session-new");
    expect(materialized).toHaveBeenCalledWith("session-new");
    // Deleted before setup finished: never offered as a pending session to reuse.
    expect(retained).not.toHaveBeenCalled();
    expect(host.setLocalError).toHaveBeenCalledWith(
      expect.stringContaining("worktree path is gone"),
    );
    warning.mockRestore();
  });

  it("reuses a live pending session of the same project on retry", async () => {
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    vi.spyOn(api, "sessionsList").mockResolvedValue([
      {
        id: "session-pending",
        projectId: "project-a",
        title: "Add login",
        updatedAt: "2026-01-01T00:00:00Z",
        modelId: null,
      },
    ]);
    const create = vi.spyOn(api, "sessionCreate");
    const provision = vi
      .spyOn(api, "worktreeProvisionForSession")
      .mockResolvedValue({
        path: "/Users/me/app-add-login",
        branch: "add-login",
        name: "add-login",
        mode: "independent",
        reused: true,
        title: null,
      });
    const connect = vi.spyOn(api, "sessionConnect").mockResolvedValue({
      ...IDLE_SNAPSHOT,
      sessionId: "session-pending",
      state: "ready",
    });
    const materialized = vi.fn();
    const retained = vi.fn();

    const host = createSessionConnectHost();
    host.activeProject = {
      id: "project-a",
      name: "app",
      path: "/Users/me/app",
      trusted: true,
    } as typeof host.activeProject;
    host.currentViewFocus = () => ({
      sessionId: host.viewingSessionIdRef.current,
      epoch: 0,
    });
    host.refreshSessions = vi.fn();
    host.setLocalError = vi.fn();
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef: { current: host },
        liveMapEnabled: false,
        viewedSessionId: null,
      }),
    );

    let connected: string | null = null;
    await act(async () => {
      connected = await result.current.ensureConnected({
        sessionId: null,
        pendingSessionId: "session-pending",
        firstMessage: "add login",
        createWorktree: true,
        onSessionMaterialized: materialized,
        onSessionRetained: retained,
      });
    });

    // 复用：不再新建会话，worktree 也沿用已绑定的那一个。
    expect(create).not.toHaveBeenCalled();
    expect(provision).toHaveBeenCalledWith("session-pending", "add login", true);
    expect(connect).toHaveBeenCalledWith(
      expect.objectContaining({
        sessionId: "session-pending",
        projectPath: "/Users/me/app-add-login",
      }),
    );
    expect(connected).toBe("session-pending");
    // Caller tracks the reused pending id for rollback, but it is not a new
    // retained session (it was already remembered when first created).
    expect(materialized).toHaveBeenCalledWith("session-pending");
    expect(retained).not.toHaveBeenCalled();
  });

  it.each([
    [
      "archived",
      [
        {
          id: "session-pending",
          projectId: "project-a",
          title: "Add login",
          updatedAt: "2026-01-01T00:00:00Z",
          modelId: null,
          archived: true,
        },
      ],
    ],
    [
      "from another project",
      [
        {
          id: "session-pending",
          projectId: "project-b",
          title: "Add login",
          updatedAt: "2026-01-01T00:00:00Z",
          modelId: null,
        },
      ],
    ],
    ["gone", []],
  ])("creates a fresh session when the pending one is %s", async (_label, rows) => {
    const warning = vi.spyOn(console, "warn").mockImplementation(() => {});
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    vi.spyOn(api, "sessionsList").mockResolvedValue(rows);
    const create = vi.spyOn(api, "sessionCreate").mockResolvedValue({
      id: "session-new",
      title: "New chat",
    });
    const provision = vi
      .spyOn(api, "worktreeProvisionForSession")
      .mockResolvedValue({
        path: "/Users/me/app-add-login",
        branch: "add-login",
        name: "add-login",
        mode: "independent",
        reused: false,
        title: null,
      });
    vi.spyOn(api, "sessionConnect").mockResolvedValue({
      ...IDLE_SNAPSHOT,
      sessionId: "session-new",
      state: "ready",
    });

    const host = createSessionConnectHost();
    host.activeProject = {
      id: "project-a",
      name: "app",
      path: "/Users/me/app",
      trusted: true,
    } as typeof host.activeProject;
    host.currentViewFocus = () => ({
      sessionId: host.viewingSessionIdRef.current,
      epoch: 0,
    });
    host.refreshSessions = vi.fn();
    host.setLocalError = vi.fn();
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef: { current: host },
        liveMapEnabled: false,
        viewedSessionId: null,
      }),
    );

    let connected: string | null = null;
    await act(async () => {
      connected = await result.current.ensureConnected({
        sessionId: null,
        pendingSessionId: "session-pending",
        firstMessage: "add login",
        createWorktree: true,
      });
    });

    expect(create).toHaveBeenCalledWith("project-a", "session.new");
    expect(provision).toHaveBeenCalledWith("session-new", "add login", true);
    expect(connected).toBe("session-new");
    warning.mockRestore();
  });

  it("never reports a session the caller already targeted", async () => {
    vi.spyOn(api, "hasHost").mockReturnValue(true);
    vi.spyOn(api, "isTauri").mockReturnValue(true);
    const create = vi.spyOn(api, "sessionCreate");
    vi.spyOn(api, "sessionConnect").mockResolvedValue({
      ...IDLE_SNAPSHOT,
      sessionId: "session-a",
      state: "ready",
    });
    const materialized = vi.fn();

    const host = createSessionConnectHost();
    host.currentViewFocus = () => ({
      sessionId: host.viewingSessionIdRef.current,
      epoch: 0,
    });
    host.refreshSessions = vi.fn();
    host.setLocalError = vi.fn();
    const { result } = renderHook(() =>
      useSessionConnect({
        hostRef: { current: host },
        liveMapEnabled: false,
        viewedSessionId: null,
      }),
    );

    await act(async () => {
      await result.current.ensureConnected({
        force: true,
        sessionId: "session-a",
        onSessionMaterialized: materialized,
      });
    });

    expect(create).not.toHaveBeenCalled();
    expect(materialized).not.toHaveBeenCalled();
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });
});
