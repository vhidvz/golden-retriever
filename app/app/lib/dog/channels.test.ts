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
    const blink = applyActivity(NEUTRAL, "stand_idle", 1.0, 0.5, 3);
    const open = applyActivity(NEUTRAL, "stand_idle", 3.0, 0.5, 3);
    expect(open.eyes).toBeGreaterThan(blink.eyes);
  });

  it("moves the legs through a walk cycle, and the same seed twice is identical", () => {
    const a = applyActivity(NEUTRAL, "walk", 0.25, 0.5, 9);
    const b = applyActivity(NEUTRAL, "walk", 0.75, 0.5, 9);
    expect(a.frontL).not.toBeCloseTo(b.frontL);
    expect(applyActivity(NEUTRAL, "walk", 0.25, 0.5, 9)).toEqual(a);
  });

  it("lies the sphinx flat with the legs forward", () => {
    const lie = posturePose("lie");
    expect(lie.hip).toBeCloseTo(0.28);
    expect(lie.frontL).toBeCloseTo(80);
    expect(lie.hindL).toBeCloseTo(75);
    expect(lie.roll).toBeCloseTo(0);
  });

  it("carries the lower-joint angles in the sit and lie dictionaries", () => {
    const sit = posturePose("sit");
    const lie = posturePose("lie");
    const side = posturePose("sleep_side");
    expect(sit.hindLLower).toBeCloseTo(-85);
    expect(sit.hindLFoot).toBeCloseTo(130);
    expect(lie.frontLLower).toBeCloseTo(-18);
    expect(lie.frontRLower).toBeCloseTo(-15);
    expect(lie.frontLPaw).toBeCloseTo(-76);
    expect(lie.frontRPaw).toBeCloseTo(-80);
    expect(lie.hindLLower).toBeCloseTo(-115);
    expect(side.frontLLower).toBeCloseTo(-70);
    expect(side.hindLLower).toBeCloseTo(-90);
    // The side lie's lower legs are more bent than the upper ones (section 3).
    expect(Math.abs(posturePose("sleep_side").hindRLower ?? 0)).toBeGreaterThan(
      Math.abs(posturePose("sleep_side").hindR),
    );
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

  it("articulates the lower joints through a walk and a scratch, and stages the laid-down transition", () => {
    const walkA = applyActivity(posturePose("stand"), "walk", 0.18, 1, 9);
    const walkB = applyActivity(posturePose("stand"), "walk", 0.52, 1, 9);
    expect(Math.abs((walkA.frontLLower ?? 0) - (walkB.frontLLower ?? 0))).toBeGreaterThan(1);
    expect(Math.abs((walkA.hindLFoot ?? 0) - (walkB.hindLFoot ?? 0))).toBeGreaterThan(1);

    const scratchA = applyActivity(posturePose("sit"), "scratch_l", 0.04, 1, 3);
    const scratchB = applyActivity(posturePose("sit"), "scratch_l", 0.12, 1, 3);
    expect(Math.abs((scratchA.hindLLower ?? 0) - (scratchB.hindLLower ?? 0))).toBeGreaterThan(1);
    expect(scratchA.hindL!).toBeLessThan(135);

    const lie = spec("stand_to_lie");
    const half = applyActivity(NEUTRAL, "stand_to_lie", lie.seconds * 0.52, 1, 1);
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

  it("rolls onto the side and closes the eyes to sleep", () => {
    const side = posturePose("sleep_side");
    expect(side.hip).toBeCloseTo(0.27);
    expect(side.roll).toBeCloseTo(-80);
    expect(side.eyes).toBe(0);
    expect(posturePose("sleep_curl").eyes).toBe(0);
    expect(posturePose("sleep_chin").eyes).toBe(0);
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
    const inRange = (value: number, lo: number, hi: number) =>
      Number.isFinite(value) && value >= lo && value <= hi;
    for (const [name, spec] of Object.entries(CLIPS)) {
      const base = posturePose(spec.posture);
      const frames = Math.max(1, Math.round(spec.seconds * spec.fps));
      for (let i = 0; i < frames; i += 1) {
        const pose = applyActivity(base, name, i / spec.fps, 1, 1);
        for (const [channel, value] of Object.entries(pose)) {
          expect(Number.isFinite(value), `${name}/${i} ${channel}`).toBe(true);
        }
        expect(inRange(pose.eyes, 0, 1), `${name}/${i} eyes`).toBe(true);
        expect(inRange(pose.jaw, 0, 1), `${name}/${i} jaw`).toBe(true);
        expect(inRange(pose.ears, -1, 1), `${name}/${i} ears`).toBe(true);
        expect(inRange(pose.faceViewer, 0, 1), `${name}/${i} faceViewer`).toBe(true);
      }
    }
  });
});
