# The body at each age. A puppy is not a small adult: he has a big round head with a short muzzle,
# short thick legs on large paws, a short barrel of a trunk, a thin stub of a tail and an even,
# paler coat with none of the adult's feathering. In between he is lanky: the legs arrive before the
# chest does. This module reshapes the adult mesh and its rig together, so one skeleton, one set
# of weights and one motion serve every age (dog-motion.md section 9).
#
# The dog faces +Y, its left is -X, the ground is z = 0.

import bpy
import numpy as np
from mathutils import Vector

# Each age's proportions against the adult's, before he is scaled to his standing height. They were
# set beside photographs of golden retriever puppies of five weeks to four months: at eight weeks
# the head, crown to chin, is about 0.30 of his height (0.25 grown), the belly clears the ground by
# a third of it, and the neck hardly shows.
# leg: length. girth: leg thickness. paw: paw size. long/deep/wide: the trunk. head, muzzle, ear,
# eye: their sizes. tail/plume: the tail's length and
# thickness. coat: how far the adult's feathering and ruff are shortened.
# The keys are the growth values the sets are baked at.
AGES = {
    0.12: dict(leg=0.72, girth=1.04, paw=1.12, long=0.80, deep=0.95, wide=1.02, neck=0.62,
               head=1.16, muzzle=0.70, ear=0.90, eye=1.12, tail=0.62, plume=0.52, coat=1.0),
    0.40: dict(leg=0.84, girth=1.02, paw=1.12, long=0.86, deep=0.92, wide=0.97, neck=0.76,
               head=1.09, muzzle=0.82, ear=0.96, eye=1.07, tail=0.74, plume=0.58, coat=0.8),
    0.70: dict(leg=1.00, girth=0.96, paw=1.06, long=0.94, deep=0.88, wide=0.88, neck=0.92,
               head=1.03, muzzle=0.93, ear=1.02, eye=1.02, tail=0.90, plume=0.74, coat=0.4),
    1.00: dict(leg=1.0, girth=1.0, paw=1.0, long=1.0, deep=1.0, wide=1.0, neck=1.0,
               head=1.0, muzzle=1.0, ear=1.0, eye=1.0, tail=1.0, plume=1.0, coat=0.0),
    # Old age keeps the grown height and adds the heavier trunk, softer ears and lower tail of a
    # senior dog; the grey muzzle comes from age_body.grey_muzzle.
    1.35: dict(leg=0.98, girth=1.03, paw=1.0, long=1.0, deep=1.03, wide=1.04, neck=0.97,
               head=1.0, muzzle=1.0, ear=1.04, eye=0.98, tail=0.97, plume=0.94, coat=0.0),
}
NEWBORN_SCALE = 0.45  # the core's rule: standing height = 0.45 + 0.55 x growth of the adult's


def proportions(growth):
    keys = sorted(AGES)
    growth = min(max(growth, keys[0]), keys[-1])
    upper = next(k for k in keys if k >= growth)
    lower = max(k for k in keys if k <= growth)
    part = 0.0 if upper == lower else (growth - lower) / (upper - lower)
    return {n: AGES[lower][n] * (1 - part) + AGES[upper][n] * part for n in AGES[1.0]}


def _scales(p):
    """Each bone's own scale (what it carries) and its joint scale (where its children go)."""
    def scale(name):
        if name.startswith(("frontFoot", "frontToe", "rearFoot", "rearToe")):
            return (p["paw"],) * 3, (p["paw"], p["paw"], p["paw"])
        if name.startswith(("frontUpr", "rearLeg")):
            # The top of a leg belongs to the trunk's volume as much as to the leg.
            thick = (p["girth"] + p["wide"]) / 2
            return (thick, thick, (p["leg"] + p["deep"]) / 2), (1.0, 1.0, p["leg"])
        if name.startswith(("frontLwr", "frontHorselink", "rearLwr", "rearHorselink")):
            return (p["girth"], p["girth"], p["leg"]), (1.0, 1.0, p["leg"])
        if name.startswith("tail"):
            return (p["plume"], p["tail"], p["plume"]), (p["tail"],) * 3
        if name.startswith("ear") or name.startswith("head_"):
            return (p["head"] * p["ear"],) * 3, (p["head"] * p["ear"],) * 3
        if name == "head" or name.startswith("jaw"):
            return (p["head"],) * 3, (p["head"],) * 3
        if name in ("neck1", "chest"):
            return (p["wide"], p["long"], p["deep"]), (p["neck"],) * 3
        return (p["wide"], p["long"], p["deep"]), (p["wide"], p["long"], p["deep"])
    return scale


def _weights(body):
    names = [g.name for g in body.vertex_groups]
    rows, columns, values = [], [], []
    for vertex in body.data.vertices:
        total = sum(g.weight for g in vertex.groups) or 1.0
        for g in vertex.groups:
            if g.weight > 0:
                rows.append(vertex.index)
                columns.append(g.group)
                values.append(g.weight / total)
    return names, np.array(rows), np.array(columns), np.array(values)


def _smooth(co, edges, amount, passes):
    """Relax the surface toward its neighbours, with a push back so it keeps its volume. Stronger
    smoothing is a trap: it melts the tufts into beads and the dog looks moulded."""
    count = np.bincount(edges.ravel(), minlength=len(co)).astype(float)
    count[count == 0] = 1

    def relax(points, factor):
        total = np.zeros_like(points)
        for axis in range(3):
            total[:, axis] = (
                np.bincount(edges[:, 0], points[edges[:, 1], axis], len(points))
                + np.bincount(edges[:, 1], points[edges[:, 0], axis], len(points))
            )
        return points + factor * amount[:, None] * (total / count[:, None] - points)

    for _ in range(passes):
        co = relax(co, 0.6)
        co = relax(co, -0.52)
    return co


def _weld(co):
    """One index per place: the mesh is split along its texture seams, and a smoothing that
    does not know it would tear them open."""
    _, first, inverse = np.unique(np.round(co, 5), axis=0, return_index=True, return_inverse=True)
    return first, inverse.ravel()


def shape(body, armature, growth, adult_height, eyes, old=False):
    """Reshape the body and the rig to an age. `eyes` are the painted eyes' centres and half
    widths. Returns the new standing height. `old` applies the senior proportions at the grown
    height instead of scaling an age below adult size."""
    if growth >= 0.999 and not old:
        return adult_height
    p = proportions(1.35 if old else growth)
    scale = _scales(p)
    bones = armature.data.bones
    old = {b.name: np.array(b.head_local) for b in bones}
    new = {}
    for bone in bones:
        if bone.parent is None:
            new[bone.name] = old[bone.name].copy()
            continue
        parent = bone.parent.name
        new[bone.name] = new[parent] + np.array(scale(parent)[1]) * (old[bone.name] - old[parent])

    count = len(body.data.vertices)
    co = np.empty(count * 3)
    body.data.vertices.foreach_get("co", co)
    co = co.reshape(-1, 3)
    names, rows, columns, values = _weights(body)

    def share(test):
        mask = np.array([test(n) for n in names], dtype=float)
        return np.clip(np.bincount(rows, values * mask[columns], count), 0, 1)

    # The coat first: the ruff and the feathering are shorter. The face and the paws keep theirs.
    if p["coat"] > 0:
        first, inverse = _weld(co)
        edges = np.empty(len(body.data.edges) * 2, dtype=np.int64)
        body.data.edges.foreach_get("vertices", edges)
        edges = inverse[edges.reshape(-1, 2)]
        edges = np.unique(np.sort(edges[edges[:, 0] != edges[:, 1]], axis=1), axis=0)
        still = share(lambda n: n in ("head", "jaw", "jaw_01") or "Foot" in n or "Toe" in n)
        amount = np.clip(1 - 1.4 * still, 0, 1)[first]
        co = _smooth(co[first], edges, amount, int(round(80 * p["coat"])))[inverse]

    # The face: a short narrow muzzle and larger eyes. All before the head grows.
    skull = old["head"]
    face = np.clip(1.5 * share(lambda n: n == "head" or n.startswith("jaw")), 0, 1)
    start = skull[1] + 0.035
    ahead = np.maximum(0.0, co[:, 1] - start)
    taper = np.clip(ahead / 0.05, 0, 1) * face * (1 - p["muzzle"])
    middle = np.array([skull[0], 0.0, skull[2] - 0.035])
    co[:, 0] += (middle[0] - co[:, 0]) * taper * 0.42
    co[:, 2] += (middle[2] - co[:, 2]) * taper * 0.30
    co[:, 1] -= ahead * (1 - p["muzzle"]) * face
    for centre, half in eyes:
        away = co - centre
        near = np.exp(-(np.linalg.norm(away, axis=1) / (2.3 * half)) ** 4)
        co += away * (near * (p["eye"] - 1))[:, None]

    moved = np.zeros_like(co)
    for index, name in enumerate(names):
        mine = columns == index
        if name not in old or not mine.any():
            continue
        at = rows[mine]
        own = np.array(scale(name)[0])
        # np.add.at is slow on this many vertices, and one group lists a vertex once.
        moved[at] += values[mine][:, None] * (new[name] + own * (co[at] - old[name]))

    # Down onto the ground, then to the standing height the core gives this age.
    floor = np.percentile(moved[:, 2], 0.02)
    tall = moved[:, 2].max() - floor
    target = adult_height if old else adult_height * (NEWBORN_SCALE + (1 - NEWBORN_SCALE) * growth)
    size = target / tall
    shift = np.array([0.0, 0.0, -floor])
    moved = (moved + shift) * size
    moved[:, 2] = np.maximum(moved[:, 2], 0.0)
    body.data.vertices.foreach_set("co", moved.ravel())
    body.data.update()
    # The adult's baked shading normals describe the adult's fur; this shape needs its own.
    if body.data.has_custom_normals:
        bpy.context.view_layer.objects.active = body
        bpy.ops.mesh.customdata_custom_splitnormals_clear()

    bpy.context.view_layer.objects.active = armature
    bpy.ops.object.mode_set(mode="EDIT")
    for bone in armature.data.edit_bones:
        along = (bone.tail - bone.head) * size
        bone.head = Vector((new[bone.name] + shift) * size)
        bone.tail = bone.head + along
    bpy.ops.object.mode_set(mode="OBJECT")
    return target


def colour(body, growth, old=False):
    """A young coat is lighter and softer than the grown dog's gold, and just as warm: pulled
    toward grey or cream paint, he looks lifeless. Old age greys the muzzle and the area around
    the eyes through a vertex mask, leaving the golden coat underneath."""
    tree = body.data.materials[0].node_tree
    shader = next(n for n in tree.nodes if n.type == "BSDF_PRINCIPLED")
    socket = shader.inputs["Base Color"]
    young = 1 - min(1.0, max(0.0, (growth - 0.12) / 0.75))
    if socket.links and young > 0:
        tint = tree.nodes.new("ShaderNodeHueSaturation")
        tint.inputs["Saturation"].default_value = 1 - 0.16 * young
        tint.inputs["Value"].default_value = 1 + 0.10 * young
        tint.inputs["Hue"].default_value = 0.5 + 0.012 * young
        tree.links.new(socket.links[0].from_socket, tint.inputs["Color"])
        tree.links.new(tint.outputs["Color"], socket)
        normal = next((n for n in tree.nodes if n.type == "NORMAL_MAP"), None)
        if normal is not None:
            strength = normal.inputs["Strength"]
            soft = tree.nodes.new("ShaderNodeMath")  # over the eyelids' own say, when there are lids
            soft.operation = "MULTIPLY"
            soft.inputs[0].default_value = strength.default_value
            soft.inputs[1].default_value = 1 - 0.35 * young
            if strength.links:
                tree.links.new(strength.links[0].from_socket, soft.inputs[0])
            tree.links.new(soft.outputs[0], strength)
    if old:
        _grey_muzzle(body, tree, socket)


def _grey_muzzle(body, tree, socket):
    """Paint a grey mask over the snout and around the eyes and mix it into the base colour."""
    count = len(body.data.vertices)
    co = np.empty(count * 3)
    body.data.vertices.foreach_get("co", co)
    co = co.reshape(-1, 3)
    head_groups = {g.index for g in body.vertex_groups if g.name == "head" or g.name.startswith("jaw")}
    head = np.zeros(count)
    for vertex in body.data.vertices:
        for group in vertex.groups:
            if group.group in head_groups:
                head[vertex.index] += group.weight
    mask = np.zeros(count)
    front = head > 0.35
    if front.any():
        ys = co[front, 1]
        y_high = float(np.percentile(ys, 99.5))
        y_low = float(np.percentile(ys, 5))
        span = max(y_high - y_low, 1e-4)
        # The snout is the front part of the head; the fade reaches back toward the eyes.
        forward = np.clip((co[:, 1] - (y_high - 0.30 * span)) / (0.16 * span), 0, 1)
        forward = forward * forward * (3 - 2 * forward)
        mask = forward * np.clip(head, 0, 1)
        # A little grey around the eyes, symmetric on both sides of the head.
        z = co[:, 2]
        eyes_z = float(np.percentile(z[front], 72))
        near_eyes = np.exp(-((z - eyes_z) / (0.035 * span * 4)) ** 2) * head
        mask = np.maximum(mask, 0.65 * near_eyes * (co[:, 1] > y_high - 0.55 * span))
    attribute = body.data.color_attributes.get("old_grey")
    if attribute is None:
        attribute = body.data.color_attributes.new(name="old_grey", type="FLOAT_COLOR", domain="POINT")
    values = np.ones((count, 4), dtype=np.float32)
    values[:, 0] = values[:, 1] = values[:, 2] = mask
    attribute.data.foreach_set("color", values.ravel())
    node = tree.nodes.new("ShaderNodeAttribute")
    node.attribute_name = "old_grey"
    separate = tree.nodes.new("ShaderNodeSeparateColor")
    tree.links.new(node.outputs["Color"], separate.inputs["Color"])
    mix = tree.nodes.new("ShaderNodeMixRGB")
    mix.blend_type = "MIX"
    mix.inputs["Color2"].default_value = (0.56, 0.52, 0.48, 1.0)
    tree.links.new(separate.outputs["Red"], mix.inputs["Fac"])
    if socket.links:
        tree.links.new(socket.links[0].from_socket, mix.inputs["Color1"])
        tree.links.new(mix.outputs["Color"], socket)
