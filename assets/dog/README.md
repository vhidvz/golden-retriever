# Dog assets

The production body is the free **CC0 1.0** rigged Golden Retriever from Grab3D (published
2026-12-14); see `MODEL-LICENSE.md` for the license, provenance, AI-assist disclosure and
SHA-256. The earlier free **CC BY 4.0** EllX6 sculpt remains as the fallback/reference body.

## Production pipeline (CC0)

```sh
# Download and checksum the rigged GLB into assets/dog/cc0/ (git-ignored)
tools/dog/body/fetch_cc0.sh

# Adapt, record the 30-channel poses, bake the adult set with EEVEE, merge and install into
# app/src-tauri/resources/dog/ (manifest + frames)
tools/dog/body/bake_cc0.sh
```

The bake uses the app's existing `tools/dog/bake.py` contract: 420 px standing height
(672×609 frame), `--engine eevee --samples 8`, slow clips at 10 fps, transitions at 15 fps,
and gaits/quick clips at their authored 30/60 fps. The merged set is `cc0-adult` (growth 1.0);
younger growth stages scale this adult set until a puppy morph exists. The frame is
transparent with no baked shadow; the overlay draws the contact shadow.

## Fallback body (CC BY)

The EllX6 sculpt is still fetched and rigged by the earlier pipeline (`assets/dog/source/`,
`tools/dog/body/rig_base.py`, `prep_bake.py`, `bake_base.sh`) for comparison and fallback; its
renders are below the owner's earlier bar. The runtime vector body remains the no-asset
fallback.
