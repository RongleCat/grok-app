/** @vitest-environment jsdom */
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { emptyLiveSnapshot } from "@/lib/sessionLiveStore";
import { sessionLiveMapStore } from "@/lib/sessionLiveMapStore";
import { sessionTranscriptStore } from "@/lib/sessionTranscriptStore";
import { petStageSnippetStore } from "@/lib/pet/petStageSnippets";
import { usePetCompanion } from "./usePetCompanion";

const host = vi.hoisted(() => ({
  listen: vi.fn(),
  petPrefsGet: vi.fn(),
  petPushFocus: vi.fn(),
  petPushTasks: vi.fn(),
}));
vi.mock("@/lib/api/host", () => ({ listen: host.listen }));
vi.mock("@/lib/api/pet", () => host);

const listeners = new Map<string, (payload: unknown) => void>();
const prefs = "pet://prefs";
const stream = "session://stream";
const turn = { sessionId: "chat", text: "stage one", kind: "assistant" };
const flush = () => act(async () => { await Promise.resolve(); });

beforeEach(() => {
  host.petPrefsGet.mockResolvedValue({ enabled: false });
  host.listen.mockImplementation(async (event: string, callback: (payload: unknown) => void) => {
    listeners.set(event, callback);
    return () => { if (listeners.get(event) === callback) listeners.delete(event); };
  });
});

afterEach(async () => {
  cleanup();
  await flush();
  listeners.clear();
  vi.resetAllMocks();
  sessionLiveMapStore.resetForTests();
  sessionTranscriptStore.resetForTests();
  petStageSnippetStore.resetForTests();
});

it("tracks streams only while enabled, preserving live chips across preference changes", async () => {
  sessionLiveMapStore.setMap({
    chat: { ...emptyLiveSnapshot("chat"), state: "streaming", startedAt: 10 },
  });
  const { unmount, rerender } = renderHook(() => usePetCompanion({ host: true, sessions: [] }));
  await flush();
  expect([...listeners.keys()]).toEqual([prefs]);
  expect(host.petPushFocus).not.toHaveBeenCalled();
  listeners.get(prefs)!({ enabled: true });
  const onStream = listeners.get(stream)!;
  onStream(turn);
  expect(host.petPushTasks).toHaveBeenLastCalledWith([
    expect.objectContaining({ sessionId: "chat", snippet: turn.text }),
  ]);
  listeners.get(prefs)!({ enabled: true, bubbleDismissSec: 12 });
  rerender();
  expect(host.listen).toHaveBeenCalledTimes(2);
  expect(petStageSnippetStore.get("chat")).toBe(turn.text);

  listeners.get(prefs)!({ enabled: false });
  expect(petStageSnippetStore.getMap()).toEqual({});
  await flush();
  expect(listeners.has(stream)).toBe(false);
  listeners.get(prefs)!({ enabled: true });
  onStream(turn);
  expect(petStageSnippetStore.getMap()).toEqual({});
  listeners.get(stream)!(turn);
  sessionTranscriptStore.deleteSession("chat");
  rerender();
  listeners.get(stream)!(turn);
  expect(petStageSnippetStore.getMap()).toEqual({});
  listeners.get(stream)!({ ...turn, sessionId: "other" });
  unmount();
  await flush();
  expect(petStageSnippetStore.getMap()).toEqual({});
  expect(listeners.size).toBe(0);
});

it("does not revive a disabled stream when an older startup preference read finishes", async () => {
  let finish!: (result: { enabled: boolean }) => void;
  host.petPrefsGet.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  renderHook(() => usePetCompanion({ host: true, sessions: [] }));
  listeners.get(prefs)!({ enabled: false });
  finish({ enabled: true });
  await flush();
  expect(host.listen).toHaveBeenCalledTimes(1);
  expect(listeners.has(stream)).toBe(false);
});

it("unregisters pending listeners even when they resolve after the main window stops", async () => {
  const offPrefs = vi.fn();
  const offStream = vi.fn();
  const finish: Array<() => void> = [];
  host.petPrefsGet.mockResolvedValueOnce({ enabled: true });
  host.listen.mockImplementation((event: string, callback: (payload: unknown) => void) => {
    listeners.set(event, callback);
    return new Promise((resolve) => {
      finish.push(() => resolve(event === prefs ? offPrefs : offStream));
    });
  });
  const { rerender } = renderHook((main) => usePetCompanion({ host: main, sessions: [] }), {
    initialProps: true,
  });
  await flush();
  expect(finish).toHaveLength(2);
  rerender(false);
  listeners.get(prefs)!({ enabled: true });
  listeners.get(stream)!(turn);
  expect(petStageSnippetStore.getMap()).toEqual({});
  for (const register of finish) register();
  await flush();
  expect(offPrefs).toHaveBeenCalledOnce();
  expect(offStream).toHaveBeenCalledOnce();
  expect(host.listen).toHaveBeenCalledTimes(2);
});
