/** Only the App journal and live tool events carry this turn suffix.
 * ACP task handoffs and permission prompts still carry the provider's id. */
const turnSuffix = /::turn:([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/i;

export function toolTurnId(id: string): string | undefined {
  return turnSuffix.exec(id)?.[1];
}

export function providerToolId(id: string): string {
  return id.replace(turnSuffix, "");
}
