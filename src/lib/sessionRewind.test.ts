import { beforeEach, describe, expect, it, vi } from "vitest";
import { refreshRewoundTranscript, resendAfterRewind, rewindFailureMessage } from "./sessionRewind";
import { sessionTranscriptStore as transcripts } from "./sessionTranscriptStore";

const user = (id: string) => ({
  id,
  role: "user" as const,
  content: id,
  createdAt: "2026-01-01T00:00:00Z",
});

describe("rewind transcript ownership", () => {
  beforeEach(() => {
    transcripts.resetForTests();
    transcripts.setViewingSessionId("a");
    transcripts.setMessages([user("keep"), user("remove")]);
  });

  it("keeps the committed cut when the follow-up read fails", async () => {
    const invalidate = vi.fn();
    const warning = vi.spyOn(console, "warn").mockImplementation(() => {});
    const read = vi.fn().mockRejectedValue(new Error("IPC lost"));
    try {
      const projected = vi.fn();
      await refreshRewoundTranscript("a", null, invalidate, read, projected);
      expect(projected).toHaveBeenCalledWith("a", [user("keep")]);
      expect(projected).toHaveBeenCalledOnce();
      expect(read).toHaveBeenCalledWith("a", { reconcile: false });
      expect(invalidate).toHaveBeenCalledOnce();
      expect(transcripts.getMessages()).toEqual([user("keep")]);
    } finally {
      warning.mockRestore();
    }
  });

  it("does not overwrite a different chat while disk is loading", async () => {
    await refreshRewoundTranscript("a", 0, vi.fn(), async () => {
      transcripts.setViewingSessionId("b");
      transcripts.setMessages([user("b")]);
      return [user("a-reloaded")];
    });
    expect(transcripts.getMessages()).toEqual([user("b")]);
    expect(transcripts.getCached("a")?.map((m) => m.id)).toEqual(["a-reloaded"]);
  });

  it("does not overwrite a newer send on the same chat", async () => {
    const projected = vi.fn();
    await refreshRewoundTranscript("a", null, vi.fn(), async () => {
      transcripts.patchSession("a", (prev) => [...prev, user("new")]);
      return [user("keep")];
    }, projected);
    expect(projected).toHaveBeenCalledOnce();
    expect(transcripts.getMessages()).toEqual([user("keep"), user("new")]);
  });

  it("leaves a newly opened chat's timers alone on background rewind", async () => {
    transcripts.cacheSession("b", [user("old")]);
    const invalidate = vi.fn();
    const read = vi.fn();
    await refreshRewoundTranscript("b", null, invalidate, read);
    expect(invalidate).not.toHaveBeenCalled();
    expect(read).not.toHaveBeenCalled();
    expect(transcripts.getCached("b")).toEqual([]);
    expect(transcripts.getMessages()).toEqual([user("keep"), user("remove")]);
  });
});

describe("first-turn edit / regenerate after rewind (#1407)", () => {
  const lost = "CONNECT_FAILED: chat a has no live agent process — reconnect and retry";
  const ready = { sessionId: "a", state: "ready" as const, lastError: null };

  it("cold-connects the original id once after host refusal", async () => {
    const send = vi.fn().mockRejectedValueOnce(lost).mockResolvedValueOnce({});
    const connect = vi.fn().mockResolvedValue(ready);
    await resendAfterRewind("a", send, connect);
    expect(connect).toHaveBeenCalledExactlyOnceWith({ sessionId: "a" });
    expect(send).toHaveBeenCalledTimes(2);
  });

  it("never dispatches into a different chat or failed connection", async () => {
    for (const snap of [{ ...ready, sessionId: "b" }, { ...ready, state: "disconnected" }]) {
      const send = vi.fn().mockRejectedValue(lost);
      await expect(resendAfterRewind("a", send, vi.fn().mockResolvedValue(snap))).rejects.toBe(lost);
      expect(send).toHaveBeenCalledOnce();
    }
  });

  it("does not retry an error after dispatch or loop on rejection", async () => {
    const connect = vi.fn().mockResolvedValue(ready);
    const crash = vi.fn().mockRejectedValue("AGENT_CRASHED");
    await expect(resendAfterRewind("a", crash, connect)).rejects.toBe("AGENT_CRASHED");
    expect(connect).not.toHaveBeenCalled();
    const send = vi.fn().mockRejectedValue(lost);
    await expect(resendAfterRewind("a", send, connect)).rejects.toBe(lost);
    expect(connect).toHaveBeenCalledOnce();
    expect(send).toHaveBeenCalledTimes(2);
  });
});

it("distinguishes a concurrent journal change from an unconfirmed file restore", () => {
  const tr = (key: string) => key;
  const reason = "journal changed during rewind";
  expect(rewindFailureMessage(tr, reason)).toBe("session.rewindChanged");
  expect(rewindFailureMessage(tr, new Error(reason))).toBe("session.rewindChanged");
  expect(rewindFailureMessage(tr, reason + " (other)")).toContain("session.rewindFailed");
});

it("explains a missing file restore without claiming a successful conversation cut", () => {
  const tr = (key: string) => key;
  expect(rewindFailureMessage(tr, new Error("agent did not restore files"))).toBe(
    "session.rewindFilesNotConfirmed",
  );
  expect(rewindFailureMessage(tr, "agent declined rewind")).toBe("session.rewindFailed");
  expect(rewindFailureMessage(tr, "unknown detail")).toContain("unknown detail");
});
