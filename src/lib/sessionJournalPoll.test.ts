import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cancelSessionJournalPoll, createSessionJournalPoll } from "./sessionJournalPoll";
import type { JournalPollResult } from "./api/session";
import { SESSION_JOURNAL_LOAD_TIMEOUT_MS } from "./sessionJournalTimeout";

function snapshot(revision: string): JournalPollResult {
  return { revision, messages: [{ id: "a", role: "assistant", content: revision }] };
}

const disposers: Array<() => void> = [];

function setup() {
  const state = { viewing: "a", disk: "first", projection: {}, busy: false, streaming: false };
  const read = vi.fn(async (_id: string, known: string) =>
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
    expect(apply).toHaveBeenCalledExactlyOnceWith("a", snapshot("first").messages, true);
    state.disk = "final";
    await vi.advanceTimersByTimeAsync(1);
    expect(apply).toHaveBeenLastCalledWith("a", snapshot("final").messages, true);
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
    expect(apply).toHaveBeenLastCalledWith("a", snapshot("first").messages, true);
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
    expect(apply).toHaveBeenCalledExactlyOnceWith("a", snapshot("first").messages, false);
    dispose();
    schedule("a");
    await vi.runAllTimersAsync();
    expect(read).toHaveBeenCalledTimes(2);
  });

  it("does not duplicate disk text while a token batch is still arriving", async () => {
    const { state, schedule, apply } = setup();
    schedule("a");
    state.streaming = true;
    await vi.advanceTimersByTimeAsync(400);
    expect(apply).not.toHaveBeenCalled();
    state.streaming = false;
    await vi.advanceTimersByTimeAsync(500);
    expect(apply).toHaveBeenCalledExactlyOnceWith("a", snapshot("first").messages, false);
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
    expect(read).toHaveBeenLastCalledWith("a", "");
    expect(apply).toHaveBeenCalledTimes(2);
  });
});
