import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cancelSessionJournalPoll, createSessionJournalPoll } from "./sessionJournalPoll";
import { mapStoredMessagesToChat } from "./mapStoredMessages";
import type { JournalPollResult } from "./api/session";
import { SESSION_JOURNAL_LOAD_TIMEOUT_MS } from "./sessionJournalTimeout";

function snapshot(revision: string): JournalPollResult {
  return { revision, messages: [{ id: "a", role: "assistant", content: revision }] };
}

const disposers: Array<() => void> = [];

function setup() {
  const state = { viewing: "a", disk: "first", projection: {}, busy: false, streaming: false };
  const read = vi.fn(async (_id: string, known: string, _appendAfter?: string) =>
    state.disk === known
      ? { revision: state.disk, messages: null }
      : snapshot(state.disk),
  );
  const apply = vi.fn(() => !state.busy);
  const poll = createSessionJournalPoll({
    isViewing: (id) => state.viewing === id,
    projection: () => state.projection,
    isStreaming: () => state.streaming,
    read,
    apply,
  });
  disposers.push(poll.dispose);
  return { state, read, apply, ...poll };
}

describe("session journal repair", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    for (const dispose of disposers.splice(0)) dispose();
    vi.useRealTimers();
  });

  it("combines a burst into one chain and keeps the last retry for a late write", async () => {
    const { schedule, read, apply, state } = setup();
    for (let i = 0; i < 100; i++) schedule("a");
    schedule("a", { clearStreaming: true });
    expect(read).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1699);
    expect(read).toHaveBeenCalledTimes(3);
    expect(apply).toHaveBeenCalledExactlyOnceWith("a", mapStoredMessagesToChat(snapshot("first").messages!), true);
    state.disk = "final";
    await vi.advanceTimersByTimeAsync(1);
    expect(apply).toHaveBeenLastCalledWith("a", mapStoredMessagesToChat(snapshot("final").messages!), true);
    expect(read.mock.calls.map(([, rev]) => rev)).toEqual(["", "first", "first", "first"]);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("reapplies unchanged data when host settles, clearing strengthens or cache changes", async () => {
    const { schedule, read, apply, state } = setup();
    state.busy = true;
    schedule("a");
    await vi.advanceTimersByTimeAsync(0);
    state.busy = false;
    await vi.advanceTimersByTimeAsync(400);
    schedule("a", { clearStreaming: true });
    await vi.advanceTimersByTimeAsync(500);
    expect(apply).toHaveBeenLastCalledWith("a", mapStoredMessagesToChat(snapshot("first").messages!), true);
    state.projection = {};
    await vi.runAllTimersAsync();
    expect(read.mock.calls.map(([, rev]) => rev)).toEqual(["", "", "", "", "first"]);
  });

  it("cancels before delayed IPC when the user leaves", async () => {
    const { schedule, read, state } = setup();
    schedule("a");
    await vi.advanceTimersByTimeAsync(1);
    state.viewing = "b";
    await vi.runAllTimersAsync();
    expect(read).toHaveBeenCalledTimes(1);
  });

  it("ignores the old journal arriving after rewind and allows new reads of the same id", async () => {
    const { schedule, read, apply, dispose } = setup();
    let release!: (result: JournalPollResult) => void;
    read.mockImplementationOnce(() => new Promise((resolve) => { release = resolve; }));
    schedule("a");
    cancelSessionJournalPoll("a");
    schedule("a");
    release(snapshot("rewound"));
    await vi.advanceTimersByTimeAsync(0);
    expect(apply).toHaveBeenCalledExactlyOnceWith("a", mapStoredMessagesToChat(snapshot("first").messages!), false);
    dispose();
    schedule("a");
    await vi.runAllTimersAsync();
    expect(read).toHaveBeenCalledTimes(2);
  });

  it("does not duplicate disk text while a token batch is still arriving", async () => {
    const { state, schedule, apply, read } = setup();
    schedule("a");
    state.streaming = true;
    await vi.advanceTimersByTimeAsync(400);
    expect(apply).not.toHaveBeenCalled();
    expect(read).toHaveBeenCalledTimes(1);
    state.streaming = false;
    await vi.advanceTimersByTimeAsync(500);
    expect(apply).toHaveBeenCalledExactlyOnceWith("a", mapStoredMessagesToChat(snapshot("first").messages!), false);
  });

  it("survives transient read failure and does not stack work behind a timeout", async () => {
    const { schedule, read, apply } = setup();
    read.mockRejectedValueOnce(new Error("journal not created yet"));
    schedule("a");
    await vi.advanceTimersByTimeAsync(400);
    expect(apply).toHaveBeenCalledTimes(1);
    read.mockImplementationOnce(() => new Promise(() => {}));
    await vi.advanceTimersByTimeAsync(500 + SESSION_JOURNAL_LOAD_TIMEOUT_MS);
    expect(read).toHaveBeenCalledTimes(3);
    expect(vi.getTimerCount()).toBe(0);
    schedule("a");
    await vi.advanceTimersByTimeAsync(0);
    expect(read).toHaveBeenLastCalledWith("a", "", undefined);
    expect(apply).toHaveBeenCalledTimes(2);
  });

  it("appends to a saved projection across turns, then replaces it on a rewrite", async () => {
    const { schedule, read, apply, state } = setup();
    const first = "123:" + "a".repeat(64);
    const next = "244:" + "b".repeat(64);
    const a = { id: "u", role: "user", content: "hello" };
    const b = { id: "a", role: "assistant", content: "reply" };
    read.mockResolvedValueOnce({ revision: first, messages: [a] });
    schedule("a");
    await vi.advanceTimersByTimeAsync(0);
    cancelSessionJournalPoll("a", "new-turn");
    state.projection = {};
    read.mockResolvedValueOnce({ revision: next, appendedTo: first, messages: [b] });
    schedule("a");
    await vi.advanceTimersByTimeAsync(0);
    expect(read).toHaveBeenLastCalledWith("a", "", first);
    expect(apply).toHaveBeenLastCalledWith("a", mapStoredMessagesToChat([a, b]), false);
    state.projection = {};
    read.mockResolvedValueOnce({ revision: next, appendedTo: next, messages: [] });
    await vi.advanceTimersByTimeAsync(400);
    expect(read).toHaveBeenLastCalledWith("a", "", next);
    expect(apply).toHaveBeenLastCalledWith("a", mapStoredMessagesToChat([a, b]), false);
    read.mockResolvedValueOnce({ revision: first, messages: [a] });
    await vi.advanceTimersByTimeAsync(500);
    expect(apply).toHaveBeenLastCalledWith("a", mapStoredMessagesToChat([a]), false);
    cancelSessionJournalPoll("a");
    schedule("a");
    expect(read).toHaveBeenLastCalledWith("a", "", undefined);
  });

  it("rejects a mismatched tail, oversized snapshots and cross-session appends", async () => {
    const { schedule, read, apply, state } = setup();
    state.disk = "180:" + "a".repeat(64);
    schedule("a");
    await vi.runAllTimersAsync();
    read.mockResolvedValueOnce({ ...snapshot("bad"), appendedTo: "wrong" });
    schedule("a");
    await vi.advanceTimersByTimeAsync(0);
    expect(read).toHaveBeenLastCalledWith("a", "", state.disk);
    expect(apply).toHaveBeenCalledTimes(1);
    state.disk = "8388609:" + "b".repeat(64);
    await vi.advanceTimersByTimeAsync(400);
    expect(read).toHaveBeenLastCalledWith("a", "", undefined);
    await vi.advanceTimersByTimeAsync(500);
    expect(read).toHaveBeenLastCalledWith("a", state.disk, undefined);
    state.disk = "180:" + "c".repeat(64);
    await vi.runAllTimersAsync();
    state.viewing = "b";
    schedule("b");
    expect(read).toHaveBeenLastCalledWith("b", "", undefined);
  });
});

describe("oversized journal cursors", () => {
  const large = "8388609:" + "a".repeat(64);
  const next = "8388909:" + "b".repeat(64);
  const first = [
    { id: "user", role: "user", content: "start" },
    { id: "answer", role: "assistant", content: "first" },
  ];
  const second = [
    { id: "next", role: "user", content: "again" },
    { id: "more", role: "assistant", content: "second" },
  ];
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => {
    for (const dispose of disposers.splice(0)) dispose();
    vi.useRealTimers();
  });

  async function open(initial = first, revision = large) {
    const state = { live: mapStoredMessagesToChat(initial), viewing: "a" };
    const read = vi.fn<() => Promise<JournalPollResult>>()
      .mockResolvedValueOnce({ revision, messages: initial })
      .mockResolvedValue({ revision: next, messages: null });
    const apply = vi.fn(() => true);
    const poll = createSessionJournalPoll({
      projection: () => state.live,
      isViewing: id => state.viewing === id,
      confirmed: () => false,
      read, apply,
    });
    disposers.push(poll.dispose);
    poll.schedule("a");
    await vi.advanceTimersByTimeAsync(0);
    cancelSessionJournalPoll("a", "new-turn");
    state.live = state.live.concat(mapStoredMessagesToChat(second));
    return { ...poll, read, apply, state };
  }

  it("restricts an append to new turns and keeps an unconfirmed prefix unconfirmed", async () => {
    const { schedule, read, apply } = await open();
    read.mockResolvedValueOnce({ revision: next, appendedTo: large, messages: second });
    schedule("a");
    await vi.advanceTimersByTimeAsync(0);
    expect(read).toHaveBeenLastCalledWith("a", "", large);
    expect(apply).toHaveBeenLastCalledWith("a", mapStoredMessagesToChat(second), false,
      expect.objectContaining({ length: 2, confirmed: false }));
    await vi.advanceTimersByTimeAsync(400);
    expect(read).toHaveBeenLastCalledWith("a", next, next);
  });

  it("does not retain an oversized number of messages even in a small journal", async () => {
    const many = Array.from({ length: 8193 }, (_, i) => ({ ...first[0]!, id: "u" + i }));
    const small = "1250000:" + "c".repeat(64);
    const { schedule, read, apply } = await open(many, small);
    read.mockResolvedValueOnce({ revision: next, appendedTo: small, messages: second });
    schedule("a");
    await vi.advanceTimersByTimeAsync(0);
    expect(apply).toHaveBeenLastCalledWith("a", mapStoredMessagesToChat(second), false,
      expect.objectContaining({ length: 8193 }));
  });

  it.each(["interjection", "tool_step"])("refetches the previous turn for a late %s", async marker => {
    const { schedule, read, apply } = await open();
    const tail = [{ ...second[0]!, role: marker === "tool_step" ? "tool" : "user", marker }];
    read.mockResolvedValueOnce({ revision: next, appendedTo: large, messages: tail })
      .mockResolvedValueOnce({ revision: next, messages: first.concat(tail) });
    schedule("a");
    await vi.advanceTimersByTimeAsync(0);
    expect(read).toHaveBeenLastCalledWith("a", "", undefined);
    expect(apply).toHaveBeenCalledTimes(2);
    expect(apply).toHaveBeenLastCalledWith("a", mapStoredMessagesToChat(first.concat(tail)), false);
  });

  it("rejects a prefix replaced while a verified disk tail was in flight", async () => {
    const { schedule, read, apply, state } = await open();
    read.mockResolvedValueOnce({ revision: next, appendedTo: large, messages: second })
      .mockResolvedValueOnce({ revision: next, messages: first.concat(second) });
    schedule("a");
    expect(read).toHaveBeenLastCalledWith("a", "", large);
    state.live[0] = { ...state.live[0]!, content: "different" };
    await vi.advanceTimersByTimeAsync(0);
    expect(read).toHaveBeenLastCalledWith("a", "", undefined);
    expect(apply).toHaveBeenLastCalledWith("a", mapStoredMessagesToChat(first.concat(second)), false);
  });

  it("invalidates the cursor on rewind, session switch and an old prompt ID in the live view", async () => {
    const { schedule, read, state } = await open();
    state.live = state.live.slice(1);
    schedule("a");
    expect(read).toHaveBeenLastCalledWith("a", "", undefined);
    cancelSessionJournalPoll("a");
    state.viewing = "b";
    schedule("b");
    expect(read).toHaveBeenLastCalledWith("b", "", undefined);
  });
});
