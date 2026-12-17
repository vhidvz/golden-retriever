"""Rig the free CC BY base (D-032, D-034) on the canonical bone set and render a pose test.

    blender -b --factory-startup --python tools/dog/body/rig_base.py -- \
        --model assets/dog/source/scene.gltf --out /tmp/base_rigged.blend [--render /tmp/pose]

The sculpt is a single unrigged surface in a raised-tail show pose, turned about 28 degrees in its
own ground plane. The script joins it, turns it so the paws-to-nose axis is +X, puts the paws on
z=0, and builds the same 25 bones the in-house body uses, from landmarks measured on this mesh.
Skin weights are a distance falloff to each bone segment, the strongest six per vertex: enough to test a
pose without Blender's bone heat, which is slow and unreliable on a joined triangulated sculpt.
The lower-joint bones (D-037) are gated to their own leg (P2a): a distance falloff alone lets the
elbow/hock and paw bones capture the belly behind the foreleg, and a large posture fold then drags
that surface. The bone names match `build_dog.py`, so a pose recorded for the in-house body
applies here.
"""
import argparse, math, sys
import bpy, numpy as np
from mathutils import Matrix, Vector

ap = argparse.ArgumentParser()
ap.add_argument("--model", required=True)
ap.add_argument("--out", required=True)
ap.add_argument("--render", default="")
ap.add_argument("--falloff", type=float, default=0.55)
ap.add_argument("--sharpness", type=float, default=3.0)
a = ap.parse_args(sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else sys.argv[1:])

# --- the mesh, joined, turned so the dog faces +X with its paws on z = 0 -------------------
bpy.ops.wm.read_factory_settings(use_empty=True)
bpy.ops.import_scene.gltf(filepath=a.model)
meshes = [o for o in bpy.context.scene.objects if o.type == "MESH"]
for o in meshes:
    o.select_set(True)
bpy.context.view_layer.objects.active = meshes[0]
bpy.ops.object.join()
body = bpy.context.view_layer.objects.active
body.select_set(True)
bpy.ops.object.parent_clear(type='CLEAR_KEEP_TRANSFORM')

vs = np.array([list(body.matrix_world @ v.co) for v in body.data.vertices])
ground = vs[vs[:, 2] < vs[:, 2].min() + 0.06]
front = ground[ground[:, 1] < np.median(ground[:, 1])]
hind = ground[ground[:, 1] >= np.median(ground[:, 1])]
axis = front.mean(0) - hind.mean(0)
angle = math.atan2(axis[1], axis[0])
body.data.transform(Matrix.Rotation(-angle, 4, 'Z'))
vs = np.array([list(body.matrix_world @ v.co) for v in body.data.vertices])
body.data.transform(Matrix.Translation((0, 0, -vs[:, 2].min())))
vs = np.array([list(body.matrix_world @ v.co) for v in body.data.vertices])
lo, hi = vs.min(0), vs.max(0)
print("BODY verts", len(vs), "bounds", lo.round(3), hi.round(3), flush=True)

# --- the canonical bones, in the oriented mesh's coordinates --------------------------------
# (name, parent, head, tail). Measured on this sculpt: ground z=0, back top 1.25, nose
# (0.906, 0.261, 1.264), tail tip (-1.03, -0.03, 1.22), paws at the four ground clusters.
B = [
    ("hips", None, (-0.50, -0.10, 0.85), (0.30, -0.10, 0.88)),
    ("chest", "hips", (0.30, -0.10, 0.88), (0.50, -0.05, 1.00)),
    ("neck", "chest", (0.50, -0.05, 1.00), (0.62, 0.00, 1.18)),
    ("head", "neck", (0.62, 0.00, 1.18), (0.78, 0.05, 1.30)),
    ("muzzle", "head", (0.78, 0.05, 1.30), (0.90, 0.25, 1.26)),
    ("jaw", "head", (0.75, 0.06, 1.16), (0.88, 0.20, 1.14)),
    ("ear_l", "head", (0.60, 0.26, 1.36), (0.55, 0.34, 1.12)),
    ("ear_r", "head", (0.60, -0.27, 1.36), (0.55, -0.36, 1.12)),
    ("tail1", "hips", (-0.55, -0.06, 1.05), (-0.75, -0.05, 1.20)),
    ("tail2", "tail1", (-0.75, -0.05, 1.20), (-0.92, -0.04, 1.32)),
    ("tail3", "tail2", (-0.92, -0.04, 1.32), (-1.03, -0.03, 1.22)),
]
for side, s in (("l", 1), ("r", -1)):
    y0, y1 = (0.06, 0.056) if s > 0 else (-0.29, -0.287)
    x0, x1 = (0.54, 0.529) if s > 0 else (0.44, 0.409)
    B += [
        (f"front_{side}_upper", "chest", (x0, y0, 0.90), (x0 - 0.01, y0, 0.55)),
        (f"front_{side}_lower", f"front_{side}_upper", (x0 - 0.01, y0, 0.55), (x1, y1, 0.22)),
        (f"front_{side}_paw", f"front_{side}_lower", (x1, y1, 0.22), (x1, y1, 0.02)),
    ]
    hx, hy = (-0.55, -0.30) if s < 0 else (-0.45, 0.08)
    hky, hkx = hy, hx
    B += [
        (f"hind_{side}_upper", "hips", (hx, hy, 0.85), (hx - 0.05, hy - 0.03 * s, 0.55)),
        (f"hind_{side}_lower", f"hind_{side}_upper", (hx - 0.05, hy - 0.03 * s, 0.55),
         (hx - 0.11, hy - 0.03 * s, 0.30)),
        (f"hind_{side}_foot", f"hind_{side}_lower", (hx - 0.11, hy - 0.03 * s, 0.30),
         (hx - 0.14, hy - 0.03 * s, 0.10)),
        (f"hind_{side}_paw", f"hind_{side}_foot", (hx - 0.14, hy - 0.03 * s, 0.10),
         (hx - 0.145, hy - 0.03 * s, 0.02)),
    ]
B = [(n, p, tuple(map(float, h)), tuple(map(float, t))) for n, p, h, t in B]
print("BONES", len(B), flush=True)

arm_data = bpy.data.armatures.new("dog")
rig = bpy.data.objects.new("dog_rig", arm_data)
bpy.context.scene.collection.objects.link(rig)
bpy.context.view_layer.objects.active = rig
bpy.ops.object.mode_set(mode='EDIT')
made = {}
for name, parent, head, tail in B:
    eb = arm_data.edit_bones.new(name)
    eb.head, eb.tail = head, tail
    if parent:
        eb.parent = made[parent]
        eb.use_connect = False
    made[name] = eb
bpy.ops.object.mode_set(mode='OBJECT')

# --- skin: distance to each bone segment, a smooth falloff, six bones per vertex ---------------
P = np.array([list(body.matrix_world @ v.co) for v in body.data.vertices], dtype=np.float64)
N = len(P)
heads = np.array([b[2] for b in B])
tails = np.array([b[3] for b in B])
W = np.zeros((N, len(B)))
D = np.zeros((N, len(B)))
for i in range(len(B)):
    h, t = heads[i], tails[i]
    d = t - h
    L2 = float(d @ d)
    u = np.clip(((P - h) @ d) / max(L2, 1e-9), 0.0, 1.0)[:, None]
    dist = np.linalg.norm(P - (h + u * d), axis=1)
    D[:, i] = dist
    w = np.maximum(0.0, 1.0 - dist / a.falloff) ** a.sharpness
    W[:, i] = w

# --- the leg gate (P2a): a lower-joint bone owns only its own leg -------------------------------
# The falloff alone gave belly vertices (e.g. rig-space (0.242, 0.036, 0.312), 1 cm under the
# chest) 0.406 front_l_lower + 0.344 front_l_paw, so a folded elbow dragged the belly. The gate
# keeps the lower-joint bones on their own leg and out of the torso: (a) a torso volume between
# the legs' transverse planes, above the chest ruff's lowest tufts, where those bones get no
# weight, and (b) a wide capsule window that trims the far falloff on the flanks. Both fade over
# a band: this sculpt's fur is thick, and a hard cut through it tears the mesh when posed. The
# upper-leg bones keep the falloff, so the shoulder/hip blend and the body behind them still
# carry weight.
LOWER_CAP = {  # (full weight within, zero beyond); the limb's fur ends by 0.27, so these trim
               # only the far falloff on the flanks and let the limb's own fur keep its weight
    "front_l_lower": (0.34, 0.50), "front_r_lower": (0.34, 0.50),
    "front_l_paw": (0.34, 0.50), "front_r_paw": (0.34, 0.50),
    "hind_l_lower": (0.28, 0.44), "hind_r_lower": (0.28, 0.44),
    "hind_l_foot": (0.28, 0.44), "hind_r_foot": (0.28, 0.44),
    "hind_l_paw": (0.28, 0.44), "hind_r_paw": (0.28, 0.44),
}
BODY_BLEND = 0.045      # the torso volume's fade; deeper than this the lower-joint weight is 0
# The torso spans from the front legs' roots to the hind legs' roots and between the left and
# right legs, above the paws: behind the front roots, in front of the hind roots, medial of the
# flank feathering, and above the chest ruff's lowest tufts (z 0.24).
LEG_BODY_MARGIN = 0.15
front_x = min(h[0] for n, _, h, _ in B if n in ("front_l_upper", "front_r_upper"))
hind_x = max(h[0] for n, _, h, _ in B if n in ("hind_l_upper", "hind_r_upper"))
BODY_X = (hind_x + LEG_BODY_MARGIN, front_x - LEG_BODY_MARGIN)  # x inside is the torso
BODY_Y = (-0.36, 0.10)  # the belly proper, medial of the flank feathering
BODY_FLOOR_Z = 0.24
lower_idx = [i for i, b in enumerate(B) if b[0] in LOWER_CAP]
# 0 on the body, 1 beyond it; the P1 belly vertex is 0.048 inside the x plane, so it is 0.
inside = np.minimum(P[:, 0] - BODY_X[0], BODY_X[1] - P[:, 0])
inside = np.minimum(inside, P[:, 1] - BODY_Y[0])
inside = np.minimum(inside, BODY_Y[1] - P[:, 1])
inside = np.minimum(inside, P[:, 2] - BODY_FLOOR_Z)
body_w = np.clip(inside / BODY_BLEND, 0.0, 1.0)
body_keep = 1.0 - body_w * body_w * (3.0 - 2.0 * body_w)  # smoothstep at both ends
lower_mask = np.ones_like(W)
for i in lower_idx:
    inner, outer = LOWER_CAP[B[i][0]]
    t = np.clip((outer - D[:, i]) / (outer - inner), 0.0, 1.0)
    lower_mask[:, i] = (t * t * (3.0 - 2.0 * t)) * body_keep
W *= lower_mask
near = D[:, lower_idx] < a.falloff
print("SKIN gate: body x", tuple(round(v, 3) for v in BODY_X), "floor z", BODY_FLOOR_Z,
      "gated", int((near & (lower_mask[:, lower_idx] < 1.0)).sum()),
      "zeroed", int((near & (lower_mask[:, lower_idx] == 0.0)).sum()),
      "of", int(near.sum()), "in-falloff lower-bone entries", flush=True)

# The mask ramps meet fur whose only nearby bone is the one being faded; normalising that alone
# amplifies a millimetre of difference into a needle. Smooth the weight field over the surface
# (eight Jacobi passes) and re-apply the smoothstep mask, whose zero slope at both ends keeps the
# torso and the far flanks exactly zero without a seam.
edges = np.empty(len(body.data.edges) * 2, dtype=np.int32)
body.data.edges.foreach_get("vertices", edges)
edges = edges.reshape(-1, 2)
deg = np.bincount(edges.ravel(), minlength=N).astype(np.float64)
deg[deg == 0] = 1.0
for _ in range(8):
    acc = np.empty_like(W)
    for col in range(len(B)):
        acc[:, col] = (0.5 * W[:, col]
                       + 0.5 * (np.bincount(edges[:, 0], weights=W[edges[:, 1], col], minlength=N)
                                + np.bincount(edges[:, 1], weights=W[edges[:, 0], col], minlength=N)) / deg)
    W = acc
W *= lower_mask
print("SKIN smoothed lower weights over the mesh", flush=True)

keep = np.argsort(-W, axis=1)[:, :6]
Wk = np.zeros_like(W)
rows = np.arange(N)[:, None]
Wk[rows, keep] = W[rows, keep]
sums = Wk.sum(1)
empty = sums < 1e-6
if empty.any():                      # far from every bone: the body's own bones own the fur
    torso = [i for i, b in enumerate(B) if b[0] not in LOWER_CAP
             and not b[0].startswith(("front_", "hind_"))]
    head_d = np.stack([np.linalg.norm(P[empty] - heads[i], axis=1) for i in torso], 1)
    Wk[np.nonzero(empty)[0], np.array(torso)[np.argmin(head_d, 1)]] = 1.0
    sums = Wk.sum(1)
print("SKIN empty (torso fallback)", int(empty.sum()), flush=True)
Wk /= sums[:, None]
print("SKIN unweighted", int(empty.sum()), "max bones/vertex", 6, flush=True)

groups = [body.vertex_groups.new(name=b[0]) for b in B]
# quantise to 1/32 steps so the groups can be filled in a few hundred batch calls instead of
# a million per-vertex ones; the largest weight of each vertex carries the rounding
Q = np.round(Wk * 32).astype(np.int32)
Q[rows[:, 0], keep[:, 0]] += (32 - Q.sum(1))

# --- verify the cleanup: no torso vertex carries a lower-joint weight, on either side -------------
# The torso region proper is deeper than BODY_BLEND; the P1 belly vertex lies in it. The blend
# band touches the chest ruff at paw height by design. Every vertex's quantised weights must sum
# to 32/32 as well.
body_proper = inside >= BODY_BLEND
body_lower = Q[body_proper][:, lower_idx].sum()
beyond = D[:, lower_idx] > np.array([LOWER_CAP[B[i][0]][1] for i in lower_idx])[None, :]
beyond_lower = Q[:, lower_idx][beyond].sum()
sums32 = Q.sum(1)
p1 = int(np.argmin(np.linalg.norm(P - np.array((0.242, 0.036, 0.312)), axis=1)))
p1w = {B[i][0]: float(Q[p1, i]) / 32.0 for i in range(len(B)) if Q[p1, i]}
print("WEIGHT CHECK torso", int(body_proper.sum()), "verts, lower-joint weight", int(body_lower))
print("WEIGHT CHECK beyond caps, lower-joint weight", int(beyond_lower))
print("WEIGHT CHECK quantised sums min", int(sums32.min()), "max", int(sums32.max()))
print("WEIGHT CHECK P1 belly vertex", P[p1].round(3), p1w, flush=True)
assert body_lower == 0, "a torso vertex carries a lower-joint weight"
assert beyond_lower == 0, "a vertex beyond its leg capsule carries a lower-joint weight"
assert sums32.min() == 32 and sums32.max() == 32, "skin weights do not sum to 1"
for i, g in enumerate(groups):
    col = Q[:, i]
    for step in np.unique(col):
        if step <= 0:
            continue
        g.add([int(j) for j in np.nonzero(col == step)[0]], float(step) / 32.0, 'REPLACE')
mod = body.modifiers.new("Armature", 'ARMATURE')
mod.object = rig
body.parent = rig

bpy.ops.wm.save_as_mainfile(filepath=a.out)
print("SAVED", a.out, flush=True)

# --- a pose test: head down and turned, tail swung, one front leg lifted ----------------------
if a.render:
    bpy.context.view_layer.objects.active = rig
    bpy.ops.object.mode_set(mode='POSE')
    def turn(name, axis, deg):
        pb = rig.pose.bones[name]
        pb.rotation_mode = 'XYZ'
        pb.rotation_euler[axis] = math.radians(deg)
    turn("head", 1, 26)        # nose toward the dog's left
    turn("neck", 0, 12)        # head down
    turn("tail2", 2, 30)       # tail swings to the side
    turn("tail3", 2, 28)
    turn("front_r_upper", 1, -22)   # right front leg lifts back
    bpy.ops.object.mode_set(mode='OBJECT')
    bpy.context.view_layer.update()

    sc = bpy.context.scene
    sc.render.engine = 'BLENDER_WORKBENCH'
    sc.display.shading.light = 'STUDIO'
    sc.display.shading.show_cavity = True
    sc.render.resolution_x = 900
    sc.render.resolution_y = 600
    mat = bpy.data.materials.new("clay")
    mat.diffuse_color = (0.75, 0.55, 0.28, 1)
    body.data.materials.clear()
    body.data.materials.append(mat)
    cam = bpy.data.cameras.new("c")
    co = bpy.data.objects.new("c", cam)
    sc.collection.objects.link(co)
    sc.camera = co
    cam.type = 'ORTHO'
    cam.ortho_scale = 2.4
    dg = bpy.context.evaluated_depsgraph_get()
    ev = body.evaluated_get(dg)
    pts = np.array([list(ev.matrix_world @ v.co) for v in ev.data.vertices])
    mid = Vector((float((pts[:, 0].min() + pts[:, 0].max()) / 2), 0.0, float((pts[:, 2].min() + pts[:, 2].max()) / 2)))
    for name, az in (("side", 90), ("front", 0)):
        r = math.radians(az)
        co.location = mid + Vector((3 * math.cos(r), 3 * math.sin(r), 0))
        co.rotation_euler = (math.radians(90), 0, r + math.radians(90))
        sc.render.filepath = f"{a.render}-{name}.png"
        bpy.ops.render.render(write_still=True)
