import { afterEach, describe, expect, it, vi } from "vitest";
import {
  FILE_RESOLVE_MAX_KEYS,
  FILE_RESOLVE_MISS_TTL_MS,
  getCachedFileResolve,
  resetFilePathResolveCacheForTests,
  setCachedFileResolve,
} from "./filePathResolveCache";

afterEach(() => {
  resetFilePathResolveCacheForTests();
  vi.useRealTimers();
});

describe("chat file resolve cache", () => {
  it("allows a new probe after a brief miss even if a card remounts repeatedly", () => {
    vi.useFakeTimers();
    setCachedFileResolve("src/new.ts", "/repo", null);
    vi.advanceTimersByTime(FILE_RESOLVE_MISS_TTL_MS - 1);
    expect(getCachedFileResolve("src/new.ts", "/repo")).toBeNull();
    vi.advanceTimersByTime(1);
    expect(getCachedFileResolve("src/new.ts", "/repo")).toBeUndefined();
    setCachedFileResolve("src/new.ts", "/repo", "/repo/src/new.ts");
    vi.advanceTimersByTime(10_000);
    expect(getCachedFileResolve(" src/new.ts ", "/repo")).toBe("/repo/src/new.ts");
    expect(getCachedFileResolve("src/new.ts", "/other")).toBeUndefined();
    expect(getCachedFileResolve("/repo/src/new.ts")).toBe("/repo/src/new.ts");
  });

  it("isolates misses and absolute aliases by SSH host, including local paths", () => {
    const path = "src/index.ts";
    const abs = "/repo/src/index.ts";
    setCachedFileResolve(path, "/repo", abs, " remote-a ");
    expect(getCachedFileResolve(abs, "/repo", "remote-a")).toBe(abs);
    expect(getCachedFileResolve(abs, null, "remote-a")).toBe(abs);
    expect(getCachedFileResolve(abs, "/repo")).toBeUndefined();
    expect(getCachedFileResolve(abs)).toBeUndefined();
    expect(getCachedFileResolve(abs, null, "remote-b")).toBeUndefined();
    setCachedFileResolve(path, "/repo", null, "remote-b");
    setCachedFileResolve(path, "/repo", "/local/src/index.ts", " ");
    expect(getCachedFileResolve(path, "/repo", "remote-b")).toBeNull();
    expect(getCachedFileResolve(path, "/repo", "remote-a")).toBe(abs);
    expect(getCachedFileResolve(path, "/repo")).toBe("/local/src/index.ts");
  });

  it("caps all keys including absolute aliases and evicts the least recently read", () => {
    vi.useFakeTimers();
    setCachedFileResolve("src/hot.ts", "/repo", "/repo/src/hot.ts");
    for (let i = 3; i < FILE_RESOLVE_MAX_KEYS; i++) {
      setCachedFileResolve("missing/" + i, "/repo", null);
    }
    expect(getCachedFileResolve("src/hot.ts", "/repo")).toBe("/repo/src/hot.ts");
    setCachedFileResolve("missing/next", "/repo", null);
    expect(getCachedFileResolve("/repo/src/hot.ts", "/repo")).toBeUndefined();
    expect(getCachedFileResolve("/repo/src/hot.ts")).toBe("/repo/src/hot.ts");
    expect(getCachedFileResolve("src/hot.ts", "/repo")).toBe("/repo/src/hot.ts");
    expect(getCachedFileResolve("missing/next", "/repo")).toBeNull();
  });
});
