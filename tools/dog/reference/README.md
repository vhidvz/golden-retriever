# Motion reference

These four GDScript files — `dog.gd`, `sprites.gd`, `voice.gd` and `export_poses.gd` — are
from the owner's previous, MIT-licensed Golden Retriever project. They were copied on
2026-12-10 as a behavior reference for the realistic-dog rewrite.

They are **not built, shipped or imported**. Nothing in the app, the bake or the tests loads
them; they are source material read by a person or an agent. The facts they establish live in
`docs/golden-retriever/dog-motion.md` in the superrepo, which is the authority; this code is
the evidence behind it.

The previous project and this repository are both MIT-licensed, copyright 2026 Vahid V., so
the copies are covered by this repository's `LICENSE`.

## What each file is a reference for

- `dog.gd` — the procedural behavior layer: the pose channel set and its neutral values, the
  sitting, sphinx and side-lying postures, the gait, breathing, blinking, tail and ear
  micro-motion, gaze and attention, and the per-activity pose recipes. This is the placeholder
  body that the professional model replaces; it is not the new body.
- `sprites.gd` — how drawn clips are chosen from the live dog's posture, pace, gaze and
  progress, with hysteresis and the clip-to-posture families.
- `voice.gd` — how recorded dog sounds are selected and played: takes, puppy recordings, pitch
  and gain.
- `export_poses.gd` — the clip list (names, durations, frame rates, loop kinds, gaze angles),
  the posture transitions, and how poses and eyes are recorded for the bake.
