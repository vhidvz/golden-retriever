"""Write a one-frame 'stand at rest, three-quarter view' PosesFile for bake_sprites.py.

    python3 tools/dog/body/make_still_poses.py --model tools/dog/body/model/retriever.json --out /tmp/poses.json [--yaw 0.55]

The camera matches the previous desktop window (420 px dog, 882x572 frame, GROUND_MARGIN 0.11,
CAMERA_PITCH 0.14) turned by --yaw towards the dog's front.
"""
import argparse, json, math

ap = argparse.ArgumentParser()
ap.add_argument("--model", required=True)
ap.add_argument("--out", required=True)
ap.add_argument("--yaw", type=float, default=0.55)
a = ap.parse_args()
model = json.load(open(a.model))
names = [b["name"] for b in model["bones"]]
I = [1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]
head = next(b["at"] for b in model["bones"] if b["name"] == "head")
eyes = []
for e in model["eyes"]:
    g = e["gaze"]; n = math.sqrt(sum(v * v for v in g))
    eyes.append({"transform": [1, 0, 0, 0, 1, 0, 0, 0, 1,
                               head[0] + e["at"][0], head[1] + e["at"][1], head[2] + e["at"][2]],
                 "radius": e["radius"], "upper": 0.0, "lower": 0.0, "look": [v / n for v in g]})
frame = {"bones": I * len(names), "eyes": eyes, "tongue": {"shown": False, "transform": I}}
p, y, aim = 0.14, a.yaw, 0.57467
cp, sp, cy, sy = math.cos(p), math.sin(p), math.cos(y), math.sin(y)
cam = [cy, 0, -sy, -sy * sp, cp, -cy * sp, sy * cp, sp, cy * cp,
       6 * sy * cp, aim + 6 * sp, 6 * cy * cp]
json.dump({"growth": 1.0, "scale": 1.0, "size_px": 420.0, "window": [882, 572], "margin": 47,
           "camera": {"transform": cam, "size": 1.3619, "near": 0.1, "far": 20.0},
           "bones": names, "clips": [{"name": "stand", "kind": "still", "frames": [frame]}]},
          open(a.out, "w"))
print("wrote", a.out)
