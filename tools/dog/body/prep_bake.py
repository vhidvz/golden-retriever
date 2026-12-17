"""Turn the rigged base into a bake-ready .blend for tools/dog/bake.py (D-034).

    blender -b --factory-startup --python tools/dog/body/prep_bake.py -- \
        --blend /tmp/base_rigged.blend --out /tmp/base_bake.blend \
        --bone-map /tmp/base_bone_map.json

`bake.py` expects a dog facing +Y with its left toward -X, so the rigged mesh (which faces +X)
and its rest bones are turned a quarter turn about Z. The coat is not stored in the blend: the
bake grows one curve coat per posed frame (`--coat`), because hair curves cannot carry a
deform modifier here and would stay in the rest pose.
"""
import argparse, json, math, sys
import bpy, numpy as np
from mathutils import Matrix

ap = argparse.ArgumentParser()
ap.add_argument("--blend", required=True)
ap.add_argument("--out", required=True)
ap.add_argument("--bone-map", required=True)
a = ap.parse_args(sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else sys.argv[1:])

bpy.ops.wm.open_mainfile(filepath=a.blend)
body = next(o for o in bpy.data.objects if o.type == "MESH")
rig = next(o for o in bpy.data.objects if o.type == "ARMATURE")

# --- face +Y (bake.py's convention): turn the mesh and the rest bones a quarter turn -------------
turn = Matrix.Rotation(math.radians(90.0), 4, 'Z')
body.data.transform(turn)
bpy.context.view_layer.objects.active = rig
bpy.ops.object.mode_set(mode='EDIT')
for eb in rig.data.edit_bones:
    eb.head = turn @ eb.head
    eb.tail = turn @ eb.tail
bpy.ops.object.mode_set(mode='OBJECT')
V = np.array([list(body.matrix_world @ v.co) for v in body.data.vertices])
lo, hi = V.min(0), V.max(0)
print("BODY", len(V), "bounds", lo.round(3), hi.round(3), flush=True)

# --- the bone map bake.py reads -----------------------------------------------------------------
bone_map = {
    "armature": rig.name,
    "height": round(float(hi[2] - lo[2]), 4),
    "ground_z": 0.0,
    "bones": {
        "root": "hips",
        "chest": "chest",
        "frontL": "front_l_upper",
        "frontR": "front_r_upper",
        # The lower-joint channels (D-037): an absent channel is neutral 0 in the bake.
        "frontLLower": "front_l_lower",
        "frontRLower": "front_r_lower",
        "frontLPaw": "front_l_paw",
        "frontRPaw": "front_r_paw",
        "hindL": "hind_l_upper",
        "hindR": "hind_r_upper",
        "hindLLower": "hind_l_lower",
        "hindRLower": "hind_r_lower",
        "hindLFoot": "hind_l_foot",
        "hindRFoot": "hind_r_foot",
        "hindLPaw": "hind_l_paw",
        "hindRPaw": "hind_r_paw",
        "neck": "neck",
        "head": "head",
        "jaw": "jaw",
        "ears": ["ear_l", "ear_r"],
        "tail": "tail1",
    },
}
with open(a.bone_map, "w", encoding="utf-8") as f:
    json.dump(bone_map, f, indent=2)
    f.write("\n")
bpy.ops.wm.save_as_mainfile(filepath=a.out)
print("SAVED", a.out, "MAP", a.bone_map, flush=True)
