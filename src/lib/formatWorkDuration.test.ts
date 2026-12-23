import { describe, expect, it } from "vitest";
import {
  workTiming,
  formatWorkDuration,
  resolveWorkDurationSec,
} from "./formatWorkDuration";

describe("formatWorkDuration", () => {
  it("formats seconds under a minute (en)", () => {
    expect(formatWorkDuration(0, "en")).toBe("0s");
    expect(formatWorkDuration(1, "en")).toBe("1s");
    expect(formatWorkDuration(38, "en")).toBe("38s");
    expect(formatWorkDuration(59, "en")).toBe("59s");
  });

  it("formats minutes + seconds like Grok web (en)", () => {
    expect(formatWorkDuration(60, "en")).toBe("1m");
    expect(formatWorkDuration(62, "en")).toBe("1m 2s");
    expect(formatWorkDuration(125, "en")).toBe("2m 5s");
  });

  it("formats hours (en)", () => {
    expect(formatWorkDuration(3600, "en")).toBe("1h");
    expect(formatWorkDuration(3661, "en")).toBe("1h 1m 1s");
    expect(formatWorkDuration(3720, "en")).toBe("1h 2m");
  });

  it("formats Chinese N分N秒 style", () => {
    expect(formatWorkDuration(4, "zh")).toBe("4秒");
    expect(formatWorkDuration(60, "zh")).toBe("1分");
    expect(formatWorkDuration(69, "zh")).toBe("1分9秒");
    expect(formatWorkDuration(125, "zh")).toBe("2分5秒");
    expect(formatWorkDuration(3661, "zh")).toBe("1小时1分1秒");
    expect(formatWorkDuration(69, "zh-TW")).toBe("1分9秒");
    expect(formatWorkDuration(3661, "zh-TW")).toBe("1小時1分1秒");
  });
});

describe("workTiming", () => {
  const at = (sec: number) => new Date(1_800_000_000_000 + sec * 1000).toISOString();
  const child = (end: number, durationMs: number) => ({
    createdAt: at(end),
    fleetHint: { durationMs },
  });

  it("orders tool timestamps and only includes the assistant in the turn span", () => {
    const tools = [{ createdAt: at(38) }, {}, { createdAt: at(0) }];
    expect(workTiming(tools)).toEqual({ earliestMs: Date.parse(at(0)), durationSec: 38 });
    expect(workTiming(tools, at(40)).durationSec).toBe(40);
  });

  it("does not invent a duration from a single stamp or clock skew", () => {
    expect(workTiming([])).toEqual({ earliestMs: null, durationSec: null });
    expect(workTiming([{ createdAt: at(0) }]).durationSec).toBeNull();
    expect(workTiming([{ createdAt: at(0) }], at(90_000)).durationSec).toBeNull();
  });

  it("spans parallel, overlapping and sequential children without adding overlaps", () => {
    const pair = [child(30.281, 30_172), child(30.271, 30_160)];
    expect(workTiming(pair).durationSec).toBe(30);
    expect(workTiming(pair, at(30.29)).durationSec).toBe(30);
    expect(workTiming([child(30, 30_000), child(45, 30_000)]).durationSec).toBe(45);
    expect(workTiming([child(60, 30_000), child(30, 30_000)]).durationSec).toBe(60);
  });

  it("does not subtract the runtime from a live start timestamp", () => {
    const live = { ...child(0, 30_000), completedAt: at(30) };
    expect(workTiming([live], at(30))).toEqual({ earliestMs: Date.parse(at(0)), durationSec: 30 });
  });

  it("preserves measured durations even with missing or implausible dates", () => {
    expect(workTiming([{ fleetHint: { durationMs: 31_500 } }]).durationSec).toBe(31);
    expect(workTiming([child(31, 31_500)], at(99_000)).durationSec).toBe(31);
    expect(workTiming([child(10, Number.NaN)]).durationSec).toBeNull();
    expect(workTiming([child(10, -3)]).durationSec).toBeNull();
  });
});

describe("resolveWorkDurationSec", () => {
  it("takes the larger of short live timer and tool-span history", () => {
    // Trailing phase often freezes liveSec at a few seconds while journal
    // tools span a full minute — never hide the real span.
    expect(resolveWorkDurationSec({ liveSec: 4, historySec: 69 })).toBe(69);
    expect(resolveWorkDurationSec({ liveSec: 90, historySec: 69 })).toBe(90);
  });

  it("falls back to whichever side is present", () => {
    expect(resolveWorkDurationSec({ liveSec: 12, historySec: null })).toBe(12);
    expect(resolveWorkDurationSec({ liveSec: null, historySec: 45 })).toBe(45);
    expect(resolveWorkDurationSec({ liveSec: null, historySec: null })).toBe(
      null,
    );
  });
});
