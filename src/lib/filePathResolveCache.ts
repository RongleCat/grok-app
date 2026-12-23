/**
 * In-memory cache of chat FilePathCard resolve results.
 * Prevents plain-code → card layout flash when the virtual list remounts
 * a row on scroll (each remount used to re-run host resolve async).
 *
 * - string = verified absolute path
 * - null = recently missing / unopenable
 * - absent = needs a fresh host probe
 */

/** Includes absolute aliases. A miss must not hide a file created next turn. */
export const FILE_RESOLVE_MAX_KEYS = 2048;
export const FILE_RESOLVE_MISS_TTL_MS = 3000;
// Numbers are miss deadlines. Reads refresh LRU order, never the deadline.
const cache = new Map<string, string | number>();

function cacheKey(
  path: string,
  projectPath?: string | null,
  sshAlias?: string | null,
): string {
  return `${sshAlias?.trim() || ""}\0${projectPath || ""}\0${path.trim()}`;
}

function remember(key: string, value: string | number): void {
  cache.delete(key);
  cache.set(key, value);
  if (cache.size > FILE_RESOLVE_MAX_KEYS) {
    const oldest = cache.keys().next().value;
    if (oldest !== undefined) cache.delete(oldest);
  }
}

export function getCachedFileResolve(
  path: string,
  projectPath?: string | null,
  sshAlias?: string | null,
): string | null | undefined {
  const key = cacheKey(path, projectPath, sshAlias);
  const hit = cache.get(key);
  if (hit === undefined) return undefined;
  if (typeof hit === "number" && Date.now() >= hit) {
    cache.delete(key);
    return undefined;
  }
  remember(key, hit);
  return typeof hit === "number" ? null : hit;
}

export function setCachedFileResolve(
  path: string,
  projectPath: string | null | undefined,
  absolutePath: string | null,
  sshAlias?: string | null,
): void {
  const p = path.trim();
  if (!p) return;
  remember(
    cacheKey(p, projectPath, sshAlias),
    absolutePath ?? Date.now() + FILE_RESOLVE_MISS_TTL_MS,
  );
  if (absolutePath) {
    // Absolute-only remounts may omit the project, but never cross hosts.
    remember(cacheKey(absolutePath, projectPath, sshAlias), absolutePath);
    remember(cacheKey(absolutePath, null, sshAlias), absolutePath);
  }
}

/** Test helper. */
export function resetFilePathResolveCacheForTests(): void {
  cache.clear();
}
