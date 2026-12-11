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

## The face pass (2026-12-11)

- `build_dog.py`: `HEAD_SIZE` 0.97 -> 1.02.
- `bake_sprites.py`: eye radius +8%, lids opened (`LID_TUCK` 16,14), a warmer iris ramp, a
  catchlight child per eye, two nostril spots on the leather, and a thin dark seam along the
  lip line (built from the lip-coloured vertices).
- Still open for the next pass: the muzzle is a little narrow, the chest coat is heavy, and the
  ears could be shaped closer to a Golden's; the blind gate is not run.

## Provenance

The two scripts are from the owner's previous MIT project (`tools/build_dog.py`,
`tools/bake_sprites.py`), copied unchanged except for the paths, `HEAD_SIZE` and the face-pass
changes above. The model is generated output from `build_dog.py`; the license is this
repository's MIT.
