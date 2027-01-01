/**
 * Turn changed-files → Review focus helpers (#998).
 * Keep clicked paths visible even when sessionChanges / git lists are empty.
 */

import {
  normalizePath,
  pathBaseName,
  pathRelativeToProject,
} from "@/lib/sessionChanges";

function reviewPath(path: string): string {
  return normalizePath(path).replace(/(^|\/)(?:\.\/)+/g, "$1");
}

/** Merge a newly clicked path into the pinned focus list (newest first, unique). */
export function pinReviewFocusPath(
  prev: readonly string[],
  path: string | null | undefined,
): string[] {
  const want = normalizePath(path || "");
  if (!want) return prev.slice();
  const out = [want];
  for (const p of prev) {
    const n = normalizePath(p);
    if (!n || n === want) continue;
    out.push(n);
  }
  return out;
}

/** Resolve display rel/name for a pinned focus path. */
export function reviewFocusPathParts(
  path: string,
  projectPath: string | null | undefined,
): { path: string; relPath: string; name: string; key: string } {
  const want = reviewPath(path);
  const rel =
    pathRelativeToProject(want, projectPath) ||
    pathBaseName(want) ||
    want;
  const name = pathBaseName(want) || rel;
  return {
    path: want,
    relPath: rel,
    name,
    key: `focus:${rel}`,
  };
}

type ReviewPathEntry = { path?: string; relPath?: string; name?: string };

/** A qualified path must never be satisfied by a different directory. */
export function reviewEntryCoversPath(
  entry: ReviewPathEntry,
  focusPath: string,
  projectPath?: string | null,
): boolean {
  return !!matchReviewFocus([entry], focusPath, projectPath).entry;
}

/** Resolve across the full list before considering a bare, unique filename. */
export function matchReviewFocus<T extends ReviewPathEntry>(
  entries: readonly T[],
  focusPath: string,
  projectPath?: string | null,
): { entry: T | null; ambiguous: boolean } {
  const want = reviewFocusPathParts(focusPath, projectPath);
  if (!want.path) return { entry: null, ambiguous: false };
  const foldedPath = want.path.toLowerCase();
  const foldedRel = want.relPath.toLowerCase();
  const bare = !/[/\\]/.test(focusPath);
  let best: T | null = null;
  let bestRank = 0;
  let ambiguous = false;
  for (const entry of entries) {
    const path = reviewPath(entry.path || "");
    if (path === want.path) return { entry, ambiguous: false };
    const candidate = reviewPath(entry.relPath || pathRelativeToProject(path, projectPath));
    let rank: number;
    if (candidate === want.relPath) rank = 3;
    else if (candidate.toLowerCase() === foldedRel || path.toLowerCase() === foldedPath) rank = 2;
    else if (bare && pathBaseName(candidate || entry.name || "").toLowerCase() === foldedRel) rank = 1;
    else continue;
    if (rank > bestRank) {
      bestRank = rank;
      best = entry;
      ambiguous = false;
    } else if (rank === bestRank) {
      ambiguous = true;
    }
  }
  return { entry: ambiguous ? null : best, ambiguous };
}

/**
 * scrollTop so `childTop` aligns with the container's visible top.
 * Pure — apply only on the Review stack scroller. Never use
 * Element.scrollIntoView: it walks ancestor overflow and can hide the
 * mac Overlay custom titlebar under traffic lights (#1041).
 */
export function scrollTopToAlignChildStart(
  containerScrollTop: number,
  containerTop: number,
  childTop: number,
): number {
  return Math.max(0, containerScrollTop + (childTop - containerTop));
}

/** Align `child` to the top of `container` without touching ancestors. */
export function scrollChildToContainerStart(
  container: HTMLElement,
  child: HTMLElement,
): void {
  const cRect = container.getBoundingClientRect();
  const eRect = child.getBoundingClientRect();
  container.scrollTop = scrollTopToAlignChildStart(
    container.scrollTop,
    cRect.top,
    eRect.top,
  );
}
