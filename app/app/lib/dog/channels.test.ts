import { describe, expect, it } from "vitest";
import { CLIPS, type ClipSpec } from "./catalog";
import { NEUTRAL, applyActivity, posturePose } from "./channels";

/** The ten lower-joint channels (dog-motion.md section 2); absent means neutral 0. */
const LOWER_CHANNELS = [
  "frontLLower",
  "frontRLower",
  "frontLPaw",
  "frontRPaw",
  "hindLLower",
  "hindRLower",
  "hindLFoot",
  "hindRFoot",
  "hindLPaw",
  "hindRPaw",
] as const;

function spec(name: string): ClipSpec {
  const found = CLIPS[name];
  if (!found) throw new Error(`the catalog is missing ${name}`);
  return found;
}

describe("channels", () => {
  it("sits as a dog sits", () => {
    const sit = posturePose("sit");
    expect(sit.hip).toBeCloseTo(0.45);
    expect(sit.frontL).toBeCloseTo(-28);
    expect(sit.hindL).toBeCloseTo(12);
  });

  it("closes the eyes on a blink and opens them after", () => {
    const { seconds } = spec("stand_idle");
    const eyes = Array.from({ length: seconds * 60 }, (_, i) =>
      applyActivity(NEUTRAL, "stand_idle", i / 60, 0.5, 3).eyes);
    expect(Math.min(...eyes)).toBeLessThan(0.1);
    // A blink is short: he is wide-eyed nearly all of the time.
    expect(eyes.filter((open) => open > 0.95).length).toBeGreaterThan(eyes.length * 0.85);
  });

  it("moves the paws through a walk cycle, and the same seed twice is identical", () => {
    const a = applyActivity(NEUTRAL, "walk", 0.25, 0.5, 9);
    const b = applyActivity(NEUTRAL, "walk", 0.75, 0.5, 9);
    expect(Math.abs(a.pawFLX - b.pawFLX)).toBeGreaterThan(0.02);
    expect(applyActivity(NEUTRAL, "walk", 0.25, 0.5, 9)).toEqual(a);
  });

  it("lies the sphinx flat with the legs forward", () => {
    const lie = posturePose("lie");
    expect(lie.weight).toBe(1);
    expect(lie.frontL).toBeCloseTo(80);
    expect(lie.hindL).toBeCloseTo(75);
    expect(lie.roll).toBeCloseTo(0);
  });

  it("carries the lower-joint angles in the sit and lie dictionaries", () => {
    const sit = posturePose("sit");
    const lie = posturePose("lie");
    expect(sit.hindLLower).toBeCloseTo(-85);
    expect(sit.hindLFoot).toBeCloseTo(130);
    expect(lie.frontLLower).toBeCloseTo(-18);
    expect(lie.frontRLower).toBeCloseTo(-15);
    expect(lie.frontLPaw).toBeCloseTo(-76);
    expect(lie.frontRPaw).toBeCloseTo(-80);
    expect(lie.hindLLower).toBeCloseTo(-115);
  });

  it("leaves every lower-joint channel out of the static standing clips", () => {
    // Walk, trot, gallop and the stepping clips carry articulated lower joints; the plain
    // standing clips (and a drawn transition recorded in a standing posture) keep their old
    // compact channel set. Locomotion is covered by its own test below.
    const staticStanding = [
      "stand_idle",
      "eat",
      "drink",
      "sniff_ground",
      "sniff_air",
      "play_bow",
      "stretch",
      "stretch_back",
      "yawn_stand",
      "shake",
      "look_front_stand",
      "look_left_stand",
      "look_right_stand",
      "look_up_stand",
      "look_down_stand",
    ];
    for (const name of staticStanding) {
      const clip = CLIPS[name]!;
      expect(clip, name).toBeDefined();
      const base = posturePose(clip.posture);
      const frames = Math.max(1, Math.round(clip.seconds * clip.fps));
      for (let i = 0; i < frames; i += 1) {
        const pose = applyActivity(base, clip.name, i / clip.fps, 1, 1);
        for (const channel of LOWER_CHANNELS) {
          expect(channel in pose, `${clip.name}/${i} carries ${channel}`).toBe(false);
        }
      }
    }
  });

  it("articulates the lower joints through a scratch, and stages the laid-down transition", () => {
    const scratchA = applyActivity(posturePose("sit"), "scratch_l", 0.04, 1, 3);
    const scratchB = applyActivity(posturePose("sit"), "scratch_l", 0.12, 1, 3);
    expect(Math.abs((scratchA.hindLLower ?? 0) - (scratchB.hindLLower ?? 0))).toBeGreaterThan(1);
    expect(scratchA.hindL!).toBeLessThan(135);

    const lie = spec("stand_to_lie");
    const half = applyActivity(NEUTRAL, "stand_to_lie", lie.seconds * 0.4, 1, 1);
    const end = applyActivity(NEUTRAL, "stand_to_lie", lie.seconds, 1, 1);
    expect(half.hip).toBeCloseTo(posturePose("sit").hip, 1);
    expect(end.frontL).toBeCloseTo(posturePose("lie").frontL);
    expect(end.hip).toBeCloseTo(posturePose("lie").hip);
  });

  it("carries the lower-joint channels in a sit and a lie frame", () => {
    const sit = applyActivity(posturePose("sit"), "sit_idle", 1.0, 1, 1);
    expect(sit.hindLLower).toBeCloseTo(-85);
    expect(sit.hindLFoot).toBeCloseTo(130);
    expect(sit.hindL).toBeCloseTo(posturePose("sit").hindL);

    const lie = applyActivity(posturePose("lie"), "lie_chin", 1.0, 1, 1);
    expect(lie.frontLLower).toBeCloseTo(-18);
    expect(lie.frontLPaw).toBeCloseTo(-76);
    expect(lie.frontRLower).toBeCloseTo(-15);
    expect(lie.frontRPaw).toBeCloseTo(-80);
    expect(lie.hindLLower).toBeCloseTo(-115);
  });

  it("carries the lower joints through a stand-to-sit blend", () => {
    const transition = spec("stand_to_sit");
    const sit = posturePose("sit");
    const start = applyActivity(NEUTRAL, "stand_to_sit", 0, 1, 1);
    const end = applyActivity(NEUTRAL, "stand_to_sit", transition.seconds, 1, 1);
    // The union of the two postures' keys is kept; an absent side lerps from neutral 0.
    for (const channel of LOWER_CHANNELS) {
      expect(start[channel], `start ${channel}`).toBeCloseTo(0);
      expect(end[channel], `end ${channel}`).toBeCloseTo(sit[channel] ?? 0);
    }
  });

  it("lies on the side with slack legs, the head level on its chin and the eyes closed", () => {
    const side = posturePose("sleep_side");
    expect(Math.abs(side.roll)).toBeGreaterThan(70);
    // The hips lie flat, the chest is only half way over, and the head stays upright.
    expect(Math.sign(side.spineRoll)).toBe(-Math.sign(side.roll));
    expect(side).toMatchObject({ headLevel: 1, headRest: 1, limp: 1, plantFL: 0, plantHR: 0, eyes: 0 });
    // Never two parallel legs: a pair at the same angles reads as a toy that fell over.
    expect(Math.abs(side.frontL - side.frontR)).toBeGreaterThan(20);
    expect(Math.abs(side.hindL - side.hindR)).toBeGreaterThan(20);
    expect(posturePose("sleep_curl")).toMatchObject({ eyes: 0, headRest: 1 });
    expect(posturePose("sleep_chin")).toMatchObject({ eyes: 0, headRest: 1 });
  });

  it("turns the head toward a look and blends the drawn transitions", () => {
    const left = applyActivity(NEUTRAL, "look_left_stand", 1.0, 1, 1);
    const right = applyActivity(NEUTRAL, "look_right_stand", 1.0, 1, 1);
    expect(Math.abs(left.headYaw)).toBeGreaterThan(30);
    expect(Math.sign(left.headYaw)).toBe(-Math.sign(right.headYaw));

    const transition = spec("stand_to_sit");
    const start = applyActivity(NEUTRAL, "stand_to_sit", 0, 1, 1);
    const end = applyActivity(NEUTRAL, "stand_to_sit", transition.seconds, 1, 1);
    expect(start.hip).toBeCloseTo(posturePose("stand").hip);
    expect(end.hip).toBeCloseTo(posturePose("sit").hip);
    expect(end.frontL).toBeCloseTo(posturePose("sit").frontL);
  });

  it("moves a turning dog along himself without bending him, and starts and ends in his place", () => {
    for (const name of ["tail_chase", "tail_chase_back", "greet_turn", "invite_turn", "turn_left", "turn_right"]) {
      const { seconds } = CLIPS[name]!;
      const turnEnd = name === "greet_turn" ? 0.35 : name === "invite_turn" ? 0.3 : 1;
      for (const at of [0, turnEnd]) {
        expect(Math.abs(applyActivity(NEUTRAL, name, seconds * at, 1, 1).pawHLX), `${name} ${at}`).toBeLessThan(0.02);
      }
      const half = applyActivity(NEUTRAL, name, seconds * turnEnd * 0.5, 1, 1);
      const paws = [half.pawFLX, half.pawFRX, half.pawHLX, half.pawHRX];
      expect(Math.max(...paws) - Math.min(...paws), name).toBeLessThan(0.02);
      expect(Math.abs(half.pawHLX), name).toBeGreaterThan(0.05);
    }
  });

  it("eases a drawn half turn left or right and rests at both ends", () => {
    for (const [name, sign] of [["turn_left", -1], ["turn_right", 1]] as const) {
      const clip = spec(name);
      const start = applyActivity(NEUTRAL, name, 0, 1, 1);
      const middle = applyActivity(NEUTRAL, name, clip.seconds / 2, 1, 1);
      const end = applyActivity(NEUTRAL, name, clip.seconds, 1, 1);
      // Left is negative spin (screen-left), right positive; the ease passes half way at half time.
      expect(start.spin, name).toBeCloseTo(0, 5);
      expect(Math.sign(middle.spin), name).toBe(sign);
      expect(Math.abs(middle.spin), name).toBeCloseTo(90, 0);
      expect(end.spin, name).toBeCloseTo(sign * 180, 0);
      // Both ends stand at rest, including the recentring shift and paw targets.
      const rest = posturePose("stand");
      for (const pose of [start, end]) {
        for (const channel of ["hip", "pitch", "roll", "shift", "pawFLX", "pawHLX", "pawHRX"] as const) {
          expect(pose[channel], `${name} ${channel}`).toBeCloseTo(rest[channel], 1);
        }
      }
    }
  });

  it("turns the body a whole turn through the spin clips", () => {
    const chase = spec("tail_chase");
    const back = spec("tail_chase_back");
    const chaseEnd = applyActivity(NEUTRAL, "tail_chase", chase.seconds, 1, 1).spin;
    const backEnd = applyActivity(NEUTRAL, "tail_chase_back", back.seconds, 1, 1).spin;
    expect(Math.abs(chaseEnd)).toBeCloseTo(360, 0);
    expect(Math.abs(backEnd)).toBeCloseTo(360, 0);
    expect(Math.sign(chaseEnd)).toBe(-Math.sign(backEnd));
    // It accumulates over the clip instead of returning to where it started.
    const halfway = applyActivity(NEUTRAL, "tail_chase", chase.seconds / 2, 1, 1).spin;
    expect(Math.abs(halfway)).toBeGreaterThan(100);
    expect(Math.abs(halfway)).toBeLessThan(360);
  });

  it("turns greet_turn in its first 35% and invite_turn in its first 30%", () => {
    const greet = spec("greet_turn");
    const greetEnd = applyActivity(NEUTRAL, "greet_turn", greet.seconds, 1, 1).spin;
    const greetAt35 = applyActivity(NEUTRAL, "greet_turn", greet.seconds * 0.35, 1, 1).spin;
    expect(Math.abs(greetEnd)).toBeCloseTo(360, 0);
    expect(Math.abs(greetAt35)).toBeCloseTo(360, 0);

    const invite = spec("invite_turn");
    const inviteTurn = applyActivity(NEUTRAL, "invite_turn", invite.seconds * 0.3, 1, 1).spin;
    expect(Math.abs(inviteTurn)).toBeCloseTo(360, 0);
  });

  it("lays the ears back asleep and pricks them with attentive displeasure", () => {
    const sleep = applyActivity(posturePose("sleep_side"), "sleep_side", 1, 1, 1);
    expect(sleep.ears).toBeCloseTo(0.4);

    // A look is attentive (0.5) and not pleased, so the effective set pricks the ears.
    const look = applyActivity(NEUTRAL, "look_front_stand", 1, 1, 1);
    expect(look.ears).toBeLessThan(0);
  });

  it("lets the ears drop a little on the down look and keeps other looks attentive", () => {
    const front = applyActivity(NEUTRAL, "look_front_stand", 1.0, 1, 1);
    const down = applyActivity(NEUTRAL, "look_down_stand", 1.0, 1, 1);
    expect(down.ears).toBeGreaterThan(front.ears);
    expect(down.ears).toBeGreaterThan(0);
  });

  it("stays finite and in range for every clip and frame", () => {
    const wrong: string[] = [];
    const ranges = { eyes: [0, 1], jaw: [0, 1], ears: [-1, 1], faceViewer: [0, 1] } as const;
    for (const [name, spec] of Object.entries(CLIPS)) {
      const base = posturePose(spec.posture);
      const frames = Math.max(1, Math.round(spec.seconds * spec.fps));
      for (let i = 0; i < frames; i += 1) {
        const pose = applyActivity(base, name, i / spec.fps, 1, 1);
        for (const [channel, value] of Object.entries(pose)) {
          if (!Number.isFinite(value)) wrong.push(`${name}/${i} ${channel} ${value}`);
        }
        for (const [channel, [low, high]] of Object.entries(ranges)) {
          const value = pose[channel as keyof typeof ranges];
          if (value < low || value > high) wrong.push(`${name}/${i} ${channel} ${value}`);
        }
      }
    }
    expect(wrong).toEqual([]);
  });

  it("begins and ends every clip that is not a loop or a gait on its posture", () => {
    // The clips are joined end to end, so a clip that starts anywhere else is a visible jump.
    const body = ["hip", "pitch", "roll", "neck", "head", "weight", "neckDown", "headRest", "pawFLX", "pawHLX"] as const;
    const far: string[] = [];
    for (const [name, clip] of Object.entries(CLIPS)) {
      if (!clip.hold && name !== "roll" && !name.startsWith("yawn")) continue;
      const lying = clip.posture === "sleep_curl" || clip.posture === "sleep_chin";
      const rest = posturePose(lying ? "lie" : clip.posture);
      for (const at of [0, clip.seconds]) {
        const pose = applyActivity(posturePose(clip.posture), name, at, 1, 1);
        for (const channel of body) {
          const slack = Math.abs(rest[channel]) > 1 || channel === "neck" || channel === "head" || channel === "roll" || channel === "pitch" ? 2.5 : 0.03;
          if (Math.abs(pose[channel] - rest[channel]) > slack) far.push(`${name}@${at} ${channel} ${pose[channel]} not ${rest[channel]}`);
        }
      }
    }
    expect(far).toEqual([]);
  });

  it("closes every loop: the pose after the last frame is the first one", () => {
    const open: string[] = [];
    for (const [name, clip] of Object.entries(CLIPS)) {
      if (!clip.loop) continue;
      const [from, until] = clip.hold ?? [0, clip.seconds];
      const base = posturePose(clip.posture);
      const a = applyActivity(base, name, from, 1, 1);
      // Just short of the seam, for a gait is not defined past its last stride.
      const b = applyActivity(base, name, until - 1e-6, 1, 1);
      for (const channel of Object.keys(a) as (keyof typeof a)[]) {
        // A quarter of a degree, or the same part of a height, cannot be seen.
        const most = /yaw|roll|pitch|neck$|head$|tilt|hind|front|tail|swing/i.test(channel) ? 0.25 : 0.01;
        if (Math.abs((a[channel] ?? 0) - (b[channel] ?? 0)) > most) open.push(`${name} ${channel}`);
      }
    }
    expect(open).toEqual([]);
  });
});
