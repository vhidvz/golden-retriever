"""Adapt the CC0 rigged Golden Retriever GLB into a bake-ready .blend and bone map.

    blender -b --factory-startup --python tools/dog/body/adapt_cc0.py -- \
        --model assets/dog/cc0/golden-retriever-rigged.glb \
        --out assets/dog/build/cc0_bake.blend --bone-map assets/dog/build/cc0_bone_map.json

The GLB (Grab3D, CC0 1.0; see assets/dog/MODEL-LICENSE.md) faces -Y in its own rest pose.
`bake.py` expects a dog facing +Y with its left toward -X, paws on z=0, and a bone map naming
the canonical channels. This script removes the GLB's helper mesh, clears the imported
animations' active action and restores the rest pose, turns the mesh and the armature bones a
half turn about Z, drops the paws to z=0, and writes the channel-to-bone map for this rig.

The model has painted/sculpted fur on the skin (no curve coat is grown), a 46-bone rig with
front/hind leg chains, ears, a jaw and a four-bone tail. The imported animations (idle, sit,
walk, run, eat) stay in the blend for reference; the bake drives the rig from the recorded
pose channels instead.
"""
import argparse
import json
import math
import sys

import bpy
from mathutils import Matrix, Vector

ap = argparse.ArgumentParser()
ap.add_argument("--model", required=True)
ap.add_argument("--out", required=True)
ap.add_argument("--bone-map", required=True)
a = ap.parse_args(sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else sys.argv[1:])

bpy.ops.wm.read_factory_settings(use_empty=True)
bpy.ops.import_scene.gltf(filepath=a.model)
armature = next(o for o in bpy.data.objects if o.type == "ARMATURE")
body = bpy.data.objects.get("golden-retriever") or next(o for o in bpy.data.objects if o.type == "MESH" and o.name != "Icosphere")

# Drop helper meshes (the GLB carries an Icosphere beside the dog) and leave only the dog.
for ob in list(bpy.data.objects):
    if ob is not body and ob is not armature:
        bpy.data.objects.remove(ob, do_unlink=True)

if armature.animation_data is not None:
    armature.animation_data_clear()
bpy.context.view_layer.objects.active = armature
bpy.ops.object.mode_set(mode="POSE")
for pose_bone in armature.pose.bones:
    pose_bone.rotation_mode = "QUATERNION"
    pose_bone.rotation_quaternion = (1.0, 0.0, 0.0, 0.0)
    pose_bone.location = (0.0, 0.0, 0.0)
    pose_bone.scale = (1.0, 1.0, 1.0)
bpy.ops.object.mode_set(mode="OBJECT")
bpy.context.view_layer.update()

# Unparent the mesh keeping its world transform and bake its transform into mesh data.
bpy.context.view_layer.objects.active = body
body.select_set(True)
bpy.ops.object.parent_clear(type="CLEAR_KEEP_TRANSFORM")
bpy.ops.object.transform_apply(location=True, rotation=True, scale=True)

# Face +Y with the left at -X: the source faces -Y.
turn = Matrix.Rotation(math.radians(180.0), 4, "Z")
body.data.transform(turn)
bpy.context.view_layer.objects.active = armature
bpy.ops.object.mode_set(mode="EDIT")
for edit_bone in armature.data.edit_bones:
    edit_bone.head = turn @ edit_bone.head
    edit_bone.tail = turn @ edit_bone.tail
bpy.ops.object.mode_set(mode="OBJECT")

# Put the paws on z=0 and record the standing height.
bpy.context.view_layer.update()
vertices = [body.matrix_world @ v.co for v in body.data.vertices]
min_z = min(v.z for v in vertices)
max_z = max(v.z for v in vertices)
ground = Matrix.Translation((0.0, 0.0, -min_z))
body.data.transform(ground)
bpy.context.view_layer.objects.active = armature
bpy.ops.object.mode_set(mode="EDIT")
for edit_bone in armature.data.edit_bones:
    edit_bone.head = ground @ edit_bone.head
    edit_bone.tail = ground @ edit_bone.tail
bpy.ops.object.mode_set(mode="OBJECT")

body.parent = armature
body.matrix_parent_inverse = armature.matrix_world.inverted()
armature.name = "dog_rig"
body.name = "dog_body"

bone_map = {
    "armature": "dog_rig",
    "height": round(max_z - min_z, 4),
    "ground_z": 0.0,
    "ground_point": [-0.06, 0.30, 0.0],
    "bones": {
        "root": "root",
        "chest": "chest",
        "frontL": "frontUpr.L",
        "frontR": "frontUpr.R",
        "frontLLower": "frontLwr.L",
        "frontRLower": "frontLwr.R",
        "frontLPaw": ["frontFoot.L", "frontToe.L"],
        "frontRPaw": ["frontFoot.R", "frontToe.R"],
        "hindL": "rearLeg.L_01",
        "hindR": "rearLeg.R_01",
        "hindLLower": "rearLwr.L",
        "hindRLower": "rearLwr.R",
        "hindLFoot": "rearHorselink.L",
        "hindRFoot": "rearHorselink.R",
        "hindLPaw": ["rearFoot.L", "rearToe.L"],
        "hindRPaw": ["rearFoot.R", "rearToe.R"],
        "neck": "neck1",
        "head": "head",
        "jaw": "jaw_01",
        "ears": ["ear.L_01", "ear.R_01"],
        "tail": "tail2",
    },
}

with open(a.bone_map, "w", encoding="utf-8") as handle:
    json.dump(bone_map, handle, indent=2)
    handle.write("\n")
bpy.ops.wm.save_as_mainfile(filepath=a.out)
print("SAVED", a.out, "MAP", a.bone_map, "HEIGHT", bone_map["height"], flush=True)
