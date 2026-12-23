import type { RefObject } from "react";
import { isComposerImeKeydown } from "@/lib/composerSendKey";
import {
  isComposerModelEntryActive,
  type ComposerModelGroup,
  type ComposerModelPick,
} from "@/lib/composerModelGroups";
import { IconCheck } from "@/components/icons";

type Selection = Parameters<typeof isComposerModelEntryActive>[1];

function duplicateTitles(items: { title: string }[]) {
  const seen = new Set<string>();
  const duplicates = new Set<string>();
  for (const item of items) {
    const name = item.title.trim().toLowerCase();
    if (seen.has(name)) duplicates.add(name);
    seen.add(name);
  }
  return duplicates;
}

export function ComposerModelChoices({
  groups, selection, searchRef, query, onQuery, onPick, labels,
}: {
  groups: ComposerModelGroup[];
  selection: Selection;
  searchRef: RefObject<HTMLInputElement | null>;
  query: string;
  onQuery: (query: string) => void;
  onPick: (pick: ComposerModelPick) => void;
  labels: { modelSearchPlaceholder: string; modelSearchEmpty: string };
}) {
  const term = query.trim().toLowerCase();
  const duplicates = duplicateTitles(groups.flatMap((group) => group.entries));
  const duplicateSources = duplicateTitles(groups);
  const showSources = !!term || groups.length > 1 || duplicates.size > 0;

  return (
    <div
      className="cmm__flyout-stack"
      onKeyDown={(e) => {
        if (isComposerImeKeydown(e.nativeEvent) || e.ctrlKey || e.altKey || e.metaKey) return;
        if (e.key === "Enter" && e.target === searchRef.current) {
          e.preventDefault();
          e.stopPropagation();
          const first = groups[0]?.entries[0];
          if (first) onPick(first.pick);
          return;
        }
        if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
        e.preventDefault();
        e.stopPropagation();
        const rows = Array.from(e.currentTarget.querySelectorAll<HTMLButtonElement>("button"));
        const index = rows.indexOf(e.target as HTMLButtonElement);
        const next = e.key === "ArrowDown" ? index + 1 : index < 0 ? rows.length - 1 : index - 1;
        (rows[next] ?? searchRef.current)?.focus();
      }}
    >
      <div className="cmm__search">
        <input
          ref={searchRef}
          type="search"
          className="cmm__search-input"
          value={query}
          onChange={(e) => onQuery(e.target.value)}
          placeholder={labels.modelSearchPlaceholder}
          aria-label={labels.modelSearchPlaceholder}
          autoComplete="off"
          spellCheck={false}
        />
      </div>
      <div className="cmm__flyout-list">
        {groups.length === 0 ? (
          <div className="cmm__opt cmm__opt--muted" role="status">
            <span className="cmm__opt-title">{labels.modelSearchEmpty}</span>
          </div>
        ) : groups.map((group) => {
          const pick = group.entries[0]?.pick;
          const sourceId = pick?.kind === "custom" ? pick.providerId : "";
          // Filtering can leave just one of two identically named providers.
          const showSourceId = sourceId && sourceId !== group.title &&
            (term || duplicateSources.has(group.title.trim().toLowerCase()));
          const source = showSourceId ? `${group.title} · ${sourceId}` : group.title;
          return (
            <div key={group.key} role="group" aria-label={source}>
              {showSources && <div className="cmm__section">{source}</div>}
              {group.entries.map((entry) => {
                const active = isComposerModelEntryActive(entry, selection);
                const duplicate = duplicates.has(entry.title.trim().toLowerCase());
                const id = entry.pick.modelId;
                const showId = (!!term || duplicate) && entry.title !== id;
                const label = [entry.title, showId && id, duplicate && source]
                  .filter(Boolean).join(" · ");
                return (
                  <button
                    key={entry.key}
                    type="button"
                    className={"cmm__opt" + (active ? " is-active" : "")}
                    aria-pressed={active}
                    aria-label={label}
                    title={entry.title === id ? entry.title : `${entry.title} · ${id}`}
                    onClick={() => onPick(entry.pick)}
                  >
                    <span className="cmm__opt-main">
                      <span className={"cmm__opt-title" + (term && entry.title === id ? " is-model-id" : "")}>
                        {entry.title}
                      </span>
                      {showId && <span className="cmm__model-id">{id}</span>}
                    </span>
                    {active ? (
                      <span className="cmm__opt-check" aria-hidden><IconCheck size={16} /></span>
                    ) : null}
                  </button>
                );
              })}
            </div>
          );
        })}
      </div>
    </div>
  );
}
