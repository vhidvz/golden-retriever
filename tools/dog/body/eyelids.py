# Eyelids for a body whose eyes are painted on its texture. Without them he sleeps with his eyes
# open and never blinks. The lids are painted too: every vertex stores its place in the nearer
# eye's own frame, and the shader draws the upper lid down over the eye, fur-coloured, with a dark
# lash line at its edge. `bake.py` moves them through the `dog_lids` value: 0 open, 1 closed.
#
# This runs on the adult rest pose, before the age shape: the stored places travel with the skin.

import bpy
import numpy as np
from mathutils import Vector

VALUE = "dog_lids"


def _painted(body):
    """Each face corner's rest position and texture colour."""
    mesh = body.data
    tree = mesh.materials[0].node_tree
    shader = next(n for n in tree.nodes if n.type == "BSDF_PRINCIPLED")
    texture = shader.inputs["Base Color"].links[0].from_node
    width, height = texture.image.size
    pixels = np.empty(width * height * 4, dtype=np.float32)
    texture.image.pixels.foreach_get(pixels)
    pixels = pixels.reshape(height, width, 4)
    uv = np.empty(len(mesh.loops) * 2)
    mesh.uv_layers.active.data.foreach_get("uv", uv)
    uv = uv.reshape(-1, 2) % 1.0
    carriers = np.empty(len(mesh.loops), dtype=np.int64)
    mesh.loops.foreach_get("vertex_index", carriers)
    co = np.empty(len(mesh.vertices) * 3)
    mesh.vertices.foreach_get("co", co)
    co = co.reshape(-1, 3)
    normals = np.empty(len(mesh.vertices) * 3)
    mesh.vertices.foreach_get("normal", normals)
    colour = pixels[
        np.minimum((uv[:, 1] * height).astype(int), height - 1),
        np.minimum((uv[:, 0] * width).astype(int), width - 1), :3]
    # The image gives its pixels in sRGB; the shader mixes in linear light.
    colour = np.where(colour <= 0.04045, colour / 12.92, ((colour + 0.055) / 1.055) ** 2.4)
    return co, normals.reshape(-1, 3)[carriers], carriers, colour, shader, texture


def add(body, armature):
    """Paint the lids. Returns each eye's centre and half width on the adult rest pose."""
    co, normals, carriers, colour, shader, texture = _painted(body)
    head = np.array(armature.data.bones["head"].head_local)
    place = co[carriers]
    dark = colour.mean(axis=1) < 0.04
    # The eyes are the dark paint just ahead of the skull joint and level with it.
    near = (np.abs(place[:, 1] - head[1] - 0.048) < 0.03) & (np.abs(place[:, 2] - head[2] - 0.005) < 0.022)
    frames = np.full((len(co), 3), 9.0, dtype=np.float32)
    best = np.full(len(co), np.inf)
    fur, eyes = [], []
    for side in (-1.0, 1.0):
        mine = dark & near & (side * (place[:, 0] - head[0]) > 0.012) & (np.abs(place[:, 0] - head[0]) < 0.05)
        if mine.sum() < 40:
            raise SystemExit("adapt: no painted eye found; the eyelids need one on each side")
        centre = np.median(place[mine], axis=0)
        mine &= np.linalg.norm(place - centre, axis=1) < 0.017
        centre = (np.percentile(place[mine], 4, axis=0) + np.percentile(place[mine], 96, axis=0)) / 2
        out = Vector(normals[mine].mean(axis=0)).normalized()
        up = (Vector((0, 0, 1)) - out * out.z).normalized()
        across = up.cross(out).normalized()
        axes = np.array([across, up, out])
        spread = np.abs((place[mine] - centre) @ axes.T)
        size = np.percentile(spread, 96, axis=0)
        local = (co - centre) @ axes.T / np.array([size[0], size[1], size[0]])
        distance = np.linalg.norm(local, axis=1)
        closer = distance < best
        frames[closer] = local[closer]
        best[closer] = distance[closer]
        ring = np.linalg.norm((place - centre) @ axes.T / size[0], axis=1)
        ring = (ring > 1.5) & (ring < 2.3) & ~dark
        fur.append(colour[ring].mean(axis=0))
        eyes.append((centre, float(size[0])))
        print("EYE", side, "centre", centre.round(4), "size", size.round(4))
    attribute = body.data.attributes.new("dog_eye", "FLOAT_VECTOR", "POINT")
    attribute.data.foreach_set("vector", frames.ravel())
    # Half way between the eyes the two frames meet, and what is interpolated there means nothing.
    near_eye = body.data.attributes.new("dog_eye_near", "FLOAT", "POINT")
    near_eye.data.foreach_set("value", (best < 2.6).astype(np.float32))
    _paint(body, shader, texture, np.mean(fur, axis=0))
    return eyes


def _paint(body, shader, texture, fur):
    tree = body.data.materials[0].node_tree
    nodes, links = tree.nodes, tree.links

    def op(operation, a, b=None, c=None, clamp=False):
        node = nodes.new("ShaderNodeMath")
        node.operation = operation
        node.use_clamp = clamp
        for socket, value in zip(node.inputs, (a, b, c)):
            if value is None:
                continue
            if isinstance(value, (int, float)):
                socket.default_value = value
            else:
                links.new(value, socket)
        return node.outputs[0]

    def step(value, start, end):
        node = nodes.new("ShaderNodeMapRange")
        node.interpolation_type = "SMOOTHSTEP"
        links.new(value, node.inputs["Value"])
        node.inputs["From Min"].default_value = start
        node.inputs["From Max"].default_value = end
        return node.outputs["Result"]

    def mix(factor, under, over):
        node = nodes.new("ShaderNodeMix")
        node.data_type = "RGBA"
        links.new(factor, node.inputs["Factor"])
        a, b = [s for s in node.inputs if s.type == "RGBA"]
        links.new(under, a)
        b.default_value = (*[float(v) for v in over], 1.0)
        return next(s for s in node.outputs if s.type == "RGBA")

    closed = nodes.new("ShaderNodeValue")
    closed.name = VALUE
    closed.outputs[0].default_value = 0.0
    read = nodes.new("ShaderNodeAttribute")
    read.attribute_name = "dog_eye"
    split = nodes.new("ShaderNodeSeparateXYZ")
    links.new(read.outputs["Vector"], split.inputs[0])
    u, v, w = split.outputs
    square = op("MULTIPLY", u, u)
    radius = op("SQRT", op("ADD", op("ADD", square, op("MULTIPLY", v, v)), op("MULTIPLY", w, w)))
    shut = closed.outputs[0]
    # The lid's edge comes down from above the eye to just under its middle, bowed like the eye.
    edge = op("ADD", op("MULTIPLY_ADD", shut, -2.0, 1.5), op("MULTIPLY", square, 0.32))
    above = op("SUBTRACT", v, edge)
    close = nodes.new("ShaderNodeAttribute")
    close.attribute_name = "dog_eye_near"
    inside = op("MULTIPLY", step(radius, 2.05, 1.35), step(close.outputs["Fac"], 0.9, 1.0))
    showing = step(shut, 0.0, 0.08)
    lid = op("MULTIPLY", op("MULTIPLY", step(above, -0.1, 0.06), inside), showing)
    # Once shut, the paint left below the edge is lower lid as well.
    under = op("MULTIPLY", op("MULTIPLY", step(shut, 0.75, 1.0), inside), 0.85)
    lash = op("MULTIPLY", step(op("ABSOLUTE", above), 0.34, 0.1), step(op("ABSOLUTE", u), 1.4, 1.0))
    lash = op("MULTIPLY", op("MULTIPLY", op("MULTIPLY", lash, showing), inside), 0.92)
    colour = mix(op("MAXIMUM", lid, under), texture.outputs["Color"], fur * 0.94)
    links.new(mix(lash, colour, fur * np.array([0.16, 0.12, 0.12])), shader.inputs["Base Color"])

    # A lid is fur, not a wet eyeball: no shine, and none of the eye's painted relief.
    cover = op("MAXIMUM", lid, under)
    for name, value in (("Roughness", 0.75), ("Metallic", 0.0)):
        socket = shader.inputs[name]
        dull = nodes.new("ShaderNodeMix")
        links.new(cover, dull.inputs["Factor"])
        if socket.links:
            links.new(socket.links[0].from_socket, dull.inputs["A"])
        else:
            dull.inputs["A"].default_value = socket.default_value
        dull.inputs["B"].default_value = value
        links.new(dull.outputs["Result"], socket)
    relief = next((n for n in nodes if n.type == "NORMAL_MAP"), None)
    if relief is not None:
        links.new(op("MULTIPLY_ADD", cover, -relief.inputs["Strength"].default_value,
                     relief.inputs["Strength"].default_value), relief.inputs["Strength"])
