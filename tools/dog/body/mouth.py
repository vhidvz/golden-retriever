# A mouth that opens, for a body whose mouth is only painted on. The source rig's `jaw_01` carries
# the whole muzzle, and nothing carries the lower jaw, so opening it tipped the nose and he yawned
# with his mouth shut. Here the skin is cut along the painted lips, the part below is given to the
# `jaw` bone, which gets its hinge at the corners, and behind the cut there is a dark mouth with a
# tongue in it.
#
# This runs on the adult rest pose, before the age shape, which carries it along with the muzzle.
# Shut, the two edges of the cut lie on each other and nothing of it shows.

import math

import bmesh
import bpy
import numpy as np

JAW = "jaw"
# The groove between the painted lips, seen from below on the adult rest pose: (x, y) from the left
# corner round the front to the right one. The source's head is turned a little, so it is not even.
LIPS = np.array([
    (-0.0395, 0.4515), (-0.0350, 0.4650), (-0.0355, 0.4755), (-0.0364, 0.4860), (-0.0362, 0.4995),
    (-0.0349, 0.5130), (-0.0300, 0.5205), (-0.0200, 0.5270), (-0.0100, 0.5245), (-0.0033, 0.5200),
    (0.0029, 0.5100), (0.0097, 0.4975), (0.0143, 0.4840), (0.0182, 0.4755), (0.0226, 0.4690),
    (0.0290, 0.4668),
])
LIP_TOP = 0.5335  # the groove is no higher than this
HINGE = (0.014, 0.529)  # how far behind the corners, and the height
# The lower lip gives over this length ahead of the corners instead of folding at one line.
GIVE = 0.026
INSIDE = (0.085, 0.016, 0.016)
TONGUE = (0.62, 0.19, 0.20)


def _ahead(points):
    """How far ahead of the line between the two corners each point is."""
    (x0, y0), (x1, y1) = LIPS[0], LIPS[-1]
    return points[:, 1] - (y0 + (y1 - y0) * (points[:, 0] - x0) / (x1 - x0))


def add(body, armature):
    """Open the mouth. Returns the direction of the jaw's hinge, from his left to his right."""
    count = len(body.data.vertices)
    co = np.empty(count * 3)
    body.data.vertices.foreach_get("co", co)
    co = co.reshape(-1, 3)
    lower = _within(co, LIPS) & (co[:, 2] < LIP_TOP)
    if not 100 < lower.sum() < 0.02 * count:
        raise SystemExit(f"adapt: {lower.sum()} vertices under the mouth; is this another body?")
    co, lower = _cut(body, co, lower)
    _weigh(body, co, lower)
    _place_hinge(armature)
    _paint_inside(body, armature)
    _lining(body)
    across = LIPS[-1] - LIPS[0]
    return [round(float(v), 4) for v in (*(across / np.linalg.norm(across)), 0.0)]


def _within(co, outline):
    """Which points lie inside the outline, looking from below."""
    x, y = co[:, 0], co[:, 1]
    inside = np.zeros(len(co), dtype=bool)
    for (x0, y0), (x1, y1) in zip(outline, np.roll(outline, -1, axis=0)):
        crosses = (y0 > y) != (y1 > y)
        inside ^= crosses & (x < (x1 - x0) * (y - y0) / (y1 - y0 if y1 != y0 else 1e-9) + x0)
    return inside


def _give(points):
    part = np.clip(_ahead(points) / GIVE, 0, 1)
    return part * part * (3 - 2 * part)


def _weigh(body, co, lower):
    groups = body.vertex_groups
    group = groups.get(JAW) or groups.new(name=JAW)
    amount = np.where(lower, _give(co), 0.0)
    # Read whole before anything is written: a change to a vertex's groups moves the others.
    carried = [[(g.group, g.weight) for g in v.groups if g.group != group.index] for v in body.data.vertices]
    group.remove(range(len(co)))  # the source left a few stray hundredths here
    for index in np.flatnonzero(amount > 0):
        mine = float(amount[index])
        total = sum(w for _, w in carried[index]) or 1.0
        for other, weight in carried[index]:
            groups[other].add([int(index)], weight / total * (1 - mine), "REPLACE")
        group.add([int(index)], mine, "REPLACE")


def _place_hinge(armature):
    bpy.context.view_layer.objects.active = armature
    bpy.ops.object.mode_set(mode="EDIT")
    bone = armature.data.edit_bones[JAW]
    along = bone.tail - bone.head
    bone.use_connect = False
    middle = (LIPS[0] + LIPS[-1]) / 2
    bone.head = (float(middle[0]), float(middle[1]) - HINGE[0], HINGE[1])
    bone.tail = bone.head + along
    bpy.ops.object.mode_set(mode="OBJECT")


def _nearest(x, y):
    point = np.array([x, y])
    best = None
    for a, b in zip(LIPS[:-1], LIPS[1:]):
        t = np.clip(np.dot(point - a, b - a) / np.dot(b - a, b - a), 0, 1)
        on = a + t * (b - a)
        if best is None or np.linalg.norm(on - point) < np.linalg.norm(best - point):
            best = on
    return float(best[0]), float(best[1])


def _cut(body, co, lower):
    """Part the lips. Returns the places again, and which vertices are the lower jaw's own."""
    mesh = bmesh.new()
    mesh.from_mesh(body.data)
    under = mesh.verts.layers.int.new("dog_lower")
    for vertex, mine in zip(mesh.verts, lower):
        vertex[under] = int(mine)
    seam = [
        edge for edge in mesh.edges
        if len(edge.link_faces) == 2 and all(v[under] for v in edge.verts)
        and any(not v[under] for f in edge.link_faces for v in f.verts)
        and _ahead(np.array([v.co[:] for v in edge.verts])).min() > 0.0015
    ]
    # The edge of the cut follows the groove itself, not the corners of the triangles beside it.
    for vertex in {v for e in seam for v in e.verts}:
        x, y = _nearest(vertex.co.x, vertex.co.y)
        if math.hypot(x - vertex.co.x, y - vertex.co.y) < 0.005:
            vertex.co.x, vertex.co.y = x, y
    upper = {f for e in seam for v in e.verts for f in v.link_faces if any(not w[under] for w in f.verts)}
    bmesh.ops.split_edges(mesh, edges=seam)
    # What now hangs only from faces of the upper lip belongs to the upper lip.
    for vertex in mesh.verts:
        if vertex[under] and vertex.link_faces and all(f in upper for f in vertex.link_faces):
            vertex[under] = 0
    mine = np.array([bool(v[under]) for v in mesh.verts])
    places = np.array([v.co[:] for v in mesh.verts])
    mesh.verts.layers.int.remove(under)
    mesh.to_mesh(body.data)
    mesh.free()
    return places, mine


def _paint_inside(body, armature):
    count = len(body.data.vertices)
    co = np.empty(count * 3)
    body.data.vertices.foreach_get("co", co)
    co = co.reshape(-1, 3)
    skull = armature.data.bones["head"].head_local
    muzzle = (co[:, 1] > skull.y + 0.02) & (co[:, 2] < skull.z + 0.01) & (np.abs(co[:, 0] - skull.x) < 0.06)
    attribute = body.data.attributes.new("dog_mouth", "FLOAT", "POINT")
    attribute.data.foreach_set("value", muzzle.astype(np.float32))
    material = body.data.materials[0]
    material.use_backface_culling = False
    nodes, links = material.node_tree.nodes, material.node_tree.links
    shader = next(n for n in nodes if n.type == "BSDF_PRINCIPLED")
    geometry = nodes.new("ShaderNodeNewGeometry")
    read = nodes.new("ShaderNodeAttribute")
    read.attribute_name = "dog_mouth"
    inside = nodes.new("ShaderNodeMath")
    inside.operation = "MULTIPLY"
    links.new(geometry.outputs["Backfacing"], inside.inputs[0])
    links.new(read.outputs["Fac"], inside.inputs[1])
    mix = nodes.new("ShaderNodeMix")
    mix.data_type = "RGBA"
    links.new(inside.outputs[0], mix.inputs["Factor"])
    a, b = [s for s in mix.inputs if s.type == "RGBA"]
    links.new(shader.inputs["Base Color"].links[0].from_socket, a)
    b.default_value = (*INSIDE, 1.0)
    links.new(next(s for s in mix.outputs if s.type == "RGBA"), shader.inputs["Base Color"])


def _rows(count):
    """Points across the mouth from the corners to the front: (left, right) for each row."""
    front = int(np.argmax(LIPS[:, 1]))
    sides = []
    for side in (LIPS[:front + 1], LIPS[front:][::-1]):
        length = np.r_[0, np.cumsum(np.linalg.norm(np.diff(side, axis=0), axis=1))]
        at = np.linspace(0, length[-1], count)
        sides.append(np.c_[np.interp(at, length, side[:, 0]), np.interp(at, length, side[:, 1])])
    return sides[0], sides[1]


def _groove(y):
    """The height of the groove: level along the cheeks, rising round the front."""
    return np.interp(y, (0.45, 0.47, 0.49, 0.505, 0.515, 0.527), (0.5235, 0.523, 0.5205, 0.5205, 0.525, 0.532))


def _sheet(rows, across, height, wide=0.91):
    """A surface over the rows; `height(u, t)` is its rise above the groove, u from -1 to 1."""
    left, right = _rows(rows)
    points, faces = [], []
    for row, (a, b) in enumerate(zip(left, right)):
        for k in range(across + 1):
            u = 2 * k / across - 1
            x, y = (a + b) / 2 + (b - a) / 2 * u * wide
            edge = _groove(a[1]) * (1 - (u + 1) / 2) + _groove(b[1]) * (u + 1) / 2
            points.append((x, y - 0.0015 * (row == rows - 1), edge + height(u, row / (rows - 1))))
    for row in range(rows - 1):
        for k in range(across):
            i = row * (across + 1) + k
            faces.append((i, i + 1, i + across + 2, i + across + 1))
    return points, faces


def _lining(body):
    """The roof, the floor and the tongue. They meet at the corners, so there is no looking past."""
    def bowl(u):
        return 1 - u * u

    def tongue(u, t, top):
        thick = 0.0022 * np.sqrt(max(0.0, 1 - u * u)) * (1 if top else -1)
        groove = 0.0008 * np.exp(-(u / 0.25) ** 2) * top
        return 0.0030 * bowl(0.5 * u) + thick - groove

    parts = [
        ("dog_mouth_roof", INSIDE, 0.6, "head", *_sheet(12, 8, lambda u, t: 0.0075 * bowl(u))),
        ("dog_mouth_floor", INSIDE, 0.6, JAW, *_sheet(12, 8, lambda u, t: -0.0015 * bowl(u))),
    ]
    points, faces = [], []
    for top in (True, False):
        p, f = _sheet(16, 10, lambda u, t, top=top: tongue(u, t, top), wide=1.0)
        p = np.array(p).reshape(16, 11, 3)
        middle = p.mean(axis=1, keepdims=True)
        t = np.linspace(0, 1, 16)
        # Narrower than the jaw, round at the tip, and short of the lip.
        shape = 0.62 * np.sqrt(np.clip(1 - np.clip((t - 0.62) / 0.36, 0, 1) ** 2, 0, 1))
        p[:, :, :2] = middle[:, :, :2] + (p[:, :, :2] - middle[:, :, :2]) * shape[:, None, None]
        p[:, :, 1] -= 0.006 * t[:, None]
        faces += [tuple(i + len(points) for i in (face if top else face[::-1])) for face in f]
        points += [tuple(v) for v in p.reshape(-1, 3)]
    parts.append(("dog_tongue", TONGUE, 0.36, JAW, points, faces))

    made = [_part(body, *part) for part in parts]
    bpy.ops.object.select_all(action="DESELECT")
    for each in [*made, body]:
        each.select_set(True)
    bpy.context.view_layer.objects.active = body
    bpy.ops.object.join()


def _part(body, name, colour, rough, bone, points, faces):
    mesh = bpy.data.meshes.new(name)
    mesh.from_pydata([tuple(map(float, p)) for p in points], [], faces)
    mesh.shade_smooth()
    material = bpy.data.materials.new(name)
    if material.node_tree is None:
        material.use_nodes = True
    skin = next(n for n in material.node_tree.nodes if n.type == "BSDF_PRINCIPLED")
    skin.inputs["Base Color"].default_value = (*colour, 1.0)
    skin.inputs["Roughness"].default_value = rough
    mesh.materials.append(material)
    part = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(part)
    # At the corners everything stays with the skull; ahead of them the floor rides on the jaw.
    give = _give(np.array(points)) if bone == JAW else np.zeros(len(points))
    for group_name, weights in ((JAW, give), ("head", 1 - give)):
        group = part.vertex_groups.new(name=group_name)
        for index, weight in enumerate(weights):
            if weight > 0:
                group.add([index], float(weight), "REPLACE")
    return part
