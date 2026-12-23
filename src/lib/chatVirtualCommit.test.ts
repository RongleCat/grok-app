import { describe, expect, it } from "vitest";
import { planChatVirtualWindowCommit } from "./chatVirtualCommit";
import { cumulativeOffsets, type ChatVirtualWindow } from "./chatVirtualList";

function win(
  partial: Partial<ChatVirtualWindow> & Pick<ChatVirtualWindow, "start" | "end">,
): ChatVirtualWindow {
  return {
    paddingTop: 0,
    paddingBottom: 0,
    totalHeight: 0,
    richStart: partial.start,
    richEnd: partial.end,
    ...partial,
  };
}

describe("planChatVirtualWindowCommit", () => {
  it("stops scheduling idle frames once the retained rows cover the target", () => {
    const count = 80;
    const offsets = cumulativeOffsets(count, () => 100);
    const next = win({ start: 5, end: 60, richStart: 22, richEnd: 34, totalHeight: 8000 });
    const plan = (committed: ChatVirtualWindow) => planChatVirtualWindowCommit({
      next, committed, offsets, count, viewTop: 2600, viewBottom: 3000,
      pinToBottom: false, freezeRich: false, scrollTopWasWritten: false,
    });
    // Keep a couple of extra rows at the start; hydrate the missing end
    // in batches, then let the animation frame queue drain.
    const first = plan({ ...next, richStart: 20, richEnd: 30 });
    expect(first.needsFollowUp).toBe(true);
    const last = plan(first.window);
    expect(last.window.richStart).toBe(20);
    expect(last.window.richEnd).toBe(34);
    expect(last.needsFollowUp).toBe(false);
    expect(plan(last.window).needsFollowUp).toBe(false);
    expect(plan({ ...next, richEnd: 36 }).needsFollowUp).toBe(false);
  });

  it("keeps a viewport hole on the urgent lane", () => {
    const count = 80;
    const offsets = cumulativeOffsets(count, () => 100);
    const planned = planChatVirtualWindowCommit({
      next: win({
        start: 20,
        end: 50,
        richStart: 24,
        richEnd: 36,
        totalHeight: 8000,
        paddingTop: 2000,
        paddingBottom: 3000,
      }),
      committed: win({
        start: 0,
        end: 12,
        richStart: 0,
        richEnd: 8,
        totalHeight: 8000,
      }),
      offsets,
      count,
      viewTop: 2400,
      viewBottom: 3000,
      pinToBottom: false,
      freezeRich: false,
      scrollTopWasWritten: false,
    });
    expect(planned.deferrable).toBe(false);
    expect(planned.window.richStart).toBeLessThanOrEqual(24);
    expect(planned.window.richEnd).toBeGreaterThan(24);
  });

  it("still paints the live viewport while a gesture freezes overscan", () => {
    const count = 80;
    const offsets = cumulativeOffsets(count, () => 100);
    const planned = planChatVirtualWindowCommit({
      next: win({
        start: 20,
        end: 50,
        richStart: 24,
        richEnd: 36,
        totalHeight: 8000,
        paddingTop: 2000,
      }),
      committed: win({
        start: 0,
        end: 12,
        richStart: 0,
        richEnd: 8,
        totalHeight: 8000,
      }),
      offsets,
      count,
      viewTop: 2400,
      viewBottom: 3000,
      pinToBottom: false,
      freezeRich: true,
      scrollTopWasWritten: false,
    });
    expect(planned.window.richStart).toBeLessThanOrEqual(24);
    expect(planned.window.richEnd).toBeGreaterThan(24);
  });
});
