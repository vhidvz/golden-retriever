# Dog assets

The body base is the free **CC BY 4.0** model by EllX6; its license and attribution are in
`MODEL-LICENSE.md`.

## Download

1. Open the [Sketchfab page](https://sketchfab.com/3d-models/realistic-golden-retriever-3d-dog-model-af9ccd61983142a9870a77e9648bd18b)
   with a free Sketchfab account.
2. **Download 3D Model** — choose glTF (with textures) or OBJ (the original if the author
   offers it); extract it under `assets/dog/source/` (git-ignored).
3. Record the downloaded archive's SHA-256 in `MODEL-LICENSE.md`.

## Next

The 994,688-face mesh is retopologised, rigged on the canonical 25 bones, groomed and given the
puppy morph in `tools/dog/body/`; then the blind gate re-runs. The previous MIT procedural body
stays as the fallback/reference, and the runtime vector body remains the no-asset fallback.
