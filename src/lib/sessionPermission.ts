import type { Dispatch, RefObject, SetStateAction } from "react";
import { sessionResolvePermission } from "./api";
import { dropGateClock, gateClockKey } from "./gateClock";
import type { PermissionPayload } from "./session";

interface PermissionState {
  pendingPermBySessionRef: RefObject<Map<string, PermissionPayload>>;
  permRaisedAtRef: RefObject<Map<string, number>>;
  setPerm: Dispatch<SetStateAction<PermissionPayload | null>>;
}

/**
 * A response or child-exit event can arrive after the next permission or a
 * chat switch. Match both the parked and rendered request independently.
 */
export function settleSessionPermission(
  state: PermissionState,
  { sessionId, rpcId }: Pick<PermissionPayload, "sessionId" | "rpcId">,
) {
  const parked = state.pendingPermBySessionRef.current;
  if (parked.get(sessionId)?.rpcId === rpcId) parked.delete(sessionId);
  dropGateClock(state.permRaisedAtRef.current, gateClockKey(sessionId, rpcId));
  state.setPerm((prev) =>
    prev?.sessionId === sessionId && prev.rpcId === rpcId ? null : prev,
  );
}

export async function resolveSessionPermission(
  state: PermissionState,
  request: PermissionPayload,
  decision: "allow_once" | "allow_session" | "deny",
  optionId: string,
) {
  await sessionResolvePermission({
    rpcId: request.rpcId,
    decision,
    optionId,
    scopeKey: request.scopeKey,
    sessionId: request.sessionId,
    // Host can coerce wire option IDs even after the pending slot changed (#542).
    options: request.options,
    toolName: request.toolName,
  });
  settleSessionPermission(state, request);
}
