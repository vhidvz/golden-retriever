# Model license

**The body base:** *Realistic Golden Retriever – 3D Dog Model* by **EllX6** (Sketchfab).

- **License:** **CC BY 4.0** — Creative Commons Attribution 4.0 International
  (<https://creativecommons.org/licenses/by/4.0/>). Commercial use is allowed; the author must
  be credited.
- **Source:** <https://sketchfab.com/3d-models/realistic-golden-retriever-3d-dog-model-af9ccd61983142a9870a77e9648bd18b>
  (the page and the Sketchfab license API were read on 2026-12-11; 994,688 faces, 497,308
  vertices, unrigged).
- **Attribution:** "Realistic Golden Retriever by EllX6, CC BY 4.0" in the app's credits
  (Settings/About) and the docs.
- **The file:** a build input, not app content. Download it with a free Sketchfab account,
  extract it under `assets/dog/source/` (git-ignored), and record the archive's SHA-256 here on
  receipt.


## Production body (2026-12-16): free CC0 rigged Golden Retriever

**The body base:** the *Golden Retriever* rigged GLB from **Grab3D**.

- **License:** **CC0 1.0 Universal** — public-domain dedication, no attribution required
  (<https://creativecommons.org/publicdomain/zero/1.0/legalcode>). The downloaded license file
  is kept beside the model input under `assets/dog/cc0/LICENSE.txt` (git-ignored).
- **Source:** <https://grab3d.com/models/animals/golden-retriever/>; rigged download
  <https://grab3d.com/dl/golden-retriever-rigged/golden-retriever-rigged.glb> (read and
  downloaded 2026-12-16; published 2026-12-14).
- **AI-assist disclosure:** the publisher discloses that the base mesh and textures began as
  AI-generated 3D (Meshy) and were cleaned up, scaled, textured and checked in Blender. The
  asset is CC0; this note records the provenance openly.
- **File:** `assets/dog/cc0/golden-retriever-rigged.glb` (16,816,160 bytes, SHA-256
  `ea6bbd0ef7d023dedfbe2390fc17e96eb78063b398ace7fb25d3a25d0c51dc8b`), a build input and
  never committed. `tools/dog/body/fetch_cc0.sh` downloads and SHA-256-checks it.
- **Contents:** dog mesh (300,000 polygons, 230,990 vertices), 46-bone armature with leg,
  ear, jaw and tail chains, one 4K PBR material, and reference actions `idle`, `sit`, `walk`,
  `run`, `eat`. `tools/dog/body/adapt_cc0.py` turns it to the bake convention and maps the
  canonical channels; `tools/dog/body/bake_cc0.sh` bakes and installs the adult picture set.
- **Attribution:** not required by CC0; the app credits "Golden Retriever body by Grab3D,
  CC0 1.0" beside the earlier EllX6 acknowledgement in the docs. The earlier EllX6 CC BY 4.0
  base remains recorded above as the fallback/reference body.
