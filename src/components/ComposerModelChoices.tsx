import type { RefObject } from "react";
import {
  isComposerModelEntryActive,
  type ComposerModelGroup,
  type ComposerModelPick,
} from "@/lib/composerModelGroups";
import { IconCheck } from "@/components/icons";

type Selection = Parameters<typeof isComposerModelEntryActive>[1];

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
  return (
    <div
      className="cmm__flyout-stack"
      onKeyDown={(e) => {
        if (e.nativeEvent.isComposing || e.ctrlKey || e.altKey || e.metaKey) return;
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
        ) : groups.map((group) => (
          <div key={group.key}>
            {groups.length > 1 ? <div className="cmm__section">{group.title}</div> : null}
            {group.entries.map((entry) => {
              const active = isComposerModelEntryActive(entry, selection);
              return (
                <button
                  key={entry.key}
                  type="button"
                  className={"cmm__opt" + (active ? " is-active" : "")}
                  aria-pressed={active}
                  title={entry.subtitle ? `${entry.title} · ${entry.subtitle}` : entry.title}
                  onClick={() => onPick(entry.pick)}
                >
                  <span className="cmm__opt-main">
                    <span className="cmm__opt-title">{entry.title}</span>
                  </span>
                  {active ? (
                    <span className="cmm__opt-check" aria-hidden><IconCheck size={16} /></span>
                  ) : null}
                </button>
              );
            })}
          </div>
        ))}
      </div>
    </div>
  );
}
