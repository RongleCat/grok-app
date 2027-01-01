/**
 * Built-in **in-app** browser for the resource pane / side workbench.
 *
 * Always uses a Tauri child Webview painted over this host element
 * (WKWebView / WebView2 / webkit2gtk). External Chrome processes are
 * intentionally not used — automation must target the same embedded surface.
 *
 * Stable label: `resource-browser` or `resource-browser-<instanceId>`
 * so host commands (`side_browser_*`) can drive navigate / eval / snapshot.
 *
 * Creation goes through host `side_browser_create` (not frontend `new Webview`)
 * so downloads get a native save dialog via wry/Tauri `on_download`.
 *
 * Lifecycle (perf):
 * - Create once per label; URL changes use `side_browser_navigate` (not recreate).
 * - Reload uses `side_browser_reload` (full document refresh without tear-down).
 * - Pane hide/show only toggles visibility; bounds re-apply only when the host
 *   rect actually moves (avoids open/close blocking on setPosition/setSize).
 *
 * Bounds: host ResizeObserver + ancestor observers + window resize, coalesced
 * through a trailing single-flight so setPosition/setSize never interleave
 * (sidebar drag used to jitter / leave a white gap).
 *
 * Non-Tauri (dev UI only): falls back to iframe + open-external affordance.
 */

import { useEffect, useRef, useState } from "react";
import {
  isTauri,
  sideBrowserClose,
  sideBrowserCreate,
  sideBrowserEval,
  sideBrowserInstallDownloadHook,
  sideBrowserNavigate,
  sideBrowserReload,
} from "@/lib/api";
import type {
  SideBrowserDownloadEvent,
  SideBrowserExternalOpenEvent,
  SideBrowserPageLoadEvent,
} from "@/lib/api";
import { createT, type Locale } from "@/i18n";
import { IconExternalLink, IconRefresh } from "@/components/icons";
import { Spinner } from "@/components/ui/spinner";
import {
  applyFloatExcludeToBounds,
  getNativeWebviewFloatExclude,
  isNativeWebviewCovered,
  subscribeNativeWebviewCover,
  subscribeNativeWebviewFloatExclude,
} from "@/lib/nativeWebviewCover";
import {
  boundsNearlyEqual,
  clipHostRectAgainstLeftResizers,
  clipHostRectToAncestor,
  createTrailingSingleFlight,
  isAsideWebviewSuppressed,
  snapBounds,
  type BoundsPx,
  type HostRectPx,
} from "@/lib/nativeWebviewBounds";
import {
  isPaneSplitMotionActive,
  runAfterPaneSplitMotion,
} from "@/lib/paneSplitMotion";

/** Collect visible vertical pane resizers that may sit under this host. */
function leftPaneResizersNear(hostEl: HTMLElement): HostRectPx[] {
  const out: HostRectPx[] = [];
  const aside = hostEl.closest(".aside");
  if (!aside) return out;
  const nodes = aside.querySelectorAll(".aside-resizer");
  for (let i = 0; i < nodes.length; i++) {
    const el = nodes[i] as HTMLElement;
    try {
      const style = window.getComputedStyle(el);
      if (style.display === "none" || style.visibility === "hidden") continue;
    } catch {
      continue;
    }
    const r = el.getBoundingClientRect();
    if (r.width < 1 || r.height < 1) continue;
    out.push({
      left: r.left,
      top: r.top,
      right: r.right,
      bottom: r.bottom,
      width: r.width,
      height: r.height,
    });
  }
  return out;
}

/** Keep the 1px aside border hairline visible under native child Webviews. */
const ASIDE_BROWSER_LEFT_INSET_PX = 1;

function hostRectForWebview(hostEl: HTMLElement): HostRectPx | null {
  const rect = hostEl.getBoundingClientRect();
  let base: HostRectPx = {
    left: rect.left,
    top: rect.top,
    right: rect.right,
    bottom: rect.bottom,
    width: rect.width,
    height: rect.height,
  };
  const aside = hostEl.closest(".aside");
  if (aside instanceof HTMLElement) {
    if (isAsideWebviewSuppressed(aside)) return null;
    const clipped = clipHostRectToAncestor(base, aside.getBoundingClientRect());
    if (!clipped) return null;
    base = clipped;
  }
  base = clipHostRectAgainstLeftResizers(base, leftPaneResizersNear(hostEl));
  // Side-pane browser only: shrink 1px from the left so the divider line shows.
  if (aside && base.width > ASIDE_BROWSER_LEFT_INSET_PX) {
    base = {
      ...base,
      left: base.left + ASIDE_BROWSER_LEFT_INSET_PX,
      width: base.width - ASIDE_BROWSER_LEFT_INSET_PX,
    };
  }
  return base;
}

const WEBVIEW_LABEL_DEFAULT = "resource-browser";
const DOWNLOAD_EVENT = "side-browser://download";
const PAGE_LOAD_EVENT = "side-browser://page-load";
const EXTERNAL_OPEN_EVENT = "side-browser://external-open";
const CREATE_TIMEOUT_MS = 15_000;
const CLOSE_GRACE_MS = 150;
/** Drop loading UI if host never emits Finished (network hang / offline). */
const PAGE_LOAD_TIMEOUT_MS = 45_000;

// React StrictMode and quick pane remounts run effect cleanup immediately
// before mounting the same label again. Closing the native WebView in that
// gap can overlap the next WebView2 add_child call on Windows. Delay the close
// briefly and cancel it when the same label is mounted again.
// null = mounted, timer = closing, missing = unowned (a late create may
// still arrive after the timeout and the original close request).
const webviewCloseTimers = new Map<string, number | null>();

function claimWebview(label: string) {
  const timer = webviewCloseTimers.get(label);
  if (timer != null) window.clearTimeout(timer);
  webviewCloseTimers.set(label, null);
}

function scheduleClose(label: string) {
  if (webviewCloseTimers.get(label) != null) return;
  const timer = window.setTimeout(() => {
    if (webviewCloseTimers.get(label) !== timer) return;
    webviewCloseTimers.delete(label);
    void sideBrowserClose(label).catch((e) => {
      console.warn("[EmbeddedBrowser] delayed close failed", e);
    });
  }, CLOSE_GRACE_MS);
  webviewCloseTimers.set(label, timer);
}

// Keep watching the host operation even if the UI times out first. A newer
// mount can already be using the same native view when this request settles.
async function createChild(options: Parameters<typeof sideBrowserCreate>[0]) {
  await sideBrowserCreate(options);
  if (!webviewCloseTimers.has(options.label)) scheduleClose(options.label);
}

async function withTimeout<T>(
  operation: Promise<T>,
  timeoutMs: number,
  message: string,
): Promise<T> {
  let timer = 0;
  try {
    return await Promise.race([
      operation,
      new Promise<T>((_, reject) => {
        timer = window.setTimeout(() => reject(new Error(message)), timeoutMs);
      }),
    ]);
  } finally {
    window.clearTimeout(timer);
  }
}

/** How many parent elements to observe so pane/splitter moves re-sync position. */
const ANCESTOR_OBSERVE_DEPTH = 6;

type DpiMod = typeof import("@tauri-apps/api/dpi");

let dpiModPromise: Promise<DpiMod> | null = null;

function loadDpi(): Promise<DpiMod> {
  if (!dpiModPromise) {
    dpiModPromise = import("@tauri-apps/api/dpi");
  }
  return dpiModPromise;
}

export interface EmbeddedBrowserProps {
  url: string;
  title?: string;
  locale?: Locale;
  /** When false, native webview is hidden (inactive tab / collapsed pane). */
  active?: boolean;
  className?: string;
  /**
   * Unique webview label suffix per browser tab (multi-instance).
   * Full label = `resource-browser-${instanceId}`.
   */
  instanceId?: string;
  /**
   * Bump to force a full document reload without changing `url`
   * (address-bar Enter on same URL / explicit refresh).
   */
  reloadKey?: number;
  /** Notify parent chrome (side BrowserTab) when document load state changes. */
  onLoadingChange?: (loading: boolean) => void;
}

/** Public label scheme for automation / host commands. */
export function sideBrowserWebviewLabel(instanceId?: string | null): string {
  if (!instanceId) return WEBVIEW_LABEL_DEFAULT;
  return sanitizeLabel(`resource-browser-${instanceId}`);
}

function sanitizeLabel(s: string): string {
  return s.replace(/[^a-zA-Z0-9\-_:/]/g, "-").slice(0, 64) || "resource-browser";
}

async function openExternalUrl(url: string) {
  try {
    if (isTauri()) {
      const api = await import("@/lib/api");
      await api.openExternalUrl(url);
      return;
    }
  } catch {
    /* fall through */
  }
  window.open(url, "_blank", "noopener,noreferrer");
}

export function EmbeddedBrowser({
  url,
  title,
  locale = "en",
  active = true,
  className = "",
  instanceId,
  reloadKey = 0,
  onLoadingChange,
}: EmbeddedBrowserProps) {
  const hostRef = useRef<HTMLDivElement>(null);
  // Dynamic import type — keep loose to avoid hard coupling on Tauri version.
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const webviewRef = useRef<any>(null);
  const currentUrlRef = useRef<string>("");
  const bootUrlRef = useRef(url.trim());
  const [error, setError] = useState<string | null>(null);
  const [ready, setReady] = useState(false);
  /**
   * Document navigation in flight — chrome progress only.
   * Never hide/show the native webview for this flag: WK/WebView2 page-load
   * events fire per frame/redirect and hide thrash makes the pane flicker.
   */
  const [pageLoading, setPageLoading] = useState(true);
  /** Short status for download save result (host event). */
  const [downloadStatus, setDownloadStatus] = useState<string | null>(null);
  /** DOM overlays (floating menus) that must paint above native Webviews. */
  const [covered, setCovered] = useState(() => isNativeWebviewCovered());
  const tr = createT(locale);
  const webviewLabel = sideBrowserWebviewLabel(instanceId);
  const activeRef = useRef(active);
  const coveredRef = useRef(covered);
  const pageLoadingRef = useRef(pageLoading);
  const lastBoundsRef = useRef<BoundsPx | null>(null);
  /** Last applied visibility — skip redundant hide/show IPC on every RO tick. */
  const lastVisibleRef = useRef<boolean | null>(null);
  const scheduleRef = useRef<ReturnType<typeof createTrailingSingleFlight> | null>(
    null,
  );
  const applyBoundsRef = useRef<() => Promise<void>>(async () => undefined);
  const roRafRef = useRef(0);
  const downloadStatusTimerRef = useRef(0);
  const pageLoadTimeoutRef = useRef(0);
  /** Coalesce Finished bursts (iframe / redirect chains). */
  const pageLoadIdleTimerRef = useRef(0);
  const injectTimersRef = useRef<number[]>([]);
  /** Last reloadKey we already applied (skip 0 / initial). */
  const appliedReloadKeyRef = useRef(0);
  const onLoadingChangeRef = useRef(onLoadingChange);
  activeRef.current = active;
  coveredRef.current = covered;
  pageLoadingRef.current = pageLoading;
  bootUrlRef.current = url.trim();
  onLoadingChangeRef.current = onLoadingChange;

  const flashDownloadStatus = (msg: string) => {
    setDownloadStatus(msg);
    window.clearTimeout(downloadStatusTimerRef.current);
    downloadStatusTimerRef.current = window.setTimeout(() => {
      setDownloadStatus(null);
    }, 4200);
  };

  const clearPageLoadTimeout = () => {
    window.clearTimeout(pageLoadTimeoutRef.current);
    pageLoadTimeoutRef.current = 0;
  };

  const clearPageLoadIdleTimer = () => {
    window.clearTimeout(pageLoadIdleTimerRef.current);
    pageLoadIdleTimerRef.current = 0;
  };

  /**
   * Update loading chrome only — never touches native webview visibility.
   * No-ops when state is unchanged to avoid parent chrome thrash.
   */
  const markPageLoading = (loading: boolean) => {
    if (loading) {
      clearPageLoadIdleTimer();
      if (pageLoadingRef.current) {
        // Already loading: only refresh the hang timeout.
        clearPageLoadTimeout();
        pageLoadTimeoutRef.current = window.setTimeout(() => {
          if (!pageLoadingRef.current) return;
          pageLoadingRef.current = false;
          setPageLoading(false);
          onLoadingChangeRef.current?.(false);
        }, PAGE_LOAD_TIMEOUT_MS);
        return;
      }
      pageLoadingRef.current = true;
      setPageLoading(true);
      onLoadingChangeRef.current?.(true);
      clearPageLoadTimeout();
      pageLoadTimeoutRef.current = window.setTimeout(() => {
        if (!pageLoadingRef.current) return;
        pageLoadingRef.current = false;
        setPageLoading(false);
        onLoadingChangeRef.current?.(false);
      }, PAGE_LOAD_TIMEOUT_MS);
      return;
    }

    // Finished: brief settle so iframe/redirect Started→Finished pairs do not
    // strobe the progress bar (and BrowserTab status) on every subresource.
    clearPageLoadTimeout();
    clearPageLoadIdleTimer();
    pageLoadIdleTimerRef.current = window.setTimeout(() => {
      pageLoadIdleTimerRef.current = 0;
      if (!pageLoadingRef.current) return;
      pageLoadingRef.current = false;
      setPageLoading(false);
      onLoadingChangeRef.current?.(false);
    }, 120);
  };

  const clearInjectTimers = () => {
    for (const id of injectTimersRef.current) window.clearTimeout(id);
    injectTimersRef.current = [];
  };

  const scheduleDownloadHookInject = () => {
    clearInjectTimers();
    // Non-blocking reinject after paint (host eval no longer waits 15s).
    // ChatCut is a slow SPA — reinject a few times until hooks stick.
    const injectHook = () => {
      void sideBrowserInstallDownloadHook(webviewLabel).catch(() => undefined);
    };
    injectTimersRef.current = [
      window.setTimeout(injectHook, 500),
      window.setTimeout(injectHook, 2000),
      window.setTimeout(injectHook, 5000),
    ];
  };

  const setWebviewVisible = async (
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    wv: any,
    wantShow: boolean,
  ) => {
    if (lastVisibleRef.current === wantShow) return;
    try {
      if (wantShow) await wv.show();
      else await wv.hide();
      if (webviewRef.current === wv) lastVisibleRef.current = wantShow;
    } catch {
      /* ignore — leave lastVisible so next tick can retry */
    }
  };

  /**
   * Apply host rect → native webview. Always re-reads DOM at start so trailing
   * coalesced runs pick up the latest sidebar/window size.
   */
  applyBoundsRef.current = async () => {
    const el = hostRef.current;
    const wv = webviewRef.current;
    if (!el || !wv || !isTauri()) return;

    const aside = el.closest(".aside");
    const mustHide =
      !activeRef.current ||
      coveredRef.current ||
      isAsideWebviewSuppressed(aside);
    if (mustHide) {
      lastBoundsRef.current = null;
      await setWebviewVisible(wv, false);
      return;
    }

    // Clip past left-edge pane resizers first (native webviews paint above DOM).
    const rect = hostRectForWebview(el);
    if (!rect || rect.width < 2 || rect.height < 2) {
      lastBoundsRef.current = null;
      await setWebviewVisible(wv, false);
      return;
    }

    if (isPaneSplitMotionActive()) {
      runAfterPaneSplitMotion(() => {
        scheduleRef.current?.schedule();
      });
      return;
    }

    const clipped = applyFloatExcludeToBounds(
      {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
        width: rect.width,
        height: rect.height,
      },
      getNativeWebviewFloatExclude(),
      10,
    );

    if (clipped.width < 2 || clipped.height < 2) {
      lastBoundsRef.current = null;
      await setWebviewVisible(wv, false);
      return;
    }

    const next = snapBounds({
      x: clipped.left,
      y: clipped.top,
      width: clipped.width,
      height: clipped.height,
    });

    // Keep webview visible during document loads — progress lives in chrome.
    // Tying visibility to pageLoading caused hide/show flicker on every
    // redirect / iframe PageLoadEvent.
    const wantShow = activeRef.current && !coveredRef.current;
    const boundsSame = boundsNearlyEqual(lastBoundsRef.current, next, 0.5);

    if (boundsSame) {
      await setWebviewVisible(wv, wantShow);
      return;
    }

    try {
      const { LogicalPosition, LogicalSize } = await loadDpi();
      if (webviewRef.current !== wv) return;
      // Position then size — one pair per apply; single-flight prevents interleave.
      // When hidden (pane closed), still update bounds so the next show is correct
      // without a second full apply — but skip show/hide thrash via lastVisibleRef.
      await wv.setPosition(new LogicalPosition(next.x, next.y));
      if (webviewRef.current !== wv) return;
      await wv.setSize(new LogicalSize(next.width, next.height));
      if (webviewRef.current !== wv) return;
      lastBoundsRef.current = next;
      await setWebviewVisible(wv, wantShow);
    } catch (e) {
      if (webviewRef.current === wv) console.error("[EmbeddedBrowser] syncBounds", e);
    }
  };

  // Stable flight controller for this mount lifetime (always calls latest apply).
  if (!scheduleRef.current) {
    scheduleRef.current = createTrailingSingleFlight(() =>
      applyBoundsRef.current(),
    );
  }

  const scheduleSync = () => {
    scheduleRef.current?.schedule();
  };

  const scheduleSyncRaf = () => {
    cancelAnimationFrame(roRafRef.current);
    roRafRef.current = requestAnimationFrame(() => {
      scheduleSync();
    });
  };

  useEffect(() => {
    return subscribeNativeWebviewCover((next) => {
      coveredRef.current = next;
      setCovered(next);
      if (next) {
        const wv = webviewRef.current;
        if (wv) void setWebviewVisible(wv, false);
      }
    });
  }, []);

  // Floating composer moved / sized — re-clip native webview without full hide.
  useEffect(() => {
    return subscribeNativeWebviewFloatExclude(() => {
      scheduleSyncRaf();
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Download status from host on_download (save dialog + finish).
  useEffect(() => {
    if (!isTauri()) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        if (cancelled) return;
        const off = await listen<SideBrowserDownloadEvent>(
          DOWNLOAD_EVENT,
          (ev) => {
            const p = ev.payload;
            if (cancelled || !p || p.label !== webviewLabel) return;
            if (p.phase === "requested") {
              const name = p.fileName || "file";
              flashDownloadStatus(
                tr("resources.browserDownloadStarted", { name }),
              );
            } else if (p.phase === "finished") {
              if (p.success) {
                const name =
                  p.fileName ||
                  (p.path ? p.path.split(/[/\\]/).pop() : "") ||
                  "file";
                flashDownloadStatus(
                  tr("resources.browserDownloadSaved", { name }),
                );
              } else {
                flashDownloadStatus(tr("resources.browserDownloadFailed"));
              }
            } else if (p.phase === "cancelled") {
              flashDownloadStatus(tr("resources.browserDownloadCancelled"));
            }
          },
        );
        if (cancelled) off();
        else unlisten = off;
      } catch {
        /* ignore */
      }
    })();
    return () => {
      cancelled = true;
      unlisten?.();
      window.clearTimeout(downloadStatusTimerRef.current);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [webviewLabel, locale]);

  // Page load start/finish from host (WKWebView / WebView2 PageLoadEvent).
  // Chrome-only: never scheduleSync / hide webview here (flicker source).
  useEffect(() => {
    if (!isTauri()) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        if (cancelled) return;
        const off = await listen<SideBrowserPageLoadEvent>(
          PAGE_LOAD_EVENT,
          (ev) => {
            const p = ev.payload;
            if (cancelled || !p || p.label !== webviewLabel) return;
            if (p.phase === "started") {
              markPageLoading(true);
            } else if (p.phase === "finished") {
              markPageLoading(false);
            }
          },
        );
        if (cancelled) off();
        else unlisten = off;
      } catch {
        /* ignore */
      }
    })();
    return () => {
      cancelled = true;
      unlisten?.();
      clearPageLoadTimeout();
      clearPageLoadIdleTimer();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [webviewLabel]);

  // Google Sign-In handoff (#1154): host cancels in-webview load and opens
  // the system browser; surface a short status so the user knows why.
  useEffect(() => {
    if (!isTauri()) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        if (cancelled) return;
        const off = await listen<SideBrowserExternalOpenEvent>(
          EXTERNAL_OPEN_EVENT,
          (ev) => {
            const p = ev.payload;
            if (cancelled || !p || p.label !== webviewLabel) return;
            if (p.reason === "google_auth") {
              flashDownloadStatus(tr("resources.browserGoogleAuthExternal"));
              markPageLoading(false);
            }
          },
        );
        if (cancelled) off();
        else unlisten = off;
      } catch {
        /* ignore */
      }
    })();
    return () => {
      cancelled = true;
      unlisten?.();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [webviewLabel, locale]);

  // Create once per label. URL changes navigate in-place (do not tear down WKWebView).
  useEffect(() => {
    if (!isTauri()) return;
    const initialUrl = bootUrlRef.current;
    if (!initialUrl) return;

    let cancelled = false;
    let resizeObs: ResizeObserver | null = null;
    let io: IntersectionObserver | null = null;

    lastBoundsRef.current = null;
    lastVisibleRef.current = null;

    const boot = async () => {
      claimWebview(webviewLabel);
      setError(null);
      setReady(false);
      markPageLoading(true);
      try {
        // Warm dpi module before create so first drag frames don't pay import cost.
        void loadDpi();
        const { Webview } = await import("@tauri-apps/api/webview");
        const { getCurrentWindow } = await import("@tauri-apps/api/window");
        const { LogicalPosition, LogicalSize } = await loadDpi();
        if (cancelled) return;
        const win = getCurrentWindow();

        // Do not close before create. The host reuses a live label, which avoids
        // overlapping WebView2 controller teardown with a new add_child call.
        webviewRef.current = null;
        currentUrlRef.current = "";
        lastVisibleRef.current = null;

        const el = hostRef.current;
        const rect = el ? hostRectForWebview(el) : null;
        const x = Math.round(rect?.left ?? 0);
        const y = Math.round(rect?.top ?? 0);
        const w = Math.max(Math.round(rect?.width ?? 320), 40);
        const h = Math.max(Math.round(rect?.height ?? 240), 40);

        // Use latest desired URL in case props changed while we awaited imports.
        const target = bootUrlRef.current || initialUrl;

        await withTimeout(
          createChild({
            label: webviewLabel,
            url: target,
            windowLabel: win.label,
            x,
            y,
            width: w,
            height: h,
          }),
          CREATE_TIMEOUT_MS,
          `side browser create timed out after ${CREATE_TIMEOUT_MS / 1000}s (${webviewLabel})`,
        );

        if (cancelled) return;

        const webview = await Webview.getByLabel(webviewLabel);
        if (cancelled) return;
        if (!webview) {
          throw new Error("side browser webview missing after create");
        }

        webviewRef.current = webview;
        currentUrlRef.current = target;
        lastBoundsRef.current = { x, y, width: w, height: h };
        await webview.setPosition(new LogicalPosition(x, y));
        if (cancelled) return;
        await webview.setSize(new LogicalSize(w, h));
        if (cancelled) return;
        // Show as soon as the child exists — do not wait on pageLoading
        // (that path caused navigate-time hide/show flicker).
        const wantShow = activeRef.current && !coveredRef.current;
        if (wantShow) await webview.show();
        else await webview.hide();
        if (cancelled) return;
        lastVisibleRef.current = wantShow;
        setReady(true);

        scheduleDownloadHookInject();

        // Layout may have changed while we awaited create — apply latest once.
        scheduleSync();

        // If URL changed during boot, navigate once (no recreate).
        const latest = bootUrlRef.current;
        const navigatedDuringBoot = !!(latest && latest !== target);
        if (navigatedDuringBoot) {
          try {
            markPageLoading(true);
            await sideBrowserNavigate(webviewLabel, latest);
            if (cancelled) return;
            currentUrlRef.current = latest;
            scheduleDownloadHookInject();
          } catch (e) {
            if (!cancelled) console.error("[EmbeddedBrowser] post-boot navigate", e);
          }
        }

        // Race fix: when reusing an already-complete webview (no navigate),
        // PageLoad Finished may never re-fire. Probe readyState once. Skip
        // after boot navigates — host page-load events own that path.
        if (!cancelled && pageLoadingRef.current && !navigatedDuringBoot) {
          try {
            const raw = await sideBrowserEval(
              webviewLabel,
              "(function(){try{return document.readyState||''}catch(e){return ''}})()",
            );
            const state = String(raw || "")
              .replace(/^"|"$/g, "")
              .trim()
              .toLowerCase();
            if (
              !cancelled &&
              pageLoadingRef.current &&
              (state === "complete" || state === "interactive")
            ) {
              markPageLoading(false);
            }
          } catch {
            /* ignore — host page-load events still drive the common path */
          }
        }

        // The readyState probe or navigation may have outlived cleanup.
        // Never subscribe to window or attach observers to a replacement tab.
        if (cancelled || !hostRef.current) return;
        if (typeof ResizeObserver !== "undefined") {
          resizeObs = new ResizeObserver(() => {
            if (!cancelled) scheduleSyncRaf();
          });
          // Host + ancestors: sidebar/aside width is often applied on a parent;
          // host size may lag a frame, and position-only moves need parent RO.
          let node: HTMLElement | null = hostRef.current;
          for (let i = 0; i < ANCESTOR_OBSERVE_DEPTH && node; i++) {
            resizeObs.observe(node);
            node = node.parentElement;
          }
        }
        if (typeof IntersectionObserver !== "undefined") {
          io = new IntersectionObserver(
            (entries) => {
              if (cancelled) return;
              if (isPaneSplitMotionActive()) {
                runAfterPaneSplitMotion(() => {
                  if (!cancelled) scheduleSyncRaf();
                });
                return;
              }
              const vis = entries.some(
                (e) => e.isIntersecting && e.intersectionRatio > 0.05,
              );
              const wv = webviewRef.current;
              if (!wv) return;
              if (!vis || !activeRef.current) {
                if (lastVisibleRef.current !== false) {
                  lastVisibleRef.current = false;
                  void wv.hide().catch(() => undefined);
                }
              } else {
                scheduleSyncRaf();
              }
            },
            { threshold: [0, 0.05, 0.5, 1] },
          );
          io.observe(hostRef.current);
        }
        window.addEventListener("resize", onResize);
      } catch (e) {
        if (!cancelled) {
          console.error("[EmbeddedBrowser] create failed", e);
          setError(String(e));
          setReady(false);
          markPageLoading(false);
        }
      }
    };

    const onResize = () => {
      scheduleSyncRaf();
    };

    void boot();

    return () => {
      cancelled = true;
      cancelAnimationFrame(roRafRef.current);
      clearInjectTimers();
      clearPageLoadTimeout();
      resizeObs?.disconnect();
      io?.disconnect();
      window.removeEventListener("resize", onResize);
      webviewRef.current = null;
      currentUrlRef.current = "";
      lastBoundsRef.current = null;
      lastVisibleRef.current = null;
      // Single delayed host close path (do not also call frontend Webview.close).
      // A same-label remount cancels this timer and reuses the existing WebView.
      scheduleClose(webviewLabel);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [webviewLabel]);

  // In-place navigate when URL changes (keeps process / session / caches warm).
  useEffect(() => {
    if (!isTauri() || !ready) return;
    const target = url.trim();
    if (!target) return;
    if (target === currentUrlRef.current) return;
    if (!webviewRef.current) return;

    let cancelled = false;
    // Chrome progress only — leave native webview painted (no hide/show).
    markPageLoading(true);
    void (async () => {
      try {
        await sideBrowserNavigate(webviewLabel, target);
        if (cancelled) return;
        currentUrlRef.current = target;
        setError(null);
        scheduleDownloadHookInject();
      } catch (e) {
        if (!cancelled) {
          console.error("[EmbeddedBrowser] navigate failed", e);
          setError(String(e));
          markPageLoading(false);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [url, ready, webviewLabel]);

  // Explicit reload (refresh button / Enter on same URL).
  useEffect(() => {
    if (!isTauri() || !ready) return;
    if (!reloadKey || reloadKey === appliedReloadKeyRef.current) return;
    appliedReloadKeyRef.current = reloadKey;
    if (!webviewRef.current) return;

    let cancelled = false;
    markPageLoading(true);
    void (async () => {
      try {
        await sideBrowserReload(webviewLabel);
        if (cancelled) return;
        setError(null);
        scheduleDownloadHookInject();
      } catch (e) {
        if (!cancelled) {
          console.error("[EmbeddedBrowser] reload failed", e);
          setError(String(e));
          markPageLoading(false);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reloadKey, ready, webviewLabel]);

  // Visibility only — do NOT null bounds (avoids open/close setPosition thrash).
  useEffect(() => {
    const wv = webviewRef.current;
    if (!wv || !isTauri()) return;
    if (!active || covered) {
      void setWebviewVisible(wv, false);
      return;
    }
    scheduleSync();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, covered]);

  // Dispose flight only on unmount (not on url change — shared scheduleRef).
  useEffect(() => {
    return () => {
      scheduleRef.current?.dispose();
      scheduleRef.current = null;
      clearInjectTimers();
      clearPageLoadTimeout();
      clearPageLoadIdleTimer();
    };
  }, []);

  const openExternal = () => {
    void openExternalUrl(url);
  };

  const reload = () => {
    if (!isTauri()) return;
    const wv = webviewRef.current;
    if (!wv) return;
    void (async () => {
      try {
        setError(null);
        markPageLoading(true);
        await sideBrowserReload(webviewLabel);
        if (webviewRef.current !== wv) return;
        scheduleDownloadHookInject();
      } catch (e) {
        if (webviewRef.current !== wv) return;
        setError(String(e));
        markPageLoading(false);
      }
    })();
  };

  // Full-host spinner only while the child webview is being created.
  // In-navigation feedback is chrome progress only (native surface stays up).
  const showBootLoading = !ready && !error;
  const displayUrl = url.trim();

  // Dev / browser preview: iframe has no host page-load events.
  useEffect(() => {
    if (isTauri()) return;
    markPageLoading(true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [url, reloadKey]);

  if (!isTauri()) {
    return (
      <div className={"embedded-browser " + className}>
        <div className="embedded-browser__bar">
          <span className="embedded-browser__url" title={url}>
            {url}
          </span>
          {pageLoading ? (
            <span
              className="embedded-browser__load-status"
              role="status"
              aria-live="polite"
            >
              <Spinner size={12} />
              {tr("resources.browserLoading")}
            </span>
          ) : null}
          <button
            type="button"
            className="chrome-btn"
            onClick={openExternal}
            title={tr("resources.openExternal")}
          >
            <IconExternalLink size={14} />
          </button>
        </div>
        <div
          className="embedded-browser__progress"
          data-active={pageLoading ? "1" : "0"}
          role="progressbar"
          aria-hidden={!pageLoading}
          aria-label={tr("resources.browserLoadingAria")}
        >
          {pageLoading ? (
            <div className="embedded-browser__progress-bar" />
          ) : null}
        </div>
        <iframe
          key={`${url}::${reloadKey}`}
          className="rp-preview__frame rp-preview__frame--browser"
          title={title || url}
          src={url}
          referrerPolicy="no-referrer"
          allow="fullscreen"
          onLoad={() => markPageLoading(false)}
        />
        <div className="embedded-browser__hint">
          {tr("resources.browserIframeHint")}
        </div>
      </div>
    );
  }

  return (
    <div
      className={"embedded-browser embedded-browser--native " + className}
      data-webview-label={webviewLabel}
      data-page-loading={pageLoading ? "1" : "0"}
    >
      <div className="embedded-browser__bar">
        <span className="embedded-browser__url" title={url}>
          {url}
        </span>
        {downloadStatus ? (
          <span
            className="embedded-browser__download-status"
            role="status"
            title={downloadStatus}
          >
            {downloadStatus}
          </span>
        ) : pageLoading ? (
          <span
            className="embedded-browser__load-status"
            role="status"
            aria-live="polite"
          >
            <Spinner size={12} />
            {tr("resources.browserLoading")}
          </span>
        ) : null}
        <button
          type="button"
          className="chrome-btn"
          onClick={reload}
          title={tr("resources.browserReload")}
          aria-busy={pageLoading}
        >
          <span
            className={pageLoading ? "embedded-browser__reload-spin" : undefined}
          >
            <IconRefresh size={14} />
          </span>
        </button>
        <button
          type="button"
          className="chrome-btn"
          onClick={openExternal}
          title={tr("resources.openExternal")}
        >
          <IconExternalLink size={14} />
        </button>
      </div>
      <div
        className="embedded-browser__progress"
        data-active={pageLoading || showBootLoading ? "1" : "0"}
        role="progressbar"
        aria-hidden={!(pageLoading || showBootLoading)}
        aria-label={tr("resources.browserLoadingAria")}
      >
        <div className="embedded-browser__progress-bar" />
      </div>
      <div
        ref={hostRef}
        className="embedded-browser__host"
        data-native-webview-host=""
        data-webview-label={webviewLabel}
        data-ready={ready ? "1" : "0"}
        data-page-loading={pageLoading ? "1" : "0"}
        data-webview-covered={covered ? "1" : "0"}
        aria-label={title || url}
        aria-busy={pageLoading || showBootLoading}
      >
        {error ? (
          <div className="rp-preview__msg" role="alert">
            <p>{tr("resources.browserFailed")}</p>
            <p className="embedded-browser__err">{error}</p>
            <button
              type="button"
              className="btn btn--primary"
              onClick={openExternal}
            >
              {tr("resources.openExternal")}
            </button>
          </div>
        ) : showBootLoading ? (
          <div
            className="embedded-browser__loading"
            role="status"
            aria-live="polite"
          >
            <Spinner size={22} />
            <div className="embedded-browser__loading-text">
              {tr("resources.loading")}
            </div>
            {displayUrl ? (
              <div className="embedded-browser__loading-url" title={displayUrl}>
                {displayUrl}
              </div>
            ) : null}
          </div>
        ) : (
          <div className="embedded-browser__host-fill" aria-hidden />
        )}
      </div>
    </div>
  );
}
