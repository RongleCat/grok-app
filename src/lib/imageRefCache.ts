/** Limits apply to references retained across remounts, never to the files. */
export const IMAGE_REF_CACHE_MAX_KEYS = 512;
export const IMAGE_REF_CACHE_MAX_CHARS = 512 * 1024;
export const IMAGE_REF_MAX_LENGTH = 8192;

export function cacheableImageRef(ref: string): boolean {
  return ref.length <= IMAGE_REF_MAX_LENGTH && !/^\s*(?:data|blob):/i.test(ref);
}

/** LRU for resolved image paths and thumbnail URLs. Count UTF-16 code units
 * across both keys and values, including percent-encoded local paths. */
export class ImageRefCache<T> {
  private readonly entries = new Map<string, { value: T; chars: number }>();
  private chars = 0;

  constructor(private readonly refs: (value: T) => readonly string[]) {}

  get(key: string): T | undefined {
    const entry = this.entries.get(key);
    if (!entry) return undefined;
    this.entries.delete(key);
    this.entries.set(key, entry);
    return entry.value;
  }

  set(key: string, value: T): T {
    this.delete(key);
    if (!key || !cacheableImageRef(key)) return value;
    let chars = key.length;
    for (const ref of this.refs(value)) {
      if (!cacheableImageRef(ref)) return value;
      chars += ref.length;
    }
    this.entries.set(key, { value, chars });
    this.chars += chars;
    while (this.entries.size > IMAGE_REF_CACHE_MAX_KEYS || this.chars > IMAGE_REF_CACHE_MAX_CHARS) {
      const oldest = this.entries.keys().next().value;
      if (oldest === undefined) break;
      this.delete(oldest);
    }
    return value;
  }

  delete(key: string): void {
    const entry = this.entries.get(key);
    if (entry) {
      this.chars -= entry.chars;
      this.entries.delete(key);
    }
  }

  clear(): void {
    this.entries.clear();
    this.chars = 0;
  }
}
