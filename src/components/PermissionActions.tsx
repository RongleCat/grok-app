import { useState } from "react";
import type { createT } from "@/i18n";
import { gateClockKey } from "@/lib/gateClock";
import { mapPermissionButtons, type MappedPermButton } from "@/lib/permissionOptions";
import type { PermissionPayload } from "@/lib/session";

type PermissionActionsProps = {
  perm: PermissionPayload;
  tr: ReturnType<typeof createT>;
  resolvePermission: (
    request: PermissionPayload,
    decision: MappedPermButton["decision"],
    optionId: string,
  ) => Promise<void>;
};

export function PermissionActions(props: PermissionActionsProps) {
  // An earlier submission can settle after the next request is on screen.
  // Remount its local state at the same boundary as the request's countdown.
  const { sessionId, rpcId } = props.perm;
  return <RequestActions key={gateClockKey(sessionId, rpcId)} {...props} />;
}

function RequestActions({ perm, tr, resolvePermission }: PermissionActionsProps) {
  const [permBusy, setPermBusy] = useState(false);
  const [permError, setPermError] = useState<string | null>(null);
  const buttons = mapPermissionButtons(
    perm.options,
    {
      allowOnce: tr("perm.allowOnce"),
      allowSession: tr("perm.allowSession"),
      deny: tr("perm.deny"),
    },
    perm.toolName,
  );
  const submit = async (btn: MappedPermButton) => {
    if (permBusy) return;
    setPermBusy(true);
    setPermError(null);
    try {
      await resolvePermission(perm, btn.decision, btn.optionId);
    } catch (error) {
      setPermError(String(error));
    } finally {
      setPermBusy(false);
    }
  };
  return (
    <>
      {permError ? (
        <p className="perm-bar__error" role="alert">
          {permError}
        </p>
      ) : null}
      <div className="perm-bar__actions" role="group">
        {buttons.map((btn) => (
          <button
            key={btn.decision + btn.optionId}
            type="button"
            className={
              "perm-bar__btn" +
              (btn.decision === "allow_once"
                ? " perm-bar__btn--allow"
                : btn.decision === "deny"
                  ? " perm-bar__btn--deny"
                  : " perm-bar__btn--session")
            }
            disabled={permBusy}
            title={
              btn.decision === "allow_once"
                ? tr("perm.hintOnce")
                : btn.decision === "allow_session"
                  ? tr("perm.hintSession")
                  : tr("perm.hintDeny")
            }
            onClick={() => void submit(btn)}
          >
            {btn.label}
          </button>
        ))}
      </div>
    </>
  );
}
