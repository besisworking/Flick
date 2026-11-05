"""Цилиндр с тремя костями, который качается, — для examples/model:
python3 tools/model_tests/make_tube.py (пишет examples/model/tube.glb)."""
import json, math, os, struct

segments, rings, radius, height = 24, 16, 0.25, 2.0
positions, normals, joints, weights, indices = [], [], [], [], []
for ring in range(rings + 1):
    y = height * ring / rings
    # Кости: 0 — основание (y 0), 1 — середина (y 2/3), 2 — верх (y 4/3); веса — по высоте.
    t = y / height * 3
    first = min(int(t), 2)
    blend = min(max(t - first, 0.0), 1.0)
    second = min(first + 1, 2)
    for segment in range(segments + 1):
        angle = 2 * math.pi * segment / segments
        x, z = math.cos(angle), math.sin(angle)
        positions.append((radius * x, y, radius * z))
        normals.append((x, 0.0, z))
        joints.append((first, second, 0, 0))
        weights.append((1 - blend, blend, 0.0, 0.0) if second != first else (1.0, 0.0, 0.0, 0.0))
for ring in range(rings):
    for segment in range(segments):
        a = ring * (segments + 1) + segment
        b = a + segments + 1
        # Против часовой стрелки снаружи.
        indices += [a, b, a + 1, a + 1, b, b + 1]

binary = bytearray(); views = []; accessors = []
def view(data):
    while len(binary) % 4:
        binary.append(0)
    views.append({"buffer": 0, "byteOffset": len(binary), "byteLength": len(data)})
    binary.extend(data)
    return len(views) - 1
def accessor(data, component, kind, count, **extra):
    accessors.append(dict({"bufferView": view(data), "componentType": component, "type": kind, "count": count}, **extra))
    return len(accessors) - 1
P = accessor(b''.join(struct.pack('<3f', *p) for p in positions), 5126, "VEC3", len(positions),
             min=[-radius, 0, -radius], max=[radius, height, radius])
N = accessor(b''.join(struct.pack('<3f', *n) for n in normals), 5126, "VEC3", len(normals))
J = accessor(b''.join(bytes(j) for j in joints), 5121, "VEC4", len(joints))
W = accessor(b''.join(struct.pack('<4f', *w) for w in weights), 5126, "VEC4", len(weights))
I = accessor(b''.join(struct.pack('<H', i) for i in indices), 5123, "SCALAR", len(indices))
step = height / 3
def inverse_translation(y):
    return [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, -y, 0, 1]
B = accessor(struct.pack('<48f', *(inverse_translation(0) + inverse_translation(step) + inverse_translation(2 * step))),
             5126, "MAT4", 3)
times = [i * 0.25 for i in range(9)]
def around_z(angle):
    return (0.0, 0.0, math.sin(angle / 2), math.cos(angle / 2))
middle = [around_z(0.5 * math.sin(2 * math.pi * t / 2)) for t in times]
top = [around_z(0.7 * math.sin(2 * math.pi * t / 2 - 0.6)) for t in times]
T = accessor(struct.pack('<9f', *times), 5126, "SCALAR", 9, min=[0], max=[2])
M = accessor(b''.join(struct.pack('<4f', *q) for q in middle), 5126, "VEC4", 9)
O = accessor(b''.join(struct.pack('<4f', *q) for q in top), 5126, "VEC4", 9)
document = {
    "asset": {"version": "2.0", "generator": "flick make_tube.py"},
    "scene": 0,
    "scenes": [{"nodes": [0, 1]}],
    "nodes": [
        {"mesh": 0, "skin": 0},
        {"children": [2]},
        {"translation": [0, step, 0], "children": [3]},
        {"translation": [0, step, 0]},
    ],
    "meshes": [{"primitives": [{"attributes": {"POSITION": P, "NORMAL": N, "JOINTS_0": J, "WEIGHTS_0": W},
                                "indices": I, "material": 0}]}],
    "materials": [{"pbrMetallicRoughness": {"baseColorFactor": [0.3, 0.75, 0.45, 1.0]}}],
    "skins": [{"joints": [1, 2, 3], "inverseBindMatrices": B}],
    "animations": [{"samplers": [{"input": T, "output": M}, {"input": T, "output": O}],
                    "channels": [{"sampler": 0, "target": {"node": 2, "path": "rotation"}},
                                 {"sampler": 1, "target": {"node": 3, "path": "rotation"}}]}],
    "accessors": accessors,
    "bufferViews": views,
    "buffers": [{"byteLength": 0}],
}
while len(binary) % 4:
    binary.append(0)
document["buffers"][0]["byteLength"] = len(binary)
text = json.dumps(document, separators=(',', ':')).encode()
while len(text) % 4:
    text += b' '
glb = (struct.pack('<III', 0x46546C67, 2, 12 + 8 + len(text) + 8 + len(binary))
       + struct.pack('<II', len(text), 0x4E4F534A) + text
       + struct.pack('<II', len(binary), 0x004E4942) + bytes(binary))
path = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', '..', 'examples', 'model', 'tube.glb')
open(path, 'wb').write(glb)
print(len(glb), 'bytes')
