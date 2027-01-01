/** @vitest-environment jsdom */
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createT } from "@/i18n";
import type { ExternalQueuePush } from "@/lib/sendQueue";
import { IDLE_SNAPSHOT } from "@/lib/session";
import { useSendQueue } from "./useSendQueue";

const PUSH = "session://send_queue";
const TAKE = "session://send_queue_take";
const item = { itemId: "one", sessionId: "a", prompt: "follow-up" };
type Listen = (event: string, handler: (p: ExternalQueuePush) => void) => Promise<() => void>;
const listen = vi.hoisted(() => vi.fn<Listen>());
vi.mock("@/lib/api", () => ({ hasHost: () => true, listen }));

function mount() {
  const showToast = vi.fn();
  const view = renderHook(
    ({ sessionId, primary, toast }) => useSendQueue({
      sessionId,
      sessionState: "streaming",
      connecting: false,
      liveHostRef: { current: IDLE_SNAPSHOT },
      viewingSessionIdRef: { current: null },
      sendInFlightRef: { current: false },
      executeSendRef: { current: async () => true },
      showToast: toast,
      acceptExternal: primary,
      tr: createT("en"),
    }),
    { initialProps: { sessionId: "a", primary: true, toast: showToast } },
  );
  return { ...view, showToast };
}

const registrations = (event: string) =>
  listen.mock.calls.filter(([name]) => name === event).map(([, fn]) => fn);

describe("external send queue subscriptions", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.spyOn(console, "warn").mockImplementation(() => {});
    listen.mockReset();
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it.each([PUSH, TAKE])("retries only %s and releases both registrations", async (failed) => {
    const stop = vi.fn();
    let failures = 12;
    listen.mockImplementation(async (event) => {
      if (event === failed && failures-- > 0) throw Error("transport unavailable");
      return () => stop(event);
    });
    const view = mount();
    await act(async () => { await vi.advanceTimersByTimeAsync(36_000); });
    expect(registrations(failed)).toHaveLength(13);
    expect(registrations(failed === PUSH ? TAKE : PUSH)).toHaveLength(1);
    // Even callbacks retained by a failed transport cannot mutate the queue.
    act(() => registrations(failed)[0]!(item));
    expect(view.result.current.activeQueue).toHaveLength(0);
    act(() => registrations(PUSH).at(-1)!(item));
    expect(view.result.current.activeQueue).toHaveLength(1);
    act(() => registrations(TAKE).at(-1)!(item));
    expect(view.result.current.activeQueue).toHaveLength(0);
    view.unmount();
    expect(stop.mock.calls).toEqual([[PUSH], [TAKE]]);
  });

  it("cancels retries and releases a late registration after unmount", async () => {
    const stop = vi.fn();
    let finish!: (stop: () => void) => void;
    listen.mockImplementation((event) => event === PUSH
      ? new Promise((resolve) => { finish = resolve; })
      : Promise.reject(Error("offline")));
    const view = mount();
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    expect(registrations(TAKE)).toHaveLength(2);
    view.unmount();
    finish(stop);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(stop).toHaveBeenCalledTimes(1);
    expect(registrations(TAKE)).toHaveLength(2);
    registrations(PUSH)[0]!(item);
    expect(view.showToast).not.toHaveBeenCalled();
  });

  it("keeps a single pair across navigation and ignores replay and stale deliveries", async () => {
    const stop = vi.fn();
    listen.mockResolvedValue(stop);
    const view = mount();
    const toast = vi.fn();
    for (let i = 0; i < 200; i++) {
      view.rerender({ sessionId: i % 2 ? "b" : "a", primary: true, toast });
    }
    await act(async () => {});
    expect(listen).toHaveBeenCalledTimes(2);
    const push = registrations(PUSH)[0]!;
    act(() => { push(item); push(item); });
    expect(view.result.current.activeQueue).toHaveLength(0);
    expect(view.showToast).not.toHaveBeenCalled();
    expect(toast).toHaveBeenCalledTimes(1);
    expect(toast).toHaveBeenCalledWith(
      createT("en")("composer.queueExternalAddedOther", { preview: item.prompt }),
      expect.any(Number),
    );
    view.rerender({ sessionId: "a", primary: true, toast });
    expect(view.result.current.activeQueue.map((row) => row.id)).toEqual(["one"]);
    view.rerender({ sessionId: "a", primary: false, toast });
    expect(stop).toHaveBeenCalledTimes(2);
    act(() => { push({ ...item, itemId: "late" }); registrations(TAKE)[0]!(item); });
    expect(view.result.current.activeQueue.map((row) => row.id)).toEqual(["one"]);
    expect(listen).toHaveBeenCalledTimes(2);
  });
});
