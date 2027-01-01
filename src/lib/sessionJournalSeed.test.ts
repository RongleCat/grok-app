import { afterEach, beforeEach, expect, it, vi } from "vitest";
import * as api from "./api";
import { hydrateSessionJournal } from "./sessionJournalHydrate";
import { cancelSessionJournalPoll, createSessionJournalPoll } from "./sessionJournalPoll";
import { sessionTranscriptStore as store } from "./sessionTranscriptStore";
import { mapStoredMessagesToChat } from "./mapStoredMessages";

vi.mock("./api", async (original) => ({
  ...await original<typeof import("./api")>(),
  isTauri: vi.fn(),
  sessionMessages: vi.fn(),
  pollSessionJournal: vi.fn(),
}));

const id = "large";
const createdAt = "2026-12-01T00:00:00Z";
const revision = (n: number) => (9440081 + n * 300) + ":" + n.toString(16).padStart(64, "0");
const open = (reconcile = false) => hydrateSessionJournal({
  sessionId: id, sessionScheduled: false, liveState: "ready", stillThisOpen: () => true, reconcile,
});

function startPoll() {
  const poll = createSessionJournalPoll({
    isViewing: (sid) => sid === id,
    projection: (sid) => store.getCached(sid),
    confirmed: (sid, rows) => store.isConfirmedSnapshot(sid, rows),
    read: api.pollSessionJournal,
    apply: () => true,
  });
  disposers.push(poll.dispose);
  return poll;
}

const disposers: Array<() => void> = [];
beforeEach(() => {
  vi.useFakeTimers();
  vi.mocked(api.isTauri).mockReturnValue(true);
  store.setViewingSessionId(id);
  store.setMessages([]);
});
afterEach(() => {
  for (const dispose of disposers.splice(0)) dispose();
  store.resetForTests();
  vi.resetAllMocks();
  vi.useRealTimers();
});

it("reuses a cold open when every large IPC takes longer than the next turn", async () => {
  const seed = Array.from({ length: 8200 }, (_, i) => ({
    id: String(i), role: i % 2 ? "assistant" : "user",
    content: Math.floor(i / 2) + " " + (i % 2 ? "长会话历史记录".repeat(95) : "早先的消息"),
    createdAt,
  }));
  let turn = 0;
  let disk = seed;
  let full = 0;
  let tails = 0;
  let transferred = 0;
  vi.mocked(api.sessionMessages).mockResolvedValue(seed);
  vi.mocked(api.pollSessionJournal).mockImplementation(async (_id, known, cursor) => {
    const hash = revision(turn);
    if (known === hash) return { revision: hash, messages: null };
    if (turn && cursor === revision(turn - 1)) {
      tails++;
      const messages = disk.slice(turn === 1 ? seed.length : -2);
      transferred += messages.length;
      return { revision: hash, appendedTo: cursor, messages };
    }
    full++;
    const messages = disk;
    transferred += messages.length;
    await new Promise(resolve => setTimeout(resolve, 920));
    return { revision: hash, messages };
  });
  const poll = startPoll();
  const opened = open();
  await vi.advanceTimersByTimeAsync(920);
  expect((await opened).status).toBe("applied");
  for (turn = 1; turn <= 16; turn++) {
    cancelSessionJournalPoll(id, "new-turn");
    const rows = [
      { id: "u" + turn, role: "user", content: "Desktop-loop-" + turn, createdAt },
      ...(turn === 1 ? Array.from({ length: 6 }, (_, i) => ({
        id: "t" + i, role: "tool", content: "tool " + i, createdAt,
      })) : []),
      { id: "a" + turn, role: "assistant", content: "Round " + turn + " ready", createdAt },
    ];
    disk = disk.concat(rows);
    store.setMessages([...store.getMessages(), ...mapStoredMessagesToChat(rows)]);
    await vi.advanceTimersByTimeAsync(1100);
    poll.schedule(id);
    await vi.advanceTimersByTimeAsync(250);
  }
  turn = 16;
  await vi.advanceTimersByTimeAsync(10000);
  expect({ full, tails, transferred }).toEqual({ full: 1, tails: 16, transferred: 8238 });
});

const history = [
  { id: "u", role: "user", content: "old", createdAt },
  { id: "a", role: "assistant", content: "complete", createdAt },
];

it.each(["missing", "null", "tail"])("uses ordinary journal recovery for a %s snapshot", async failure => {
  const read = vi.mocked(api.pollSessionJournal);
  if (failure === "missing") read.mockRejectedValueOnce(new Error("file not found"));
  else read.mockResolvedValueOnce(failure === "null"
    ? { revision: revision(0), messages: null }
    : { revision: revision(0), appendedTo: revision(0), messages: [] });
  vi.mocked(api.sessionMessages).mockResolvedValueOnce(history);
  const poll = startPoll();
  expect((await open()).status).toBe("applied");
  expect(api.sessionMessages).toHaveBeenCalledExactlyOnceWith(id, { reconcile: false });
  expect(store.getMessages().map(row => row.content)).toEqual(["old", "complete"]);
  read.mockResolvedValueOnce({ revision: revision(1), messages: null });
  poll.schedule(id);
  expect(read).toHaveBeenLastCalledWith(id, "", undefined);
});

it.each(["mirror", "reconcile", "warm"])("keeps the %s read path unchanged", async path => {
  if (path === "mirror") vi.mocked(api.isTauri).mockReturnValue(false);
  if (path === "warm") store.setMessages(mapStoredMessagesToChat(history));
  vi.mocked(api.sessionMessages).mockResolvedValueOnce(history);
  expect((await open(path === "reconcile")).status).toBe("applied");
  expect(api.sessionMessages).toHaveBeenCalledExactlyOnceWith(id, { reconcile: path === "reconcile" });
  expect(api.pollSessionJournal).not.toHaveBeenCalled();
});

it.each(["rewind", "delete", "replace", "dispose"])("drops the cold cursor on %s", async change => {
  const read = vi.mocked(api.pollSessionJournal)
    .mockResolvedValueOnce({ revision: revision(0), messages: history })
    .mockResolvedValueOnce({ revision: revision(1), messages: null });
  let poll = startPoll();
  expect((await open()).status).toBe("applied");
  if (change === "rewind") cancelSessionJournalPoll(id);
  if (change === "delete") store.deleteSession(id);
  if (change === "replace") store.setMessages(mapStoredMessagesToChat(history));
  if (change === "dispose") {
    poll.dispose();
    poll = startPoll();
  }
  poll.schedule(id);
  expect(read).toHaveBeenLastCalledWith(id, "", undefined);
});

it("never seeds a mixed projection when a live send wins the cold read race", async () => {
  const read = vi.mocked(api.pollSessionJournal)
    .mockResolvedValueOnce({ revision: revision(0), messages: history })
    .mockResolvedValueOnce({ revision: revision(1), messages: null });
  const poll = startPoll();
  const opened = open();
  const current = mapStoredMessagesToChat(history);
  store.setMessages([...current, { role: "user", id: "u2", content: "new" }]);
  expect((await opened).status).toBe("applied");
  expect(store.getMessages().at(-1)?.content).toBe("new");
  poll.schedule(id);
  expect(read).toHaveBeenLastCalledWith(id, "", undefined);
});
