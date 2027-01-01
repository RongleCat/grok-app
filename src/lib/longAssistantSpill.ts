/**
 * Spill oversized assistant bubbles to a .txt file card.
 *
 * Only Windows WebView2 is known to freeze on a single huge markdown tree.
 * macOS / Linux keep the existing full-body render. Callers must also skip
 * spilling while in-chat find is active so matches in the tail stay visible.
 */

import type { AppPlatform } from "@/lib/appPlatform";

/** Paint a file card / preview instead of the full markdown tree (Windows). */
export const LONG_ASSISTANT_SPILL_CHARS = 8000;

/** Characters kept in the live/preview markdown parse. */
export const LONG_ASSISTANT_PREVIEW_CHARS = 800;

/** Windows WebView only — huge plain text in the composer or one bubble. */
export function shouldSpillHugePlainText(
  length: number,
  platform: AppPlatform,
): boolean {
  if (platform !== "win") return false;
  return length >= LONG_ASSISTANT_SPILL_CHARS;
}

export function shouldSpillLongAssistant(
  length: number,
  platform: AppPlatform,
): boolean {
  return shouldSpillHugePlainText(length, platform);
}

/** First-line preview filename, same idea as DeepSeek's paste chip. */
export function hugePlainTextFileName(text: string): string {
  const first = (text.trim().split(/\r?\n/, 1)[0] || "paste").trim();
  const stem = first
    .replace(/[<>:"/\\|?*\u0000-\u001f]+/g, " ")
    .replace(/\s+/g, " ")
    .slice(0, 36)
    .trim() || "paste";
  return `${stem}.txt`;
}

/** Turn a huge clipboard string into a .txt File for the existing attach path. */
export function hugePlainTextToFile(
  text: string,
  name = "paste.txt",
): File {
  return new File([text], name || hugePlainTextFileName(text), {
    type: "text/plain",
  });
}

/**
 * First ~previewChars, snapped back to a nearby newline so we rarely split
 * a fence or table row. Always shorter than `src` when spilling.
 */
export function previewLongAssistant(
  src: string,
  max: number = LONG_ASSISTANT_PREVIEW_CHARS,
): string {
  if (src.length <= max) return src;
  const slice = src.slice(0, max);
  const nl = slice.lastIndexOf("\n");
  let cut = nl >= Math.floor(max * 0.6) ? nl : max;
  if (/[\uD800-\uDBFF]/.test(src.charAt(cut - 1))) cut--;
  return src.slice(0, cut).trimEnd() + "\n";
}

/** A bounded plain-text ending below the file card, never another Markdown
 * parse. Look only at the suffix: a very long fenced log may end with just
 * one line of useful prose, or with the closing fence and no conclusion. */
export function longAssistantEnding(src: string): string {
  const limit = 350;
  const text = src.trimEnd();
  const head = previewLongAssistant(src).trimEnd();
  if (text.length <= head.length) return "";
  const suffix = text.slice(Math.max(head.length, text.length - limit * 2));
  const lines = suffix.split(/\r\n?|\n/).slice(-4);
  let first = lines.length;
  while (first && !/^\s*(?:`{3,}|~{3,})/.test(lines[first - 1])) first--;
  let ending = lines.slice(first).join("\n").trim();
  if (!ending) return "";
  // Prefer whole lines. If even the last line is huge, keep its last
  // graphemes (including joined emoji) without segmenting the full reply.
  let prefix = "";
  if (ending.length > limit) {
    const offset = ending.length - limit;
    const newline = ending.indexOf("\n", offset);
    if (newline >= 0) {
      ending = ending.slice(newline + 1).trimStart();
    } else {
      const grapheme = new Intl.Segmenter().segment(ending).containing(offset);
      ending = ending.slice(grapheme ? grapheme.index + grapheme.segment.length : offset + 1);
      prefix = "…";
    }
  }
  // A short conclusion like “通过” can also occur inside “尚未通过”.
  const repeated = prefix
    ? head.includes(ending)
    : `\n${head.replace(/\r\n?/g, "\n")}\n`.includes(`\n${ending}\n`);
  return repeated ? "" : prefix + ending;
}

// Exact text equality, including edits in the middle of a reply. Build this
// key only once the stream settles. Bound both row count and retained UTF-16
// code units so a few very large replies cannot dominate the cache.
const MAX_SPILL_PATHS = 64;
const MAX_SPILL_UNITS = 1024 * 1024;
const spillPathCache = new Map<string, string>();
let spillUnits = 0;
const pendingSpills = new Map<string, Promise<string>>();

export function spillCacheKey(messageId: string, fullText: string): string {
  return `${messageId.length}:${messageId}${fullText}`;
}

export function getCachedSpillPath(key: string): string | undefined {
  return spillPathCache.get(key);
}

function rememberSpillPath(key: string, path: string): void {
  const units = key.length + path.length;
  if (!path || units > MAX_SPILL_UNITS) return;
  while (spillPathCache.size >= MAX_SPILL_PATHS || spillUnits + units > MAX_SPILL_UNITS) {
    const oldest = spillPathCache.entries().next().value;
    if (!oldest) break;
    spillPathCache.delete(oldest[0]);
    spillUnits -= oldest[0].length + oldest[1].length;
  }
  spillPathCache.set(key, path);
  spillUnits += units;
}

/** A virtual row can unmount before the host responds. The save belongs to
 * the reply, so all mounts share it and failures remain retryable. */
export function resolveSpillPath(key: string, save: () => Promise<string>): Promise<string> {
  const cached = spillPathCache.get(key);
  if (cached) {
    spillPathCache.delete(key);
    spillPathCache.set(key, cached);
    return Promise.resolve(cached);
  }
  const pending = pendingSpills.get(key);
  if (pending) return pending;
  const work = Promise.resolve()
    .then(save)
    .then((path) => {
      if (pendingSpills.get(key) === work) rememberSpillPath(key, path);
      return path;
    })
    .finally(() => {
      if (pendingSpills.get(key) === work) pendingSpills.delete(key);
    });
  pendingSpills.set(key, work);
  return work;
}

/** Test-only. */
export function clearSpillPathCache(): void {
  spillPathCache.clear();
  spillUnits = 0;
  pendingSpills.clear();
}

/** UTF-8 → standard base64 for save_temp_attachment. */
export function utf8ToBase64(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

export function safeSpillFileStem(messageId: string): string {
  const raw = (messageId || "reply").replace(/[^a-zA-Z0-9_-]+/g, "");
  const stem = raw.slice(0, 12) || "reply";
  return `assistant-${stem}`;
}
