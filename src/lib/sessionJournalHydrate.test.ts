import { beforeEach, describe, expect, it } from "vitest";
import type { StoredJournalMessage } from "./mapStoredMessages";
import type { ChatMessage } from "./session";
import {
  MAX_IDLE_JOURNAL_CHARS,
  MAX_IDLE_JOURNALS,
  sessionTranscriptStore,
} from "./sessionTranscriptStore";
import { sessionLiveMapStore } from "./sessionLiveMapStore";
import { emptyLiveSnapshot } from "./sessionLiveStore";
import {
  hydrateSessionJournal,
  journalHasScheduledUser,
  projectJournalToChat,
  projectTrimmedJournalToChat,
  refineJournalAttachments,
  stripAutomationFences,
  type JournalIo,
} from "./sessionJournalHydrate";

function user(id: string, content: string): ChatMessage {
  return { id, role: "user", content, createdAt: "2026-01-01T00:00:00Z" };
}

function assistant(
  id: string,
  content: string,
  extra?: Partial<ChatMessage>,
): ChatMessage {
  return {
    id,
    role: "assistant",
    content,
    createdAt: "2026-01-01T00:00:01Z",
    ...extra,
  };
}

function stored(
  partial: Partial<StoredJournalMessage> & { id: string; content: string },
): StoredJournalMessage {
  return {
    role: partial.role ?? "assistant",
    createdAt: partial.createdAt ?? "2026-01-01T00:00:00Z",
    ...partial,
  };
}

function ioWith(
  storedRows: StoredJournalMessage[],
  extra?: Partial<JournalIo>,
): JournalIo {
  return {
    isTauri: () => true,
    sessionMessages: async () => storedRows,
    sessionResolveRelativeMedia: async () => [],
    pathsClassify: async () => [],
    ...extra,
  };
}

describe("stripAutomationFences / journalHasScheduledUser", () => {
  it("strips grok-automation fences from assistant bodies", () => {
    const fenced = [
      "ok",
      "",
      "```grok-automation",
      JSON.stringify({
        title: "t",
        prompt: "p",
        frequency: "daily",
        time: "09:00",
        weekdays: [],
        enabled: true,
      }),
      "```",
    ].join("\n");
    const out = stripAutomationFences([assistant("a", fenced)]);
    expect(out[0]?.content).toContain("ok");
    expect(out[0]?.content).not.toContain("grok-automation");
  });

  it("detects scheduled user header", () => {
    expect(
      journalHasScheduledUser([
        user("u", "[Scheduled: ping]\n\ndo the thing"),
      ]),
    ).toBe(true);
    expect(journalHasScheduledUser([user("u", "hello")])).toBe(false);
  });
});

describe("refineJournalAttachments", () => {
  it("drops local attachments classify says are missing", () => {
    const rows = [
      assistant("a", "hi", {
        attachments: [
          { path: "/Users/me/gone.png", name: "gone.png", isDir: false },
        ],
      }),
    ];
    const out = refineJournalAttachments(rows, {
      resolved: [],
      classifyByPath: new Map([
        [
          "/Users/me/gone.png",
          {
            path: "/Users/me/gone.png",
            name: "gone.png",
            isDir: false,
            exists: false,
          },
        ],
      ]),
      classifyFailed: false,
    });
    expect(out[0]?.attachments).toBeUndefined();
  });

  it("keeps http(s) attachments even without classify", () => {
    const rows = [
      assistant("a", "hi", {
        attachments: [
          {
            path: "https://example.com/a.png",
            name: "a.png",
            isDir: false,
          },
        ],
      }),
    ];
    const out = refineJournalAttachments(rows, {
      resolved: [],
      classifyByPath: new Map(),
      classifyFailed: false,
    });
    expect(out[0]?.attachments?.[0]?.path).toBe("https://example.com/a.png");
  });

  it("on classify failure keeps only displayable paths", () => {
    const rows = [
      assistant("a", "hi", {
        attachments: [
          { path: "/img_001.png", name: "img_001.png", isDir: false },
          {
            path: "/Users/me/real.png",
            name: "real.png",
            isDir: false,
          },
        ],
      }),
    ];
    const out = refineJournalAttachments(rows, {
      resolved: [],
      classifyByPath: null,
      classifyFailed: true,
    });
    expect(out[0]?.attachments?.map((a) => a.path)).toEqual([
      "/Users/me/real.png",
    ]);
  });
});

describe("hydrateSessionJournal", () => {
  beforeEach(() => {
    sessionTranscriptStore.resetForTests();
    sessionLiveMapStore.resetForTests();
  });

  it("bounds reopened live turns once disk supplies the whole transcript", async () => {
    const store = sessionTranscriptStore;
    async function open(id: string) {
      store.setViewingSessionId(id);
      return hydrateSessionJournal({
        sessionId: id,
        sessionScheduled: false,
        stillThisOpen: () => true,
        liveState: "idle",
        io: ioWith([stored({ id: "prompt", role: "user", content: id }),
          stored({ id: "reply", content: "complete" })]),
      });
    }
    const live = (id: string) => [user("u-123", id), assistant("reply", "complete")];
    store.cacheSession("edited", [...live("edited"), user("local", "not persisted")]);
    await open("edited");
    for (let i = 0; i < 96; i++) {
      const id = "live" + i;
      store.cacheSession(id, live(id));
      await open(id);
    }
    expect(store.getBySessionMap().size).toBe(MAX_IDLE_JOURNALS + 2);
    expect(store.getCached("edited")?.at(-1)?.content).toBe("not persisted");
    expect(store.isJournalHydrated("live0")).toBe(false);
    expect((await open("live0")).painted.map((m) => m.content)).toEqual(["live0", "complete"]);
  });

  it("a no-paint reconcile with matching ids cannot certify a same-length local edit", async () => {
    const store = sessionTranscriptStore;
    store.setViewingSessionId("edited");
    const local = [user("u", "question"), assistant("a", "edit"), user("u2", "more")];
    store.setMessages(local);
    const result = await hydrateSessionJournal({
      sessionId: "edited",
      sessionScheduled: false,
      stillThisOpen: () => true,
      liveState: "idle",
      reconcile: true,
      io: ioWith([local[0]!, assistant("a", "disk"), local[2]!]),
    });
    expect(result.unchanged).toBe(true);
    for (let i = 0; i <= MAX_IDLE_JOURNALS; i++) {
      store.setViewingSessionId("other" + i);
      const rows = [assistant("a", "history")];
      store.setMessages(rows);
      store.rememberDiskSnapshot("other" + i, undefined, rows);
    }
    expect(store.getCached("edited")).toBe(local);
  });

  it.each([true, false])("a late cold read cannot restore a deleted chat (viewing=%s)", async (viewing) => {
    const store = sessionTranscriptStore;
    store.setViewingSessionId("gone");
    store.beginJournalLoad("gone");
    const read = hydrateSessionJournal({
      sessionId: "gone",
      sessionScheduled: false,
      stillThisOpen: () => viewing,
      liveState: "idle",
      io: ioWith([stored({ id: "a", content: "deleted" })]),
    });
    store.deleteSession("gone");
    store.setViewingSessionId("other");
    const current = [user("other", "another chat")];
    store.setMessages(current);
    expect((await read).status).toBe("aborted");
    expect(store.getCached("gone")).toBeUndefined();
    expect(store.isJournalHydrated("gone")).toBe(false);
    expect(store.getMessages()).toBe(current);
  });

  it("bounds cold disk history and reloads evicted journals without losing newer edits", async () => {
    const store = sessionTranscriptStore;
    async function open(id: string) {
      store.setViewingSessionId(id);
      store.beginJournalLoad(id);
      await hydrateSessionJournal({
        sessionId: id,
        sessionScheduled: false,
        stillThisOpen: () => true,
        liveState: "idle",
        io: ioWith([stored({ id, content: "from disk" })]),
      });
    }
    store.cacheSession("__draft__", [user("draft", "pending")]);
    await open("edited");
    store.patchSession("edited", (rows) => [...rows, user("u", "not persisted")]);
    await open("busy");
    sessionLiveMapStore.setMap({
      busy: { ...emptyLiveSnapshot("busy"), state: "awaiting_permission" },
    });
    for (let i = 0; i < 100; ++i) await open("chat" + i);
    expect(store.getBySessionMap().size).toBe(MAX_IDLE_JOURNALS + 1 + 3);
    expect(store.getCached("chat0")).toBeUndefined();
    expect(store.isJournalHydrated("chat0")).toBe(false);
    expect(store.getMessages()[0]?.id).toBe("chat99");
    expect(store.getCached("edited")?.at(-1)?.content).toBe("not persisted");
    expect(store.getCached("busy")).toHaveLength(1);
    expect(store.getCached("__draft__")?.[0]?.content).toBe("pending");
    await open("chat0");
    expect(store.getMessages()[0]?.content).toBe("from disk");
    expect(store.isJournalHydrated("chat0")).toBe(true);
    sessionLiveMapStore.resetForTests();
  });

  it("keeps oversized history in the active view and drops only its cold copy", () => {
    const store = sessionTranscriptStore;
    const large = [assistant("a", "x".repeat(MAX_IDLE_JOURNAL_CHARS + 1))];
    store.setViewingSessionId("big");
    store.setMessages(large);
    store.rememberDiskSnapshot("big", undefined, large);
    expect(store.getCached("big")).toBe(large);
    const small = [assistant("b", "short")];
    store.setViewingSessionId("small");
    store.setMessages(small);
    store.rememberDiskSnapshot("small", undefined, small);
    expect(store.getCached("big")).toBeUndefined();
    expect(store.getCached("small")).toBe(small);
  });

  it("does not warm an abandoned open over a newer rewind", async () => {
    const store = sessionTranscriptStore;
    store.cacheSession("s", [assistant("old", "old")]);
    const read = hydrateSessionJournal({
      sessionId: "s",
      sessionScheduled: false,
      stillThisOpen: () => false,
      liveState: "idle",
      io: ioWith([stored({ id: "old", content: "old" })]),
    });
    store.cacheSession("s", []);
    expect((await read).status).toBe("aborted");
    expect(store.getCached("s")).toEqual([]);
  });

  it("aborts after fetch: caches prefer(), does not paint viewing", async () => {
    sessionTranscriptStore.setViewingSessionId("s1");
    sessionTranscriptStore.beginJournalLoad("s1");
    sessionTranscriptStore.cacheSession("s1", [user("old", "cached")]);
    sessionTranscriptStore.setMessages([user("old", "cached")]);
    sessionTranscriptStore.setViewingSessionId("s2");
    sessionTranscriptStore.setMessages([user("other", "other chat")]);

    const result = await hydrateSessionJournal({
      sessionId: "s1",
      sessionScheduled: false,
      stillThisOpen: () => false,
      liveState: "idle",
      io: ioWith([stored({ id: "u1", role: "user", content: "from disk" })]),
    });

    expect(result.status).toBe("aborted");
    expect(sessionTranscriptStore.getMessages()[0]?.content).toBe("other chat");
    // Completed disk wins prefer(); cache warms for a later return.
    expect(sessionTranscriptStore.getCached("s1")?.[0]?.content).toBe(
      "from disk",
    );
  });

  it("paints stripped assistant bodies on a live open", async () => {
    const fenced = [
      "hello",
      "",
      "```grok-automation",
      JSON.stringify({
        title: "t",
        prompt: "p",
        frequency: "daily",
        time: "09:00",
        weekdays: [],
        enabled: true,
      }),
      "```",
    ].join("\n");
    sessionTranscriptStore.setViewingSessionId("s1");
    sessionTranscriptStore.beginJournalLoad("s1");

    const result = await hydrateSessionJournal({
      sessionId: "s1",
      sessionScheduled: false,
      stillThisOpen: () => true,
      liveState: "idle",
      io: ioWith([
        stored({ id: "u1", role: "user", content: "hi" }),
        stored({ id: "a1", role: "assistant", content: fenced }),
      ]),
    });

    expect(result.status).toBe("applied");
    const painted = sessionTranscriptStore.getMessages();
    const asst = painted.find((m) => m.role === "assistant");
    expect(asst?.content).toContain("hello");
    expect(asst?.content).not.toContain("grok-automation");
    expect(result.painted.find((m) => m.role === "assistant")?.content).not.toContain(
      "grok-automation",
    );
  });

  it("skips second paint when deferred reconcile is unchanged", async () => {
    sessionTranscriptStore.setViewingSessionId("s1");
    sessionTranscriptStore.beginJournalLoad("s1");
    const rows = [
      stored({ id: "u1", role: "user", content: "hi" }),
      stored({ id: "a1", role: "assistant", content: "yo" }),
    ];
    const first = await hydrateSessionJournal({
      sessionId: "s1",
      sessionScheduled: false,
      stillThisOpen: () => true,
      liveState: "idle",
      io: ioWith(rows),
    });
    expect(first.status).toBe("applied");
    const rev = sessionTranscriptStore.getMetaSnapshot().structuralRev;

    const second = await hydrateSessionJournal({
      sessionId: "s1",
      sessionScheduled: false,
      stillThisOpen: () => true,
      liveState: "idle",
      reconcile: true,
      io: ioWith(rows),
    });
    expect(second.status).toBe("applied");
    expect(second.unchanged).toBe(true);
    expect(sessionTranscriptStore.getMetaSnapshot().structuralRev).toBe(rev);
  });

  it("flags scheduled-from-journal when the session row is not yet marked", async () => {
    sessionTranscriptStore.setViewingSessionId("s1");
    sessionTranscriptStore.beginJournalLoad("s1");
    const result = await hydrateSessionJournal({
      sessionId: "s1",
      sessionScheduled: false,
      stillThisOpen: () => true,
      liveState: "idle",
      io: ioWith([
        stored({
          id: "u1",
          role: "user",
          content: "[Scheduled: ping]\n\ndo it",
        }),
      ]),
    });
    expect(result.scheduledFromJournal).toBe(true);
  });

  it("returns timed_out and keeps cache when sessionMessages never resolves", async () => {
    sessionTranscriptStore.setViewingSessionId("s1");
    sessionTranscriptStore.beginJournalLoad("s1");
    sessionTranscriptStore.cacheSession("s1", [user("old", "cached")]);
    sessionTranscriptStore.setMessages([user("old", "cached")]);

    const result = await hydrateSessionJournal({
      sessionId: "s1",
      sessionScheduled: false,
      stillThisOpen: () => true,
      liveState: "idle",
      loadTimeoutMs: 20,
      io: {
        ...ioWith([]),
        sessionMessages: () =>
          new Promise(() => {
            /* never */
          }),
      },
    });

    expect(result.status).toBe("timed_out");
    expect(result.painted[0]?.content).toBe("cached");
    expect(sessionTranscriptStore.getMessages()[0]?.content).toBe("cached");
    expect(sessionTranscriptStore.getMetaSnapshot().journalLoading).toBe(false);
  });

  it("returns failed on sessionMessages rejection while keeping cache", async () => {
    sessionTranscriptStore.setViewingSessionId("s1");
    sessionTranscriptStore.beginJournalLoad("s1");
    sessionTranscriptStore.cacheSession("s1", [user("old", "cached")]);

    const result = await hydrateSessionJournal({
      sessionId: "s1",
      sessionScheduled: false,
      stillThisOpen: () => true,
      liveState: "idle",
      io: {
        ...ioWith([]),
        sessionMessages: async () => {
          throw new Error("disk boom");
        },
      },
    });

    expect(result.status).toBe("failed");
    expect(result.painted[0]?.content).toBe("cached");
  });

  it("aborts without timed_out when generation is already stale", async () => {
    sessionTranscriptStore.setViewingSessionId("s1");
    sessionTranscriptStore.beginJournalLoad("s1");

    const result = await hydrateSessionJournal({
      sessionId: "s1",
      sessionScheduled: false,
      stillThisOpen: () => false,
      liveState: "idle",
      loadTimeoutMs: 20,
      io: {
        ...ioWith([]),
        sessionMessages: () =>
          new Promise(() => {
            /* never */
          }),
      },
    });

    // Timeout fires first while stillThisOpen is false → aborted path.
    expect(result.status).toBe("aborted");
  });

  it("projectJournalToChat keeps a streaming cache ahead of disk", () => {
    const out = projectJournalToChat({
      stored: [stored({ id: "a1", role: "assistant", content: "disk" })],
      cached: [assistant("a1", "partial", { streaming: true })],
      liveState: "streaming",
    });
    expect(out[0]?.content).toBe("partial");
    expect(out[0]?.streaming).toBe(true);
  });

  it("projectTrimmedJournalToChat drops later parent turns that cache still holds", () => {
    const disk = [
      stored({ id: "u1", role: "user", content: "q1" }),
      stored({ id: "a1", role: "assistant", content: "a1" }),
    ];
    const cached = [
      user("u1", "q1"),
      assistant("a1", "a1"),
      user("u2", "q2"),
      assistant("a2", "a2"),
    ];
    const leaked = projectJournalToChat({
      stored: disk,
      cached,
      liveState: "idle",
    });
    expect(leaked.map((m) => m.id)).toEqual(["u1", "a1", "u2", "a2"]);

    const trimmed = projectTrimmedJournalToChat(disk);
    expect(trimmed.map((m) => m.id)).toEqual(["u1", "a1"]);
    expect(trimmed.map((m) => m.content)).toEqual(["q1", "a1"]);
    // patchSessionMessages reducer must ignore prev — same as this helper.
    expect(projectTrimmedJournalToChat(disk).map((m) => m.id)).toEqual(
      cached.slice(0, 2).map((m) => m.id),
    );
  });
});
