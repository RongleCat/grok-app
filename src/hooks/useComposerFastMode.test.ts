/** @vitest-environment jsdom */
import { act, renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { useComposerFastMode } from "./useComposerFastMode";

const models = ["one", "two"].map((id) => ({ id, label: id, supportsFast: true }));
const initialProps = {
  source: "official", userId: "alpha", modelId: "one",
  sessionId: "A" as string | null, epoch: 1, connecting: false,
};

function setup() {
  return renderHook(({ userId, modelId, source, connecting, ...view }) =>
    useComposerFastMode({
      profile: { signedIn: true, userId, email: null }, modelId, models, source,
    }, view, connecting),
  { initialProps });
}

describe("Fast mode scopes", () => {
  it("keeps background queue choices separate and clears a switched model", () => {
    const { result, rerender } = setup();
    act(() => result.current.control!.onChange(true));
    rerender({ ...initialProps, sessionId: "B" });
    expect(result.current.control!.enabled).toBe(false);
    expect(result.current.forSend("B")).toEqual({ modelId: "one", enabled: false });
    expect(result.current.forSend("A")).toEqual({ modelId: "one", enabled: true });
    expect(result.current.forSend("C")).toBeUndefined();
    rerender(initialProps);
    expect(result.current.control!.enabled).toBe(true);
    rerender({ ...initialProps, modelId: "two" });
    expect(result.current.control!.enabled).toBe(false);
    rerender(initialProps);
    expect(result.current.control!.enabled).toBe(false);
  });

  it("never copies an old draft's preference into a new view", () => {
    const { result, rerender } = setup();
    rerender({ ...initialProps, sessionId: null });
    act(() => result.current.control!.onChange(true));
    const old = result.current;
    rerender({ ...initialProps, sessionId: null, epoch: 2 });
    expect(result.current.control!.enabled).toBe(false);
    act(() => old.materialize("C"));
    expect(result.current.forSend("C")?.enabled).toBe(true);
    expect(result.current.forSend(null)?.enabled).toBe(false);
  });

  it("does not transfer a choice to a relay, different account, or unsupported model", () => {
    const { result, rerender } = setup();
    act(() => result.current.control!.onChange(true));
    const pending = result.current;
    rerender({ ...initialProps, userId: "beta" });
    expect(pending.isCurrentAccount()).toBe(false);
    expect(result.current.control!.enabled).toBe(false);
    rerender({ ...initialProps, userId: "   " });
    expect(result.current.control).toBeUndefined();
    expect(result.current.forSend("A")).toBeUndefined();
    rerender({ ...initialProps, source: "custom" });
    expect(result.current.forSend("A")).toBeUndefined();
    rerender({ ...initialProps, modelId: "default" });
    expect(result.current.control).toBeUndefined();
    rerender({ ...initialProps, connecting: true });
    expect(result.current.control!.disabled).toBe(true);
    act(() => result.current.control!.onChange(true));
    expect(result.current.control!.enabled).toBe(false);
  });
});
