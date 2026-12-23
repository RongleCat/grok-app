/**
 * Localized work duration labels for chat activity chrome
 * ("Worked for …" / "Working for …").
 *
 * en: 38s · 1m 2s · 1h 3m
 * zh / zh-TW: 38秒 · 1分2秒 · 1小时3分
 */

import type { MessageToolSegment } from "./session/types";
import type { Locale } from "@/i18n";
import { t } from "@/i18n";

/** Format elapsed seconds with locale-aware unit strings. */
export function formatWorkDuration(
  totalSeconds: number,
  locale: Locale = "en",
): string {
  const s = Math.max(0, Math.floor(totalSeconds));
  if (s < 60) return t(locale, "chat.duration.seconds", { n: s });
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  if (h > 0) {
    if (m === 0 && sec === 0) {
      return t(locale, "chat.duration.hours", { n: h });
    }
    if (sec === 0) {
      return t(locale, "chat.duration.hoursMinutes", { h, m });
    }
    return t(locale, "chat.duration.hoursMinutesSeconds", {
      h,
      m,
      s: sec,
    });
  }
  if (sec === 0) return t(locale, "chat.duration.minutes", { n: m });
  return t(locale, "chat.duration.minutesSeconds", { m, s: sec });
}

type TimedTool = Pick<MessageToolSegment, "createdAt" | "completedAt" | "fleetHint">;

/**
 * A journal tool is stamped at completion. A live tool keeps its original
 * start stamp and a separate completion time. Reconstruct measured intervals
 * before taking the span, so simultaneous children count once. Include the
 * assistant stamp only in the whole-turn summary, never in each phase.
 */
export function workTiming(
  tools: readonly TimedTool[],
  assistantAt?: string,
): { earliestMs: number | null; durationSec: number | null } {
  let earliest = Infinity;
  let latest = -Infinity;
  let count = 0;
  let measured = 0;
  function include(ms: number) {
    if (!Number.isFinite(ms)) return;
    earliest = Math.min(earliest, ms);
    latest = Math.max(latest, ms);
    count++;
  }
  if (assistantAt) include(Date.parse(assistantAt));
  for (const tool of tools) {
    const stamp = tool.createdAt ? Date.parse(tool.createdAt) : NaN;
    include(stamp);
    const end = tool.completedAt ? Date.parse(tool.completedAt) : stamp;
    if (tool.completedAt) include(end);
    const duration = tool.fleetHint?.durationMs;
    if (duration == null || !Number.isSafeInteger(duration) || duration <= 0) continue;
    measured = Math.max(measured, duration);
    include(end - duration);
  }
  // Ignore clock skew in reconstructed spans. Even when journal stamps
  // are missing or unusable, the longest measured child is a lower bound.
  const span = latest - earliest;
  const validSpan = count >= 2 && span <= 86_400_000;
  const ms = Math.max(measured, validSpan ? span : 0);
  return {
    earliestMs: count ? earliest : null,
    durationSec: validSpan || measured > 0 ? Math.max(1, Math.floor(ms / 1000)) : null,
  };
}

/**
 * Pick the label duration for a work phase.
 *
 * Live wall-clock alone is wrong when content splits phases mid-turn (timer
 * restarts on the trailing phase) or when a phase remounts after segment
 * reorder — that often freezes at a few seconds and used to *override* the
 * real tool-span from journal timestamps. Always take the larger of live and
 * history so "Worked for …" matches the actual work window.
 */
export function resolveWorkDurationSec(opts: {
  liveSec: number | null | undefined;
  historySec: number | null | undefined;
}): number | null {
  const live =
    opts.liveSec != null && opts.liveSec > 0 ? Math.floor(opts.liveSec) : null;
  const history =
    opts.historySec != null && opts.historySec > 0
      ? Math.floor(opts.historySec)
      : null;
  if (live != null && history != null) return Math.max(live, history);
  return live ?? history;
}
