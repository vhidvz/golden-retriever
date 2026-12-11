"""Grow a real hair groom over the free CC BY sculpt (D-032) and render the gate camera.

    blender -b --factory-startup --python tools/dog/body/groom_base.py -- \
        --model assets/dog/source/scene.gltf --out /tmp/groom/v3.png [--view 3] [--strands 250000] [--samples 24]

The sculpt is a single PBR surface with painted fur; this script samples roots by area, keeps
only the golden fur (the chain collar and the dark nose/eyes are excluded by the base colour),
grows 8-point hair curves with the fur flowing toward the tail and down, colours them from the
base colour, and renders with Cycles. The in-house procedural body is untouched.
"""
import argparse, math, os, sys
import bpy, numpy as np
from mathutils import Vector

ap = argparse.ArgumentParser()
ap.add_argument("--model", required=True)
ap.add_argument("--out", required=True)
ap.add_argument("--view", type=int, default=3)
ap.add_argument("--strands", type=int, default=250000)
ap.add_argument("--samples", type=int, default=24)
ap.add_argument("--elev", type=float, default=0.30)
ap.add_argument("--zoom", type=float, default=1.0)
ap.add_argument("--transparent", action="store_true")
ap.add_argument("--forward", default="0,-1,0", help="the body axis toward the nose, e.g. 1,0,0")
ap.add_argument("--up", default="0,0,1")
a = ap.parse_args(sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else sys.argv[1:])

POINTS = 8
HAIR_PX = 0.18
rng = np.random.default_rng(7)

bpy.ops.wm.read_factory_settings(use_empty=True)
bpy.ops.import_scene.gltf(filepath=a.model)
meshes = [o for o in bpy.context.scene.objects if o.type == "MESH"]
for o in meshes:
    o.select_set(True)
bpy.context.view_layer.objects.active = meshes[0]
bpy.ops.object.join()
body = bpy.context.view_layer.objects.active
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
lo = verts.min(axis=0); hi = verts.max(axis=0)
print("MESH", len(verts), len(tris), "BOUNDS", lo.round(2), hi.round(2), flush=True)

# base colour, downsampled, for the fur mask and the hair tint: the model's own image when it
# has one (the rigged export carries it in the material), the source texture otherwise
colour = None
for mat in body.data.materials:
    if mat and mat.use_nodes:
        for node in mat.node_tree.nodes:
            if node.type == "TEX_IMAGE" and node.image:
                colour = node.image
                break
    if colour:
        break
if colour is None:
    colour = bpy.data.images.load(os.path.join(os.path.dirname(a.model), "textures", "material_0_baseColor.jpeg"))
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
pick = rng.choice(len(tris), size=a.strands, p=weight / weight.sum())
u, v = rng.random(a.strands), rng.random(a.strands)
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

# fur flows toward the tail and hangs down (-Z); the body axis is given by --forward, so the
# same script grooms the source sculpt (facing +Y) and the rigged, re-oriented body (facing +X)
fwd = np.array([float(c) for c in a.forward.split(",")], dtype=float)
fwd /= np.linalg.norm(fwd)
up = np.array([float(c) for c in a.up.split(",")], dtype=float)
up /= np.linalg.norm(up)
side_dir = np.cross(up, fwd)
back = -fwd[None, :]
f = back - n * np.sum(back * n, axis=1)[:, None]
small = np.linalg.norm(f, axis=1) < 1e-4
f[small] = side_dir[None, :]
f /= np.maximum(np.linalg.norm(f, axis=1), 1e-9)[:, None]

# length by region, measured along the body axis: short on the face, long on the ears, tail
# and chest. u runs from the tail end (0) to the nose end (1); the old fixed offsets become
# fractions of the body length so the two orientations behave alike.
axis = verts @ fwd
a0, a1 = float(axis.min()), float(axis.max())
fwd_span = max(a1 - a0, 1e-6)
u = (root @ fwd - a0) / fwd_span
lateral = np.abs(root @ side_dir - float(np.median(verts @ side_dir)))
z0, z1 = lo[2], hi[2]
length = np.full(a.strands, 0.052)
length = np.where(u > 0.76, 0.030, length)                              # face
length = np.where((u > 0.66) & (root[:, 2] > (z0 + z1) * 0.55) & (lateral > 0.22), 0.105, length)  # ears
length = np.where(u < 0.20, 0.120, length)                              # tail
length = np.where((u > 0.61) & (root[:, 2] < (z0 + z1) * 0.5), 0.095, length)  # chest
length = np.where(root[:, 2] < z0 + 0.55, 0.060, length)                # legs
length *= rng.uniform(0.8, 1.15, a.strands)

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
wave = 0.06 * length[:, None] * long[:, :, 0] * np.sin(2.0 * math.pi * 1.6 * k[:, :, 0] + rng.random(a.strands)[:, None]) * k[:, :, 0]
pts += side[:, None, :] * wave[:, :, None]

curves = bpy.data.hair_curves.new("coat")
curves.add_curves([POINTS] * a.strands)
curves.position_data.foreach_set("vector", pts.ravel().astype(np.float32))
px_per_unit = 572 / (max(hi - lo) * 572 / 420)
r = (HAIR_PX / px_per_unit) * (1.0 - 0.8 * np.linspace(0, 1, POINTS))
rad = curves.attributes.new("radius", "FLOAT", "POINT")
rad.data.foreach_set("value", np.tile(r, a.strands).astype(np.float32))
tint_attr = curves.attributes.new("hair_tint", "FLOAT_COLOR", "CURVE")
lin = np.where(tint > 0.04045, ((tint + 0.055) / 1.055) ** 2.4, tint / 12.92)
tint_attr.data.foreach_set("color", np.concatenate([lin, np.ones((a.strands, 1))], axis=1).ravel())
hair = bpy.data.objects.new("coat", curves)
bpy.context.scene.collection.objects.link(hair)

m = bpy.data.materials.new("hair")
m.use_nodes = True
nt = m.node_tree; nt.nodes.clear()
out = nt.nodes.new("ShaderNodeOutputMaterial")
bsdf = nt.nodes.new("ShaderNodeBsdfHairPrincipled")
bsdf.parametrization = "MELANIN"
bsdf.inputs["Melanin"].default_value = 0.18
bsdf.inputs["Melanin Redness"].default_value = 0.58
bsdf.inputs["Roughness"].default_value = 0.42
bsdf.inputs["Random Color"].default_value = 0.16
bsdf.inputs["Random Roughness"].default_value = 0.2
attr = nt.nodes.new("ShaderNodeAttribute"); attr.attribute_type = "GEOMETRY"; attr.attribute_name = "hair_tint"
nt.links.new(attr.outputs["Color"], bsdf.inputs["Tint"])
nt.links.new(bsdf.outputs[0], out.inputs["Surface"])
curves.materials.append(m)

# camera and light: the gate camera, three-quarter
c = (lo + hi) / 2; s = hi - lo
cam = bpy.data.objects.new("cam", bpy.data.cameras.new("cam"))
cam.data.type = "ORTHO"; cam.data.ortho_scale = s[2] * 572 / 420 * a.zoom
bpy.context.scene.collection.objects.link(cam)
bpy.context.scene.camera = cam
quad = [(-1, -1), (1, -1), (-1, 1), (1, 1)]
dvec = Vector((quad[a.view % 4][0], quad[a.view % 4][1], a.elev)).normalized()
cam.location = Vector(c) + dvec * max(s) * 2.2
cam.rotation_euler = (-dvec).to_track_quat("-Z", "Y").to_euler()
world = bpy.data.worlds.new("w"); world.use_nodes = True
world.node_tree.nodes["Background"].inputs["Color"].default_value = (0.74, 0.72, 0.68, 1)
world.node_tree.nodes["Background"].inputs["Strength"].default_value = 1.0
bpy.context.scene.world = world
sun = bpy.data.objects.new("sun", bpy.data.lights.new("sun", "SUN"))
sun.data.energy = 3.0; sun.data.angle = math.radians(18)
sun.rotation_euler = (math.radians(55), 0, math.radians(35)); bpy.context.scene.collection.objects.link(sun)
fill = bpy.data.objects.new("fill", bpy.data.lights.new("fill", "AREA"))
fill.data.energy = 180; fill.data.size = 3.0; fill.location = (2, -3, 2.5)
fill.rotation_euler = (math.radians(60), 0, math.radians(-35)); bpy.context.scene.collection.objects.link(fill)
scene = bpy.context.scene
scene.render.resolution_x, scene.render.resolution_y = 882, 572
scene.render.film_transparent = a.transparent
scene.render.engine = "CYCLES"; scene.cycles.device = "CPU"; scene.cycles.samples = a.samples
scene.cycles_curves.shape = "THICK"
scene.render.image_settings.file_format = "WEBP"; scene.render.image_settings.color_mode = "RGBA"
scene.render.filepath = a.out
os.makedirs(os.path.dirname(a.out), exist_ok=True)
bpy.ops.render.render(write_still=True)
print("WROTE", a.out, flush=True)
