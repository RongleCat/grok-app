/**
 * Memoized sidebar session row (project tree + orphan history).
 * Keeps row UI out of App so stream re-renders skip unchanged rows.
 */

import {
  memo,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type KeyboardEvent,
  type MouseEvent,
} from "react";
import { isSelectModifierEvent } from "@/lib/sessionSelect";
import { nextSessionTitle } from "@/lib/sidebarSessionRename";
import type { TaskSessionChip } from "@/lib/projectTasks";
import type { Locale } from "@/i18n";
import {
  IconArchive,
  IconBellOff,
  IconCheck,
  IconClock,
  IconMore,
  IconNotes,
  IconPin,
  IconPinOff,
  IconPlan,
  IconWorktree,
} from "@/components/icons";
import { Spinner } from "@/components/ui/spinner";
import { Tip } from "@/components/ui/tooltip";
import { SidebarSessionName } from "@/components/SidebarSessionName";
import { SidebarSessionRelativeTime } from "@/components/SidebarSessionRelativeTime";
import { SessionOrderBadge } from "@/components/SessionHotkeyBadges";
import {
  getSessionHotkeyState,
  subscribeSessionHotkeyState,
} from "@/lib/sessionHotkeyStore";

export type SidebarSessionRowSession = {
  id: string;
  title: string;
  pinned?: boolean;
  archived?: boolean;
  scheduled?: boolean;
  updatedAt?: string;
};

export type SidebarSessionWorktreeBadgeProp = {
  /** Pre-translated tooltip body. */
  title: string;
  /** Pre-translated aria-label. */
  ariaLabel: string;
};

/** Plain strings already translated by the parent (row does not call tr()). */
export type SidebarSessionRowLabels = {
  unreadAria: string;
  /** Plan review / re-park pending — decorative only. */
  planPendingAria: string;
  pinned: string;
  muted: string;
  noteAria: string;
  automationsTag: string;
  working: string;
  pin: string;
  unpin: string;
  archive: string;
  unarchive: string;
  menu: string;
  untitled: string;
  renameLabel: string;
  renamePlaceholder: string;
};

export type SidebarSessionRowProps = {
  session: SidebarSessionRowSession;
  variant: "project" | "orphan";
  active: boolean;
  working: boolean;
  unread: boolean;
  /**
   * Plan awaiting user approve / re-park. Pure badge — does not change row
   * click, busy spinner, or select-mode behavior.
   */
  planPending?: boolean;
  checked: boolean;
  selectMode: boolean;
  muted: boolean;
  /** Non-null when session has a note; used as title (+ falls back to noteAria). */
  noteTitle: string | null;
  worktreeBadge: SidebarSessionWorktreeBadgeProp | null;
  /** The task this session executes (`T-n`, full title on hover). */
  taskChip?: TaskSessionChip | null;
  /** False in the global pinned group — the section already marks these chats. */
  showPinBadge?: boolean;
  labels: SidebarSessionRowLabels;
  locale: Locale;
  showRelativeTime: boolean;
  /** Prefer stable useCallbacks from App (session-parameterized). */
  onOpen: (session: SidebarSessionRowSession) => void;
  onContextMenu: (e: MouseEvent, session: SidebarSessionRowSession) => void;
  /**
   * Select-mode click / Space / Enter.
   * `shiftKey` enables contiguous range select from the last anchor.
   */
  onToggleSelect: (
    sessionId: string,
    opts?: { shiftKey?: boolean },
  ) => void;
  onPin: (session: SidebarSessionRowSession) => void;
  onArchive: (session: SidebarSessionRowSession) => void;
  onMenu: (e: MouseEvent, session: SidebarSessionRowSession) => void;
  /** Persist a committed in-row title (already trimmed, non-empty, changed). */
  onRename: (session: SidebarSessionRowSession, title: string) => void;
};

function SidebarSessionRowInner({
  session,
  variant,
  active,
  working,
  unread,
  planPending = false,
  checked,
  selectMode,
  muted,
  noteTitle,
  worktreeBadge,
  taskChip = null,
  showPinBadge = true,
  labels,
  locale,
  showRelativeTime,
  onOpen,
  onContextMenu,
  onToggleSelect,
  onPin,
  onArchive,
  onMenu,
  onRename,
}: SidebarSessionRowProps) {
  const displayTitle = session.title || labels.untitled;
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("");
  const editingRef = useRef(false);
  const inputRef = useRef<HTMLInputElement>(null);
  /** Cmd/Ctrl mousedown already toggled — ignore the following click. */
  const modSelectLockRef = useRef(false);

  const hotkeyState = useSyncExternalStore(
    subscribeSessionHotkeyState,
    getSessionHotkeyState,
    getSessionHotkeyState,
  );
  const hotkeySlotIndex = hotkeyState.active
    ? hotkeyState.slots.indexOf(session.id)
    : -1;
  const hotkeySlot =
    hotkeySlotIndex >= 0 && hotkeySlotIndex < 9 && !session.archived
      ? hotkeySlotIndex + 1
      : null;
  const showHotkeyBadge = hotkeySlot !== null && !editing && !selectMode;

  const className =
    (variant === "orphan" ? "tree-l3 tree-l3--orphan" : "tree-l3") +
    (active ? " tree-l3--active" : "") +
    (variant === "project" && session.archived ? " tree-l3--archived" : "") +
    (working ? " tree-l3--working" : "") +
    (unread ? " tree-l3--unread" : "") +
    (planPending ? " tree-l3--plan-pending" : "") +
    (selectMode ? " tree-l3--select-mode" : "") +
    (checked ? " tree-l3--checked" : "") +
    (editing ? " tree-l3--renaming" : "");

  const closeRename = (commit: boolean) => {
    if (!editingRef.current) return;
    editingRef.current = false;
    setEditing(false);
    if (!commit) return;
    const next = nextSessionTitle(draft, displayTitle);
    if (!next) return;
    onRename(session, next);
  };

  const beginRename = () => {
    if (selectMode || editingRef.current) return;
    editingRef.current = true;
    setDraft(displayTitle);
    setEditing(true);
  };

  useLayoutEffect(() => {
    if (!selectMode || !editingRef.current) return;
    editingRef.current = false;
    setEditing(false);
  }, [selectMode]);

  useLayoutEffect(() => {
    if (!editing) return;
    const el = inputRef.current;
    if (!el) return;
    el.focus();
    el.select();
  }, [editing]);

  /**
   * Double-click starts in-row rename. The first click of the pair still
   * opens the chat — delaying onOpen would make single-click feel laggy.
   * `detail > 1` skips the extra click so open is not invoked twice.
   */
  const handleMouseDown = (e: MouseEvent) => {
    if (editingRef.current) return;
    if (e.button !== 0) return;
    if (!isSelectModifierEvent(e)) return;
    e.preventDefault();
    e.stopPropagation();
    modSelectLockRef.current = true;
    onToggleSelect(session.id, { shiftKey: e.shiftKey });
  };

  const handleClick = (e: MouseEvent) => {
    if (editingRef.current) return;
    if (e.detail > 1) return;
    if (modSelectLockRef.current) {
      modSelectLockRef.current = false;
      e.preventDefault();
      e.stopPropagation();
      return;
    }
    if (selectMode || isSelectModifierEvent(e)) {
      e.preventDefault();
      onToggleSelect(session.id, { shiftKey: e.shiftKey });
      return;
    }
    onOpen(session);
  };

  const handleDoubleClick = (e: MouseEvent) => {
    if (selectMode) return;
    e.preventDefault();
    e.stopPropagation();
    beginRename();
  };

  const handleKeyDown = (e: KeyboardEvent) => {
    if (editingRef.current) return;
    if (e.key === "F2" && !selectMode) {
      e.preventDefault();
      beginRename();
      return;
    }
    if (e.key === "Enter" || e.key === " ") {
      if (selectMode) {
        e.preventDefault();
        onToggleSelect(session.id, { shiftKey: e.shiftKey });
        return;
      }
      if (e.key === "Enter") onOpen(session);
    }
  };

  const pinLabel = session.pinned ? labels.unpin : labels.pin;
  // Project rows toggle archive tip; orphans always show "archive" (legacy).
  const archiveLabel =
    variant === "project" && session.archived
      ? labels.unarchive
      : labels.archive;
  const menuButton = (
    <button
      type="button"
      className="tree-icon-btn"
      onClick={(e) => onMenu(e, session)}
      onDoubleClick={(e) => e.stopPropagation()}
    >
      <IconMore size={13} />
    </button>
  );

  return (
    <div
      className={className}
      data-session-id={session.id}
      data-archived={session.archived ? "true" : undefined}
      role="button"
      tabIndex={0}
      aria-checked={selectMode ? checked : undefined}
      onMouseDown={handleMouseDown}
      onClick={handleClick}
      onDoubleClick={handleDoubleClick}
      onContextMenu={(e) => onContextMenu(e, session)}
      onKeyDown={handleKeyDown}
      draggable={false}
      onDragStart={(e) => {
        e.preventDefault();
        e.stopPropagation();
      }}
    >
      {selectMode ? (
        <span
          className={"tree-l3__check" + (checked ? " is-on" : "")}
          aria-hidden
        >
          {checked ? <IconCheck size={11} stroke={2.4} /> : null}
        </span>
      ) : null}
      <span className="tree-l3__title">
        {unread ? (
          <span
            className="tree-l3__unread"
            title={labels.unreadAria}
            aria-label={labels.unreadAria}
          />
        ) : null}
        {planPending ? (
          <span
            className="tree-l3__plan-pending"
            title={labels.planPendingAria}
            aria-label={labels.planPendingAria}
            data-testid="sidebar-session-plan-pending"
          >
            <IconPlan size={12} aria-hidden />
          </span>
        ) : null}
        {working ? (
          <span
            className="tree-l3__kind"
            title={labels.working}
            aria-label={labels.working}
          >
            <Spinner variant="ring" size={12} className="tree-l3__spinner" />
          </span>
        ) : null}
        {showPinBadge && session.pinned ? (
          <span
            className="tree-l3__kind"
            title={labels.pinned}
            aria-label={labels.pinned}
          >
            <IconPin size={12} className="tree-l3__pin" />
          </span>
        ) : null}
        {muted ? (
          <span
            className="tree-l3__kind tree-l3__muted"
            title={labels.muted}
            aria-label={labels.muted}
          >
            <IconBellOff size={12} />
          </span>
        ) : null}
        {noteTitle ? (
          <span
            className="tree-l3__kind"
            title={noteTitle}
            aria-label={labels.noteAria}
          >
            <IconNotes size={12} />
          </span>
        ) : null}
        {session.scheduled ? (
          <span
            className="tree-l3__kind"
            title={labels.automationsTag}
            aria-label={labels.automationsTag}
          >
            <IconClock size={13} />
          </span>
        ) : null}
        {worktreeBadge ? (
          <span
            className="tree-l3__wt"
            title={worktreeBadge.title}
            aria-label={worktreeBadge.ariaLabel}
          >
            <IconWorktree size={13} aria-hidden="true" />
          </span>
        ) : null}
        {taskChip ? (
          <span
            className="tree-l3__wt tree-l3__wt--task"
            title={taskChip.title}
            aria-label={taskChip.ariaLabel}
            data-testid="sidebar-session-task-chip"
          >
            {taskChip.label}
          </span>
        ) : null}
        {editing ? (
          <input
            ref={inputRef}
            className="tree-l3__rename"
            value={draft}
            aria-label={labels.renameLabel}
            placeholder={labels.renamePlaceholder}
            spellCheck={false}
            autoComplete="off"
            data-no-session-move=""
            data-testid="sidebar-session-rename"
            onChange={(e) => setDraft(e.target.value)}
            onClick={(e) => e.stopPropagation()}
            onDoubleClick={(e) => e.stopPropagation()}
            onMouseDown={(e) => e.stopPropagation()}
            onKeyDown={(e) => {
              e.stopPropagation();
              if (e.nativeEvent.isComposing || e.key === "Process") return;
              if (e.key === "Enter") {
                e.preventDefault();
                closeRename(true);
              } else if (e.key === "Escape") {
                e.preventDefault();
                closeRename(false);
              }
            }}
            onBlur={() => closeRename(true)}
          />
        ) : (
          <SidebarSessionName title={displayTitle} />
        )}
      </span>
      {showHotkeyBadge ? (
        <SessionOrderBadge
          slot={hotkeySlot}
          modifier={hotkeyState.modifier}
          locale={locale}
        />
      ) : (
        <SidebarSessionRelativeTime
          updatedAt={session.updatedAt}
          locale={locale}
          enabled={showRelativeTime}
        />
      )}
      {selectMode || showHotkeyBadge ? null : (
        <span className="tree-l3__actions tree-l3__actions--triple">
          <Tip label={pinLabel}>
            <button
              type="button"
              className="tree-icon-btn"
              onClick={(e) => {
                e.stopPropagation();
                onPin(session);
              }}
              onDoubleClick={(e) => e.stopPropagation()}
            >
              {session.pinned ? (
                <IconPinOff size={13} />
              ) : (
                <IconPin size={13} />
              )}
            </button>
          </Tip>
          <Tip label={archiveLabel}>
            <button
              type="button"
              className="tree-icon-btn"
              onClick={(e) => {
                e.stopPropagation();
                onArchive(session);
              }}
              onDoubleClick={(e) => e.stopPropagation()}
            >
              <IconArchive size={13} />
            </button>
          </Tip>
          {variant === "project" ? (
            <Tip label={labels.menu}>{menuButton}</Tip>
          ) : (
            menuButton
          )}
        </span>
      )}
    </div>
  );
}

function worktreeBadgeEqual(
  a: SidebarSessionWorktreeBadgeProp | null,
  b: SidebarSessionWorktreeBadgeProp | null,
): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.title === b.title && a.ariaLabel === b.ariaLabel;
}

function sidebarSessionRowPropsEqual(
  prev: SidebarSessionRowProps,
  next: SidebarSessionRowProps,
): boolean {
  return (
    prev.session.id === next.session.id &&
    prev.session.title === next.session.title &&
    prev.session.pinned === next.session.pinned &&
    prev.session.archived === next.session.archived &&
    prev.session.scheduled === next.session.scheduled &&
    prev.session.updatedAt === next.session.updatedAt &&
    prev.variant === next.variant &&
    prev.active === next.active &&
    prev.working === next.working &&
    prev.unread === next.unread &&
    prev.planPending === next.planPending &&
    prev.checked === next.checked &&
    prev.selectMode === next.selectMode &&
    prev.muted === next.muted &&
    prev.noteTitle === next.noteTitle &&
    (prev.showPinBadge !== false) === (next.showPinBadge !== false) &&
    prev.locale === next.locale &&
    prev.showRelativeTime === next.showRelativeTime &&
    prev.labels === next.labels &&
    prev.onOpen === next.onOpen &&
    prev.onContextMenu === next.onContextMenu &&
    prev.onToggleSelect === next.onToggleSelect &&
    prev.onPin === next.onPin &&
    prev.onArchive === next.onArchive &&
    prev.onMenu === next.onMenu &&
    prev.onRename === next.onRename &&
    worktreeBadgeEqual(prev.worktreeBadge, next.worktreeBadge) &&
    taskChipEqual(prev.taskChip ?? null, next.taskChip ?? null)
  );
}

function taskChipEqual(a: TaskSessionChip | null, b: TaskSessionChip | null): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.label === b.label && a.title === b.title && a.ariaLabel === b.ariaLabel;
}

export const SidebarSessionRow = memo(
  SidebarSessionRowInner,
  sidebarSessionRowPropsEqual,
);
