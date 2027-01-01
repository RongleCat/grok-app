import { describe, expect, it, beforeEach } from "vitest";
import {
  IMAGE_ASPECT_CACHE_MAX,
  IMAGE_ASPECT_CACHE_STORAGE_KEY,
  flushImageAspectCache,
  getImageAspect,
  imageAspectBasenameKey,
  imageAspectCacheKey,
  resetImageAspectCacheForTests,
  setImageAspect,
  type ImageAspectStorage,
} from "./imageAspectCache";
import { IMAGE_REF_MAX_LENGTH } from "./imageRefCache";

function memStorage(): ImageAspectStorage & { data: Map<string, string> } {
  const data = new Map<string, string>();
  return {
    data,
    getItem: (k) => data.get(k) ?? null,
    setItem: (k, v) => {
      data.set(k, v);
    },
  };
}

beforeEach(() => {
  resetImageAspectCacheForTests();
});

describe("imageAspectCacheKey", () => {
  it("prefers absolute path over media URL", () => {
    const path = "/Users/me/out/shot.png";
    const url =
      "http://127.0.0.1:54321/v1/media?t=abc&p=" +
      encodeURIComponent(path);
    expect(imageAspectCacheKey(url, path)).toBe(path);
  });

  it("extracts path from loopback media query", () => {
    const path = "/Users/me/a.jpg";
    const url =
      "http://127.0.0.1:9/v1/media?t=tok&p=" + encodeURIComponent(path);
    expect(imageAspectCacheKey(url)).toBe(path);
  });

  it("normalizes windows backslashes", () => {
    expect(imageAspectCacheKey("C:\\Users\\x\\a.png")).toBe(
      "C:/Users/x/a.png",
    );
  });

  it("keeps %-encoded path segments (agent-home sessions/%2F… dirs) intact", () => {
    // The p= value is already decoded once by URLSearchParams; a second decode
    // would turn `%2F` into `/` and never match the real on-disk path.
    const path =
      "/Users/me/Library/Application Support/app/agent-home/sessions/%2FUsers%2Fme%2Fproj/019f/images/1.jpg";
    const url =
      "http://127.0.0.1:9/v1/media?t=tok&p=" + encodeURIComponent(path);
    expect(imageAspectCacheKey(url)).toBe(path);
  });

  it("fused t:/… query keys are not treated as local cache keys", () => {
    expect(imageAspectCacheKey("t:/Users/me/pic.png")).toBe(
      "t:/Users/me/pic.png",
    );
  });
});

describe("get/setImageAspect", () => {
  it("skips oversized aliases on write and when loading an old cache", () => {
    const storage = memStorage();
    const long = "/tmp/" + "x".repeat(IMAGE_REF_MAX_LENGTH) + ".jpg";
    storage.setItem(IMAGE_ASPECT_CACHE_STORAGE_KEY, JSON.stringify({
      v: 1, e: { [long]: { ar: 3, ts: 2 } },
    }));
    setImageAspect(long, "/tmp/card.jpg", 2, [long], storage);
    flushImageAspectCache(storage);
    expect(getImageAspect("/tmp/card.jpg", undefined, storage)).toBe(2);
    expect(storage.getItem(IMAGE_ASPECT_CACHE_STORAGE_KEY)).not.toContain("x".repeat(100));
  });

  it("keeps inline image bytes out of cache keys and still caches a stable path", () => {
    const s = memStorage();
    const data = "data:image/png;base64,QUJDRA==";
    setImageAspect(data, undefined, 2, ["png;base64,QUJDRA=="], s);
    setImageAspect("blob:preview", undefined, 1, [], s);
    expect(getImageAspect(data, undefined, s)).toBeNull();
    setImageAspect(data, "/images/new.png", 3, [], s);
    flushImageAspectCache(s);
    const raw = s.getItem(IMAGE_ASPECT_CACHE_STORAGE_KEY);
    expect(raw).not.toContain("QUJDRA==");
    expect(raw).not.toContain("blob:preview");
    resetImageAspectCacheForTests();
    expect(getImageAspect(data, "/images/new.png", s)).toBe(3);
  });

  it("bounds memory during continuous writes before the persistence timer fires", () => {
    const s = memStorage();
    for (let i = 0; i < IMAGE_ASPECT_CACHE_MAX; i++) {
      setImageAspect("/image-" + i, undefined, 1, [], s);
    }
    setImageAspect("/image-0", undefined, 2, [], s);
    setImageAspect("/latest.png", undefined, 3, [], s);
    expect(s.data.size).toBe(0);
    expect(getImageAspect("/image-1", undefined, s)).toBeNull();
    expect(getImageAspect("/image-2", undefined, s)).toBeNull();
    expect(getImageAspect("/image-0", undefined, s)).toBe(2);
    expect(getImageAspect("latest.png", undefined, s)).toBe(3);
    flushImageAspectCache(s);
    const saved = JSON.parse(s.getItem(IMAGE_ASPECT_CACHE_STORAGE_KEY)!);
    expect(Object.keys(saved.e)).toHaveLength(IMAGE_ASPECT_CACHE_MAX);
  });

  it("hydrates only the newest valid entries, even from an oversized v1 cache", () => {
    const s = memStorage();
    const e = Object.fromEntries(
      Array.from({ length: IMAGE_ASPECT_CACHE_MAX + 1 }, (_, i) => [
        "/old-" + i, { ar: 1, ts: IMAGE_ASPECT_CACHE_MAX - i },
      ]),
    );
    e["/invalid"] = { ar: -1, ts: 9999 };
    s.setItem(IMAGE_ASPECT_CACHE_STORAGE_KEY, JSON.stringify({ v: 1, e }));
    expect(getImageAspect("/old-" + IMAGE_ASPECT_CACHE_MAX, undefined, s)).toBeNull();
    expect(getImageAspect("/old-0", undefined, s)).toBe(1);
    const oldest = "/old-" + (IMAGE_ASPECT_CACHE_MAX - 1);
    expect(getImageAspect(oldest, undefined, s)).toBe(1);
    setImageAspect("/new", undefined, 2, [], s);
    expect(getImageAspect(oldest, undefined, s)).toBeNull();
  });

  it("returns null when empty", () => {
    const s = memStorage();
    expect(getImageAspect("/nope.png", undefined, s)).toBeNull();
  });

  it("stores and reads by path; media URL hits same entry", () => {
    const s = memStorage();
    const path = "/Users/me/img.png";
    setImageAspect(path, path, 1.5, [], s);
    flushImageAspectCache(s);
    expect(getImageAspect(path, path, s)).toBeCloseTo(1.5);
    const url =
      "http://127.0.0.1:1/v1/media?t=x&p=" + encodeURIComponent(path);
    expect(getImageAspect(url, undefined, s)).toBeCloseTo(1.5);
  });

  it("survives rehydrate from storage", () => {
    const s = memStorage();
    const path = "/tmp/x.webp";
    setImageAspect(path, path, 0.75, [], s);
    flushImageAspectCache(s);
    resetImageAspectCacheForTests();
    expect(getImageAspect(path, path, s)).toBeCloseTo(0.75);
  });

  it("ignores invalid ratios", () => {
    const s = memStorage();
    setImageAspect("/a.png", "/a.png", 0, [], s);
    setImageAspect("/a.png", "/a.png", NaN, [], s);
    expect(getImageAspect("/a.png", "/a.png", s)).toBeNull();
  });

  it("stores a basename alias so tick citations hit the same occupancy box", () => {
    const s = memStorage();
    const path = "/Users/ronglecat/Documents/workspace/grok/puppy-soda-pixel.png";
    setImageAspect(path, path, 1.2, [], s);
    flushImageAspectCache(s);
    expect(imageAspectBasenameKey(path)).toBe("bn:puppy-soda-pixel.png");
    expect(getImageAspect("puppy-soda-pixel.png", undefined, s)).toBeCloseTo(
      1.2,
    );
    expect(
      getImageAspect("puppy-soda-pixel.png", "puppy-soda-pixel.png", s),
    ).toBeCloseTo(1.2);
  });
});
