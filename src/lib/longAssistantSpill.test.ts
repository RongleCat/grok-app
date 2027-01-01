import { describe, expect, it, beforeEach } from "vitest";
import {
  LONG_ASSISTANT_PREVIEW_CHARS,
  LONG_ASSISTANT_SPILL_CHARS,
  clearSpillPathCache,
  getCachedSpillPath,
  hugePlainTextFileName,
  hugePlainTextToFile,
  longAssistantEnding,
  previewLongAssistant,
  safeSpillFileStem,
  resolveSpillPath,
  shouldSpillHugePlainText,
  shouldSpillLongAssistant,
  spillCacheKey,
  utf8ToBase64,
} from "./longAssistantSpill";

describe("longAssistantSpill", () => {
  beforeEach(() => {
    clearSpillPathCache();
  });

  it("does not spill short replies on Windows", () => {
    expect(shouldSpillLongAssistant(0, "win")).toBe(false);
    expect(
      shouldSpillLongAssistant(LONG_ASSISTANT_SPILL_CHARS - 1, "win"),
    ).toBe(false);
  });

  it("never auto-spills macOS or Linux (keep existing full markdown)", () => {
    const huge = LONG_ASSISTANT_SPILL_CHARS + 50_000;
    expect(shouldSpillLongAssistant(huge, "mac")).toBe(false);
    expect(shouldSpillLongAssistant(huge, "linux")).toBe(false);
    expect(shouldSpillLongAssistant(huge, "other")).toBe(false);
  });

  it("spills at the character threshold only on Windows", () => {
    expect(shouldSpillLongAssistant(LONG_ASSISTANT_SPILL_CHARS, "win")).toBe(
      true,
    );
    expect(
      shouldSpillLongAssistant(LONG_ASSISTANT_SPILL_CHARS + 50_000, "win"),
    ).toBe(true);
  });

  it("preview is shorter than a spilling body and snaps to a newline", () => {
    const head = "alpha\nbeta\n";
    const rest = "x".repeat(LONG_ASSISTANT_SPILL_CHARS);
    const src = head + rest;
    const preview = previewLongAssistant(src, 20);
    expect(preview.length).toBeLessThan(src.length);
    expect(preview.endsWith("\n")).toBe(true);
    expect(preview.startsWith("alpha")).toBe(true);
    expect(preview.includes("beta")).toBe(true);
  });

  it("preview default width stays far below the spill threshold", () => {
    const src = "n".repeat(LONG_ASSISTANT_SPILL_CHARS);
    const preview = previewLongAssistant(src);
    expect(preview.length).toBeLessThanOrEqual(LONG_ASSISTANT_PREVIEW_CHARS + 1);
    expect(preview.length).toBeLessThan(LONG_ASSISTANT_SPILL_CHARS);
  });

  it("avoids splitting a UTF-16 pair at the head of the preview", () => {
    expect(previewLongAssistant("甲乙🎉后文", 3)).toBe("甲乙\n");
  });

  describe("plain-text ending", () => {
    const log = "Round 1 build log\r\n\r\n```text\r\n" + "构建中\r\n".repeat(20_000);
    it("keeps only the short conclusion after a huge fenced log", () => {
      expect(longAssistantEnding(log + "```\r\n\r\nRound 1 ready\r\n   \n")).toBe("Round 1 ready");
      expect(longAssistantEnding(log + "~~~\n完成\n\n下一步")).toBe("完成\n\n下一步");
      expect(longAssistantEnding("尚未通过\n" + log + "```\n通过")).toBe("通过");
      expect(longAssistantEnding("甲".repeat(799) + "🎉" + "\n".repeat(9000))).toBe("🎉");
    });
    it("does not duplicate the opening, a closed code block or a whitespace-only ending", () => {
      expect(longAssistantEnding("简短回复")).toBe("");
      expect(longAssistantEnding("重复".repeat(5000))).toBe("");
      expect(longAssistantEnding(log + "```\n  ")).toBe("");
      expect(longAssistantEnding(log + "```\nRound 1 build log")).toBe("");
      expect(longAssistantEnding("首段" + "\n ".repeat(9000))).toBe("");
    });
    it("keeps at most four lines and avoids partial earlier lines", () => {
      expect(longAssistantEnding(log + "a\nb\nc\nd\ne")).toBe("b\nc\nd\ne");
      expect(longAssistantEnding(log + "大".repeat(9000) + "\n✓ 通过")).toBe("✓ 通过");
    });
    it("keeps joined emoji intact when a single line needs clipping", () => {
      const family = "👨‍👩‍👧‍👦";
      const ending = longAssistantEnding(log + family.repeat(200) + " 完成🎉");
      expect(ending.length).toBeLessThanOrEqual(350);
      expect(ending.startsWith("…" + family)).toBe(true);
      expect(ending.replaceAll(family, "")).toBe("… 完成🎉");
    });
  });

  it("utf8ToBase64 round-trips CJK", () => {
    const src = "全文已保存为文本文件";
    const b64 = utf8ToBase64(src);
    const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
    expect(new TextDecoder().decode(bytes)).toBe(src);
  });

  it("distinguishes edits anywhere in the body and ids containing separators", async () => {
    const edge = "a".repeat(8_000);
    const key = spillCacheKey("a:b", edge + "甲" + edge);
    await resolveSpillPath(key, async () => "original.txt");
    expect(getCachedSpillPath(key)).toBe("original.txt");
    expect(getCachedSpillPath(spillCacheKey("a:b", edge + "乙" + edge))).toBeUndefined();
    expect(spillCacheKey("a:b", "c")).not.toBe(spillCacheKey("a", ":bc"));
  });

  it("retains recently reused replies when the 64-entry cache fills", async () => {
    const key = (n: number) => spillCacheKey(String(n), "x".repeat(8000));
    for (let i = 0; i < 64; i++) {
      await resolveSpillPath(key(i), async () => i + ".txt");
    }
    expect(await resolveSpillPath(key(0), async () => "new.txt")).toBe("0.txt");
    await resolveSpillPath(key(64), async () => "64.txt");
    expect(getCachedSpillPath(key(0))).toBe("0.txt");
    expect(getCachedSpillPath(key(1))).toBeUndefined();
    expect(getCachedSpillPath(key(64))).toBe("64.txt");
  });

  it("bounds retained text and returns oversize paths without caching them", async () => {
    const half = "中".repeat(512 * 1024);
    const a = spillCacheKey("a", half);
    const b = spillCacheKey("b", half);
    const huge = spillCacheKey("c", half + half);
    await resolveSpillPath(a, async () => "a.txt");
    await resolveSpillPath(b, async () => "b.txt");
    expect(getCachedSpillPath(a)).toBeUndefined();
    expect(await resolveSpillPath(huge, async () => "huge.txt")).toBe("huge.txt");
    expect(getCachedSpillPath(huge)).toBeUndefined();
    expect(getCachedSpillPath(b)).toBe("b.txt");
  });

  it("never caches an empty host response or a failed write", async () => {
    const key = spillCacheKey("id", "text");
    await expect(resolveSpillPath(key, async () => { throw Error("failed"); }))
      .rejects.toThrow("failed");
    expect(await resolveSpillPath(key, async () => "")).toBe("");
    expect(getCachedSpillPath(key)).toBeUndefined();
    expect(await resolveSpillPath(key, async () => "ok.txt")).toBe("ok.txt");
  });

  it("names the paste file from the first line", () => {
    expect(
      hugePlainTextFileName("const Version = '2026-08-17'\nmore"),
    ).toBe("const Version = '2026-08-17'.txt");
  });

  it("turns huge clipboard text into a text File", () => {
    const f = hugePlainTextToFile("hello-world", "paste.txt");
    expect(f.name).toBe("paste.txt");
    expect(f.type).toBe("text/plain");
    expect(f.size).toBeGreaterThan(0);
    expect(shouldSpillHugePlainText(LONG_ASSISTANT_SPILL_CHARS, "win")).toBe(
      true,
    );
    expect(shouldSpillHugePlainText(LONG_ASSISTANT_SPILL_CHARS, "mac")).toBe(
      false,
    );
  });

  it("sanitizes the file stem", () => {
    expect(safeSpillFileStem("msg/../evil id!")).toBe("assistant-msgevilid");
    expect(safeSpillFileStem("")).toBe("assistant-reply");
  });
});
