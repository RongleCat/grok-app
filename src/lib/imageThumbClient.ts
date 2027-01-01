/**
 * Client-side chat image thumb resolver.
 * Host materializes ≤480px JPEG under app cache; we map original path/url →
 * loopback media URL for the thumb so virtual-list remounts stay cheap.
 */

import * as api from "@/lib/api";
import {
  ensureMediaEndpoint,
  getMediaEndpoint,
  isViewableSrc,
  localPathToMediaHttpUrl,
  onMediaEndpointChange,
  resolveImageSrc,
  resolveImageSrcSync,
} from "@/lib/imageSrc";
import { isFusedQueryKeyPath } from "@/lib/pathNormalize";
import { setImageAspect } from "@/lib/imageAspectCache";
import { cacheableImageRef, IMAGE_REF_CACHE_MAX_KEYS, ImageRefCache } from "@/lib/imageRefCache";

export type ThumbResolve = {
  /** src for <img> in chat card (thumb or fallback original). */
  displaySrc: string;
  /** Full original for lightbox (path or url). */
  fullKey: string;
  width: number;
  height: number;
  fromCache: boolean;
};

/** Session memory: original path/url → displaySrc (loopback to thumb file). */
const displayCache = new ImageRefCache<ThumbResolve>((r) => [r.displaySrc, r.fullKey]);
const pending = new Map<string, Promise<ThumbResolve | null>>();

// A media server restart (new port/token) invalidates every cached loopback
// URL — drop them so the next remount re-resolves with the live endpoint.
onMediaEndpointChange((previous) => {
  displayCache.clear();
  // Cold boot resolves the endpoint *inside* our first thumbnail request.
  // Only replacing or retiring an existing endpoint invalidates that work.
  if (previous) pending.clear();
});

function isHttpUrl(s: string): boolean {
  return /^https?:\/\//i.test(s.trim());
}

function isLocalAbs(s: string): boolean {
  const t = s.trim();
  if (!t || isHttpUrl(t)) return false;
  if (t.startsWith("data:") || t.startsWith("blob:")) return false;
  if (isFusedQueryKeyPath(t)) return false;
  return t.startsWith("/") || /^[A-Za-z]:[\\/]/.test(t);
}

/** Whether this source is eligible for Host thumb cache (local or remote image URL). */
export function canUseImageThumb(src: string, path?: string): boolean {
  const p = (path || "").trim();
  if (p && isLocalAbs(p)) return true;
  const s = (src || "").trim();
  if (isLocalAbs(s)) return true;
  if (isHttpUrl(s) && !s.includes("127.0.0.1") && !s.includes("localhost")) {
    return true;
  }
  return false;
}

function cacheKey(src: string, path?: string): string {
  const p = (path || "").trim();
  if (p && isLocalAbs(p)) return p.replace(/\\/g, "/");
  const s = (src || "").trim();
  return isLocalAbs(s) ? s.replace(/\\/g, "/") : s;
}

/** Sync lookup of the session thumb cache — remounts must first-paint this. */
export function peekChatImageThumb(
  src: string,
  path?: string,
): ThumbResolve | null {
  const key = cacheKey(src, path);
  if (!key) return null;
  return displayCache.get(key) ?? null;
}

/**
 * Next `<img src>` after a thumb resolve. Never wipe a working live URL
 * when materialization returns null / empty (journal remount would flash
 * a broken card over a still-valid https original).
 */
export function nextChatCardDisplaySrc(
  current: string | null | undefined,
  thumb: ThumbResolve | { displaySrc?: string | null } | null | undefined,
): string | null {
  const next = (thumb?.displaySrc || "").trim();
  if (next) return next;
  const keep = (current || "").trim();
  return keep || null;
}

/**
 * Sync first-paint src for a chat card (or resource pane).
 *
 * Card + empty thumb cache: return null so `<img>` does not load the full
 * original (WKWebView decode of a multi-MB Imagine PNG freezes the UI).
 * Remounts first-paint the in-memory thumb. Pane / non-thumb sources still
 * resolve the original (lightbox and resource preview stay full-size).
 */
export function chatCardFirstPaintSrc(
  src: string,
  path?: string,
  layout: "card" | "pane" = "card",
): string | null {
  if (layout === "pane") {
    if (isViewableSrc(src)) return src;
    return resolveImageSrcSync(path && isLocalAbs(path) ? path : src);
  }
  const peek = peekChatImageThumb(src, path)?.displaySrc?.trim();
  if (peek) return peek;
  if (canUseImageThumb(src, path)) return null;
  if (isViewableSrc(src)) return src;
  return resolveImageSrcSync(path && isLocalAbs(path) ? path : src);
}

/**
 * Resolve a chat-card display URL, preferring a Host-cached thumb.
 * Falls back to normal media resolve when thumb fails.
 */
export async function resolveChatImageThumb(
  src: string,
  path?: string,
): Promise<ThumbResolve | null> {
  const key = cacheKey(src, path);
  if (!key) return null;

  const hit = displayCache.get(key);
  if (hit) return hit;
  const inflight = pending.get(key);
  if (inflight) return inflight;

  // The cards in a large virtual list can remount before the Host finishes.
  // Share a single lookup, including the grant retry, across all consumers.
  // Oversized references and overflow still render, without retaining them.
  if (
    !cacheableImageRef(src) ||
    (path && !cacheableImageRef(path)) ||
    pending.size >= IMAGE_REF_CACHE_MAX_KEYS
  ) {
    return loadThumbnail(src, path, () => true);
  }
  const current = (): boolean => pending.get(key) === request;
  const request = loadThumbnail(src, path, current)
    .then((result) => {
      if (!current() || !result) return null;
      if (result.width > 0 && result.height > 0) {
        setImageAspect(src, path, result.width / result.height, [path || "", key]);
      }
      return displayCache.set(key, result);
    })
    .finally(() => {
      if (current()) pending.delete(key);
    });
  pending.set(key, request);
  return request;
}

async function loadThumbnail(
  src: string,
  path: string | undefined,
  current: () => boolean,
): Promise<ThumbResolve | null> {
  const fullKey = path || src;
  const original = (url: string | null): ThumbResolve | null =>
    url ? { displaySrc: url, fullKey, width: 0, height: 0, fromCache: false } : null;

  // Thumb materialization is desktop Host only (not phone mirror).
  if (!api.isDesktopHost()) {
    return original(isViewableSrc(src) ? src : await resolveImageSrc(src));
  }
  if (!canUseImageThumb(src, path)) return original(await resolveImageSrc(fullKey));

  const target = path && isLocalAbs(path) ? path : src.trim();
  try {
    await ensureMediaEndpoint();
    if (!current()) return null;
    let thumb: api.ImageThumbResult | null = null;
    try {
      thumb = await api.mediaImageThumb(target);
    } catch {
      // History can paint before paths_classify grants have arrived.
      // Keep the single retry, but never pass remote URLs to filesystem IPC.
      if (!current()) return null;
      if (isLocalAbs(target)) {
        await api.pathsClassify([target]).catch(() => null);
        if (!current()) return null;
      }
      thumb = await api.mediaImageThumb(target).catch(() => null);
    }
    if (!current()) return null;
    if (thumb?.thumbPath) {
      let display =
        localPathToMediaHttpUrl(thumb.thumbPath) ||
        (await resolveImageSrc(thumb.thumbPath));
      if (!display && current()) {
        // Endpoint race — retry once.
        await ensureMediaEndpoint();
        if (!current()) return null;
        display =
          localPathToMediaHttpUrl(thumb.thumbPath) ||
          (await resolveImageSrc(thumb.thumbPath));
      }
      if (display) {
        return {
          displaySrc: display,
          fullKey,
          width: thumb.width || 0,
          height: thumb.height || 0,
          fromCache: !!thumb.fromCache,
        };
      }
    }
  } catch {
    /* fall through to full resolve */
  }

  return current() ? original(await resolveImageSrc(target)) : null;
}

/** A late result must neither repopulate the cache nor drop a newer retry. */
export function invalidateChatImageThumb(src: string, path?: string): void {
  const key = cacheKey(src, path);
  pending.delete(key);
  displayCache.delete(key);
}

/** Test helper. */
export function clearChatImageThumbClientCache(): void {
  pending.clear();
  displayCache.clear();
}

/** Test helper — access current endpoint for cache-staleness assertions. */
export function getThumbCacheEndpoint(): string | null {
  const ep = getMediaEndpoint();
  return ep ? `${ep.baseUrl}?t=${ep.token}` : null;
}
