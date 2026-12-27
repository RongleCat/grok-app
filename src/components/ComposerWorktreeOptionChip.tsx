/**
 * New-session worktree option chip (composer context bar).
 *
 * Off: the chat works in the workspace folder. On: the host provisions a
 * named worktree for the chat when it sends its first message. When the
 * draft was pointed at one of the workspace's existing worktrees, the chip
 * shows that binding and a click returns the draft to the workspace folder.
 */
import { IconWorktree } from "@/components/icons";
import { Tip } from "@/components/ui/tooltip";
import type { DraftWorktreeBinding } from "@/lib/newSessionWorktree";

type Props = {
  /** User choice: provision a worktree for this chat's first message. */
  enabled: boolean;
  /** Existing workspace worktree the draft is bound to, if any. */
  bound?: DraftWorktreeBinding | null;
  disabled?: boolean;
  labels: {
    option: string;
    /** 关闭态 / 开启态的说明文案（已本地化）。 */
    tip: string;
    /** 草稿已绑定某个 worktree 时的说明文案（已本地化）。 */
    boundTip: string;
  };
  onToggle: (next: boolean) => void;
  onClearBound: () => void;
};

export function ComposerWorktreeOptionChip({
  enabled,
  bound = null,
  disabled,
  labels,
  onToggle,
  onClearBound,
}: Props) {
  const isBound = !!bound;
  const active = isBound || enabled;
  const branchLabel = bound?.branch?.trim() || bound?.path || "";
  const tip = isBound ? labels.boundTip : labels.tip;
  return (
    <Tip label={tip}>
      <button
        type="button"
        className={
          "composer__context-item composer__context-item--worktree-option" +
          (active ? " is-active" : "")
        }
        aria-pressed={active}
        disabled={disabled}
        onClick={() => {
          if (isBound) onClearBound();
          else onToggle(!enabled);
        }}
      >
        <IconWorktree size={14} aria-hidden />
        <span className="composer__context-label">
          {isBound ? branchLabel : labels.option}
        </span>
      </button>
    </Tip>
  );
}
