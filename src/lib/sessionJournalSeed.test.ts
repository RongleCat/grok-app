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
const open = (reconcile = false, liveState = "ready") => hydrateSessionJournal({
  sessionId: id, sessionScheduled: false, liveState, stillThisOpen: () => true, reconcile,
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

const firstPrompt = { role: "user", id: "550e8400-e29b-41d4-a716-446655440000", content: "new" } as const;

it("reuses an exact cold disk prefix without confirming an early host prompt", async () => {
  const read = vi.mocked(api.pollSessionJournal)
    .mockResolvedValueOnce({ revision: revision(0), messages: history })
    .mockResolvedValueOnce({ revision: revision(1), messages: null });
  const poll = startPoll();
  const pending = open();
  store.setMessages([firstPrompt]);
  expect((await pending).status).toBe("applied");
  const painted = store.getMessages();
  expect(painted.map(row => row.content)).toEqual(["old", "complete", "new"]);
  expect(store.isConfirmedSnapshot(id, painted)).toBe(false);
  cancelSessionJournalPoll(id, "new-turn");
  store.setMessages([...painted, { role: "assistant", id: "a2", content: "new reply" }]);
  poll.schedule(id);
  expect(read).toHaveBeenLastCalledWith(id, "", revision(0));
});

it.each([
  { name: "queued", rows: [{ ...firstPrompt, id: "queued" }] },
  { name: "interjection", rows: [{ ...firstPrompt, marker: "interjection" }] },
  { name: "wake", rows: [{ ...firstPrompt, marker: "auto_wake" }] },
  { name: "corrected reply", rows: [{ role: "assistant" as const, id: "a", content: "latest" }, firstPrompt] },
])("does not reuse a cold prefix with an early $name", async ({ rows }) => {
  const read = vi.mocked(api.pollSessionJournal)
    .mockResolvedValueOnce({ revision: revision(0), messages: history })
    .mockResolvedValueOnce({ revision: revision(1), messages: null });
  const poll = startPoll();
  const pending = open();
  store.setMessages(rows);
  expect((await pending).status).toBe("applied");
  expect(store.isConfirmedSnapshot(id, store.getMessages())).toBe(false);
  poll.schedule(id);
  expect(read).toHaveBeenLastCalledWith(id, "", undefined);
});

function warmToolHistory() {
  const rows = Array.from({ length: 8200 }, (_, i) => ({
    id: String(i), role: i % 2 ? "assistant" : "user", content: "row " + i, createdAt,
  }));
  rows.push(
    { id: "send", role: "user", content: "check", createdAt },
    { id: "tool-read", role: "tool", content: "tool_step|completed|read|Read file", createdAt },
    { id: "reply", role: "assistant", content: "ready", createdAt },
  );
  return rows;
}

it.each([
  { name: "cold open", cold: true, state: "ready", latest: "new answer" },
  { name: "warm open", state: "ready", latest: "fresh" },
  { name: "stream completion", state: "streaming", latest: "new and complete" },
  { name: "shorter correction", state: "awaiting_permission", latest: "read" },
  { name: "deferred reconcile", reconcile: true, state: "streaming", latest: "new answer" },
])("preserves a same-ID reply delivered during $name", async ({ cold, state, latest, reconcile }) => {
  const disk = warmToolHistory().filter(row => row.role !== "tool");
  const initial = mapStoredMessagesToChat(disk);
  initial.at(-1)!.streaming = state !== "ready";
  if (!cold) store.setMessages(initial);
  // A disk-only row makes the deferred read exercise the paint path too.
  if (reconcile) disk.unshift({ id: "earlier", role: "user", content: "earlier", createdAt });
  const read = vi.mocked(api.pollSessionJournal);
  if (reconcile) vi.mocked(api.sessionMessages).mockResolvedValueOnce(disk);
  else read.mockResolvedValueOnce({ revision: revision(1), messages: disk });
  read.mockResolvedValueOnce({ revision: revision(2), messages: null });
  const poll = startPoll();
  const pending = open(reconcile, state);
  const reply = mapStoredMessagesToChat([{ ...disk.at(-1)!, content: latest }])[0]!;
  store.setMessages([...(cold ? initial.slice(-2, -1) : initial.slice(0, -1)), reply]);
  const result = await pending;
  expect(result.painted).toHaveLength(disk.length);
  expect(result.painted.at(-1)).toMatchObject({ id: "reply", content: latest, streaming: false });
  expect(store.getMessages().at(-1)?.segments).toEqual(reply.segments);
  expect(store.isConfirmedSnapshot(id, store.getMessages())).toBe(false);
  poll.schedule(id);
  expect(read).toHaveBeenLastCalledWith(id, "", undefined);
});

it("still repairs a dropped suffix if the reply settles during the read", async () => {
  const disk = [...history.slice(0, 1), { ...history[1]!, content: "complete answer" }];
  vi.mocked(api.pollSessionJournal).mockResolvedValueOnce({ revision: revision(1), messages: disk });
  const pending = open(false, "streaming");
  store.setMessages(mapStoredMessagesToChat(history));
  expect((await pending).painted.at(-1)).toMatchObject({ content: "complete answer", streaming: false });
});

it("keeps interleaved tools without re-opening a finished stream", async () => {
  const rows = warmToolHistory();
  vi.mocked(api.pollSessionJournal).mockResolvedValue({ revision: revision(1), messages: rows });
  await open();
  const current = store.getMessages();
  const reply = current.at(-1)!;
  const prior = current.slice(0, -1);
  store.setMessages([...prior, { ...reply, streaming: true }]);
  const pending = open(false, "streaming");
  const segments = reply.segments?.map(s => s.kind === "content" ? { ...s, text: "finished" } : s);
  store.setMessages([...prior, { ...reply, content: "finished", segments, streaming: false }]);
  const painted = (await pending).painted.at(-1);
  expect(painted).toMatchObject({ content: "finished", streaming: false });
  expect(painted?.segments?.filter(s => s.kind === "tool")).toHaveLength(1);
});

it("restores a large cursor after a sidebar return with interleaved tools", async () => {
  const rows = warmToolHistory();
  const read = vi.mocked(api.pollSessionJournal)
    .mockResolvedValueOnce({ revision: revision(1), messages: rows })
    .mockResolvedValueOnce({ revision: revision(2), messages: rows })
    .mockResolvedValueOnce({ revision: revision(3), messages: null });
  vi.mocked(api.sessionMessages).mockResolvedValue(rows);
  const poll = startPoll();
  expect((await open()).status).toBe("applied");
  cancelSessionJournalPoll(id);
  store.setViewingSessionId("other");
  store.setMessages([]);
  store.setViewingSessionId(id);
  store.setMessages(store.getCached(id)!);
  expect((await open()).status).toBe("applied");
  expect(store.getMessages().some(m => m.segments?.some(s => s.kind === "tool"))).toBe(true);
  store.setMessages([...store.getMessages(), { id: "next", role: "user", content: "more" }]);
  poll.schedule(id);
  expect(read).toHaveBeenLastCalledWith(id, "", revision(2));
});

it("discards a large warm cursor when a queued prompt wins the read", async () => {
  const rows = warmToolHistory();
  store.setMessages(mapStoredMessagesToChat(rows));
  const read = vi.mocked(api.pollSessionJournal)
    .mockResolvedValueOnce({ revision: revision(2), messages: rows })
    .mockResolvedValueOnce({ revision: revision(3), messages: null });
  const poll = startPoll();
  const pending = open();
  store.setMessages([...store.getMessages(), { id: "queued", role: "user", content: "keep me" }]);
  expect((await pending).status).toBe("applied");
  expect(store.getMessages().at(-1)?.id).toBe("queued");
  poll.schedule(id);
  expect(read).toHaveBeenLastCalledWith(id, "", undefined);
});

it("reuses only completed warm turns if the host starts the next prompt during open", async () => {
  const rows = warmToolHistory();
  const read = vi.mocked(api.pollSessionJournal)
    .mockResolvedValueOnce({ revision: revision(1), messages: rows })
    .mockResolvedValueOnce({ revision: revision(2), messages: rows })
    .mockResolvedValueOnce({ revision: revision(3), messages: null });
  const poll = startPoll();
  expect((await open()).status).toBe("applied");
  cancelSessionJournalPoll(id);
  const pending = open();
  const next = "550e8400-e29b-41d4-a716-446655440000";
  store.setMessages([...store.getMessages(),
    { role: "user", id: next, content: "keep me" },
    { role: "assistant", id: "new", content: "still working", streaming: true },
  ]);
  expect((await pending).status).toBe("applied");
  expect(store.getMessages().at(-1)).toMatchObject({ content: "still working", streaming: true });
  expect(store.isConfirmedSnapshot(id, store.getMessages())).toBe(false);
  poll.schedule(id);
  expect(read).toHaveBeenLastCalledWith(id, "", revision(2));
});
