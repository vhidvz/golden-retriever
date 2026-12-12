"""Write a one-frame camera/pose file for bake_sprites.py.

    python3 tools/dog/body/make_still_poses.py --model tools/dog/body/model/retriever.json --out /tmp/poses.json \
        [--yaw 0.55] [--pitch 0.14] [--head-yaw 0] [--head-tilt 0]

The camera matches the desktop window (420 px dog, 882x572 frame, GROUND_MARGIN 0.11,
CAMERA_PITCH 0.14) turned by --yaw towards the dog's front. A head turn rotates the head,
muzzle, jaw, ears and the eyes about the head pivot.
"""
import argparse, json, math
import numpy as np

ap = argparse.ArgumentParser()
ap.add_argument("--model", required=True)
ap.add_argument("--out", required=True)
ap.add_argument("--yaw", type=float, default=0.55)
ap.add_argument("--pitch", type=float, default=0.14)
ap.add_argument("--head-yaw", type=float, default=0.0)
ap.add_argument("--head-tilt", type=float, default=0.0)
a = ap.parse_args()
model = json.load(open(a.model))
names = [b["name"] for b in model["bones"]]
at = {b["name"]: np.array(b["at"], dtype=float) for b in model["bones"]}
head = at["head"]
I = [1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]

# R = yaw about up (Y) then tilt about forward (X), in the model's +X forward / +Y up frame.
cy, sy = math.cos(a.head_yaw), math.sin(a.head_yaw)
ct, st = math.cos(a.head_tilt), math.sin(a.head_tilt)
Ry = np.array([[cy, 0.0, sy], [0.0, 1.0, 0.0], [-sy, 0.0, cy]])
Rx = np.array([[1.0, 0.0, 0.0], [0.0, ct, -st], [0.0, st, ct]])
R = Ry @ Rx
desc = {"head", "muzzle", "jaw", "ear_l", "ear_r"}
def delta(name):
    if name in desc:
        o = head - R @ head
        return [*R[:, 0], *R[:, 1], *R[:, 2], *o]
    return I

eyes = []
for e in model["eyes"]:
    g = np.array(e["gaze"], dtype=float); g /= np.linalg.norm(g)
    pos = at["head"] + np.array(e["at"], dtype=float)
    o = head + R @ (pos - head)
    eyes.append({"transform": [*R[:, 0], *R[:, 1], *R[:, 2], *o],
                 "radius": e["radius"], "upper": 0.0, "lower": 0.0, "look": [float(v) for v in g]})
frame = {"bones": [v for n in names for v in delta(n)], "eyes": eyes,
         "tongue": {"shown": False, "transform": I}}

p, y = a.pitch, a.yaw
aim = 0.56905 / math.cos(p)
cp, sp, cy2, sy2 = math.cos(p), math.sin(p), math.cos(y), math.sin(y)
cam = [cy2, 0, -sy2, -sy2 * sp, cp, -cy2 * sp, sy2 * cp, sp, cy2 * cp,
       6 * sy2 * cp, aim + 6 * sp, 6 * cy2 * cp]
json.dump({"growth": 1.0, "scale": 1.0, "size_px": 420.0, "window": [882, 572], "margin": 47,
           "camera": {"transform": cam, "size": 1.3619, "near": 0.1, "far": 20.0},
           "bones": names, "clips": [{"name": "stand", "kind": "still", "frames": [frame]}]},
          open(a.out, "w"))
print("wrote", a.out)
