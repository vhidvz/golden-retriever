// Frame URLs and the decoded-frame cache. A baked film is a folder per set and clip of
// numbered WebP frames; the canvas asks for the URL of one frame and draws the decoded bitmap.
// The cache is an LRU capped in decoded bytes (width × height × 4), so a long session cannot
// grow the renderer's memory without bound. The loader is injectable: the tests use a plain
// counter, the app fetches and decodes a bitmap.
//
// Plain TypeScript with relative imports only: the unit test runs it without Nuxt.

/** The decoded frames a cache holds: an ImageBitmap, or a test stand-in that reports `bytes`. */
export type FrameImage = ImageBitmap & { bytes?: number };

/** One frame URL to a decoded image. It rejects for a missing or undecodable frame. */
export type FrameLoader = (url: string) => Promise<FrameImage>;

/** The decoded-frame memory cap the design allows (96 MB). */
export const FRAME_CACHE_BYTES = 96 * 1024 * 1024;

export interface FrameCacheOptions {
  /** The cap in decoded bytes; production uses FRAME_CACHE_BYTES. */
  maxBytes: number;
  load: FrameLoader;
}

interface Entry {
  image: FrameImage;
  bytes: number;
}

/** The URL of one numbered frame below `base`, e.g. `/dog/g09/walk/007.webp`. */
export function assetUrl(base: string, setId: string, clip: string, frame: number): string {
  return `${base}/${setId}/${clip}/${String(frame).padStart(3, "0")}.webp`;
}

/** A frame's decoded size: what the loader reports, or the RGBA bitmap's width × height. */
function decodedBytes(image: FrameImage): number {
  if (typeof image.bytes === "number") return image.bytes;
  return image.width * image.height * 4;
}

/**
 * A bounded LRU of decoded frames, keyed by URL. A hit makes the frame the most recently
 * used; a new frame evicts the least recently used ones until it fits. A frame larger than
 * the whole cap is still returned to its caller but is not kept. A failed load is not
 * remembered, so the next request asks the loader again.
 */
export class FrameCache {
  private readonly maxBytes: number;
  private readonly load: FrameLoader;
  /** Insertion order is the LRU order: the first entry is the next to evict. */
  private readonly frames = new Map<string, Entry>();
  /** Requests in flight, so a frame loop asking every tick loads one picture once. */
  private readonly pending = new Map<string, Promise<FrameImage>>();
  private total = 0;

  constructor(options: FrameCacheOptions) {
    this.maxBytes = options.maxBytes;
    this.load = options.load;
  }

  /** Whether the decoded frame is currently held. A pending load is not a hit. */
  has(url: string): boolean {
    return this.frames.has(url);
  }

  /** The decoded frame without touching the LRU or starting a load. */
  peek(url: string): FrameImage | undefined {
    return this.frames.get(url)?.image;
  }

  /** The decoded bytes currently held, for tests and diagnostics. */
  get bytes(): number {
    return this.total;
  }

  /** The decoded frame, loading it once when needed. Rejects when the loader does. */
  async get(url: string): Promise<FrameImage> {
    const hit = this.frames.get(url);
    if (hit) {
      // A hit is the most recently used: reinsert it at the end of the Map's order.
      this.frames.delete(url);
      this.frames.set(url, hit);
      return hit.image;
    }
    const inFlight = this.pending.get(url);
    if (inFlight) return inFlight;

    const request = this.load(url).then(
      (image) => {
        this.pending.delete(url);
        this.remember(url, image);
        return image;
      },
      (error: unknown) => {
        this.pending.delete(url);
        throw error;
      },
    );
    this.pending.set(url, request);
    return request;
  }

  /** Evict least-recently-used frames until `bytes` more decoded bytes fit under the cap. */
  evictToFit(bytes: number): void {
    for (const [url, entry] of this.frames) {
      if (this.total + bytes <= this.maxBytes) return;
      this.frames.delete(url);
      this.total -= entry.bytes;
    }
  }

  private remember(url: string, image: FrameImage): void {
    const bytes = decodedBytes(image);
    // A zero-sized or oversized frame cannot be kept: it would evict everything and still
    // not fit. The caller has the image; the next request simply loads it again.
    if (!(bytes > 0) || bytes > this.maxBytes) return;
    this.evictToFit(bytes);
    this.frames.set(url, { image, bytes });
    this.total += bytes;
  }
}

/** The production loader: fetch the picture and decode it off the main thread. */
export async function fetchFrame(url: string): Promise<FrameImage> {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`frame ${url}: HTTP ${response.status}`);
  const blob = await response.blob();
  return (await createImageBitmap(blob)) as FrameImage;
}

/** The cache the canvas uses: the 96 MB production cap and the network loader. */
export function createFrameCache(): FrameCache {
  return new FrameCache({ maxBytes: FRAME_CACHE_BYTES, load: fetchFrame });
}
