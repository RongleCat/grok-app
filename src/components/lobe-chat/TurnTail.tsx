/**
 * Turn tail — DSH-inspired `turn-tail` footer for finished assistant turns.
 *
 * Report unsuccessful edits even when a single tool is folded. Model
 * prose never counts as a tool result.
 */

import { memo, useMemo } from "react";
import type { Locale } from "@/i18n";
import { createT } from "@/i18n";
import { formatWorkDuration } from "@/lib/formatWorkDuration";
import type { TimelineUnit } from "@/lib/timelinePhases";
import {
  buildTurnProcessSummary,
  shouldCompactTurnProcess,
} from "@/lib/turnProcess";

export const TurnTail = memo(function TurnTail({
  units,
  locale,
  streaming,
  durationSec,
}: {
  units: TimelineUnit[];
  locale: Locale;
  streaming?: boolean;
  /** History duration seconds (phase rail already computes this). */
  durationSec?: number | null;
}) {
  const tr = useMemo(() => createT(locale), [locale]);
  const summary = useMemo(() => buildTurnProcessSummary(units), [units]);
  if (streaming) return null;
  const compact = shouldCompactTurnProcess(summary);
  if (!compact && !summary.editIssues.size) return null;
  const parts: string[] = [];
  if (compact && durationSec != null && Number.isFinite(durationSec) && durationSec > 0) {
    parts.push(
      tr("chat.workedFor", {
        duration: formatWorkDuration(durationSec, locale),
      }),
    );
  }
  if (compact && summary.toolCount > 0) {
    parts.push(
      tr("chat.ranTools", {
        n: summary.toolCount,
      }),
    );
  }
  const issues = Array.from(summary.editIssues, issue => tr(issue)).join(" · ");
  return (
    <div
      className="lobe-chat-reply-length"
      data-testid="turn-tail"
      aria-label={[...parts, issues].filter(Boolean).join(" · ")}
    >
      {parts.join(" · ")}
      {issues && (
        <span className="lobe-chat-reply-length__edit">{parts.length ? " · " : ""}{issues}</span>
      )}
    </div>
  );
});
