import { describe, expect, it } from "vitest";
import { buildErrorDeck, resolveErrorDeckCode } from "../errorDeck";
import { formatTurnErrorBody, turnErrorContinuesOnRetry } from "./errors";

describe("provider refusal (#1418)", () => {
  const detail = "HTTP 403: permission-denied: I'm sorry, I can't help with that request";
  it.each(["REQUEST_DECLINED", "AGENT_CRASHED", "NETWORK_PROVIDER"])(
    "keeps a %s journal entry out of crash recovery",
    (code) => {
      const content = `**${code}**\n\n${detail}`;
      expect(formatTurnErrorBody({ content }, "zh")).toContain("模型拒绝");
      expect(turnErrorContinuesOnRetry(content)).toBe(false);
      const deck = buildErrorDeck(resolveErrorDeckCode(code, detail), "en");
      expect(deck.primary.id).toBe("dismiss");
      expect(deck.secondary).toBeNull();
    },
  );
  it("preserves actual credential, filesystem and process errors", () => {
    expect(resolveErrorDeckCode(null, "HTTP 403 invalid api key")).toBe("AUTH_API_KEY");
    expect(resolveErrorDeckCode(null, "EACCES permission denied")).toBe("PERMISSION_DENIED");
    expect(resolveErrorDeckCode("AGENT_CRASHED", "EOF")).toBe("AGENT_CRASHED");
  });
});
