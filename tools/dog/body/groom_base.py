"""Grow a real hair groom over the free CC BY sculpt (D-032) and render the gate camera.

    blender -b --factory-startup --python tools/dog/body/groom_base.py -- \
        --model assets/dog/source/scene.gltf --out /tmp/groom/v3.webp [--view 3] [--strands 250000] [--samples 24]

The coat itself is `coat.py`, shared with the bake; this script joins the sculpt, grows the coat
and renders it with Cycles from the gate's three-quarter camera. `--forward` is the body axis
toward the nose: the source sculpt faces -Y, the rigged and re-oriented base faces +X.
"""
import argparse, math, os, sys
import bpy, numpy as np
from mathutils import Vector

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import coat  # noqa: E402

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

bpy.ops.wm.read_factory_settings(use_empty=True)
bpy.ops.import_scene.gltf(filepath=a.model)
meshes = [o for o in bpy.context.scene.objects if o.type == "MESH"]
for o in meshes:
    o.select_set(True)
bpy.context.view_layer.objects.active = meshes[0]
bpy.ops.object.join()
body = bpy.context.view_layer.objects.active
mw = body.matrix_world
verts = np.array([list(mw @ v.co) for v in body.data.vertices])
lo, hi = verts.min(axis=0), verts.max(axis=0)
print("MESH", len(verts), "BOUNDS", lo.round(2), hi.round(2), flush=True)

# the gate camera draws the dog's height into 420 of 572 px
px_per_unit = 420.0 / float(max(hi - lo))
hair = coat.grow_coat(body, strands=a.strands, px_per_unit=px_per_unit,
                      forward=tuple(float(c) for c in a.forward.split(",")),
                      up=tuple(float(c) for c in a.up.split(",")))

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
os.makedirs(os.path.dirname(a.out) or ".", exist_ok=True)
bpy.ops.render.render(write_still=True)
print("WROTE", a.out, flush=True)
