# The fixture dog. Builds a simple, clearly animal-shaped body (trunk, head, muzzle, four legs,
# a tail, two ears and eyes) bound rigidly to a small armature whose bones carry the canonical
# pose channels. It exists only to prove the bake pipeline end to end; it never judges the look.
# The professional path (`bake.py --model`) loads the sourced rig instead and applies a bone map.
#
# Imported by `bake.py`, which inserts this directory on sys.path before importing it. Plain
# `bpy`/`bmesh`; no third-party modules.

import math

import bmesh
import bpy
from mathutils import Matrix, Vector

# Adult geometry, in world units, standing height 1.0 (ground at z=0, top of the head at z~1.0).
# Every coordinate and radius is multiplied by the growth factor when the body is built.
BONES = [
    # name, head, tail, parent. Bone names are the channel keys where they map one to one.
    ("root", (0.0, 0.0, 0.0), (0.0, 0.18, 0.0), None),
    ("hips", (0.0, -0.16, 0.46), (0.0, 0.10, 0.46), "root"),
    ("chest", (0.0, 0.10, 0.46), (0.0, 0.30, 0.62), "hips"),
    ("neck", (0.0, 0.30, 0.62), (0.0, 0.40, 0.82), "chest"),
    ("head", (0.0, 0.40, 0.82), (0.0, 0.58, 0.88), "neck"),
    ("jaw", (0.0, 0.52, 0.80), (0.0, 0.66, 0.78), "head"),
    ("earL", (0.085, 0.42, 0.93), (0.10, 0.40, 1.02), "head"),
    ("earR", (-0.085, 0.42, 0.93), (-0.10, 0.40, 1.02), "head"),
    ("tail", (0.0, -0.28, 0.52), (0.0, -0.50, 0.62), "hips"),
    ("frontL", (0.115, 0.20, 0.45), (0.115, 0.20, 0.02), "chest"),
    ("frontR", (-0.115, 0.20, 0.45), (-0.115, 0.20, 0.02), "chest"),
    ("hindL", (0.12, -0.22, 0.45), (0.12, -0.22, 0.02), "hips"),
    ("hindR", (-0.12, -0.22, 0.45), (-0.12, -0.22, 0.02), "hips"),
]

# The channel -> bone map for this rig: the ears channel drives both ear bones.
DEFAULT_BONE_MAP = {
    "root": "root",
    "hips": "hips",
    "chest": "chest",
    "frontL": "frontL",
    "frontR": "frontR",
    "hindL": "hindL",
    "hindR": "hindR",
    "neck": "neck",
    "head": "head",
    "jaw": "jaw",
    "ears": ["earL", "earR"],
    "tail": "tail",
}

COAT = (0.46, 0.21, 0.065, 1.0)
COAT_DARK = (0.28, 0.115, 0.035, 1.0)
BELLY = (0.62, 0.42, 0.20, 1.0)
NOSE = (0.05, 0.04, 0.035, 1.0)
EYE = (0.02, 0.015, 0.01, 1.0)


def _material(name, color, roughness=0.6):
    mat = bpy.data.materials.get(name)
    if mat is not None:
        return mat
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    mat.diffuse_color = color
    bsdf = mat.node_tree.nodes.get("Principled BSDF")
    if bsdf is not None:
        bsdf.inputs["Base Color"].default_value = color
        bsdf.inputs["Roughness"].default_value = roughness
    return mat


def _mesh_from_bmesh(name, bm, material, smooth=True):
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    bm.free()
    if smooth:
        for polygon in mesh.polygons:
            polygon.use_smooth = True
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    if material is not None:
        obj.data.materials.append(material)
    return obj


def _ellipsoid(name, center, radii, material, rotation=None):
    """A UV sphere scaled to `radii` and placed at `center`, with the vertices in mesh space
    and the object at the origin (so rigging is a pure rest-space deformation)."""
    bm = bmesh.new()
    bmesh.ops.create_uvsphere(bm, u_segments=24, v_segments=12, radius=1.0)
    bmesh.ops.scale(bm, vec=Vector(radii), verts=bm.verts)
    if rotation is not None:
        bmesh.ops.rotate(bm, cent=(0, 0, 0), matrix=rotation, verts=bm.verts)
    bmesh.ops.translate(bm, vec=Vector(center), verts=bm.verts)
    return _mesh_from_bmesh(name, bm, material)


def _capsule(name, center, radius, depth, material):
    """A cylinder along Z, baked around `center`; the paws read as the rounded ends."""
    bm = bmesh.new()
    bmesh.ops.create_cone(
        bm, cap_ends=True, cap_tris=False, segments=16, radius1=radius, radius2=radius,
        depth=depth,
    )
    bmesh.ops.translate(bm, vec=Vector(center), verts=bm.verts)
    return _mesh_from_bmesh(name, bm, material)


def _eye(name, center, radius, material):
    """A sphere whose object origin sits at its own center, so scaling Z blinks it in place."""
    bm = bmesh.new()
    bmesh.ops.create_uvsphere(bm, u_segments=16, v_segments=8, radius=radius)
    obj = _mesh_from_bmesh(name, bm, material)
    obj.location = Vector(center)
    return obj


def _build_armature(growth):
    arm_data = bpy.data.armatures.new("FixtureRig")
    arm = bpy.data.objects.new("FixtureRig", arm_data)
    bpy.context.scene.collection.objects.link(arm)

    bpy.context.view_layer.objects.active = arm
    bpy.ops.object.mode_set(mode="EDIT")
    for name, head, tail, parent in BONES:
        bone = arm_data.edit_bones.new(name)
        bone.head = Vector(head) * growth
        bone.tail = Vector(tail) * growth
        bone.roll = 0.0
        if parent is not None:
            bone.parent = arm_data.edit_bones[parent]
            bone.use_connect = False
    bpy.ops.object.mode_set(mode="OBJECT")
    return arm


def _bind(obj, arm, bone_name):
    group = obj.vertex_groups.new(name=bone_name)
    group.add(list(range(len(obj.data.vertices))), 1.0, "REPLACE")
    modifier = obj.modifiers.new("Armature", "ARMATURE")
    modifier.object = arm
    obj.parent = arm
    obj.matrix_parent_inverse = arm.matrix_world.inverted()


def build(growth):
    """Build the fixture at `growth` (0..1). Returns the armature, the eye objects for the
    `eyes` channel, the channel->bone map, the model's adult standing height in world units
    (1.0) and its ground plane (0.0)."""
    g = float(growth)
    arm = _build_armature(g)

    coat = _material("fixture_coat", COAT)
    coat_dark = _material("fixture_coat_dark", COAT_DARK)
    belly = _material("fixture_belly", BELLY)
    nose_mat = _material("fixture_nose", NOSE, roughness=0.35)
    eye_mat = _material("fixture_eye", EYE, roughness=0.15)

    parts = []

    # Trunk: a rear ellipsoid on the hips and a chest ellipsoid on the chest, so the body
    # pitching reads through the middle.
    parts.append((_ellipsoid("trunk_rear", (0.0, -0.10, 0.52), (0.20, 0.29, 0.20), coat), "hips"))
    parts.append((_ellipsoid("trunk_front", (0.0, 0.20, 0.55), (0.19, 0.22, 0.21), coat), "chest"))
    parts.append((_ellipsoid("belly", (0.0, 0.04, 0.40), (0.16, 0.26, 0.10), belly), "hips"))

    # Neck and head; the muzzle and nose go with the head, the lower jaw with the jaw bone.
    parts.append((_ellipsoid("neck", (0.0, 0.33, 0.72), (0.10, 0.14, 0.16), coat), "neck"))
    parts.append((_ellipsoid("head", (0.0, 0.47, 0.87), (0.14, 0.15, 0.14), coat), "head"))
    parts.append((_ellipsoid("muzzle", (0.0, 0.60, 0.83), (0.075, 0.12, 0.06), coat_dark), "head"))
    parts.append((_ellipsoid("nose", (0.0, 0.725, 0.855), (0.03, 0.025, 0.025), nose_mat), "head"))
    parts.append((_ellipsoid("jaw", (0.0, 0.60, 0.795), (0.06, 0.10, 0.035), coat), "jaw"))
    parts.append((_ellipsoid("earL", (0.10, 0.44, 0.965), (0.05, 0.075, 0.075), coat_dark), "earL"))
    parts.append((_ellipsoid("earR", (-0.10, 0.44, 0.965), (0.05, 0.075, 0.075), coat_dark), "earR"))

    # Legs and paws. The cylinder runs from the shoulder/hip joint down to just above the paw.
    for side, x, y, bone in (
        ("frontL", 0.115, 0.20, "frontL"),
        ("frontR", -0.115, 0.20, "frontR"),
        ("hindL", 0.12, -0.22, "hindL"),
        ("hindR", -0.12, -0.22, "hindR"),
    ):
        parts.append((_capsule(f"leg_{side}", (x, y, 0.235), 0.038, 0.43, coat), bone))
        parts.append((_ellipsoid(f"paw_{side}", (x, y, 0.045), (0.055, 0.075, 0.045), coat_dark), bone))

    tail_rotation = Matrix.Rotation(math.radians(-18.0), 3, "X")
    parts.append(
        (
            _ellipsoid(
                "tail", (0.0, -0.39, 0.57), (0.05, 0.13, 0.05), coat, rotation=tail_rotation
            ),
            "tail",
        )
    )

    for obj, bone in parts:
        for vertex in obj.data.vertices:
            vertex.co *= g
        _bind(obj, arm, bone)

    # Eyes: dark spheres, scaled on Z by the `eyes` channel. Object origin at the eye center.
    eyes = []
    for side, x in (("eyeL", 0.055), ("eyeR", -0.055)):
        eye = _eye(side, (x * g, 0.585 * g, 0.895 * g), 0.024 * g, eye_mat)
        # The mesh is built at the origin and the object carries the rest position; the
        # armature modifier maps the rest position through the head bone, so the eye stays
        # on the face. Scaling Z blinks it in place.
        _bind(eye, arm, "head")
        eyes.append(eye)

    return {
        "armature": arm,
        "eyes": eyes,
        "bone_map": dict(DEFAULT_BONE_MAP),
        "adult_height": 1.0,
        "ground_z": 0.0,
    }
