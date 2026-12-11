import { beforeEach, describe, expect, it, vi } from "vitest";
import { createSoundLoader, DogVoice } from "./voice";

// The voice reaches the speakers only through an `AudioContext` and the recordings only
// through its loader, so both are faked here: a play is a recorded entry, and the committed
// index still decides which kinds exist and how many takes each has. A fake loader serves
// fewer takes than the index names, which also proves a take that fails to load falls
// through to the next one instead of leaving him silent.

interface Played {
  name: string;
  gain: number;
  rate: number;
}

interface FakeGain {
  gain: { value: number };
  connect: (target: unknown) => FakeGain;
  disconnect: () => void;
}

interface FakeSource {
  buffer: { name: string } | null;
  onended: (() => void) | null;
  playing: boolean;
  gain: FakeGain | null;
  playbackRate: { value: number };
  connect: (target: FakeGain) => FakeSource;
  start: () => void;
  stop: () => void;
  disconnect: () => void;
}

/** The one fake context; `fakeAudio()` reads as the same object in the constructor and the assertions. */
const audio = {
  state: "running" as AudioContextState,
  destination: {} as AudioDestinationNode,
  played: [] as Played[],
  sources: [] as FakeSource[],
  resume: vi.fn(async () => {}),
  decodeAudioData: vi.fn(async () => ({ duration: 1 }) as unknown as AudioBuffer),
  createGain(): FakeGain {
    const node: FakeGain = {
      gain: { value: 1 },
      connect: () => node,
      disconnect: () => {},
    };
    return node;
  },
  createBufferSource(): FakeSource {
    const source: FakeSource = {
      buffer: null,
      onended: null,
      playing: false,
      gain: null,
      playbackRate: { value: 1 },
      connect(target) {
        source.gain = target;
        return source;
      },
      start() {
        source.playing = true;
        audio.played.push({
          name: source.buffer!.name,
          gain: source.gain!.gain.value,
          rate: source.playbackRate.value,
        });
      },
      stop() {
        source.playing = false;
      },
      disconnect: () => {},
    };
    audio.sources.push(source);
    return source;
  },
};

function fakeAudio(): typeof audio & AudioContext {
  return audio as unknown as typeof audio & AudioContext;
}

/** Serves a decoded take for the named recordings and rejects every other URL. */
function fakeLoader(names: string[]): (url: string) => Promise<AudioBuffer> {
  return (url) => {
    const name = url.replace(/^sounds\//, "").replace(/\.ogg$/, "");
    if (!names.includes(name)) return Promise.reject(new Error(`no recording ${url}`));
    return Promise.resolve({ name } as unknown as AudioBuffer);
  };
}

/** Let every pending load and its play run; the player chains loads through microtasks. */
function settle(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

beforeEach(() => {
  audio.played.length = 0;
  audio.sources.length = 0;
  audio.resume.mockClear();
  audio.decodeAudioData.mockClear();
});

describe("DogVoice", () => {
  it("plays a recorded take, never a human voice, and never repeats the last take", async () => {
    const voice = new DogVoice(fakeLoader(["bark_1", "bark_2"]), fakeAudio());
    voice.say("bark", 0.8, 1);
    await settle();
    voice.say("bark", 0.8, 1);
    await settle();
    const played = fakeAudio().played.map((p) => p.name);
    expect(new Set(played).size).toBe(2); // both takes, in either order
  });

  it("prefers the puppy recordings while he is young", async () => {
    const voice = new DogVoice(fakeLoader(["whine_1", "whine_pup_1"]), fakeAudio());
    voice.say("whine", 0.5, 0.2);
    await settle();
    expect(fakeAudio().played[0]!.name).toBe("whine_pup_1");
  });

  it("uses the adult recordings once he has grown", async () => {
    const voice = new DogVoice(fakeLoader(["whine_1", "whine_pup_1"]), fakeAudio());
    voice.say("whine", 0.5, 0.5);
    await settle();
    expect(fakeAudio().played[0]!.name).toBe("whine_1");
  });

  it("is silent when silenced or when the kind has no recording", async () => {
    const voice = new DogVoice(fakeLoader(["bark_1"]), fakeAudio());
    voice.silence();
    voice.say("bark", 1, 1);
    voice.say("growl", 1, 1);
    await settle();
    expect(fakeAudio().played).toHaveLength(0);
  });

  it("stops the recordings already playing when silenced", async () => {
    const voice = new DogVoice(fakeLoader(["bark_1"]), fakeAudio());
    voice.say("bark", 0.5, 1);
    await settle();
    expect(audio.sources[0]!.playing).toBe(true);
    voice.silence();
    expect(audio.sources[0]!.playing).toBe(false);
  });

  it("does not start a recording whose load resolves after the silence began", async () => {
    const voice = new DogVoice(
      () => new Promise((resolve) => setTimeout(() => resolve({ name: "bark_1" } as unknown as AudioBuffer), 10)),
      fakeAudio(),
    );
    voice.say("bark", 0.5, 1);
    voice.silence();
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(audio.played).toHaveLength(0);
  });

  it("plays again after the silence ends", async () => {
    const voice = new DogVoice(fakeLoader(["bark_1"]), fakeAudio());
    voice.silence();
    voice.resume();
    voice.say("bark", 0.5, 1);
    await settle();
    expect(audio.played).toHaveLength(1);
  });

  it("varies an adult take's pitch with intensity and leaves a puppy take as recorded", async () => {
    const voice = new DogVoice(fakeLoader(["bark_1", "whine_pup_1"]), fakeAudio());
    voice.say("bark", 0, 1);
    await settle();
    voice.say("bark", 1, 1);
    await settle();
    voice.say("whine", 1, 0.2);
    await settle();
    expect(audio.played[0]!.rate).toBeCloseTo(0.96, 5);
    expect(audio.played[1]!.rate).toBeCloseTo(1.04, 5);
    expect(audio.played[2]!.rate).toBe(1);
  });

  it("maps intensity onto a gain between −24 dB and −9 dB", async () => {
    const voice = new DogVoice(fakeLoader(["bark_1"]), fakeAudio());
    voice.say("bark", 0, 1);
    await settle();
    voice.say("bark", 1, 1);
    await settle();
    const [soft, loud] = audio.played.map((p) => 20 * Math.log10(p.gain));
    expect(soft).toBeCloseTo(-24, 5);
    expect(loud).toBeCloseTo(-9, 5);
  });
});

describe("createSoundLoader", () => {
  it("fetches and decodes a recording once, then reuses the buffer", async () => {
    const response = {
      ok: true,
      status: 200,
      arrayBuffer: async () => new ArrayBuffer(8),
    } as unknown as Response;
    const fetcher = vi.fn(async () => response);
    const load = createSoundLoader(fakeAudio(), fetcher as unknown as typeof fetch);

    await load("sounds/bark_1.ogg");
    await load("sounds/bark_1.ogg");

    expect(fetcher).toHaveBeenCalledTimes(1);
    expect(audio.decodeAudioData).toHaveBeenCalledTimes(1);
  });

  it("rejects a recording the app cannot fetch", async () => {
    const fetcher = vi.fn(async () => ({ ok: false, status: 404 }) as unknown as Response);
    const load = createSoundLoader(fakeAudio(), fetcher as unknown as typeof fetch);
    await expect(load("sounds/missing.ogg")).rejects.toThrow("404");
  });
});
