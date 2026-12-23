import { useLayoutEffect, useMemo, useRef, useState, type Ref } from "react";
import { createT, type Locale } from "@/i18n";
import { IconClose } from "@/components/icons";
import type { RewindTimelineState } from "@/hooks/useAppDialogs";

const PAGE_SIZE = 32;

type Props = {
  locale: Locale;
  timeline: RewindTimelineState | null;
  busy: boolean;
  panelRef: Ref<HTMLDivElement>;
  onClose: () => void;
  onPick: (promptIndex: number, preview: string) => void;
};

export function RewindTimelineModal({ timeline, ...props }: Props) {
  // Closing or switching sessions discards the previous filter and page.
  return timeline ? (
    <OpenTimeline key={timeline.sessionId} {...props} timeline={timeline} />
  ) : null;
}

function OpenTimeline(props: Props & { timeline: RewindTimelineState }) {
  const tr = createT(props.locale);
  const { points } = props.timeline;
  const [limit, setLimit] = useState(PAGE_SIZE);
  const [query, setQuery] = useState("");
  const firstNewRow = useRef<HTMLButtonElement>(null);
  const newestFirst = useMemo(
    () => [...points].sort((a, b) => b.promptIndex - a.promptIndex),
    [points],
  );
  const latest = newestFirst[0]?.promptIndex;
  const matches = useMemo(() => {
    const text = query.trim().toLowerCase();
    if (!text) return newestFirst;
    const number = /^#(\d+)$/.exec(text);
    return newestFirst.filter((p) =>
      number
        ? p.promptIndex + 1 === Number(number[1])
        : p.preview.toLowerCase().includes(text),
    );
  }, [newestFirst, query]);

  // Keep the next keyboard action on the first newly revealed turn, even
  // when showing the final page removes the Show more button.
  useLayoutEffect(() => {
    if (limit > PAGE_SIZE) firstNewRow.current?.focus();
  }, [limit]);

  return (
    <div
      className="overlay"
      role="presentation"
      onClick={() => {
        if (!props.busy) props.onClose();
      }}
    >
      <div
        ref={props.panelRef}
        className="modal rewind-modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby="rewind-modal-title"
        onClick={(e) => e.stopPropagation()}
      >
        <header className="modal-head">
          <h2 id="rewind-modal-title" className="modal-title">
            {tr("session.rewindTitle")}
          </h2>
          <button
            type="button"
            className="icon-btn modal-close"
            onClick={props.onClose}
            aria-label={tr("common.close")}
            disabled={props.busy}
          >
            <IconClose size={16} />
          </button>
        </header>
        <p className="rewind-modal__msg">{tr("session.rewindHint")}</p>
        {points.length > PAGE_SIZE && (
          <input
            className="settings-input"
            type="text"
            inputMode="search"
            aria-label={tr("search.title")}
            placeholder={`${tr("search.title")} · #…`}
            value={query}
            disabled={props.busy}
            onChange={(e) => {
              setQuery(e.target.value);
              setLimit(PAGE_SIZE);
            }}
          />
        )}
        <div key={query} className="rewind-modal__list" role="list">
          {matches.slice(0, limit).map((p, index) => {
            const isLast = p.promptIndex === latest;
            return (
              <div key={`${p.promptIndex}-${p.messageId ?? ""}`} role="listitem">
                <button
                  ref={index === limit - PAGE_SIZE ? firstNewRow : undefined}
                  type="button"
                  className="rewind-modal__item"
                  disabled={props.busy || isLast}
                  title={isLast ? tr("session.rewindNoop") : tr("message.rewindHere")}
                  onClick={() => props.onPick(p.promptIndex, p.preview)}
                >
                  <span className="rewind-modal__idx">#{p.promptIndex + 1}</span>
                  <span className="rewind-modal__preview">{p.preview || "…"}</span>
                </button>
              </div>
            );
          })}
        </div>
        {!matches.length && (
          <p className="rewind-modal__msg" role="status">
            {tr(points.length ? "search.noMatches" : "session.rewindEmpty")}
          </p>
        )}
        <div className="modal-actions">
          {matches.length > limit && (
            <button
              type="button"
              className="btn btn--ghost"
              disabled={props.busy}
              onClick={() => setLimit((n) => n + PAGE_SIZE)}
            >
              {tr("sidebar.showMore")}
            </button>
          )}
          <button
            type="button"
            className="btn btn--ghost"
            disabled={props.busy}
            onClick={props.onClose}
          >
            {tr("common.cancel")}
          </button>
        </div>
      </div>
    </div>
  );
}
