"""The curve coat: grow the free base's hair over any mesh object (D-032, D-034).

    import coat
    hair = coat.grow_coat(body, strands=250000, px_per_unit=276)

Extracted from `groom_base.py` so the gate stills, the bake and the pose tests share one
implementation. Roots are sampled by triangle area and only where the base colour is golden, so
the chain collar and the dark nose stay bare; the fur flows toward the tail and down, and the
length follows the body axis (short face and legs, medium body, long ears, tail and chest).
"""
import math

import bpy
import numpy as np

POINTS = 8
HAIR_PX = 0.18


def _base_colour_image(body, fallback_path=None):
    image = None
    for mat in body.data.materials:
        if mat and mat.use_nodes:
            for node in mat.node_tree.nodes:
                if node.type == "TEX_IMAGE" and node.image:
                    image = node.image
                    break
        if image:
            break
    if image is None and fallback_path:
        image = bpy.data.images.load(fallback_path)
    if image is None:
        raise RuntimeError("coat: the body has no base-colour image")
    return image


def grow_coat(body, strands, px_per_unit, forward=(0.0, 1.0, 0.0), up=(0.0, 0.0, 1.0),
              seed=7, fallback_image=None):
    """Grow the coat over `body` and return the curves object that carries it."""
    rng = np.random.default_rng(seed)
    mesh = body.data
    mw = body.matrix_world
    mesh.calc_loop_triangles()
    verts = np.array([list(mw @ v.co) for v in mesh.vertices])
    rot = mw.to_3x3()
    normals = np.array([list(rot @ v.normal) for v in mesh.vertices])
    normals /= np.maximum(np.linalg.norm(normals, axis=1), 1e-9)[:, None]
    tris = np.array([[lt.vertices[0], lt.vertices[1], lt.vertices[2]] for lt in mesh.loop_triangles])
    loops = np.array([[lt.loops[0], lt.loops[1], lt.loops[2]] for lt in mesh.loop_triangles])
    uvl = mesh.uv_layers.active
    uvs = np.array([list(uvl.data[l].uv) for l in range(len(uvl.data))])[loops]   # (T,3,2)
    lo, hi = verts.min(axis=0), verts.max(axis=0)

    colour = _base_colour_image(body, fallback_image)
    colour.scale(1024, 1024)
    w, h = colour.size
    buf = np.empty(w * h * 4, dtype=np.float32)
    colour.pixels.foreach_get(buf)
    pix = buf.reshape(h, w, 4)[:, :, :3]

    def sample(uv):
        x = np.clip((uv[..., 0] % 1.0) * w, 0, w - 1).astype(int)
        y = np.clip((uv[..., 1] % 1.0) * h, 0, h - 1).astype(int)
        return pix[y, x]

    # roots by area, only on golden fur
    ar = 0.5 * np.linalg.norm(np.cross(verts[tris[:, 1]] - verts[tris[:, 0]],
                                        verts[tris[:, 2]] - verts[tris[:, 0]]), axis=1)
    corner = sample(uvs)                                   # (T,3,3)
    gold = ((corner.max(axis=2) - corner.min(axis=2)) / np.maximum(corner.max(axis=2), 1e-6) > 0.16) \
           & (corner.max(axis=2) > 0.18) & (corner[..., 0] > corner[..., 2])
    weight = ar * gold.min(axis=1)
    pick = rng.choice(len(tris), size=strands, p=weight / weight.sum())
    u, v = rng.random(strands), rng.random(strands)
    flip = u + v > 1.0
    u[flip], v[flip] = 1.0 - u[flip], 1.0 - v[flip]
    wc = 1.0 - u - v
    t = tris[pick]
    uv = uvs[pick]
    mix = lambda arr: (arr[t[:, 0]].T * wc + arr[t[:, 1]].T * u + arr[t[:, 2]].T * v).T
    root, n = mix(verts), mix(normals)
    uvr = (uv[:, 0].T * wc + uv[:, 1].T * u + uv[:, 2].T * v).T
    tint = sample(uvr)
    n /= np.maximum(np.linalg.norm(n, axis=1), 1e-9)[:, None]

    # fur flows toward the tail and hangs down; the body axis comes from the caller
    fwd = np.array(forward, dtype=float)
    fwd /= np.linalg.norm(fwd)
    upv = np.array(up, dtype=float)
    upv /= np.linalg.norm(upv)
    side_dir = np.cross(upv, fwd)
    back = -fwd[None, :]
    f = back - n * np.sum(back * n, axis=1)[:, None]
    small = np.linalg.norm(f, axis=1) < 1e-4
    f[small] = side_dir[None, :]
    f /= np.maximum(np.linalg.norm(f, axis=1), 1e-9)[:, None]

    # length by region, measured along the body axis
    axis = verts @ fwd
    a0, a1 = float(axis.min()), float(axis.max())
    span = max(a1 - a0, 1e-6)
    uu = (root @ fwd - a0) / span
    lateral = np.abs(root @ side_dir - float(np.median(verts @ side_dir)))
    z0, z1 = lo[2], hi[2]
    length = np.full(strands, 0.052)
    length = np.where(uu > 0.76, 0.030, length)                              # face
    length = np.where((uu > 0.66) & (root[:, 2] > (z0 + z1) * 0.55) & (lateral > 0.22), 0.105, length)  # ears
    length = np.where(uu < 0.20, 0.120, length)                              # tail
    length = np.where((uu > 0.61) & (root[:, 2] < (z0 + z1) * 0.5), 0.095, length)  # chest
    length = np.where(root[:, 2] < z0 + 0.55, 0.060, length)                 # legs
    length *= rng.uniform(0.8, 1.15, strands)

    # hair curve points
    k = np.linspace(0.0, 1.0, POINTS)[None, :, None]
    long = np.clip((length - 0.02) / 0.08, 0.0, 1.0)[:, None, None]
    under = np.clip(-n[:, 2], 0.0, 1.0)[:, None, None]
    lift = 0.10 + 0.16 * long
    gravity = (0.10 + 0.75 * long + 1.1 * under * long) * k ** 1.6
    down = np.array([0.0, 0.0, -1.0])
    d = n[:, None, :] * lift * (1.0 - 0.7 * k) + f[:, None, :] * (1.0 - lift) + down[None, None, :] * gravity
    d /= np.linalg.norm(d, axis=2)[:, :, None]
    step = (length[:, None] / (POINTS - 1))[:, :, None]
    pts = root[:, None, :] + np.concatenate([np.zeros_like(d[:, :1]), np.cumsum(d[:, 1:] * step, axis=1)], axis=1)
    height = np.sum((pts - root[:, None, :]) * n[:, None, :], axis=2)
    floor = (0.10 + 0.10 * (1.0 - long[:, :, 0])) * length[:, None] * np.sqrt(k[:, :, 0])
    pts += n[:, None, :] * np.maximum(floor - height, 0.0)[:, :, None]
    side = np.cross(n, f)
    wave = 0.06 * length[:, None] * long[:, :, 0] * np.sin(2.0 * math.pi * 1.6 * k[:, :, 0] + rng.random(strands)[:, None]) * k[:, :, 0]
    pts += side[:, None, :] * wave[:, :, None]

    curves = bpy.data.hair_curves.new("coat")
    curves.add_curves([POINTS] * strands)
    curves.position_data.foreach_set("vector", pts.ravel().astype(np.float32))
    r = (HAIR_PX / px_per_unit) * (1.0 - 0.8 * np.linspace(0, 1, POINTS))
    rad = curves.attributes.new("radius", "FLOAT", "POINT")
    rad.data.foreach_set("value", np.tile(r, strands).astype(np.float32))
    tint_attr = curves.attributes.new("hair_tint", "FLOAT_COLOR", "CURVE")
    lin = np.where(tint > 0.04045, ((tint + 0.055) / 1.055) ** 2.4, tint / 12.92)
    tint_attr.data.foreach_set("color", np.concatenate([lin, np.ones((strands, 1))], axis=1).ravel())
    hair = bpy.data.objects.new("coat", curves)
    bpy.context.scene.collection.objects.link(hair)

    m = bpy.data.materials.new("hair")
    m.use_nodes = True
    nt = m.node_tree
    nt.nodes.clear()
    out = nt.nodes.new("ShaderNodeOutputMaterial")
    bsdf = nt.nodes.new("ShaderNodeBsdfHairPrincipled")
    bsdf.parametrization = "MELANIN"
    bsdf.inputs["Melanin"].default_value = 0.18
    bsdf.inputs["Melanin Redness"].default_value = 0.58
    bsdf.inputs["Roughness"].default_value = 0.42
    bsdf.inputs["Random Color"].default_value = 0.16
    bsdf.inputs["Random Roughness"].default_value = 0.2
    attr = nt.nodes.new("ShaderNodeAttribute")
    attr.attribute_type = "GEOMETRY"
    attr.attribute_name = "hair_tint"
    nt.links.new(attr.outputs["Color"], bsdf.inputs["Tint"])
    nt.links.new(bsdf.outputs[0], out.inputs["Surface"])
    curves.materials.append(m)
    return hair
