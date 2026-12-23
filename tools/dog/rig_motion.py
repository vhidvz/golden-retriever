# The production rig's motion solver: it turns one recorded frame (channels.ts) into bone poses
# on a full quadruped rig, with weight. `bake.py` uses it when the bone map names `legs` chains;
# a rig without them (the fixture) keeps the plain channel-to-bone path.
#
# What it adds over rotating one bone per channel:
#   - Planted paws. Each leg is solved from the hip to a paw target on the ground, so the body can
#     sink, sway and breathe while the paws stay where they are.
#   - Chains. Spine, neck and tail angles are shared along their bones, and the tail tip and the
#     ears carry their own lagging swing.
#   - Weight. With `weight` above 0 the body rests on the ground: the lowest point of the trunk is
#     found and the body is set on it, whatever the age's proportions.
#   - Flesh. A geometry-node modifier breathes the ribcage, sags the soft parts and flattens
#     whatever touches the ground, spreading it sideways instead of cutting through the floor.
#
# The armature space is bake.py's: the dog faces +Y, its left is -X, the ground is z = 0.

import math

import bpy
import numpy as np
from mathutils import Matrix, Quaternion, Vector

LEGS = ("FL", "FR", "HL", "HR")
FK_CHANNELS = {
    "FL": ("frontL", "frontLLower", "frontLPaw", None),
    "FR": ("frontR", "frontRLower", "frontRPaw", None),
    "HL": ("hindL", "hindLLower", "hindLFoot", "hindLPaw"),
    "HR": ("hindR", "hindRLower", "hindRFoot", "hindRPaw"),
}
# How deep the resting trunk presses into the ground, in standing heights: flesh, not a plate.
REST_PRESS = 0.014
# How far the lower jaw drops in a full yawn, in degrees.
JAW_OPEN = 34.0
AXIS_X = Vector((1.0, 0.0, 0.0))
AXIS_Y = Vector((0.0, 1.0, 0.0))
AXIS_Z = Vector((0.0, 0.0, 1.0))


def _turn(axis, degrees):
    return Quaternion(axis, math.radians(degrees))


def _angle(vector):
    """The sagittal angle of a vector, in degrees from forward (+Y) toward up (+Z)."""
    return math.degrees(math.atan2(vector.z, vector.y))


def _sagittal(vector):
    return math.hypot(vector.y, vector.z)


class RigMotion:
    def __init__(self, armature, body, bone_map, height):
        self.armature = armature
        self.body = body
        self.map = bone_map
        self.height = height
        self.legs = bone_map["legs"]
        self.rest = {b.name: b.matrix_local.copy() for b in armature.data.bones}
        self.head = {b.name: b.head_local.copy() for b in armature.data.bones}
        self.parent = {b.name: (b.parent.name if b.parent else None) for b in armature.data.bones}
        self.order = [b.name for b in armature.data.bones]  # parents come first
        self.root = bone_map["root"]
        self.hip_height = self.head[self.root].z
        self.delta = {}
        self.slides = {}
        self._sample_parts()
        # The painted eyelids (body/eyelids.py), when the body has them.
        nodes = body.data.materials[0].node_tree.nodes if body.data.materials else {}
        self.lids = nodes["dog_lids"].outputs[0] if "dog_lids" in nodes else None
        self.flesh = _flesh_modifier(body, bone_map)

    # --- pose bookkeeping: `delta[b]` is the armature-space transform of bone b from rest.
    # Solving on these matrices instead of asking Blender to update keeps one frame cheap on a
    # body of 230,000 vertices.

    def _solve(self, turns, root_offset):
        self.delta = {}
        self.fixed = {}  # bones held where they are while the ones above them move
        self.turns = turns
        self.offset = root_offset
        for name in self.order:
            self._place(name)

    def _place(self, name):
        if name in self.fixed:
            self.delta[name] = self.fixed[name]
            return
        parent = self.parent[name]
        base = self.delta[parent] if parent else Matrix.Identity(4)
        pivot = Matrix.Translation(self.head[name])
        turn = self.turns.get(name, Quaternion()).to_matrix().to_4x4()
        local = pivot @ turn @ pivot.inverted()
        if name == self.root:
            local = Matrix.Translation(self.offset) @ local
        elif name in self.slides:
            # In armature directions whatever the body's pitch: down is down.
            along = base.to_3x3().inverted() @ self.slides[name]
            local = Matrix.Translation(along) @ local
        self.delta[name] = base @ local

    def _set_world(self, name, quaternion):
        """Give a bone this armature-space rotation from rest, whatever its parents did."""
        parent = self.parent[name]
        above = self.delta[parent].to_quaternion() if parent else Quaternion()
        self.turns[name] = above.inverted() @ quaternion
        self._place(name)

    def _replace_below(self, names):
        for name in self.order:
            if name in names:
                self._place(name)

    def _below(self, top):
        found = {top}
        for name in self.order:
            if self.parent[name] in found:
                found.add(name)
        return found

    # --- the trunk's contact with the ground

    def _sample_parts(self):
        """Sample points of the parts that meet the ground, with the bones that carry them."""
        body = self.body
        groups = {g.index: g.name for g in body.vertex_groups}
        parts = {"trunk": (set(self.map["trunk"]), 23), "head": (self._head_bones(), 11)}
        for leg in LEGS:
            for index, top in enumerate(self.legs[leg][1:], start=1):
                parts[f"{leg}{index}"] = (self._below(top), 5)
        found = {name: ([], [], []) for name in parts}
        for vertex in body.data.vertices:
            wanted = [n for n, (_, stride) in parts.items() if vertex.index % stride == 0]
            if not wanted:
                continue
            pairs = [(groups[g.group], g.weight) for g in vertex.groups if g.weight > 0.02]
            total = sum(w for _, w in pairs)
            if total <= 0:
                continue
            four = sorted(pairs, key=lambda p: -p[1])[:4]
            four_total = sum(w for _, w in four)
            for name in wanted:
                bones = parts[name][0]
                if sum(w for n, w in pairs if n in bones) / total < 0.6:
                    continue
                points, carriers, weights = found[name]
                points.append((*vertex.co, 1.0))
                carriers.append([n for n, _ in four] + [None] * (4 - len(four)))
                weights.append([w / four_total for _, w in four] + [0.0] * (4 - len(four)))
        self.clouds = {}
        for name, (points, carriers, weights) in found.items():
            used = sorted({n for row in carriers for n in row if n})
            index = np.array([[used.index(n) if n else 0 for n in row] for row in carriers])
            self.clouds[name] = (used, index, np.array(points), np.array(weights))

    def _head_bones(self):
        """The skull and the jaw. The ears hang by themselves and never hold the head up."""
        ears = {n for names in self.map["earChains"].values() for n in names}
        return self._below(self.map["head"]) - ears

    def _place_cloud(self, name):
        used, index, points, weights = self.clouds[name]
        moves = np.array([[self.delta[n].row[r][:] for r in range(3)] for n in used])
        return np.einsum("ijrk,ik,ij->ir", moves[index], points, weights)

    def _trunk_floor(self):
        # Not quite the minimum: a few stray fur tips must not hold the dog up.
        return float(np.percentile(self._place_cloud("trunk")[:, 2], 0.3))

    def _settle(self, pivot, cloud, rest, unit, height=0.0, keep=None, limit=70.0):
        """Turn a part about its joint until it lies on the ground.

        A part below the ground always comes up to it. A part above it falls by `rest`, 0..1:
        how far the muscles have let go. `keep` names a bone that holds its own orientation, so
        a neck can lower a head without tipping it over.
        """
        target = (height - 0.006) * unit
        left = math.radians(limit)
        for _ in range(3):
            points = self._place_cloud(cloud)
            z = points[:, 2]
            lowest = points[z <= np.percentile(z, 1.5)].mean(axis=0)
            gap = target - lowest[2]
            if gap < 0:
                gap *= rest
            if abs(gap) < 0.001 * unit:
                return
            here = (self.delta[pivot] @ self.head[pivot].to_4d()).to_3d()
            arm = Vector(lowest) - here
            flat, length = math.hypot(arm.x, arm.y), arm.length
            if flat < 0.03 * unit:
                return
            now = math.atan2(arm.z, flat)
            want = math.asin(max(-1.0, min(1.0, (arm.z + gap) / length)))
            step = max(-left, min(left, want - now))
            left -= abs(step)
            axis = Vector((arm.y, -arm.x, 0.0)).normalized()
            held = self.delta[keep].to_quaternion() if keep else None
            self._set_world(pivot, Quaternion(axis, step) @ self.delta[pivot].to_quaternion())
            self._replace_below(self._below(pivot) - {pivot})
            if keep:
                self._set_world(keep, held)
                self._replace_below(self._below(keep) - {keep})
            if rest < 1 and gap < 0:
                return  # a part-way fall is one step, not a creep to the floor

    def _level_head(self, level, pitch):
        """Whatever the body's roll, the head is carried upright and comes down on its chin; the
        neck takes half of the twist."""
        if level <= 0:
            return
        skull, root = self.map["head"], self.map["neckRoot"]
        now = self.delta[skull].to_quaternion()
        ahead = now @ AXIS_Y
        upright = _turn(AXIS_Z, math.degrees(math.atan2(-ahead.x, ahead.y))) @ _turn(AXIS_X, pitch)
        target = now.slerp(upright, level)
        twist = Quaternion().slerp(target @ now.inverted(), 0.5)
        self._set_world(root, twist @ self.delta[root].to_quaternion())
        self._replace_below(self._below(root) - {root})
        self._set_world(skull, target)
        self._replace_below(self._below(skull) - {skull})

    def _lower_head(self, rest, unit):
        """What the neck's bend leaves of the way down, the neck's length gives: bent any
        further, the short neck bones would fold the nape into a hump."""
        z = self._place_cloud("head")[:, 2]
        gap = -0.006 * unit - z[z <= np.percentile(z, 1.5)].mean()
        gap = max(-0.26 * unit, gap * rest) if gap < 0 else gap
        if abs(gap) < 0.001 * unit:
            return
        # Most of it at the root: between the shoulder blades, the base of the neck sinks as he
        # lets go, and the nape runs down in one line from the withers.
        for name, part in self.map["neckSink"]:
            self.slides[name] = self.slides.get(name, Vector()) + Vector((0.0, 0.0, gap * part))
        # The shoulder blades ride down with it, or the withers would stay behind as a hump.
        for name in self.map["shoulders"]:
            self.fixed[name] = Matrix.Translation((0.0, 0.0, gap * 0.62)) @ self.fixed[name]
        self._replace_below(self._below(self.map["neckRoot"]))

    def _drape(self, leg, unit, limp, plant):
        """A leg that carries nothing: every joint gives, from the shoulder or hip outward."""
        upper, lower, meta = self.legs[leg][:3]
        other = self.legs[leg[0] + ("R" if leg[1] == "L" else "L")][0]
        above = self.delta[upper] @ self.head[upper].to_4d()
        below = self.delta[other] @ self.head[other].to_4d()
        # The upper leg comes to rest against the lower one, not inside it.
        height = 0.03 * limp if above.z > below.z + 0.05 * unit else 0.0
        fall = limp * (1.0 - plant)
        self._settle(upper, f"{leg}1", fall * 0.75, unit, height)
        self._settle(lower, f"{leg}2", fall, unit, height)
        self._settle(meta, f"{leg}3", fall, unit, height * 0.5)

    # --- one frame

    def apply(self, frame):
        get = lambda key: float(frame.get(key, 0.0))  # noqa: E731
        unit = self.height
        turns = {}

        def share(names, rotations):
            for name, part in names:
                turn = Quaternion()
                for axis, degrees in rotations:
                    turn = _turn(axis, degrees * part) @ turn
                turns[name] = turn @ turns.get(name, Quaternion())

        turns[self.root] = _turn(AXIS_Y, get("roll")) @ _turn(AXIS_X, get("pitch"))
        share(self.map["spine"], [
            (AXIS_X, get("spinePitch")), (AXIS_Z, get("spineYaw")), (AXIS_Y, get("spineRoll")),
        ])
        share(self.map["neckChain"], [(AXIS_X, get("neck"))])
        share([(self.map["head"], 1.0)], [
            (AXIS_X, get("head")), (AXIS_Z, 0.7 * get("headYaw")), (AXIS_Y, get("headTilt")),
        ])
        # The neck takes part of a head turn, so the head never twists on a still neck.
        share(self.map["neckChain"], [(AXIS_Z, 0.35 * get("headYaw"))])
        # The hinge runs through the corners of the mouth, which may not lie square to the body.
        hinge = Vector(self.map.get("jawAxis", AXIS_X))
        share([(self.map["jaw"], 1.0)], [(hinge, -JAW_OPEN * get("jaw"))])
        # A neck lengthens as the head goes down to a bowl or onto the paws; the bones alone are
        # too short for it, so each gives a part of the way.
        extend = Vector((0.0, get("neckOut") * unit, -get("neckDown") * unit))
        self.slides = {
            name: extend * part for name, part in self.map["neckSlide"]
        } if extend.length > 1e-6 else {}
        self._tail(turns, get)
        self._ears(turns, get)
        for leg in LEGS:
            for name, channel in zip(self.legs[leg], FK_CHANNELS[leg]):
                if channel:
                    turns[name] = _turn(AXIS_X, get(channel))
            # Legs that carry nothing fall open.
            side = -1.0 if leg[1] == "L" else 1.0
            upper = self.legs[leg][0]
            turns[upper] = _turn(AXIS_Y, -side * get("splay")) @ turns[upper]

        drop = self.hip_height * (float(frame.get("hip", 1.0)) - 1.0) + get("lift") * unit
        offset = Vector((0.0, get("shift") * unit, drop))
        weight = get("weight")
        # The folded thighs touch the ground too, and they follow from where the body is, so the
        # height and the legs settle together in a few passes.
        for _ in range(4 if weight > 0 else 1):
            self._solve(dict(turns), offset)
            for leg in LEGS:
                plant = float(frame.get(f"plant{leg}", 1.0))
                if plant > 0:
                    self._plant(leg, frame, plant, unit)
            if weight > 0:
                gap = weight * (-REST_PRESS * unit - self._trunk_floor())
                if abs(gap) < 0.0005 * unit:
                    break
                offset = offset + Vector((0.0, 0.0, gap))
        # The neck gives from its root between the shoulders, which stay where they are. A head
        # that rests falls to the ground; any other only stays above it: a puppy's short legs bring
        # the bowl's reach well below the floor.
        for name in self.map["shoulders"]:
            self.fixed[name] = self.delta[name].copy()
        skull = self.map["head"]
        self._level_head(get("headLevel"), get("head"))
        rest = get("headRest")
        self._settle(self.map["neckRoot"], "head", rest, unit, keep=skull, limit=26.0)
        self._lower_head(rest, unit)
        if rest > 0:
            for leg in LEGS[:2]:
                plant = float(frame.get(f"plant{leg}", 1.0))
                if plant > 0:
                    self._plant(leg, frame, plant, unit)
        # Last, for the shoulders may have moved with the neck.
        for leg in LEGS:
            plant = float(frame.get(f"plant{leg}", 1.0))
            if weight > 0 and plant < 1:
                self._drape(leg, unit, get("limp"), plant)
        self._rest_tail(unit, weight)
        self._write()
        self._yaw(get("spin") + get("faceViewer") * self.map["face_degrees"])
        if self.lids is not None:
            self.lids.default_value = 1.0 - max(0.0, min(1.0, float(frame.get("eyes", 1.0))))
        soft = self.flesh
        soft["breath"](get("breath") * 0.013 * unit)
        soft["sag"](get("sag") * 0.03 * unit)

    def _tail(self, turns, get):
        chain = self.map["tailChain"]
        # The droop is the neutral 18 degrees of the reference; the rig's own tail already
        # carries it, so only the difference turns the bones.
        lift, yaw = get("tail") - 18.0, get("tailYaw")
        tip, tip_yaw = get("tailTip"), get("tailTipYaw")
        count = len(chain)
        for index, (name, part) in enumerate(chain):
            along = index / max(1, count - 1)
            turns[name] = _turn(AXIS_Z, yaw * part + tip_yaw * along * 0.5) @ _turn(
                AXIS_X, lift * part + tip * along * 0.5
            )

    def _rest_tail(self, unit, weight):
        """A tail that would go through the ground lies along it instead, bone by bone."""
        chain = [name for name, _ in self.map["tailChain"]]
        thick = 0.075 * unit
        for index, name in enumerate(chain):
            base = self.head[name]
            if index + 1 < len(chain):
                end = self.head[chain[index + 1]]
            else:
                end = base + (base - self.head[chain[index - 1]]) * 0.7
            here = (self.delta[name] @ base.to_4d()).to_3d()
            there = (self.delta[name] @ end.to_4d()).to_3d()
            room = thick * (1.0 - 0.35 * index / len(chain))
            # Beside a body that is down, the tail is let go: it sinks to the floor as well.
            falls = weight * (1.0 - min(1.0, max(0.0, here.z / unit - 0.16) / 0.1))
            if there.z >= room and falls <= 0:
                continue
            along = there - here
            length = along.length
            flat = math.hypot(along.x, along.y)
            if length < 1e-6 or flat < 1e-6:
                continue
            now = math.atan2(along.z, flat)
            # Never more than a gentle rise: the root of the tail may sit right on the floor.
            want = math.asin(max(-1.0, min(0.22, (room - here.z) / length)))
            if there.z >= room:
                want = now + (max(want, -0.6) - now) * falls
            axis = Vector((along.y, -along.x, 0.0)).normalized()
            lift = Quaternion(axis, want - now)
            self._set_world(name, lift @ self.delta[name].to_quaternion())
            self._replace_below(self._below(name) - {name})

    def _ears(self, turns, get):
        for side, names in self.map["earChains"].items():
            sign = -1.0 if side == "L" else 1.0
            for index, name in enumerate(names):
                follow = 0.6 if index == 0 else 0.9
                turns[name] = _turn(AXIS_Y, sign * 10.0 * get("earLift") * follow) @ _turn(
                    AXIS_X, (12.0 * get("ears") + get("earSwing")) * follow
                )

    def _plant(self, leg, frame, plant, unit):
        """Solve one leg to its paw target; the metapodial and the paw keep their own pitch."""
        upper, lower, meta_bone, paw_bone = self.legs[leg]
        get = lambda key: float(frame.get(f"paw{leg}{key}", 0.0))  # noqa: E731
        a, b, c, d = (self.head[n] for n in (upper, lower, meta_bone, paw_bone))
        target = d + Vector((0.0, get("X") * unit, get("Z") * unit))
        meta = _turn(AXIS_X, get("M"))
        paw = _turn(AXIS_X, get("T"))
        ankle = target - meta @ (d - c)

        parent = self.parent[upper]
        hip = (self.delta[parent] @ a.to_4d()).to_3d()
        thigh, shank = b - a, c - b
        lu, ll = _sagittal(thigh), _sagittal(shank)
        reach = ankle - hip
        full = (lu + ll) * 0.9985
        distance = min(max(_sagittal(reach), abs(lu - ll) + 1e-4), full)
        cosine = (lu * lu + distance * distance - ll * ll) / (2 * lu * distance)
        bend = math.degrees(math.acos(max(-1.0, min(1.0, cosine))))
        base = _angle(reach)
        # The stifle points forward and the elbow points back.
        thigh_angle = base + (bend if leg[0] == "H" else -bend)
        knee = Vector((0.0, math.cos(math.radians(thigh_angle)) * lu,
                       math.sin(math.radians(thigh_angle)) * lu))
        end = Vector((0.0, math.cos(math.radians(base)) * distance,
                      math.sin(math.radians(base)) * distance))
        goals = (
            _turn(AXIS_X, thigh_angle - _angle(thigh)),
            _turn(AXIS_X, _angle(end - knee) - _angle(shank)),
            meta,
            paw,
        )
        # The body's roll and sway tilt the leg a little with it instead of leaving it upright.
        for name, goal in zip((upper, lower, meta_bone, paw_bone), goals):
            if plant < 1:
                current = self.delta[name].to_quaternion()
                goal = current.slerp(goal, plant)
            self._set_world(name, goal)
        self._replace_below(self._below(paw_bone) - {paw_bone})

    def _write(self):
        for pose_bone in self.armature.pose.bones:
            name = pose_bone.name
            parent = self.parent[name]
            local = self.delta[parent].inverted() @ self.delta[name] if parent else self.delta[name]
            basis = self.rest[name].inverted() @ local @ self.rest[name]
            pose_bone.rotation_mode = "QUATERNION"
            pose_bone.rotation_quaternion = basis.to_quaternion()
            pose_bone.location = basis.to_translation()
            pose_bone.scale = (1.0, 1.0, 1.0)

    def _yaw(self, degrees):
        """Turn the whole dog about its middle, paws included."""
        self.armature.matrix_world = Matrix.Rotation(math.radians(degrees), 4, "Z")

    def paw_positions(self):
        """Where each paw joint ended up, in standing heights (the ground check)."""
        out = {}
        for leg in LEGS:
            name = self.legs[leg][3]
            point = (self.delta[name] @ self.head[name].to_4d()).to_3d()
            out[leg] = ((point.y - self.head[name].y) / self.height,
                        (point.z - self.head[name].z) / self.height)
        return out


# --- the flesh ------------------------------------------------------------------------------


def _region(body, names):
    """A smooth 0..1 vertex mask from the summed weights of some bones."""
    index = {g.index for g in body.vertex_groups if g.name in names}
    mask = np.zeros(len(body.data.vertices))
    for vertex in body.data.vertices:
        mask[vertex.index] = sum(g.weight for g in vertex.groups if g.group in index)
    return np.clip(mask, 0, 1)


def _store(body, name, values):
    attribute = body.data.attributes.get(name) or body.data.attributes.new(name, "FLOAT", "POINT")
    attribute.data.foreach_set("value", values.astype(np.float32))


def _flesh_modifier(body, bone_map):
    armature_modifier = next(m for m in body.modifiers if m.type == "ARMATURE")
    # Volume-preserving skinning: a folded elbow or stifle keeps its thickness.
    armature_modifier.use_deform_preserve_volume = True
    co = np.empty(len(body.data.vertices) * 3)
    body.data.vertices.foreach_get("co", co)
    co = co.reshape(-1, 3)
    ribs = _region(body, bone_map["ribs"])
    trunk = _region(body, bone_map["trunk"])
    top, bottom = np.percentile(co[trunk > 0.6][:, 2], [98, 2])
    low = np.clip((top - co[:, 2]) / max(1e-6, top - bottom), 0, 1)
    _store(body, "dog_ribs", ribs)
    _store(body, "dog_soft", trunk * low ** 2)

    # The Laplacian pass relaxes skin that folds over a joint, so it reads as a layer over the
    # bones rather than a bent tube.
    smooth = body.modifiers.new("dog_skin", "CORRECTIVE_SMOOTH")
    smooth.factor = 0.5
    smooth.iterations = 6
    smooth.smooth_type = "LENGTH_WEIGHTED"
    smooth.rest_source = "ORCO"

    tree = bpy.data.node_groups.new("dog_flesh", "GeometryNodeTree")
    tree.interface.new_socket("Geometry", in_out="INPUT", socket_type="NodeSocketGeometry")
    tree.interface.new_socket("Geometry", in_out="OUTPUT", socket_type="NodeSocketGeometry")
    nodes, links = tree.nodes, tree.links
    source, sink = nodes.new("NodeGroupInput"), nodes.new("NodeGroupOutput")

    def math_node(operation, a=None, b=None, c=None):
        node = nodes.new("ShaderNodeMath")
        node.operation = operation
        for socket, value in zip(node.inputs, (a, b, c)):
            if value is None:
                continue
            if isinstance(value, (int, float)):
                socket.default_value = value
            else:
                links.new(value, socket)
        return node.outputs[0]

    def mask(name):
        node = nodes.new("GeometryNodeInputNamedAttribute")
        node.data_type = "FLOAT"
        node.inputs["Name"].default_value = name
        return next(o for o in node.outputs if o.name == "Attribute" and o.enabled)

    breath, sag = nodes.new("ShaderNodeValue"), nodes.new("ShaderNodeValue")
    position, normal = nodes.new("GeometryNodeInputPosition"), nodes.new("GeometryNodeInputNormal")
    split_p, split_n = nodes.new("ShaderNodeSeparateXYZ"), nodes.new("ShaderNodeSeparateXYZ")
    links.new(position.outputs[0], split_p.inputs[0])
    links.new(normal.outputs[0], split_n.inputs[0])
    swell = math_node("MULTIPLY", mask("dog_ribs"), breath.outputs[0])
    droop = math_node("MULTIPLY", mask("dog_soft"), sag.outputs[0])
    nx, ny, nz = split_n.outputs
    height = math_node("SUBTRACT", math_node("MULTIPLY_ADD", nz, swell, split_p.outputs[2]), droop)
    scale = bone_map["height"]
    floor = math_node("SMOOTH_MAX", height, 0.0, 0.014 * scale)
    pressed = math_node("SUBTRACT", floor, height)
    # Flesh pressed against the ground goes sideways.
    spread = math_node("MULTIPLY_ADD", pressed, 0.55, swell)
    join = nodes.new("ShaderNodeCombineXYZ")
    links.new(math_node("MULTIPLY_ADD", nx, spread, split_p.outputs[0]), join.inputs[0])
    links.new(math_node("MULTIPLY_ADD", ny, spread, split_p.outputs[1]), join.inputs[1])
    links.new(floor, join.inputs[2])
    place = nodes.new("GeometryNodeSetPosition")
    links.new(source.outputs[0], place.inputs["Geometry"])
    links.new(join.outputs[0], place.inputs["Position"])
    links.new(place.outputs[0], sink.inputs[0])
    modifier = body.modifiers.new("dog_flesh", "NODES")
    modifier.node_group = tree
    # The solver never needs the viewport's copy of the body; only the render evaluates it.
    for item in body.modifiers:
        item.show_viewport = False
        item.show_render = True

    def setter(node):
        def assign(value):
            node.outputs[0].default_value = value
        return assign

    return {"breath": setter(breath), "sag": setter(sag)}
