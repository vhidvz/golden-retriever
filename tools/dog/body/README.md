# In-house body

The Golden Retriever's body is built here (D-031), not bought. `build_dog.py` and
`bake_sprites.py` are the previous project's MIT tools, copied on 2026-12-11 and modified in
this repository; `model/retriever.json` is the model they generate (adult/puppy vertices, a
25-bone skeleton, coat and skin data). The render is Cycles with a real hair groom.

## Commands

```sh
# Rebuild the model (writes model/retriever.json; ~9 s)
blender -b --factory-startup --python tools/dog/body/build_dog.py

# A one-frame still: stand at rest, three-quarter view, 420 px dog / 882x572 frame
python3 tools/dog/body/make_still_poses.py --model tools/dog/body/model/retriever.json --out /tmp/poses.json
DEVICE=GPU COMPUTE=CUDA blender -b --factory-startup --python tools/dog/body/bake_sprites.py -- \
  /tmp/poses.json /tmp/coated --strands 150000 --samples 24
```

The bake writes `<out>/<clip>/NNN.webp` and a manifest, as `tools/dog/check.mjs` expects.

`--yaw` turns the camera toward his front (0.55 by default); `--pitch` raises or lowers it
(0.14); `--head-yaw` and `--head-tilt` turn the head, muzzle, jaw, ears and eyes about the head
pivot (0 at rest). The defaults give the three-quarter still above.

## The face pass (2026-12-11)

- `build_dog.py`: `HEAD_SIZE` 0.97 -> 1.02.
- `bake_sprites.py`: eye radius +8%, lids opened (`LID_TUCK` 16,14), a warmer iris ramp, a
  catchlight child per eye, two nostril spots on the leather, and a thin dark seam along the
  lip line (built from the lip-coloured vertices).
- Still open for the next pass: the muzzle is a little narrow, the chest coat is heavy, and the
  ears could be shaped closer to a Golden's; the blind gate is not run.

## The CC0 production body (2026-12-16)

`fetch_cc0.sh` downloads the free CC0 Grab3D rigged Golden Retriever into `assets/dog/cc0/`
(SHA-256 checked). `adapt_cc0.py` removes the GLB's helper mesh, restores the rest pose, turns
it to face +Y with its left toward -X, puts the paws on z=0, and writes the canonical
30-channel bone map (including lower joints, ears, jaw and tail). `bake_cc0.sh` records the
poses, bakes the adult picture set with EEVEE at 420 px (672x609) and merges the rate groups
into one complete set; `tools/dog/install.mjs` writes the install manifest into
`app/src-tauri/resources/dog/`. The body carries its fur in painted textures, so no curve coat
is grown; the overlay draws a soft contact shadow because EEVEE has no Cycles shadow catcher.

## The free CC BY base (D-034)

The production body is now the free EllX6 sculpt in `assets/dog/source/` (licence:
`assets/dog/MODEL-LICENSE.md`), not the in-house model above. It is rigged and groomed by:

- `rig_base.py` — join the sculpt, turn it to face +X with the paws on z=0, build the canonical
  25 bones, skin by a distance falloff, and (with `--render`) draw a pose test.
- `coat.py` — the groom: roots by triangle area on golden fur only, flowing toward the tail,
  short on the face and legs, long on the ears, tail and chest. Shared by `groom_base.py` (gate
  stills) and `bake.py --coat` (animated frames).
- `prep_bake.py` — turn the rigged blend to face +Y (the bake's convention) and write the bone
  map that `tools/dog/bake.py --model` reads.
- `bake_base.sh` — the resumable driver: rig, prepare, record and bake into the git-ignored
  `assets/dog/build/`, then run `check.mjs` on the set.

```sh
blender -b --factory-startup --python tools/dog/body/rig_base.py -- \
  --model assets/dog/source/scene.gltf --out /tmp/base_rigged.blend --render /tmp/pose
blender -b --factory-startup --python tools/dog/body/prep_bake.py -- \
  --blend /tmp/base_rigged.blend --out /tmp/base_bake.blend --bone-map /tmp/base_bone_map.json
```

The in-house tools above stay for the record and the earlier gate stills; new work uses the base.

## Provenance

The two scripts are from the owner's previous MIT project (`tools/build_dog.py`,
`tools/bake_sprites.py`), copied unchanged except for the paths, `HEAD_SIZE` and the face-pass
changes above. The model is generated output from `build_dog.py`; the license is this
repository's MIT.
