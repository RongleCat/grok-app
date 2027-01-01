/** Only the App journal and live tool events carry this turn suffix.
 * ACP task handoffs and permission prompts still carry the provider's id. */
const uuid = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";
const turnSuffix = new RegExp(`::turn:(${uuid})$`, "i");
const hostPrompt = new RegExp(`^${uuid}$`, "i");

export function isHostPromptId(id: string): boolean {
  return hostPrompt.test(id);
}

/** Match the host journal's unsuccessful outcomes, including cancellation. */
export function isNegativeToolStatus(status?: string | null): boolean {
  return /^(failed|error|denied|rejected|cancelled|canceled)$/i.test(status?.trim() ?? "");
}

export function isTerminalToolStatus(status?: string | null): boolean {
  return isNegativeToolStatus(status) || /^completed?$/i.test(status?.trim() ?? "");
}

export function correctsToolSuccess(previous: string | undefined, status: string): boolean {
  return isNegativeToolStatus(status) && /^completed?$/i.test(previous?.trim() ?? "");
}

export function toolTurnId(id: string): string | undefined {
  return turnSuffix.exec(id)?.[1];
}

export function providerToolId(id: string): string {
  return id.replace(turnSuffix, "");
}
