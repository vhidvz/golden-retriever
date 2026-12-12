"""The curve coat: grow the free base's hair over any mesh object (D-032, D-034).

    builder = coat.CoatBuilder(body, strands=250000, px_per_unit=442)
    hair = builder.grow()               # rest pose
    hair = builder.grow(verts, normals)  # a posed frame's deformed vertices and normals

Roots are sampled by triangle area and only where the base colour is golden, so the chain collar
and the dark nose stay bare; the fur flows toward the tail and down, and the length follows the
body axis (short face and legs, medium body, long ears, tail and chest).

The builder exists for the bake: everything that depends only on the mesh's topology and UVs
(triangles, corner colours, the golden mask, the per-strand root sample, the tint) is computed
once, so an animated frame only has to move the vertices, re-derive the roots and write the
curves. `grow_coat()` is the one-shot form the still renderer uses.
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


class CoatBuilder:
    """Static coat data for one mesh; `grow()` draws it for one pose."""

    def __init__(self, body, strands, px_per_unit, forward=(0.0, 1.0, 0.0),
                 up=(0.0, 0.0, 1.0), seed=7, fallback_image=None):
        self.body = body
        self.strands = int(strands)
        self.px_per_unit = float(px_per_unit)
        self.rng = np.random.default_rng(seed)
        mesh = body.data
        self.mw = body.matrix_world
        self.rot = np.array(self.mw.to_3x3())
        mesh.calc_loop_triangles()
        self.verts0 = self._read("co")
        self.normals0 = self._read_normals()
        self.translation = np.array(self.mw.translation)
        # static geometry is kept in world space, like the curves; a posed frame converts its
        # local arrays the same way before mixing roots
        self.verts0 = self.verts0 @ self.rot.T + self.translation
        self.normals0 = self.normals0 @ self.rot.T
        self.tris = np.array([[lt.vertices[0], lt.vertices[1], lt.vertices[2]]
                              for lt in mesh.loop_triangles])
        loops = np.array([[lt.loops[0], lt.loops[1], lt.loops[2]] for lt in mesh.loop_triangles])
        uvl = mesh.uv_layers.active
        self.uvs = np.array([list(uvl.data[l].uv) for l in range(len(uvl.data))])[loops]
        lo, hi = self.verts0.min(axis=0), self.verts0.max(axis=0)
        self.lo, self.hi = lo, hi

        colour = _base_colour_image(body, fallback_image)
        colour.scale(1024, 1024)
        w, h = colour.size
        buf = np.empty(w * h * 4, dtype=np.float32)
        colour.pixels.foreach_get(buf)
        self.pix = buf.reshape(h, w, 4)[:, :, :3]
        self.size = (w, h)

        # the per-strand sample is independent of the pose: pick a triangle by area (only on
        # golden fur), then a point in it by barycentric coordinates
        ar = 0.5 * np.linalg.norm(np.cross(self.verts0[self.tris[:, 1]] - self.verts0[self.tris[:, 0]],
                                            self.verts0[self.tris[:, 2]] - self.verts0[self.tris[:, 0]]), axis=1)
        corner = self._sample(self.uvs)                       # (T,3,3)
        gold = ((corner.max(axis=2) - corner.min(axis=2)) / np.maximum(corner.max(axis=2), 1e-6) > 0.16) \
               & (corner.max(axis=2) > 0.18) & (corner[..., 0] > corner[..., 2])
        weight = ar * gold.min(axis=1)
        self.pick = self.rng.choice(len(self.tris), size=self.strands, p=weight / weight.sum())
        u, v = self.rng.random(self.strands), self.rng.random(self.strands)
        flip = u + v > 1.0
        u[flip], v[flip] = 1.0 - u[flip], 1.0 - v[flip]
        self.u, self.v = u, v
        self.wc = 1.0 - u - v
        t = self.tris[self.pick]
        self.t0, self.t1, self.t2 = t[:, 0], t[:, 1], t[:, 2]
        uv = self.uvs[self.pick]
        self.uv_root = (uv[:, 0].T * self.wc + uv[:, 1].T * u + uv[:, 2].T * v).T
        self.tint = self._sample(self.uv_root)

        self.fwd = np.array(forward, dtype=float)
        self.fwd /= np.linalg.norm(self.fwd)
        self.upv = np.array(up, dtype=float)
        self.upv /= np.linalg.norm(self.upv)
        self.side_dir = np.cross(self.upv, self.fwd)

        axis = self.verts0 @ self.fwd
        self.a0, self.a1 = float(axis.min()), float(axis.max())
        self.median_side = float(np.median(self.verts0 @ self.side_dir))
        self.radii = (HAIR_PX / self.px_per_unit) * (1.0 - 0.8 * np.linspace(0, 1, POINTS))
        # per-strand randomness is drawn once: a new draw per frame would make the coat flicker
        self.length_jitter = self.rng.uniform(0.8, 1.15, self.strands)
        self.wave_phase = self.rng.random(self.strands)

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
        self.material = m

    def _read(self, attr):
        n = len(self.body.data.vertices)
        arr = np.empty(n * 3, dtype=np.float64)
        self.body.data.vertices.foreach_get(attr, arr)
        return arr.reshape(-1, 3)

    def _read_normals(self):
        n = len(self.body.data.vertices)
        arr = np.empty(n * 3, dtype=np.float64)
        self.body.data.vertex_normals.foreach_get("vector", arr)
        return arr.reshape(-1, 3)

    def _sample(self, uv):
        w, h = self.size
        x = np.clip((uv[..., 0] % 1.0) * w, 0, w - 1).astype(int)
        y = np.clip((uv[..., 1] % 1.0) * h, 0, h - 1).astype(int)
        return self.pix[y, x]

    def grow(self, verts=None, normals=None):
        """Build the curves for one pose; `verts`/`normals` are the deformed mesh's arrays."""
        if verts is None:
            verts, normals = self.verts0, self.normals0
        else:
            verts = np.asarray(verts, dtype=np.float64) @ self.rot.T + self.translation
            normals = np.asarray(normals, dtype=np.float64) @ self.rot.T
        root = verts[self.t0] * self.wc[:, None] + verts[self.t1] * self.u[:, None] + verts[self.t2] * self.v[:, None]
        n = normals[self.t0] * self.wc[:, None] + normals[self.t1] * self.u[:, None] + normals[self.t2] * self.v[:, None]
        n /= np.maximum(np.linalg.norm(n, axis=1), 1e-9)[:, None]

        back = -self.fwd[None, :]
        f = back - n * np.sum(back * n, axis=1)[:, None]
        small = np.linalg.norm(f, axis=1) < 1e-4
        f[small] = self.side_dir[None, :]
        f /= np.maximum(np.linalg.norm(f, axis=1), 1e-9)[:, None]

        uu = (root @ self.fwd - self.a0) / max(self.a1 - self.a0, 1e-6)
        lateral = np.abs(root @ self.side_dir - self.median_side)
        z0, z1 = self.lo[2], self.hi[2]
        length = np.full(self.strands, 0.052)
        length = np.where(uu > 0.76, 0.030, length)                              # face
        length = np.where((uu > 0.66) & (root[:, 2] > (z0 + z1) * 0.55) & (lateral > 0.22), 0.105, length)  # ears
        length = np.where(uu < 0.20, 0.120, length)                              # tail
        length = np.where((uu > 0.61) & (root[:, 2] < (z0 + z1) * 0.5), 0.095, length)  # chest
        length = np.where(root[:, 2] < z0 + 0.55, 0.060, length)                 # legs
        length *= self.length_jitter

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
        wave = 0.06 * length[:, None] * long[:, :, 0] * np.sin(2.0 * math.pi * 1.6 * k[:, :, 0] + self.wave_phase[:, None]) * k[:, :, 0]
        pts += side[:, None, :] * wave[:, :, None]

        wpts = pts.reshape(-1, 3)
        curves = bpy.data.hair_curves.new("coat")
        curves.add_curves([POINTS] * self.strands)
        curves.position_data.foreach_set("vector", wpts.ravel().astype(np.float32))
        rad = curves.attributes.new("radius", "FLOAT", "POINT")
        rad.data.foreach_set("value", np.tile(self.radii, self.strands).astype(np.float32))
        tint_attr = curves.attributes.new("hair_tint", "FLOAT_COLOR", "CURVE")
        lin = np.where(self.tint > 0.04045, ((self.tint + 0.055) / 1.055) ** 2.4, self.tint / 12.92)
        tint_attr.data.foreach_set("color", np.concatenate([lin, np.ones((self.strands, 1))], axis=1).ravel())
        hair = bpy.data.objects.new("coat", curves)
        bpy.context.scene.collection.objects.link(hair)
        curves.materials.append(self.material)
        return hair


def grow_coat(body, strands, px_per_unit, forward=(0.0, 1.0, 0.0), up=(0.0, 0.0, 1.0),
              seed=7, fallback_image=None):
    """The one-shot form: build a coat over `body` in its current pose and return the curves."""
    builder = CoatBuilder(body, strands, px_per_unit, forward, up, seed, fallback_image)
    return builder.grow()
