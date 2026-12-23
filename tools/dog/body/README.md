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

## The CC0 production body (D-046, D-071)

`bake_cc0.sh` runs the whole chain and installs the result into `app/src-tauri/resources/dog/`:

```sh
tools/dog/body/bake_cc0.sh                 # bake what is missing or changed, check, install
tools/dog/body/bake_cc0.sh --stop          # ask a running bake to stop after its current frame
tools/dog/body/bake_cc0.sh --install-only  # check and install the sets already baked
```

It takes about two hours on the development machine and resumes where it stopped. **Do not kill it,
and do not raise `JOBS` on a small graphics card:** on 2026-12-23 three renders at once and a kill
left the graphics driver hung until a restart.

- `fetch_cc0.sh` downloads the free CC0 Grab3D rigged Golden Retriever into `assets/dog/cc0/`
  (SHA-256 checked).
- `adapt_cc0.py` removes the helper mesh, restores the rest pose, turns him to face +Y with his left
  toward -X and his paws on z=0, joins the surface along its texture seams, and writes the bone map
  with its leg chains.
- `age_body.py` reshapes the body and the rig together for `--growth`; the proportions are in
  `dog-motion.md` section 9.
- `eyelids.py` paints lids that the `eyes` channel closes.
- `mouth.py` opens the mouth: the source only paints one, and its `jaw_01` carries the whole muzzle.
  It cuts along the painted lips, gives the lower jaw its own hinge, and adds a roof, a floor and a
  tongue. The outline of the lips is measured on this source; another body needs its own.
- `../rig_motion.py` turns one recorded frame into bone poses: planted legs, resting weight, limp
  legs, the head laid down, flesh.

The body carries its fur in painted textures, so no curve coat is grown; the overlay draws the soft
contact shadow.

## The free CC BY base (D-034)

An earlier body, replaced by the CC0 one above and kept for the record: the free EllX6 sculpt in
`assets/dog/source/` (licence: `assets/dog/MODEL-LICENSE.md`). It is rigged and groomed by:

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

The in-house tools above stay for the record too; new work uses the CC0 body.

## Provenance

The two scripts are from the owner's previous MIT project (`tools/build_dog.py`,
`tools/bake_sprites.py`), copied unchanged except for the paths, `HEAD_SIZE` and the face-pass
changes above. The model is generated output from `build_dog.py`; the license is this
repository's MIT.
