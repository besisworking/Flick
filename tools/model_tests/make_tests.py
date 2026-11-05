"""Проверочная модель glTF (.glb) и проверки standard.model.

Пишет library/standard/model/model_tests.flick: байты модели константой и ожидаемые
значения, посчитанные здесь независимо (матрицы узлов — numpy-подобной арифметикой на списках).
Запуск: python3 tools/model_tests/make_tests.py
"""
import json, math, struct, zlib, os

def png_1x1(r, g, b, a):
    raw = b'\x00' + bytes([r, g, b, a])
    def chunk(kind, data):
        return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data) & 0xffffffff)
    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', 1, 1, 8, 6, 0, 0, 0))
            + chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b''))

binary = bytearray()
views = []
def view(data, stride=None):
    while len(binary) % 4:
        binary.append(0)
    entry = {"buffer": 0, "byteOffset": len(binary), "byteLength": len(data)}
    if stride:
        entry["byteStride"] = stride
    binary.extend(data)
    views.append(entry)
    return len(views) - 1

accessors = []
def accessor(view_number, component, kind, count, offset=0, normalized=False):
    entry = {"bufferView": view_number, "componentType": component, "type": kind, "count": count}
    if offset:
        entry["byteOffset"] = offset
    if normalized:
        entry["normalized"] = True
    accessors.append(entry)
    return len(accessors) - 1

FLOAT, U8, U16, U32 = 5126, 5121, 5123, 5125
# Сетка 0, примитив A: треугольник с нормалями, координатами float и номерами uint16.
a_positions = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]
a_normals = [(0, 0, 1)] * 3
a_uv = [(0, 0), (1, 0), (0, 1)]
a_indices = [0, 1, 2]
pa = accessor(view(b''.join(struct.pack('<3f', *p) for p in a_positions)), FLOAT, "VEC3", 3)
na = accessor(view(b''.join(struct.pack('<3f', *n) for n in a_normals)), FLOAT, "VEC3", 3)
ua = accessor(view(b''.join(struct.pack('<2f', *u) for u in a_uv)), FLOAT, "VEC2", 3)
ia = accessor(view(struct.pack('<3H', *a_indices) + b'\x00\x00'), U16, "SCALAR", 3)
# Примитив B: без номеров и нормалей; место и координаты (uint8, нормированные) вперемешку,
# шаг 16 байтов.
b_positions = [(0, 0, 0), (0, 0, 2), (2, 0, 0)]
b_uv8 = [(0, 255), (255, 0), (51, 102)]
interleaved = b''
for p, u in zip(b_positions, b_uv8):
    interleaved += struct.pack('<3f', *p) + bytes(u) + b'\x00\x00'
vb = view(interleaved, stride=16)
pb = accessor(vb, FLOAT, "VEC3", 3)
ub = accessor(vb, U8, "VEC2", 3, offset=12, normalized=True)
# Примитив C — линии: пропускается.
pc = accessor(view(struct.pack('<6f', 0, 0, 0, 1, 1, 1)), FLOAT, "VEC3", 2)
# Сетка 1: треугольник с номерами uint8 и uint32 во втором примитиве.
m1_positions = [(1, 0, 0), (0, 1, 0), (0, 0, 1)]
p1 = accessor(view(b''.join(struct.pack('<3f', *p) for p in m1_positions)), FLOAT, "VEC3", 3)
i1 = accessor(view(bytes([2, 1, 0, 0])), U8, "SCALAR", 3)
i2 = accessor(view(struct.pack('<3I', 0, 2, 1)), U32, "SCALAR", 3)
image = png_1x1(10, 20, 30, 255)
image_view = view(image)

document = {
    "asset": {"version": "2.0", "generator": "flick tests"},
    "scene": 0,
    "scenes": [{"nodes": [0, 2]}],
    "nodes": [
        {"translation": [1, 2, 3], "children": [1]},
        {"mesh": 0, "scale": [2, 2, 2]},
        {"mesh": 1, "rotation": [0, 0, math.sin(math.pi / 4), math.cos(math.pi / 4)]},
        {"mesh": 0},
    ],
    "meshes": [
        {"primitives": [
            {"attributes": {"POSITION": pa, "NORMAL": na, "TEXCOORD_0": ua}, "indices": ia, "material": 0},
            {"attributes": {"POSITION": pb, "TEXCOORD_0": ub}, "material": 1},
            {"attributes": {"POSITION": pc}, "mode": 1},
        ]},
        {"primitives": [
            {"attributes": {"POSITION": p1}, "indices": i1},
            {"attributes": {"POSITION": p1}, "indices": i2},
        ]},
    ],
    "materials": [
        {"pbrMetallicRoughness": {"baseColorFactor": [1, 0, 0, 1], "metallicFactor": 0,
                                  "roughnessFactor": 0.5, "baseColorTexture": {"index": 0}}},
        {},
    ],
    "textures": [{"source": 0}],
    "images": [{"bufferView": image_view, "mimeType": "image/png"}],
    "accessors": accessors,
    "bufferViews": views,
    "buffers": [{"byteLength": len(binary)}],
}
while len(binary) % 4:
    binary.append(0)
document["buffers"][0]["byteLength"] = len(binary)
json_bytes = json.dumps(document, separators=(',', ':')).encode()
while len(json_bytes) % 4:
    json_bytes += b' '
glb = (struct.pack('<III', 0x46546C67, 2, 12 + 8 + len(json_bytes) + 8 + len(binary))
       + struct.pack('<II', len(json_bytes), 0x4E4F534A) + json_bytes
       + struct.pack('<II', len(binary), 0x004E4942) + bytes(binary))

# Ожидаемое: мир узла 1 — перенос (1,2,3) · масштаб 2; узла 2 — поворот на 90° вокруг z.
def node1(p):
    return (1 + 2 * p[0], 2 + 2 * p[1], 3 + 2 * p[2])
def node2(p):
    return (-p[1], p[0], p[2])
expected_positions = [node1(p) for p in a_positions] + [node1(p) for p in b_positions] \
    + [node2(p) for p in m1_positions] + [node2(p) for p in m1_positions]
expected_indices = [0, 1, 2] + [3, 4, 5] + [8, 7, 6] + [9, 11, 10]
# Нормаль B — по треугольнику (0,0,0),(0,0,2),(2,0,0): (b−a)×(c−a) = (0,4,0) → (0,1,0).
expected_normals = [(0, 0, 1)] * 3 + [(0, 1, 0)] * 3
expected_uv = a_uv + [(u / 255, v / 255) for u, v in b_uv8]

def number(value):
    text = repr(float(value))
    return text

lines = []
emit = lines.append
emit('module standard.model')
emit('')
emit('import standard.image.DecodePng')
emit('')
emit('// Создано tools/model_tests/make_tests.py — не править руками.')
emit('')
emit('/// Проверочная модель: узлы с переносом, масштабом и поворотом, узел вне сцены, номера')
emit('/// uint8/uint16/uint32 и без номеров, вершины вперемешку с шагом 16, нормированные uint8,')
emit('/// нормали из файла и вычисленные, линии (пропускаются), два материала, картинка PNG.')
emit('constant Array<uint8> TestModel = [')
row = []
for byte in glb:
    row.append(str(byte))
    if len(row) == 24:
        emit('    ' + ', '.join(row) + ',')
        row = []
if row:
    emit('    ' + ', '.join(row))
else:
    lines[-1] = lines[-1].rstrip(',')
emit(']')
emit('')
emit('function boolean Near(float32 actual, float64 expected)')
emit('{')
emit('    return (float64.FromNearest(actual) - expected).Absolute() < 0.00001')
emit('}')
emit('')
emit('function boolean NearVector(vector3_float32 actual, float64 x, float64 y, float64 z)')
emit('{')
emit('    return Near(actual.x, x) && Near(actual.y, y) && Near(actual.z, z)')
emit('}')
emit('')
emit('test AModelIsReadWithItsNodes')
emit('{')
emit('    region frame capacity 65536')
emit('    {')
emit('        let model = match (Model.Parse(frame, TestModel))')
emit('        {')
emit('            Ok(model) => model')
emit('            Error(_) =>')
emit('            {')
emit('                Test.Expect(false)')
emit('                return')
emit('            }')
emit('        }')
emit(f'        Test.Expect(model.Vertices().count == {len(expected_positions)})')
emit(f'        Test.Expect(model.Indices().count == {len(expected_indices)})')
for i, p in enumerate(expected_positions):
    emit(f'        Test.Expect(NearVector(model.Vertices()[{i}].position, {number(p[0])}, {number(p[1])}, {number(p[2])}))')
for i, value in enumerate(expected_indices):
    emit(f'        Test.Expect(model.Indices()[{i}] == {value})')
for i, n in enumerate(expected_normals):
    emit(f'        Test.Expect(NearVector(model.Vertices()[{i}].normal, {number(n[0])}, {number(n[1])}, {number(n[2])}))')
for i, uv in enumerate(expected_uv):
    emit(f'        Test.Expect(Near(model.Vertices()[{i}].textureCoordinate.x, {number(uv[0])}) && Near(model.Vertices()[{i}].textureCoordinate.y, {number(uv[1])}))')
emit('        // Нормали сетки 1 — по треугольникам после поворота: длина 1.')
emit('        for (let vertex in 6..12)')
emit('        {')
emit('            Test.Expect(Near(model.Vertices()[vertex].normal.Length(), 1.0))')
emit('        }')
emit('        // Части: две из сетки 0 (линии пропущены), две из сетки 1.')
emit('        let parts = model.Parts()')
emit('        Test.Expect(parts.count == 4)')
emit('        Test.Expect(parts[0].firstIndex == 0 && parts[0].indexCount == 3 && parts[0].material == Option.Some(0))')
emit('        Test.Expect(parts[1].firstIndex == 3 && parts[1].material == Option.Some(1))')
emit('        Test.Expect(parts[2].firstIndex == 6 && parts[2].material.IsNone())')
emit('        Test.Expect(parts[3].firstIndex == 9 && parts[3].indexCount == 3)')
xs = [p[0] for p in expected_positions]; ys = [p[1] for p in expected_positions]; zs = [p[2] for p in expected_positions]
emit('        let bounds = model.Bounds()')
emit(f'        Test.Expect(NearVector(bounds.lowest, {number(min(xs))}, {number(min(ys))}, {number(min(zs))}))')
emit(f'        Test.Expect(NearVector(bounds.highest, {number(max(xs))}, {number(max(ys))}, {number(max(zs))}))')
emit('        // Материалы.')
emit('        let materials = model.Materials()')
emit('        Test.Expect(materials.count == 2)')
emit('        let red = materials[0].baseColor')
emit('        Test.Expect(Near(red.x, 1.0) && Near(red.y, 0.0) && Near(red.z, 0.0) && Near(red.w, 1.0))')
emit('        Test.Expect(materials[0].baseColorImage == Option.Some(0))')
emit('        Test.Expect(Near(materials[0].metallic, 0.0) && Near(materials[0].roughness, 0.5))')
emit('        let white = materials[1].baseColor')
emit('        Test.Expect(Near(white.x, 1.0) && Near(white.w, 1.0) && materials[1].baseColorImage.IsNone())')
emit('        Test.Expect(Near(materials[1].metallic, 1.0) && Near(materials[1].roughness, 1.0))')
emit('        // Картинка — PNG 1×1 цвета (10, 20, 30).')
emit('        Test.Expect(model.ImageCount() == 1 && model.ImageBytes(1).IsNone())')
emit('        match (model.ImageBytes(0))')
emit('        {')
emit('            Some(bytes) =>')
emit('            {')
emit('                match (DecodePng(frame, bytes))')
emit('                {')
emit('                    Ok(image) => Test.Expect(image.width == 1 && image.pixels[0] == 10 && image.pixels[1] == 20 && image.pixels[2] == 30)')
emit('                    Error(_) => Test.Expect(false)')
emit('                }')
emit('            }')
emit('            None => Test.Expect(false)')
emit('        }')
emit('        // Треугольники подряд для `Gpu.Draw`.')
emit('        match (model.TriangleCorners(frame))')
emit('        {')
emit('            Ok(corners) =>')
emit('            {')
emit(f'                Test.Expect(corners.count == {len(expected_indices)})')
emit('                let corner = corners[6].position')
emit('                let vertex = model.Vertices()[8].position')
emit('                Test.Expect(corner.x == vertex.x && corner.y == vertex.y && corner.z == vertex.z)')
emit('            }')
emit('            Error(_) => Test.Expect(false)')
emit('        }')
emit('    }')
emit('}')
emit('')
emit('/// Ошибка именно эта.')
emit('function boolean FailsWith(Result<Model, ModelError> result, ModelError expected)')
emit('{')
emit('    return match (result)')
emit('    {')
emit('        Ok(_) => false')
emit('        Error(problem) => problem == expected')
emit('    }')
emit('}')
emit('')
emit('test WrongModelsAreRefused')
emit('{')
emit('    region frame capacity 65536')
emit('    {')
emit('        uint8 zero = 0')
emit('        var copy = match (frame.NewArray(TestModel.count, zero))')
emit('        {')
emit('            Ok(made) => made')
emit('            Error(_) => return')
emit('        }')
emit('        for (let place in 0..TestModel.count)')
emit('        {')
emit('            copy[place] = TestModel[place]')
emit('        }')
emit('        // Не та подпись, не та версия, обрезанный файл.')
emit('        copy[0] = 0x47')
emit('        Test.Expect(FailsWith(Model.Parse(frame, copy), ModelError.WrongFormat))')
emit('        copy[0] = TestModel[0]')
emit('        copy[4] = 1')
emit('        Test.Expect(FailsWith(Model.Parse(frame, copy), ModelError.Unsupported))')
emit('        copy[4] = 2')
emit('        Test.Expect(Model.Parse(frame, TestModel[0..100]).IsError())')
emit('        Test.Expect(FailsWith(Model.Parse(frame, TestModel[0..10]), ModelError.WrongFormat))')
emit('    }')
emit('}')
emit('')
emit('test DamagedModelsDoNotStopTheProgram')
emit('{')
emit('    // 300 копий с 1–4 испорченными байтами: каждая читается или отвергается, но не')
emit('    // останавливает программу.')
emit('    mutable uint32 seed = 12345')
emit('    mutable index accepted = 0')
emit('    for (let round in 0..300)')
emit('    {')
emit('        region frame capacity 262144')
emit('        {')
emit('            uint8 zero = 0')
emit('            var copy = match (frame.NewArray(TestModel.count, zero))')
emit('            {')
emit('                Ok(made) => made')
emit('                Error(_) => return')
emit('            }')
emit('            for (let place in 0..TestModel.count)')
emit('            {')
emit('                copy[place] = TestModel[place]')
emit('            }')
emit('            for (let _ in 0..1 + round % 4)')
emit('            {')
emit('                seed = seed.MultiplyWrapping(1664525).AddWrapping(1013904223)')
emit('                let place = index.From(seed >> 8) % copy.count')
emit('                seed = seed.MultiplyWrapping(1664525).AddWrapping(1013904223)')
emit('                copy[place] = uint8.FromWrapping(seed >> 24)')
emit('            }')
emit('            match (Model.Parse(frame, copy))')
emit('            {')
emit('                Ok(model) =>')
emit('                {')
emit('                    accepted = accepted + 1')
emit('                    // Принятая модель читается целиком: номера — в пределах вершин.')
emit('                    for (let place in 0..model.Indices().count)')
emit('                    {')
emit('                        Test.Expect(index.From(model.Indices()[place]) < model.Vertices().count)')
emit('                    }')
emit('                }')
emit('                Error(_) => {}')
emit('            }')
emit('        }')
emit('    }')
emit('    Test.Expect(accepted > 0)')
emit('}')

# ----- Модель со скелетом и анимацией -----
binary2 = bytearray(); views2 = []; accessors2 = []
def view2(data):
    while len(binary2) % 4:
        binary2.append(0)
    views2.append({"buffer": 0, "byteOffset": len(binary2), "byteLength": len(data)})
    binary2.extend(data)
    return len(views2) - 1
def accessor2(view_number, component, kind, count):
    accessors2.append({"bufferView": view_number, "componentType": component, "type": kind, "count": count})
    return len(accessors2) - 1
s_positions = [(0, 0, 0), (0, 1, 0), (0, 2, 0)]
s_joints = [(0, 0, 0, 0), (1, 0, 0, 0), (1, 0, 0, 0)]
s_weights = [(1, 0, 0, 0), (0.25, 0.75, 0, 0), (0, 1, 0, 0)]
sp = accessor2(view2(b''.join(struct.pack('<3f', *v) for v in s_positions)), FLOAT, "VEC3", 3)
sj = accessor2(view2(b''.join(bytes(v) for v in s_joints)), U8, "VEC4", 3)
sw = accessor2(view2(b''.join(struct.pack('<4f', *v) for v in s_weights)), FLOAT, "VEC4", 3)
si = accessor2(view2(struct.pack('<3H', 0, 1, 2) + b'\x00\x00'), U16, "SCALAR", 3)
# Обратные матрицы привязки (по столбцам): кость 0 — в начале, кость 1 — на (0, 1, 0).
identity = [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]
down = [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, -1, 0, 1]
sb = accessor2(view2(struct.pack('<32f', *(identity + down))), FLOAT, "MAT4", 2)
quarter = math.sin(math.pi / 4)
rt = accessor2(view2(struct.pack('<2f', 0, 1)), FLOAT, "SCALAR", 2)
rv = accessor2(view2(struct.pack('<8f', 0, 0, 0, 1, 0, 0, quarter, quarter)), FLOAT, "VEC4", 2)
tt = accessor2(view2(struct.pack('<2f', 0, 0.5)), FLOAT, "SCALAR", 2)
tv = accessor2(view2(struct.pack('<6f', 0, 0, 0, 1, 0, 0)), FLOAT, "VEC3", 2)
skin_document = {
    "asset": {"version": "2.0"},
    "scene": 0,
    "scenes": [{"nodes": [0, 1]}],
    "nodes": [
        {"mesh": 0, "skin": 0, "translation": [5, 0, 0]},
        {"children": [2]},
        {"translation": [0, 1, 0]},
    ],
    "meshes": [{"primitives": [{"attributes": {"POSITION": sp, "JOINTS_0": sj, "WEIGHTS_0": sw}, "indices": si}]}],
    "skins": [{"joints": [1, 2], "inverseBindMatrices": sb}],
    "animations": [{
        "samplers": [
            {"input": rt, "output": rv},
            {"input": tt, "output": tv, "interpolation": "STEP"},
        ],
        "channels": [
            {"sampler": 0, "target": {"node": 2, "path": "rotation"}},
            {"sampler": 1, "target": {"node": 1, "path": "translation"}},
        ],
    }],
    "accessors": accessors2,
    "bufferViews": views2,
    "buffers": [{"byteLength": 0}],
}
while len(binary2) % 4:
    binary2.append(0)
skin_document["buffers"][0]["byteLength"] = len(binary2)
skin_json = json.dumps(skin_document, separators=(',', ':')).encode()
while len(skin_json) % 4:
    skin_json += b' '
skin_glb = (struct.pack('<III', 0x46546C67, 2, 12 + 8 + len(skin_json) + 8 + len(binary2))
            + struct.pack('<II', len(skin_json), 0x4E4F534A) + skin_json
            + struct.pack('<II', len(binary2), 0x004E4942) + bytes(binary2))

def rotation_z(angle):
    c, s = math.cos(angle), math.sin(angle)
    return lambda p: (c * p[0] - s * p[1], s * p[0] + c * p[1], p[2])
def skinned(time, point, joint, weight_table):
    # Кость 0: перенос бедра; кость 1: перенос бедра · (0,1,0) · поворот колена · (0,−1,0).
    hip = (1.0, 0.0, 0.0) if time >= 0.5 else (0.0, 0.0, 0.0)
    angle = min(time, 1.0) * math.pi / 2
    def joint0(p):
        return (p[0] + hip[0], p[1] + hip[1], p[2] + hip[2])
    def joint1(p):
        q = rotation_z(angle)((p[0], p[1] - 1, p[2]))
        return (q[0] + hip[0], q[1] + 1 + hip[1], q[2] + hip[2])
    a, b = joint0(point), joint1(point)
    w0, w1 = weight_table
    return tuple(w0 * x + w1 * y for x, y in zip(a, b))

emit('')
emit('/// Модель со скелетом: две кости, анимация — поворот колена (линейно) и перенос бедра')
emit('/// (ступенькой); у узла сетки свой перенос, его кости не учитывают.')
emit('constant Array<uint8> TestSkin = [')
row = []
for byte in skin_glb:
    row.append(str(byte))
    if len(row) == 24:
        emit('    ' + ', '.join(row) + ',')
        row = []
if row:
    emit('    ' + ', '.join(row))
else:
    lines[-1] = lines[-1].rstrip(',')
emit(']')
emit('')
emit('/// Вершина, согнутая позой: Σ вес · (матрица кости · место).')
emit('function vector3_float32 Skinned(ModelPose pose, ModelVertex vertex)')
emit('{')
emit('    let place = vector4_float32{x: vertex.position.x, y: vertex.position.y, z: vertex.position.z, w: 1.0}')
emit('    let joints = pose.Joints()')
emit('    let first = joints[index.FromChecked(vertex.joints.x).Or(0)] * place')
emit('    let second = joints[index.FromChecked(vertex.joints.y).Or(0)] * place')
emit('    let sum = first.Scaled(vertex.weights.x) + second.Scaled(vertex.weights.y)')
emit('    return vector3_float32{x: sum.x, y: sum.y, z: sum.z}')
emit('}')
emit('')
emit('test ASkeletonIsPosedByItsAnimation')
emit('{')
emit('    region frame capacity 65536')
emit('    {')
emit('        let model = match (Model.Parse(frame, TestSkin))')
emit('        {')
emit('            Ok(model) => model')
emit('            Error(_) =>')
emit('            {')
emit('                Test.Expect(false)')
emit('                return')
emit('            }')
emit('        }')
emit('        Test.Expect(model.JointCount() == 2 && model.AnimationCount() == 1)')
emit('        Test.Expect(Near(model.AnimationDuration(0), 1.0))')
emit('        // Сетку со скелетом узел не двигает: места — как в файле.')
for i, p_ in enumerate(s_positions):
    emit(f'        Test.Expect(NearVector(model.Vertices()[{i}].position, {number(p_[0])}, {number(p_[1])}, {number(p_[2])}))')
emit('        Test.Expect(model.Vertices()[1].joints.x == 1.0 && Near(model.Vertices()[1].weights.y, 0.75))')
emit('        var pose = match (ModelPose.Create(frame, model))')
emit('        {')
emit('            Ok(made) => made')
emit('            Error(_) =>')
emit('            {')
emit('                Test.Expect(false)')
emit('                return')
emit('            }')
emit('        }')
for time in [0.0, 0.25, 0.5, 0.75, 1.0, 2.0]:
    emit(f'        pose.Update(model, 0, {number(time)})')
    for i, p_ in enumerate(s_positions):
        j = s_joints[i]
        w = s_weights[i]
        weights = (w[0], w[1]) if j[0] == 0 else (w[0], w[1])
        # Номера костей вершины: первая — j[0], вторая — j[1].
        def apply(time, p_, j, w):
            hip_point = None
        e = None
        # Вершина берёт кости j[0] с весом w[0] и j[1] с весом w[1].
        def joint_point(joint):
            full = skinned(time, p_, joint, (1.0, 0.0) if joint == 0 else (0.0, 1.0))
            return full
        a = joint_point(j[0]); b = joint_point(j[1])
        expected = tuple(w[0] * x + w[1] * y for x, y in zip(a, b))
        emit(f'        Test.Expect(NearVector(Skinned(pose, model.Vertices()[{i}]), {number(expected[0])}, {number(expected[1])}, {number(expected[2])}))')
emit('        // Номер за концом списка анимаций — положение привязки.')
emit(f'        pose.Update(model, 1, 0.5)')
emit('        Test.Expect(NearVector(Skinned(pose, model.Vertices()[2]), 0.0, 2.0, 0.0))')
emit('        Test.Expect(NearVector(Skinned(pose, model.Vertices()[1]), 0.0, 1.0, 0.0))')
emit('    }')
emit('}')

out = os.path.join(os.path.dirname(__file__), '..', '..', 'library', 'standard', 'model', 'model_tests.flick')
open(out, 'w').write('\n'.join(lines) + '\n')
print('bytes', len(glb))
