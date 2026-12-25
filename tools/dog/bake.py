# The Blender bake: turn a recorded PosesFile into one picture set (numbered WebP frames and a
# manifest.json). Run under Blender, not the app's Node toolchain:
#
#   blender -b --factory-startup --python tools/dog/bake.py -- \
#     --poses /tmp/poses.json --out /tmp/set --fixture
#
# Arguments after the `--` are ours. `--fixture` builds the throwaway fixture body
# (`fixture_model.py`); `--model <blend> --bone-map <json>` is the professional path, where the
# bone map maps each canonical channel to a bone of the sourced rig. The manifest is written
# first with `complete: false` and again with `complete: true` once every declared frame exists.
#
# Exit code: 0 on success, 2 on a usage error. Blender itself may exit 0 after a Python error, so
# the integration check also validates the produced set with `check.mjs`.

import argparse
import hashlib
import json
import math
import os
import re
import signal
import sys

import bmesh
import bpy
import numpy as np
from bpy_extras.object_utils import world_to_camera_view
from mathutils import Quaternion, Vector

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "body"))
import fixture_model  # noqa: E402  (after the sys.path insertion)
import rig_motion  # noqa: E402

WORLD_X = (1.0, 0.0, 0.0)
WORLD_Y = (0.0, 1.0, 0.0)
WORLD_Z = (0.0, 0.0, 1.0)

# The camera: front-left three-quarter, a slight downward tilt, orthographic so a set's scale is
# exact and independent of distance.
AZIMUTH_DEG = 35.0   # from the dog's forward axis toward its left
ELEVATION_DEG = 10.0
# `face_viewer` turns the body up to 80% of the way from the baked three-quarter view toward the
# person (dog-motion.md section 1); the rest of the angle keeps the view readable.
FACE_VIEWER_FRACTION = 0.8
FRAME_WIDTH_FACTOR = 1.9    # frame width = 1.9 x standing height: he stretches out on his side
FRAME_HEIGHT_FACTOR = 1.45  # frame height = 1.45 x adult standing height
GROUND_FROM_TOP = 0.92      # the paw line, measured through the camera

# Hip pivot rest height in standing heights (dog-motion.md section 2); the `hip` channel is a
# multiplier on it and `lift` adds on top.
HIP_REST = 0.44

FRAME_FILE = re.compile(r"^\d{3}\.webp$")
# Beside a clip's frames: the pose_hash and render settings they came from, so --resume never
# mixes frames of two recordings or two looks. check.mjs looks only at numbered frames, so it ignores this file.
POSE_HASH_FILE = ".pose_hash"

# A render is never cut off in the middle: on 2026-12-23 a killed one was left hanging inside the
# graphics driver until the computer was restarted. A signal or the stop file ends the bake after
# the frame it is on, with this exit code; --resume carries on from there.
STOPPED = 3
_stop_asked = False


def _ask_to_stop(_signal, _frame):
    global _stop_asked
    _stop_asked = True


def _stop_if_asked(args):
    if _stop_asked or (args.stop_file and os.path.exists(args.stop_file)):
        print("bake: stopped between two frames; run it again with --resume to go on", file=sys.stderr)
        raise SystemExit(STOPPED)


def _read_text(path):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            return handle.read().strip()
    except OSError:
        return None


def _write_text(path, text):
    with open(f"{path}.tmp", "w", encoding="utf-8") as handle:
        handle.write(text + "\n")
    os.replace(f"{path}.tmp", path)

# The model-mode coat's body axis: bake.py's convention puts the dog facing +Y, its left at -X.
COAT_FORWARD = (0.0, 1.0, 0.0)
COAT_UP = (0.0, 0.0, 1.0)


def die(message):
    print(f"bake: {message}", file=sys.stderr)
    raise SystemExit(2)


def _plain_name(name):
    """A clip name is a directory name; it must not escape the set directory (check.mjs)."""
    return (
        isinstance(name, str)
        and name not in (".", "..")
        and "/" not in name
        and "\\" not in name
    )


def parse_args(argv):
    parser = argparse.ArgumentParser(prog="bake.py", add_help=True)
    parser.add_argument("--poses", required=True, help="the PosesFile from record.ts")
    parser.add_argument("--out", required=True, help="the set directory to write")
    parser.add_argument("--fixture", action="store_true", help="build the fixture body")
    parser.add_argument("--clip", default=None, help="bake only this clip")
    parser.add_argument("--clips", default=None,
                        help="comma-separated clip names to bake from the poses file")
    parser.add_argument("--stage", type=float, default=None, help="growth override, 0..1")
    parser.add_argument("--old", action="store_true", help="write the senior set manifest (id -old, old: true)")
    parser.add_argument("--fps", type=float, default=None, help="override each clip's rate")
    parser.add_argument("--frames", type=int, default=None, help="override each clip's count")
    parser.add_argument("--adult-height", type=int, default=672,
                        help="adult standing height in pixels (default 672)")
    parser.add_argument("--samples", type=int, default=None, help="Cycles samples or EEVEE TAA samples")
    parser.add_argument("--engine", choices=("cycles", "eevee"), default="cycles",
                        help="render engine (default cycles; eevee is fast for painted texture bodies)")
    parser.add_argument("--bone-map", default=None, help="JSON channel -> bone map")
    parser.add_argument("--model", default=None, help="a .blend with the sourced rig")
    parser.add_argument("--coat", type=int, default=0,
                        help="grow a curve coat of N strands on each posed frame (model mode)")
    parser.add_argument("--resume", action="store_true",
                        help="keep finished frames whose poses and render settings are unchanged")
    parser.add_argument("--stop-file", default=None,
                        help="stop after the current frame once this file exists")
    parser.add_argument("--denoise", action="store_true",
                        help="denoise each frame (OpenImageDenoise); lets a low sample count stand")
    args = parser.parse_args(argv)

    if args.fixture == (args.model is not None):
        die("pass exactly one of --fixture or --model <blend>")
    if args.coat and args.fixture:
        die("--coat grows a curve coat on a --model blend; the fixture grows its own")
    if args.adult_height <= 0:
        die("--adult-height must be positive")
    if args.frames is not None and args.frames <= 0:
        die("--frames must be positive")
    if args.fps is not None and args.fps <= 0:
        die("--fps must be positive")
    return args


def load_poses(path):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            data = json.load(handle)
    except OSError as error:
        die(f"cannot read poses file {path}: {error}")
    except json.JSONDecodeError as error:
        die(f"poses file {path} is not JSON: {error}")
    if not isinstance(data, dict) or not isinstance(data.get("clips"), list):
        die(f"poses file {path} has no clips array")
    return data


def load_bone_map(path, fixture):
    channel_map = dict(fixture_model.DEFAULT_BONE_MAP) if fixture else {}
    meta = {"height": 1.0, "ground_z": 0.0, "armature": None, "eye_objects": [], "ground_point": None}
    if path is None:
        return channel_map, meta
    try:
        with open(path, "r", encoding="utf-8") as handle:
            data = json.load(handle)
    except OSError as error:
        die(f"cannot read bone map {path}: {error}")
    except json.JSONDecodeError as error:
        die(f"bone map {path} is not JSON: {error}")
    if not isinstance(data, dict):
        die(f"bone map {path} must be a JSON object")
    bones = data.get("bones") if isinstance(data.get("bones"), dict) else data
    for key, value in bones.items():
        if key in ("bones", "height", "ground_z", "armature", "eye_objects", "eyes"):
            continue
        channel_map[key] = value
    if "eyes" in data and "eye_objects" not in data:
        meta["eye_objects"] = data["eyes"] if isinstance(data["eyes"], list) else []
    for key in ("height", "ground_z"):
        if key in data:
            meta[key] = float(data[key])
    if isinstance(data.get("ground_point"), list) and len(data["ground_point"]) in (2, 3):
        point = [float(v) for v in data["ground_point"]]
        if len(point) == 2:
            point.append(meta["ground_z"])
        meta["ground_point"] = point
    if "armature" in data:
        meta["armature"] = data["armature"]
    if isinstance(data.get("eye_objects"), list):
        meta["eye_objects"] = data["eye_objects"]
    return channel_map, meta


# --- pose application ---------------------------------------------------------------------

def _bone_names(channel_map, channel):
    value = channel_map.get(channel)
    if isinstance(value, str):
        return [value]
    if isinstance(value, list):
        return [name for name in value if isinstance(name, str)]
    return []


def _local_rotation(armature, bone_name, rotations):
    """Compose world-axis rotations and return the bone-local quaternion that applies them.

    A pose bone's rotation is expressed relative to its rest orientation, so a world rotation
    Q becomes `rest^-1 * Q * rest` in bone space. Rotations about several axes compose in the
    order given.
    """
    pose_bone = armature.pose.bones.get(bone_name)
    if pose_bone is None:
        return None

    world = Quaternion((1.0, 0.0, 0.0, 0.0))
    for axis, degrees in rotations:
        if abs(degrees) < 1e-9:
            continue
        world = Quaternion(Vector(axis).normalized(), math.radians(degrees)) @ world
    if abs(world.angle) < 1e-9:
        return Quaternion((1.0, 0.0, 0.0, 0.0))
    rest = pose_bone.bone.matrix_local.to_3x3()
    local = rest.inverted() @ world.to_matrix() @ rest
    return local.to_quaternion()


def _rotate(armature, bone_name, rotations):
    quaternion = _local_rotation(armature, bone_name, rotations)
    if quaternion is not None:
        pose_bone = armature.pose.bones[bone_name]
        pose_bone.rotation_mode = "QUATERNION"
        pose_bone.rotation_quaternion = quaternion


def _translate(armature, bone_name, world_vector):
    pose_bone = armature.pose.bones.get(bone_name)
    if pose_bone is None:
        return

    rest = pose_bone.bone.matrix_local.to_3x3()
    pose_bone.location = rest.inverted() @ Vector(world_vector)


def _reset_pose(armature):
    for pose_bone in armature.pose.bones:
        pose_bone.rotation_mode = "QUATERNION"
        pose_bone.rotation_quaternion = Quaternion((1.0, 0.0, 0.0, 0.0))
        pose_bone.location = (0.0, 0.0, 0.0)
        pose_bone.scale = (1.0, 1.0, 1.0)


def apply_frame(model, frame, growth):
    """Apply one recorded frame's channels to the model's bones at `growth`."""
    if model.get("motion") is not None:
        model["motion"].apply(frame)
        return
    armature = model["armature"]
    channel_map = model["bone_map"]
    unit = model["adult_height"] * growth  # the standing height in world units at this stage
    get = frame.get
    _reset_pose(armature)

    for name in _bone_names(channel_map, "root"):
        height = HIP_REST * unit * (get("hip", 1.0) - 1.0) + get("lift", 0.0) * unit
        _translate(armature, name, (0.0, 0.0, height))
        # The body rotation. `pitch` and `roll` are **body** channels (dog-motion.md section 2),
        # and the reference applies them to the body, not the chest: the whole dog pitches and
        # rolls, hind legs and tail included. The chest carries only the spine channels, which
        # are relative to the hips. `spin` is the authored turn (cumulative, degrees), and
        # `face_viewer` adds its documented fraction of the camera's three-quarter angle so the
        # dog turns toward the person. The yaw is applied last, about the world vertical.
        body_yaw = get("spin", 0.0) + get("faceViewer", 0.0) * FACE_VIEWER_FRACTION * AZIMUTH_DEG
        _rotate(armature, name, [
            (WORLD_X, get("pitch", 0.0)),
            (WORLD_Y, get("roll", 0.0)),
            (WORLD_Z, body_yaw),
        ])

    for name in _bone_names(channel_map, "chest"):
        _rotate(armature, name, [
            (WORLD_Z, get("spineYaw", 0.0)),
            (WORLD_X, get("spinePitch", 0.0)),
        ])

    # The whole leg chain: the upper joints, then each lower joint of the chain (D-037). The
    # lower-joint channels are optional; absent is 0. A rig whose bone map has no lower bones
    # (the fixture) simply has nothing to rotate here.
    for channel in (
        "frontL", "frontR",
        "frontLLower", "frontRLower", "frontLPaw", "frontRPaw",
        "hindL", "hindR",
        "hindLLower", "hindRLower", "hindLFoot", "hindRFoot", "hindLPaw", "hindRPaw",
    ):
        for name in _bone_names(channel_map, channel):
            _rotate(armature, name, [(WORLD_X, get(channel, 0.0))])

    for name in _bone_names(channel_map, "neck"):
        _rotate(armature, name, [(WORLD_X, get("neck", 0.0))])

    for name in _bone_names(channel_map, "head"):
        _rotate(armature, name, [
            (WORLD_X, get("head", 0.0)),
            (WORLD_Z, get("headYaw", 0.0)),
            (WORLD_Y, get("headTilt", 0.0)),
        ])

    for name in _bone_names(channel_map, "jaw"):
        _rotate(armature, name, [(WORLD_X, -get("jaw", 0.0) * 30.0)])

    for name in _bone_names(channel_map, "ears"):
        _rotate(armature, name, [(WORLD_X, get("ears", 0.0) * 25.0)])

    for name in _bone_names(channel_map, "tail"):
        _rotate(armature, name, [
            (WORLD_X, get("tail", 18.0)),
            (WORLD_Z, get("tailYaw", 0.0)),
        ])

    blink = max(0.05, min(1.0, get("eyes", 1.0)))
    for eye in model["eyes"]:
        eye.scale = (1.0, 1.0, blink)


# --- scene --------------------------------------------------------------------------------

def _look_at(obj, target):
    direction = Vector(target) - obj.location
    obj.rotation_euler = direction.to_track_quat("-Z", "Y").to_euler()


def _add_light(scene, name, location, energy, size):
    data = bpy.data.lights.new(name, "AREA")
    data.energy = energy
    data.size = size
    data.color = (1.0, 0.97, 0.92)
    obj = bpy.data.objects.new(name, data)
    scene.collection.objects.link(obj)
    obj.location = location
    _look_at(obj, (0.0, 0.0, 0.5))
    return obj


def _setup_render(scene, res_x, res_y, samples, denoise=False, engine="cycles"):
    scene.render.resolution_x = res_x
    scene.render.resolution_y = res_y
    scene.render.resolution_percentage = 100
    scene.render.film_transparent = True
    scene.render.use_file_extension = False
    scene.render.image_settings.file_format = "WEBP"
    scene.render.image_settings.color_mode = "RGBA"
    scene.render.image_settings.quality = 84
    if engine == "eevee":
        scene.render.engine = "BLENDER_EEVEE"
        # EEVEE's TAA samples replace path-tracing samples; 8 is clean at the 672 px frame and
        # several times faster for a painted-texture body.
        scene.eevee.taa_render_samples = max(1, int(samples))
    else:
        scene.render.engine = "CYCLES"
        scene.cycles.device = "CPU"
        scene.cycles.samples = samples
        scene.cycles.use_denoising = denoise
        scene.cycles.max_bounces = 4
        scene.cycles.transparent_max_bounces = 4
    # Standard (not AgX) so a frame's colors are what the material says and the app draws them
    # unchanged; the professional look pass (Task 15) owns the final color management.
    scene.view_settings.view_transform = "Standard"
    scene.view_settings.look = "None"

    world = bpy.data.worlds.new("BakeWorld") if scene.world is None else scene.world
    background = world.node_tree.nodes.get("Background")
    if background is not None:
        background.inputs[0].default_value = (0.86, 0.88, 0.92, 1.0)
        background.inputs[1].default_value = 0.35
    scene.world = world


def _setup_camera(scene, adult_world_height, res_x, res_y, ground_z, ground_point=None):
    azimuth = math.radians(AZIMUTH_DEG)
    elevation = math.radians(ELEVATION_DEG)
    # Position direction from the dog (dog faces +Y; its left is -X): front-left, slightly up.
    toward_camera = Vector((-math.sin(azimuth), math.cos(azimuth), math.tan(elevation)))
    toward_camera.normalize()
    # The dog's paws rest at `ground_z`, not the world origin (a sourced model may offset it).
    target = Vector((0.0, 0.0, ground_z + 0.5 * adult_world_height))

    data = bpy.data.cameras.new("BakeCamera")
    data.type = "ORTHO"
    # A vertical world segment of the adult height must fill the frame's adult pixel height.
    data.ortho_scale = FRAME_WIDTH_FACTOR * adult_world_height * math.cos(elevation)
    camera = bpy.data.objects.new("BakeCamera", data)
    scene.collection.objects.link(camera)
    camera.location = target + toward_camera * (4.0 * adult_world_height)
    _look_at(camera, target)
    scene.camera = camera

    # Shift the camera laterally so the paw line projects to GROUND_FROM_TOP and the dog is
    # horizontally centered. Orthographic projection makes this a pure offset. A rig whose
    # front paws are farther forward than the centre names a ground_point in its bone map so
    # the tilted camera puts the actual contact line there instead of the origin.
    reference = Vector(ground_point) if ground_point is not None else Vector((0.0, 0.0, ground_z))
    bpy.context.view_layer.update()
    view_width = data.ortho_scale
    view_height = view_width * res_y / res_x
    ground = world_to_camera_view(scene, camera, reference)
    orientation = camera.matrix_world.to_quaternion()
    right = orientation @ Vector((1.0, 0.0, 0.0))
    up = orientation @ Vector((0.0, 1.0, 0.0))
    camera.location += right * ((ground.x - 0.5) * view_width)
    camera.location += up * ((ground.y - (1.0 - GROUND_FROM_TOP)) * view_height)
    bpy.context.view_layer.update()
    return camera


def _add_shadow_catcher(scene, adult_world_height, ground_z):
    mesh = bpy.data.meshes.new("ground")
    bm = bmesh.new()
    bmesh.ops.create_grid(bm, x_segments=1, y_segments=1, size=3.0 * adult_world_height)
    bm.to_mesh(mesh)
    bm.free()
    plane = bpy.data.objects.new("ground", mesh)
    scene.collection.objects.link(plane)
    # The shadow is cast on the model's own ground plane, not the world origin.
    plane.location = (0.0, 0.0, ground_z)
    plane.is_shadow_catcher = True


def _build_scene(args, growth, channel_map, meta):
    """Set up the scene and return the model dict (armature, eyes, map, adult height, ground)."""
    if args.model is not None:
        bpy.ops.wm.open_mainfile(filepath=args.model)
        scene = bpy.context.scene
        name = meta.get("armature")
        armature = bpy.data.objects.get(name) if name else None
        if armature is None or armature.type != "ARMATURE":
            armature = next((ob for ob in bpy.data.objects if ob.type == "ARMATURE"), None)
        if armature is None:
            die("model mode: no armature found (name one with bone-map \"armature\")")
        # The sourced model is scaled by growth as a placeholder until Task 15 drives the morph
        # or the shape keys; the camera uses the map's adult world height.
        # A body with leg chains comes already shaped and sized for its age (body/age_body.py).
        if abs(growth - 1.0) > 1e-6 and "legs" not in channel_map:
            armature.scale = (growth, growth, growth)
            for ob in bpy.data.objects:
                if ob.type == "MESH" and ob.parent is None:
                    ob.scale = (growth, growth, growth)
        eyes = [bpy.data.objects.get(name) for name in meta["eye_objects"]]
        eyes = [eye for eye in eyes if eye is not None]
        body = max((ob for ob in bpy.data.objects if ob.type == "MESH"),
                   key=lambda ob: len(ob.data.vertices), default=None)
        model = {
            "armature": armature,
            "eyes": eyes,
            "body": body,
            "bone_map": channel_map,
            "adult_height": meta["height"],
            "ground_z": meta["ground_z"],
        }
        if "legs" in channel_map:
            motion_map = dict(channel_map)
            motion_map["height"] = meta["height"]
            motion_map["face_degrees"] = FACE_VIEWER_FRACTION * AZIMUTH_DEG
            model["motion"] = rig_motion.RigMotion(armature, body, motion_map, motion_map["height"])
    else:
        bpy.ops.wm.read_factory_settings(use_empty=True)
        scene = bpy.context.scene
        fixture = fixture_model.build(growth)
        model = {
            "armature": fixture["armature"],
            "eyes": fixture["eyes"],
            "bone_map": channel_map or fixture["bone_map"],
            "adult_height": fixture["adult_height"],
            "ground_z": fixture["ground_z"],
        }
    return scene, model


# --- manifest and render loop -------------------------------------------------------------

def _clip_timing(clip, args):
    recorded_fps = float(clip["fps"])
    recorded_count = len(clip["frames"])
    fps = float(args.fps) if args.fps is not None else recorded_fps
    if args.frames is not None:
        count = int(args.frames)
    else:
        count = max(1, int(round(recorded_count * fps / recorded_fps)))
    return fps, count


def _source_frame(clip, index, fps):
    frames = clip["frames"]
    recorded_fps = float(clip["fps"])
    if fps == recorded_fps and index < len(frames):
        return frames[index]  # the common bake: frame i is frame i, no resampling
    source = int(round(index * recorded_fps / fps))
    if clip.get("loop", True):
        return frames[source % len(frames)]
    return frames[min(source, len(frames) - 1)]


def _manifest_clip(clip, fps, count):
    return {
        "name": clip["name"],
        "posture": clip["posture"],
        "fps": fps,
        "frames": count,
        "loop": bool(clip["loop"]),
        "gaze": clip["gaze"],
        "ground_speed": clip["ground_speed"],
        "pose_hash": clip["pose_hash"],
    }


def _write_manifest(out_dir, manifest):
    path = os.path.join(out_dir, "manifest.json")
    temporary = f"{path}.tmp"
    with open(temporary, "w", encoding="utf-8") as handle:
        json.dump(manifest, handle, indent=2)
        handle.write("\n")
    os.replace(temporary, path)


def _frames_whole(out_dir, manifest_clips):
    for clip in manifest_clips:
        directory = os.path.join(out_dir, clip["name"])
        for index in range(clip["frames"]):
            path = os.path.join(directory, f"{index:03d}.webp")
            try:
                if os.path.getsize(path) <= 0:
                    return False
            except OSError:
                return False
    return True


def bake(args):
    poses = load_poses(args.poses)
    growth = float(args.stage) if args.stage is not None else float(poses.get("growth", 1.0))
    if not 0.0 < growth <= 1.0:
        die("growth must be greater than 0 and at most 1")

    clips = [clip for clip in poses["clips"] if isinstance(clip, dict) and clip.get("frames")]
    if args.clip is not None:
        clips = [clip for clip in clips if clip.get("name") == args.clip]
        if not clips:
            die(f"clip \"{args.clip}\" is not in {args.poses}")
    if args.clips is not None:
        wanted = {name.strip() for name in args.clips.split(",") if name.strip()}
        clips = [clip for clip in clips if clip.get("name") in wanted]
        if not clips:
            die(f"none of --clips {args.clips!r} is in {args.poses}")
    if not clips:
        die(f"poses file {args.poses} has no clips to bake")
    # A clip name becomes a directory name; the checker's guard applies before the first write.
    for clip in clips:
        if not _plain_name(clip.get("name")):
            die(f"clip name {clip.get('name')!r} is not a plain directory name")

    channel_map, meta = load_bone_map(args.bone_map, args.fixture)
    scene, model = _build_scene(args, growth, channel_map, meta)

    adult_height = int(args.adult_height)
    res_x = int(round(FRAME_WIDTH_FACTOR * adult_height))
    res_y = int(round(FRAME_HEIGHT_FACTOR * adult_height))
    if args.samples is not None:
        samples = args.samples
    elif args.engine == "eevee":
        samples = 8
    else:
        samples = 4 if args.fixture else 32
    _setup_render(scene, res_x, res_y, samples, args.denoise, args.engine)

    adult_world_height = model["adult_height"]
    ground_z = model["ground_z"]
    camera = _setup_camera(scene, adult_world_height, res_x, res_y, ground_z, meta.get("ground_point"))
    # EEVEE does not render Cycles' shadow-catcher plane; adding it there would show an opaque
    # grey floor in a transparent overlay. The canvas draws the contact shadow instead.
    if args.engine != "eevee":
        _add_shadow_catcher(scene, adult_world_height, ground_z)
    _add_light(scene, "key", (-2.5 * adult_world_height, 2.5 * adult_world_height,
                              3.2 * adult_world_height),
               260.0 * adult_world_height ** 2, 2.0 * adult_world_height)
    _add_light(scene, "fill", (2.5 * adult_world_height, 1.8 * adult_world_height,
                               1.4 * adult_world_height),
               70.0 * adult_world_height ** 2, 2.5 * adult_world_height)

    # An aged body's own height is already in its bone map; the fixture's is scaled here.
    stage_height = adult_world_height * (1.0 if model.get("motion") else growth)
    ground_reference = (
        Vector(meta["ground_point"]) if meta.get("ground_point") is not None
        else Vector((0.0, 0.0, model["ground_z"]))
    )
    ground_projection = world_to_camera_view(scene, camera, ground_reference)
    top_projection = world_to_camera_view(
        scene, camera, ground_reference + Vector((0.0, 0.0, stage_height))
    )
    ground = 1.0 - ground_projection.y
    bake_height_px = (top_projection.y - ground_projection.y) * res_y
    px_per_unit = bake_height_px / max(stage_height, 1e-6)

    os.makedirs(args.out, exist_ok=True)
    builder = None
    if args.coat:
        import coat
        builder = coat.CoatBuilder(model["body"], args.coat, px_per_unit, COAT_FORWARD, COAT_UP)
    manifest_clips = []
    timings = []
    for clip in clips:
        fps, count = _clip_timing(clip, args)
        manifest_clips.append(_manifest_clip(clip, fps, count))

    manifest = {
        "id": f"g{int(round(growth * 100)):03d}" + ("-old" if args.old else ""),
        "growth": growth,
        "bake_height_px": round(bake_height_px, 3),
        "frame": {"width": res_x, "height": res_y},
        "ground": round(ground, 4),
        "complete": False,
        "clips": manifest_clips,
    }
    if args.old:
        manifest["old"] = True
    # The recorder and the checker rely on this: the manifest exists first, claiming no more
    # than the frames that are about to be written, and turns complete only at the end.
    _write_manifest(args.out, manifest)

    body_key = _body_key(args)
    cut = []
    for clip, entry in zip(clips, manifest_clips):
        clip_dir = os.path.join(args.out, clip["name"])
        os.makedirs(clip_dir, exist_ok=True)
        # Resume keeps a clip's finished frames only when they were rendered from the same
        # recording: the hash file names the poses they came from.
        hash_path = os.path.join(clip_dir, POSE_HASH_FILE)
        fps = float(entry["fps"])
        # Everything that changes a frame's pixels: the poses, the rate, the growth and the
        # render settings. A frame on disk is reused only under the same key.
        render_key = (f"{entry['pose_hash']} fps={fps:g} growth={growth:g} "
                      f"height={adult_height} coat={args.coat} samples={samples} "
                      f"engine={args.engine} denoise={int(args.denoise)} {body_key}")
        keep = args.resume and _read_text(hash_path) == render_key
        for name in os.listdir(clip_dir):
            stale = FRAME_FILE.match(name) and (
                not keep or int(name[:3]) >= entry["frames"]
            )
            # A rerun with fewer frames must not leave numbered extras behind for the checker.
            if stale or name.endswith(".tmp"):
                os.remove(os.path.join(clip_dir, name))
        _write_text(hash_path, render_key)
        for index in range(entry["frames"]):
            frame_path = os.path.join(clip_dir, f"{index:03d}.webp")
            if keep and os.path.isfile(frame_path) and os.path.getsize(frame_path) > 0:
                continue
            _stop_if_asked(args)
            apply_frame(model, _source_frame(clip, index, fps), growth)
            bpy.context.view_layer.update()
            hair = None
            if builder is not None:
                verts, normals = _evaluated_arrays(model["body"])
                hair = builder.grow(verts, normals)
            # Written under a temporary name and renamed, so a frame cut off by a shutdown is
            # never taken for a finished one on resume.
            scene.render.filepath = f"{frame_path}.tmp"
            bpy.ops.render.render(write_still=True)
            blank, touches = _look_at_frame(scene.render.filepath)
            if blank:
                # A graphics card that ran out of memory returns an empty picture, not an error.
                bpy.ops.render.render(write_still=True)
                blank, touches = _look_at_frame(scene.render.filepath)
                if blank:
                    raise SystemExit(f"bake: {clip['name']}/{index:03d} rendered empty twice")
            if touches:
                cut.append(f"{clip['name']}/{index:03d}")
            os.replace(f"{frame_path}.tmp", frame_path)
            if hair is not None:
                # Removing the object alone leaves its zero-user curve datablock behind, so a
                # long bake would keep one coat of strands per frame and grow without bound.
                curves = hair.data
                bpy.data.objects.remove(hair, do_unlink=True)
                bpy.data.hair_curves.remove(curves, do_unlink=True)
        timings.append((clip["name"], entry["frames"], fps))

    manifest["complete"] = _frames_whole(args.out, manifest_clips)
    _write_manifest(args.out, manifest)

    print(
        f"bake: {len(clips)} clip(s), {res_x}x{res_y}, bake_height_px={manifest['bake_height_px']}, "
        f"ground={manifest['ground']}, complete={manifest['complete']}"
    )
    for name, frames, fps in timings:
        print(f"bake: {name}: {frames} frame(s) @ {fps:g} fps")
    if cut:
        print(f"bake: {len(cut)} frame(s) cut by the edge of the picture: {', '.join(cut[:12])}")


def _body_key(args):
    """What else a frame depends on: the body, its bone map and the code that poses it."""
    here = os.path.dirname(os.path.abspath(__file__))
    digest = hashlib.sha256()
    for path in (args.model, args.bone_map, os.path.abspath(__file__),
                 os.path.join(here, "rig_motion.py")):
        if path and os.path.isfile(path):
            with open(path, "rb") as source:
                digest.update(source.read())
    return f"body={digest.hexdigest()[:16]}"


def _look_at_frame(path):
    """(blank, touches the frame's edge) of a rendered picture."""
    image = bpy.data.images.load(path)
    width, height = image.size
    pixels = np.empty(width * height * 4, dtype=np.float32)
    image.pixels.foreach_get(pixels)
    bpy.data.images.remove(image)
    alpha = pixels.reshape(height, width, 4)[:, :, 3]
    edge = max(alpha[0].max(), alpha[-1].max(), alpha[:, 0].max(), alpha[:, -1].max())
    return bool(alpha.max() < 0.5), bool(edge > 0.3)


def _evaluated_arrays(body):
    """A frame's deformed vertex positions and normals, in the body's local space."""
    depsgraph = bpy.context.evaluated_depsgraph_get()
    evaluated = body.evaluated_get(depsgraph)
    mesh = evaluated.to_mesh()
    count = len(mesh.vertices)
    co = np.empty(count * 3, dtype=np.float64)
    nr = np.empty(count * 3, dtype=np.float64)
    mesh.vertices.foreach_get("co", co)
    mesh.vertex_normals.foreach_get("vector", nr)
    evaluated.to_mesh_clear()
    return co.reshape(-1, 3), nr.reshape(-1, 3)


def main():
    argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    args = parse_args(argv)
    signal.signal(signal.SIGTERM, _ask_to_stop)
    signal.signal(signal.SIGINT, _ask_to_stop)
    bake(args)


if __name__ == "__main__":
    main()
