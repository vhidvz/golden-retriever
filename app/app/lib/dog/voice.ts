// The voice: recorded dog sounds, never a human voice. `index.json` is committed and names
// every take of each kind (regenerate it with `node tools/sounds/index.mjs`); a take is
// fetched and decoded once, then played through a gain and a slight playback-rate rise set by
// the event's intensity. The recorded puppy takes (`<kind>_pup`) stand in while he is young,
// exactly as recorded, without a pitch rise.
//
// The player owns no clock and no loop: it is called from the overlay's event listener and
// never blocks the drawing. A context the browser keeps suspended is simply silent.

import recordings from "../../../public/sounds/index.json";

/** The recording index: kind → take filenames. */
export type SoundIndex = Record<string, string[]>;

/** The committed index, generated from `public/sounds` (see SOURCES.md). */
const SOUNDS: SoundIndex = recordings;

/** An intensity maps onto this gain range, in decibels (the recorded takes are levelled). */
const SOFTEST_DB = -24;
const LOUDEST_DB = -9;

/** Below this growth he is a puppy, and the recorded puppy takes are used when there are any. */
const PUP_GROWTH = 0.4;

/** The playback-rate swing across intensity for an adult take: ±4% (0.96 to 1.04). */
const PITCH_SPAN = 0.08;

/** An intensity clamped to 0..1 as a linear gain between `SOFTEST_DB` and `LOUDEST_DB`. */
function gainOf(intensity: number): number {
  const level = Number.isFinite(intensity) ? Math.min(1, Math.max(0, intensity)) : 0.5;
  return 10 ** ((SOFTEST_DB + (LOUDEST_DB - SOFTEST_DB) * level) / 20);
}

/** The playback rate for a take: a slight rise with intensity, exactly 1.0 for a puppy take. */
function rateOf(intensity: number, pup: boolean): number {
  if (pup) return 1;
  const level = Number.isFinite(intensity) ? Math.min(1, Math.max(0, intensity)) : 0.5;
  return 1 + (level - 0.5) * PITCH_SPAN;
}

/** A shuffled copy (Fisher–Yates); the caller's array is left alone. */
function shuffled<T>(items: readonly T[]): T[] {
  const copy = [...items];
  for (let i = copy.length - 1; i > 0; i -= 1) {
    const j = Math.floor(Math.random() * (i + 1));
    [copy[i], copy[j]] = [copy[j]!, copy[i]!];
  }
  return copy;
}

/**
 * Plays one take of a `vocalize` kind. A kind with no recordings is silent; so is a silenced
 * player. The same take is not played twice running for a kind, and a take that fails to
 * load falls through to the next one rather than leaving him silent.
 */
export class DogVoice {
  private readonly loader: (url: string) => Promise<AudioBuffer>;
  private readonly audio: AudioContext;
  private readonly sounds: SoundIndex;
  /** Kind (with `_pup` when it applies) → the take played last, or reserved for a pending one. */
  private readonly last = new Map<string, string>();
  /** Sources still sounding, stopped by `silence()`. */
  private readonly playing = new Set<AudioBufferSourceNode>();
  private silenced = false;

  constructor(
    load: (url: string) => Promise<AudioBuffer>,
    audio: AudioContext,
    sounds: SoundIndex = SOUNDS,
  ) {
    this.loader = load;
    this.audio = audio;
    this.sounds = sounds;
  }

  /**
   * Make a sound. `intensity` is clamped to 0..1 and sets the gain; `growth` below 0.4
   * prefers the recorded puppy takes. Returns at once; the fetch and the play are async.
   */
  say(kind: string, intensity: number, growth: number): void {
    if (this.silenced) return;
    const group = this.groupFor(kind, growth);
    const takes = this.sounds[group];
    if (takes === undefined || takes.length === 0) return;

    // The last take goes to the end, so every other recording is tried first; with a single
    // take it still plays (the repetition is the only sound he has of that kind).
    const last = this.last.get(group);
    const rest = takes.filter((take) => take !== last);
    const order = last === undefined || rest.length === takes.length
      ? shuffled(rest)
      : [...shuffled(rest), last];
    const first = order[0];
    if (first === undefined) return;

    // Reserve the take now: two events in the same tick must not land on the same recording.
    // `play` corrects the reservation when a take fails to load and the next one is heard.
    this.last.set(group, first);
    void this.play(group, order, intensity);
  }

  /** Stop every recording still sounding and refuse new ones until `resume()`. */
  silence(): void {
    this.silenced = true;
    for (const source of this.playing) {
      try {
        source.stop();
      } catch {
        // The source already ended; the end handler has cleaned it up.
      }
    }
    this.playing.clear();
  }

  /** Allow sound again after the state that silenced him has cleared. */
  resume(): void {
    this.silenced = false;
  }

  private groupFor(kind: string, growth: number): string {
    const pup = `${kind}_pup`;
    if (growth < PUP_GROWTH && (this.sounds[pup]?.length ?? 0) > 0) return pup;
    return kind;
  }

  private async play(group: string, order: readonly string[], intensity: number): Promise<void> {
    for (const take of order) {
      let buffer: AudioBuffer;
      try {
        buffer = await this.loader(`sounds/${take}`);
      } catch {
        continue;
      }
      if (this.silenced) return;
      try {
        this.start(buffer, intensity, group);
      } catch {
        // A context closed with the window (or an engine refusing a source): stay silent.
        return;
      }
      this.last.set(group, take); // what he actually heard
      return;
    }
    // Nothing loaded, so the reservation is not a take he heard; do not shun it next time.
    if (this.last.get(group) === order[0]) this.last.delete(group);
  }

  private start(buffer: AudioBuffer, intensity: number, group: string): void {
    const source = this.audio.createBufferSource();
    source.buffer = buffer;
    // An adult take rises a little in pitch with intensity (the previous player did); a
    // recorded puppy take stands exactly as recorded, without the rise.
    source.playbackRate.value = rateOf(intensity, group.endsWith("_pup"));
    const gain = this.audio.createGain();
    gain.gain.value = gainOf(intensity);
    source.connect(gain);
    gain.connect(this.audio.destination);
    source.onended = () => {
      this.playing.delete(source);
      try {
        source.disconnect();
        gain.disconnect();
      } catch {
        // A context torn down with the overlay may refuse the disconnect.
      }
    };
    this.playing.add(source);
    source.start();
  }
}

/**
 * The production loader: fetch a recording once, decode it once, and keep the buffer. A
 * failed fetch is forgotten, so a later sound may retry it.
 */
export function createSoundLoader(
  audio: AudioContext,
  fetcher: typeof fetch = fetch,
): (url: string) => Promise<AudioBuffer> {
  const decoded = new Map<string, Promise<AudioBuffer>>();
  return (url) => {
    const cached = decoded.get(url);
    if (cached !== undefined) return cached;
    const pending = (async () => {
      const response = await fetcher(url);
      if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`);
      return audio.decodeAudioData(await response.arrayBuffer());
    })();
    decoded.set(url, pending);
    void pending.catch(() => decoded.delete(url));
    return pending;
  };
}
