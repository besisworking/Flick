//! Рисование `Gpu.Draw` на настоящей видеокарте против эталона на процессоре.
//!
//! Одна и та же сцена (вершины, константы, настройки шейдеров) рисуется интерпретатором
//! (эталонный растеризатор `lowering/src/drawing.rs`; программа печатает точки) и
//! видеокартой через `GpuDevice::draw`. Допуски — из `gpu-v1.md`: канал может отличаться на
//! одну-две ступени (смешивание и смешивание значений в точности видеокарты), а точка на
//! самой границе треугольника может достаться соседу.
//!
//! Без видеокарты проверки только собирают сцену и эталон; `FLICK_REQUIRE_GPU=1` делает
//! отсутствие видеокарты ошибкой.

use std::sync::{Mutex, OnceLock};

use gpu_code::simulator::ImageSize;
use gpu_code::{GpuProgram, ShaderInterface, generate};
use gpu_device::{Blending, DrawCall, Faces, GpuDevice, SharedBinding, SharedDrawing, SharedSpan};
use intermediate_representation::{Module, ShaderStage};
use interpreter::Machine;
use name_resolution::{ProgramFile, resolve_names};
use source_files::SourceFile;
use type_checking::check_types;

fn device() -> Option<&'static Mutex<GpuDevice>> {
    static DEVICE: OnceLock<Option<Mutex<GpuDevice>>> = OnceLock::new();
    DEVICE
        .get_or_init(|| match GpuDevice::open() {
            Ok(device) => {
                eprintln!("video card: {}", device.name());
                Some(Mutex::new(device))
            }
            Err(error) => {
                assert!(
                    std::env::var("FLICK_REQUIRE_GPU").as_deref() != Ok("1"),
                    "a video card is required: {error}"
                );
                eprintln!("no video card ({error}): only the reference is checked");
                None
            }
        })
        .as_ref()
}

const SHADERS: &str = "
struct Corner
{
    vector4_float32 place
    vector4_float32 tint
    uint32 layer
}

struct Painted
{
    vector4_float32 position
    vector4_float32 tint
    uint32 layer
}

/// Сдвиг на `shift` (в долях экрана, до деления на `w`).
vertex function Painted Pass(Corner corner, vector2_float32 shift)
{
    let place = corner.place
    let moved = vector4_float32{x: place.x + shift.x * place.w, y: place.y + shift.y * place.w, z: place.z, w: place.w}
    return Painted{position: moved, tint: corner.tint, layer: corner.layer}
}

/// Текстура в вершинном шейдере: вершина поднимается по точной точке (`Read`), цвет — из
/// сглаженного чтения (`Sample`) по месту из цвета вершины и из точной точки.
vertex function Painted Lifted(Corner corner, vector2_float32 shift, shared GpuTexture heights)
{
    let place = corner.place
    let exact = heights.Read(corner.layer % 4, corner.layer / 4 % 2)
    let smooth = heights.Sample(vector2_float32{x: corner.tint.x, y: corner.tint.y})
    let lift = (exact.x - 0.5) * 0.25
    let moved = vector4_float32{x: place.x + shift.x * place.w, y: place.y + (shift.y + lift) * place.w, z: place.z, w: place.w}
    return Painted{position: moved, tint: vector4_float32{x: smooth.x, y: smooth.y, z: exact.y, w: 1.0}, layer: corner.layer}
}

/// Сдвиг вершины — из массива по номеру слоя (массив вершинного шейдера).
vertex function Painted Offset(Corner corner, vector2_float32 shift, shared GpuArray<vector4_float32> offsets)
{
    let offset = offsets[corner.layer % offsets.Count()]
    let place = corner.place
    let moved = vector4_float32{x: place.x + (shift.x + offset.x) * place.w, y: place.y + (shift.y + offset.y) * place.w, z: place.z, w: place.w}
    return Painted{position: moved, tint: corner.tint, layer: corner.layer}
}

/// Цвет, умноженный на вес слоя из массива, плюс точка текстуры: у пиксельного шейдера
/// текстура и массив делят привязки по порядку параметров.
fragment function vector4_float32 Weighted(Painted pixel, shared GpuTexture picture, shared GpuArray<float32> weights)
{
    let weight = weights[pixel.layer % weights.Count()]
    let corner = picture.Read(1, 1)
    return vector4_float32{x: pixel.tint.x * weight, y: pixel.tint.y * weight + corner.y * 0.25, z: pixel.tint.z, w: 1.0}
}

struct Unit
{
    vector2_float32 offset
    float32 shade
    uint32 layer
}

/// Рисование копиями: сдвиг, яркость и слой — из данных копии.
vertex(instance: unit) function Painted Copied(Corner corner, Unit unit, vector2_float32 shift)
{
    let place = corner.place
    let moved = vector4_float32{x: place.x + (shift.x + unit.offset.x) * place.w, y: place.y + (shift.y + unit.offset.y) * place.w, z: place.z, w: place.w}
    let tint = corner.tint
    return Painted{position: moved, tint: vector4_float32{x: tint.x * unit.shade, y: tint.y * unit.shade, z: tint.z, w: tint.w}, layer: corner.layer + unit.layer}
}

fragment function vector4_float32 Fill(Painted pixel)
{
    return pixel.tint
}

/// Слой (целое — от первой вершины), глубина и место точки.
fragment function vector4_float32 Describe(Painted pixel, float32 scale)
{
    return vector4_float32{x: float32.FromNearest(pixel.layer) / 10.0, y: pixel.position.z, z: pixel.position.x * scale, w: pixel.position.y * scale}
}

fragment(blend: alpha) function vector4_float32 Glass(Painted pixel)
{
    return pixel.tint
}

fragment(blend: add) function vector4_float32 Glow(Painted pixel)
{
    return pixel.tint
}

fragment(faces: front) function vector4_float32 Solid(Painted pixel)
{
    return pixel.tint
}

/// Сглаженное чтение текстуры (за краем — крайняя точка) по координатам из цвета вершин,
/// плюс точное чтение угла.
fragment function vector4_float32 Textured(Painted pixel, shared GpuTexture picture)
{
    let smooth = picture.SampleClamped(vector2_float32{x: pixel.tint.x, y: pixel.tint.y})
    let corner = picture.Read(1, 2)
    return vector4_float32{x: smooth.x, y: smooth.y, z: smooth.z * 0.5 + corner.z * 0.5, w: 1.0}
}

function uint32 Byte(float32 value)
{
    return match (uint32.FromChecked(value * 255.0 + 0.5))
    {
        Some(number) => number
        None => 0
    }
}

function uint32 Millionths(float32 value)
{
    return match (uint32.FromChecked(value * 1000000.0 + 0.5))
    {
        Some(number) => number
        None => 0
    }
}
";

/// Вершина сцены: место в пространстве отсечения, цвет, слой.
#[derive(Clone, Copy)]
struct Corner {
    place: [f32; 4],
    tint: [f32; 4],
    layer: u32,
}

fn corner(x: f32, y: f32, z: f32, w: f32, tint: [f32; 4], layer: u32) -> Corner {
    Corner {
        place: [x * w, y * w, z * w, w],
        tint,
        layer,
    }
}

/// Одно рисование сцены.
/// Копия рисунка (`Gpu.DrawInstances`): сдвиг, яркость, прибавка к слою.
#[derive(Clone, Copy)]
struct Unit {
    offset: [f32; 2],
    shade: f32,
    layer: u32,
}

struct Draw {
    vertex: &'static str,
    fragment: &'static str,
    corners: Vec<Corner>,
    shift: [f32; 2],
    scale: f32,
    /// Копии — у вершинного шейдера `Copied`.
    units: Vec<Unit>,
    /// Номера вершин (`Gpu.DrawIndexed…`); пусто — вершины по порядку.
    indices: Vec<u32>,
}

impl Draw {
    fn new(fragment: &'static str, corners: Vec<Corner>) -> Draw {
        Draw {
            vertex: "Pass",
            fragment,
            corners,
            shift: [0.0, 0.0],
            scale: 1.0,
            units: Vec::new(),
            indices: Vec::new(),
        }
    }
}

struct Scene {
    width: u32,
    height: u32,
    background: [f32; 4],
    with_depth: bool,
    draws: Vec<Draw>,
    /// Текстура для `Textured`: ширина, высота и точки RGBA.
    picture: Option<(u32, u32, Vec<[u8; 4]>)>,
    /// Текстура для вершинного шейдера `Lifted`.
    heights: Option<(u32, u32, Vec<[u8; 4]>)>,
    /// Массивы шейдеров `Offset` и `Weighted`.
    offsets: Vec<[f32; 4]>,
    weights: Vec<f32>,
}

/// Число дробью Flick (всегда с точкой).
fn literal(value: f32) -> String {
    let text = format!("{value:?}");
    assert!(!text.contains('e'), "{text}");
    text
}

fn vector4(values: [f32; 4]) -> String {
    format!(
        "vector4_float32{{x: {}, y: {}, z: {}, w: {}}}",
        literal(values[0]),
        literal(values[1]),
        literal(values[2]),
        literal(values[3])
    )
}

/// Программа сцены: шейдеры и `Render`, которая рисует и печатает точки (байты RGBA) и
/// глубину (миллионные).
fn program_text(scene: &Scene) -> String {
    let mut lines = vec![
        "may_block function Result<uint32, GpuError> Render()".to_string(),
        "{".to_string(),
        format!(
            "    var frame = try Gpu.NewTexture({}, {}, {})",
            scene.width,
            scene.height,
            vector4(scene.background)
        ),
        format!(
            "    var depth = try Gpu.NewDepthBuffer({}, {})",
            scene.width, scene.height
        ),
    ];
    for (name, texture) in [("picture", &scene.picture), ("heights", &scene.heights)] {
        let Some((width, height, points)) = texture else {
            continue;
        };
        lines.push(format!(
            "    var {name} = try Gpu.NewTexture({width}, {height}, {})",
            vector4([0.0; 4])
        ));
        for (index, point) in points.iter().enumerate() {
            let color = point.map(|byte| f32::from(byte) / 255.0);
            lines.push(format!(
                "    {name}.Write({}, {}, {})",
                index as u32 % width,
                index as u32 / width,
                vector4(color)
            ));
        }
    }
    if !scene.offsets.is_empty() {
        for (index, offset) in scene.offsets.iter().enumerate() {
            if index == 0 {
                lines.push(format!(
                    "    var offsets = try Gpu.NewArray({}, {})",
                    scene.offsets.len(),
                    vector4(*offset)
                ));
            } else {
                lines.push(format!("    offsets.Write({index}, {})", vector4(*offset)));
            }
        }
    }
    if !scene.weights.is_empty() {
        for (index, weight) in scene.weights.iter().enumerate() {
            if index == 0 {
                lines.push(format!(
                    "    var weights = try Gpu.NewArray({}, {})",
                    scene.weights.len(),
                    literal(*weight)
                ));
            } else {
                lines.push(format!("    weights.Write({index}, {})", literal(*weight)));
            }
        }
    }
    for (number, draw) in scene.draws.iter().enumerate() {
        let corners = format!("corners{number}");
        let units = format!("units{number}");
        for (index, unit) in draw.units.iter().enumerate() {
            let value = format!(
                "Unit{{offset: vector2_float32{{x: {}, y: {}}}, shade: {}, layer: {}}}",
                literal(unit.offset[0]),
                literal(unit.offset[1]),
                literal(unit.shade),
                unit.layer
            );
            if index == 0 {
                lines.push(format!(
                    "    var {units} = try Gpu.NewArray({}, {value})",
                    draw.units.len()
                ));
            } else {
                lines.push(format!("    {units}.Write({index}, {value})"));
            }
        }
        if draw.vertex == "Copied" && draw.units.is_empty() {
            // Ни одной копии: рисунок пуст.
            lines.push(format!(
                "    var {units} = try Gpu.NewArray(0, Unit{{offset: vector2_float32{{x: 0.0, y: 0.0}}, shade: 0.0, layer: 0}})"
            ));
        }
        let (call, mut copies) = if draw.vertex == "Copied" {
            ("DrawInstances", format!(", {units}"))
        } else {
            ("Draw", String::new())
        };
        let call = if draw.indices.is_empty() {
            call.to_string()
        } else {
            let indices = format!("indices{number}");
            for (index, value) in draw.indices.iter().enumerate() {
                if index == 0 {
                    lines.push(format!("    uint32 {indices}First = {value}"));
                    lines.push(format!(
                        "    var {indices} = try Gpu.NewArray({}, {indices}First)",
                        draw.indices.len()
                    ));
                } else {
                    lines.push(format!("    {indices}.Write({index}, {value})"));
                }
            }
            copies.push_str(&format!(", {indices}"));
            format!("{call}Indexed")
        };
        for (index, corner) in draw.corners.iter().enumerate() {
            let value = format!(
                "Corner{{place: {}, tint: {}, layer: {}}}",
                vector4(corner.place),
                vector4(corner.tint),
                corner.layer
            );
            if index == 0 {
                lines.push(format!(
                    "    var {corners} = try Gpu.NewArray({}, {value})",
                    draw.corners.len()
                ));
            } else {
                lines.push(format!("    {corners}.Write({index}, {value})"));
            }
        }
        let shift = format!(
            "vector2_float32{{x: {}, y: {}}}",
            literal(draw.shift[0]),
            literal(draw.shift[1])
        );
        let vertex_values = match draw.vertex {
            "Lifted" => ", heights",
            "Offset" => ", offsets",
            _ => "",
        };
        let fragment_values = match draw.fragment {
            "Describe" => format!(", {}", literal(draw.scale)),
            "Textured" => ", picture".to_string(),
            "Weighted" => ", picture, weights".to_string(),
            _ => String::new(),
        };
        if scene.with_depth {
            lines.push(format!(
                "    try Gpu.{call}WithDepth({}, {}, {corners}{copies}, frame, depth, {shift}{vertex_values}{fragment_values})",
                draw.vertex, draw.fragment
            ));
        } else {
            lines.push(format!(
                "    try Gpu.{call}({}, {}, {corners}{copies}, frame, {shift}{vertex_values}{fragment_values})",
                draw.vertex, draw.fragment
            ));
        }
    }
    lines.extend([
        format!("    uint32 height = {}", scene.height),
        format!("    uint32 width = {}", scene.width),
        "    for (let y in 0..height)".to_string(),
        "    {".to_string(),
        "        for (let x in 0..width)".to_string(),
        "        {".to_string(),
        "            let color = frame.Read(x, y)".to_string(),
        "            Console.Print(Byte(color.x))".to_string(),
        "            Console.Print(\" \")".to_string(),
        "            Console.Print(Byte(color.y))".to_string(),
        "            Console.Print(\" \")".to_string(),
        "            Console.Print(Byte(color.z))".to_string(),
        "            Console.Print(\" \")".to_string(),
        "            Console.Print(Byte(color.w))".to_string(),
        "            Console.Print(\" \")".to_string(),
        "            Console.PrintLine(Millionths(depth.Read(x, y)))".to_string(),
        "        }".to_string(),
        "    }".to_string(),
        "    return ok(0)".to_string(),
        "}".to_string(),
    ]);
    format!("module game\n{SHADERS}\n{}\n", lines.join("\n"))
}

fn compile(text: &str) -> (Module, GpuProgram) {
    let source_files = [SourceFile::new("main.flick", text)];
    let parsed: Vec<parser::ParsedFile> = source_files.iter().map(parser::parse).collect();
    assert!(
        parsed[0].diagnostics.is_empty(),
        "{:?}\n{text}",
        parsed[0].diagnostics
    );
    let program_files: Vec<ProgramFile> = source_files
        .iter()
        .zip(&parsed)
        .map(|(source_file, parsed_file)| ProgramFile {
            source_file,
            tree: &parsed_file.tree,
        })
        .collect();
    let program = resolve_names(&program_files);
    let typed = check_types(&program_files, &program);
    let errors: Vec<String> = program
        .diagnostics
        .iter()
        .chain(&typed.diagnostics)
        .flatten()
        .filter(|diagnostic| diagnostic.severity == diagnostics::Severity::Error)
        .map(|diagnostic| diagnostic.message.clone())
        .collect();
    assert!(errors.is_empty(), "{errors:?}\n{text}");
    let lowered = lowering::lower_program(&program_files, &program, &typed);
    assert!(
        lowered.diagnostics.iter().all(Vec::is_empty),
        "{:?}",
        lowered.diagnostics
    );
    let gpu = generate(
        &lowered.module,
        &lowered.kernels,
        &lowered.shaders,
        &lowered.group_kernels,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    if let Ok(folder) = std::env::var("FLICK_DUMP_SPIRV") {
        let bytes: Vec<u8> = gpu
            .words
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect();
        let _ = std::fs::create_dir_all(&folder);
        let _ = std::fs::write(std::path::Path::new(&folder).join("drawing.spv"), bytes);
    }
    (lowered.module, gpu)
}

/// Точка картинки: байты RGBA и глубина в миллионных.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Point {
    color: [u8; 4],
    depth: u32,
}

/// Эталон: интерпретатор рисует сцену и печатает точки.
fn reference(module: &Module, scene: &Scene) -> Vec<Point> {
    let mut machine = Machine::new(module);
    let result = machine.call_by_name("game.Render", Vec::new());
    assert!(result.is_ok(), "{result:?}");
    let points: Vec<Point> = machine
        .output()
        .lines()
        .map(|line| {
            let numbers: Vec<u32> = line
                .split(' ')
                .map(|part| part.parse().unwrap_or_else(|_| panic!("{line}")))
                .collect();
            Point {
                color: [
                    numbers[0] as u8,
                    numbers[1] as u8,
                    numbers[2] as u8,
                    numbers[3] as u8,
                ],
                depth: numbers[4],
            }
        })
        .collect();
    assert_eq!(points.len(), (scene.width * scene.height) as usize);
    points
}

fn shader<'a>(program: &'a GpuProgram, name: &str, stage: ShaderStage) -> &'a ShaderInterface {
    program
        .shaders
        .iter()
        .find(|shader| shader.name == format!("game.{name}") && shader.stage == stage)
        .unwrap_or_else(|| panic!("no shader {name}"))
}

/// Вершины — байтами массива входов: поля по смещениям `ShaderSlot.offset`.
fn vertex_bytes(vertex: &ShaderInterface, corners: &[Corner]) -> Vec<u8> {
    let stride = vertex.input_stride as usize;
    let mut bytes = vec![0u8; stride * corners.len()];
    for (index, corner) in corners.iter().enumerate() {
        for slot in &vertex.inputs {
            let words: Vec<u32> = match slot.field.as_str() {
                "place" => corner.place.iter().map(|value| value.to_bits()).collect(),
                "tint" => corner.tint.iter().map(|value| value.to_bits()).collect(),
                "layer" => vec![corner.layer],
                other => panic!("unknown field {other}"),
            };
            let start = index * stride + slot.offset as usize;
            for (number, word) in words.iter().enumerate() {
                bytes[start + number * 4..start + number * 4 + 4]
                    .copy_from_slice(&word.to_le_bytes());
            }
        }
    }
    bytes
}

/// Копии — байтами массива: поля по смещениям `instance_inputs` (шаг — `instance_stride`).
fn unit_bytes(vertex: &ShaderInterface, units: &[Unit]) -> Vec<u8> {
    let stride = vertex.instance_stride as usize;
    let mut bytes = vec![0u8; stride * units.len()];
    for (index, unit) in units.iter().enumerate() {
        for slot in &vertex.instance_inputs {
            let words: Vec<u32> = match slot.field.as_str() {
                "offset" => unit.offset.iter().map(|value| value.to_bits()).collect(),
                "shade" => vec![unit.shade.to_bits()],
                "layer" => vec![unit.layer],
                other => panic!("unknown field {other}"),
            };
            let start = index * stride + slot.offset as usize;
            for (number, word) in words.iter().enumerate() {
                bytes[start + number * 4..start + number * 4 + 4]
                    .copy_from_slice(&word.to_le_bytes());
            }
        }
    }
    bytes
}

fn byte_of(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round_ties_even() as u8
}

/// Части одной общей памяти: цель, глубина, текстуры (`picture`, `heights`) и вершины —
/// каждая с начала, кратного 256 (цель — не с нуля, чтобы смещения проверялись).
struct SharedLayout {
    memory: gpu_device::SharedMemory,
    target: u64,
    depth: u64,
    textures: [u64; 2],
    /// Массивы `offsets` и `weights`.
    arrays: [u64; 2],
    vertices: u64,
    /// Копии рисования.
    units: u64,
    /// Номера вершин рисования.
    indices: u64,
}

impl SharedLayout {
    fn bytes(&self, offset: u64, length: usize) -> &'static mut [u8] {
        // SAFETY: общая память отображена до `release_shared`; части не пересекаются,
        // а проверка пользуется ими по очереди.
        unsafe { std::slice::from_raw_parts_mut(self.memory.address.add(offset as usize), length) }
    }

    fn span(&self, offset: u64, length: usize) -> SharedSpan {
        SharedSpan {
            memory: self.memory.id,
            offset,
            length: length as u64,
        }
    }
}

/// Байты текстуры сцены.
fn texture_bytes(texture: &Option<(u32, u32, Vec<[u8; 4]>)>) -> usize {
    texture
        .as_ref()
        .map_or(0, |(width, height, _)| (width * height * 4) as usize)
}

/// Сцена на видеокарте; `None` — видеокарты нет. `in_shared_memory` — цель, глубина,
/// вершины и текстуры лежат в общей памяти (их копирует видеокарта, а не процессор).
fn on_the_card(program: &GpuProgram, scene: &Scene, in_shared_memory: bool) -> Option<Vec<Point>> {
    let device = device()?
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let pixels = (scene.width * scene.height) as usize;
    let background = scene.background.map(byte_of);
    let mut target: Vec<u8> = (0..pixels).flat_map(|_| background).collect();
    let mut depth = vec![1.0f32; pixels];
    // У всех вершинных шейдеров сцены вход — `Corner`: шаг один.
    let stride = shader(program, "Pass", ShaderStage::Vertex).input_stride as usize;
    let scene_textures = [&scene.picture, &scene.heights];
    let array_bytes: [Vec<u8>; 2] = [
        scene
            .offsets
            .iter()
            .flatten()
            .flat_map(|value| value.to_le_bytes())
            .collect(),
        scene
            .weights
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect(),
    ];
    let shared = in_shared_memory.then(|| {
        let align = |size: usize| (size as u64).next_multiple_of(256);
        let most_vertices = scene
            .draws
            .iter()
            .map(|draw| draw.corners.len() * stride)
            .max()
            .unwrap_or(0);
        let target_at = 256;
        let depth_at = target_at + align(pixels * 4);
        let picture_at = depth_at + align(pixels * 4);
        let heights_at = picture_at + align(texture_bytes(&scene.picture));
        let offsets_at = heights_at + align(texture_bytes(&scene.heights));
        let weights_at = offsets_at + align(scene.offsets.len() * 16);
        let vertices_at = weights_at + align(scene.weights.len() * 4);
        let most_units = scene
            .draws
            .iter()
            .map(|draw| draw.units.len() * 32)
            .max()
            .unwrap_or(0);
        let units_at = vertices_at + align(most_vertices);
        let most_indices = scene
            .draws
            .iter()
            .map(|draw| draw.indices.len() * 4)
            .max()
            .unwrap_or(0);
        let indices_at = units_at + align(most_units);
        let memory = device
            .allocate_shared(indices_at + align(most_indices))
            .unwrap_or_else(|error| panic!("{error}"));
        let layout = SharedLayout {
            memory,
            target: target_at,
            depth: depth_at,
            textures: [picture_at, heights_at],
            arrays: [offsets_at, weights_at],
            vertices: vertices_at,
            units: units_at,
            indices: indices_at,
        };
        layout.bytes(target_at, pixels * 4).copy_from_slice(&target);
        let depth_bytes: Vec<u8> = depth.iter().flat_map(|value| value.to_le_bytes()).collect();
        layout
            .bytes(depth_at, pixels * 4)
            .copy_from_slice(&depth_bytes);
        for (texture, offset) in scene_textures.iter().zip(layout.textures) {
            if let Some((_, _, points)) = texture {
                layout
                    .bytes(offset, texture_bytes(texture))
                    .copy_from_slice(&points.concat());
            }
        }
        for (offset, bytes) in layout.arrays.iter().zip(&array_bytes) {
            layout.bytes(*offset, bytes.len()).copy_from_slice(bytes);
        }
        layout
    });
    for draw in &scene.draws {
        let vertex = shader(program, draw.vertex, ShaderStage::Vertex);
        let fragment = shader(program, draw.fragment, ShaderStage::Fragment);
        let mut push = vec![0u8; 128];
        let shift_offset = vertex.value_offsets[0] as usize;
        push[shift_offset..shift_offset + 4].copy_from_slice(&draw.shift[0].to_le_bytes());
        push[shift_offset + 4..shift_offset + 8].copy_from_slice(&draw.shift[1].to_le_bytes());
        if let Some(offset) = fragment.value_offsets.first() {
            let offset = *offset as usize;
            push[offset..offset + 4].copy_from_slice(&draw.scale.to_le_bytes());
        }
        let (blending, faces) = match draw.fragment {
            "Glass" => (Blending::Alpha, Faces::Both),
            "Glow" => (Blending::Add, Faces::Both),
            "Solid" => (Blending::Replace, Faces::Front),
            _ => (Blending::Replace, Faces::Both),
        };
        let vertices = vertex_bytes(vertex, &draw.corners);
        let units = unit_bytes(vertex, &draw.units);
        let index_bytes: Vec<u8> = draw
            .indices
            .iter()
            .flat_map(|index| index.to_le_bytes())
            .collect();
        // Текстуры: `picture` — у пиксельного шейдера, `heights` — у вершинного; привязки —
        // из генератора (у вершинного — свои, с `VERTEX_TEXTURE_FIRST_BINDING`).
        let used = [(0, fragment.textures.first()), (1, vertex.textures.first())];
        let mut textures = vec![Vec::new(); 32];
        let mut images = Vec::new();
        let mut shared_drawing = SharedDrawing::default();
        for (which, binding) in used {
            let (Some(binding), Some((width, height, points))) = (binding, scene_textures[which])
            else {
                continue;
            };
            images.push(ImageSize {
                binding: binding.binding,
                width: *width,
                height: *height,
                float: false,
                sampling: binding.sampling,
                srgb: false,
                levels: 1,
            });
            match &shared {
                // Точки — только в общей памяти.
                Some(layout) => {
                    let span =
                        layout.span(layout.textures[which], texture_bytes(scene_textures[which]));
                    shared_drawing.bindings.push(SharedBinding {
                        binding: binding.binding,
                        memory: span.memory,
                        offset: span.offset,
                        length: span.length,
                    });
                }
                None => textures[binding.binding as usize] = points.concat(),
            }
        }
        // Массивы: `offsets` — у вершинного шейдера, `weights` — у пиксельного.
        for (which, binding) in [(0, vertex.arrays.first()), (1, fragment.arrays.first())] {
            let Some(binding) = binding else {
                continue;
            };
            match &shared {
                Some(layout) => {
                    let span = layout.span(layout.arrays[which], array_bytes[which].len());
                    shared_drawing.bindings.push(SharedBinding {
                        binding: binding.binding,
                        memory: span.memory,
                        offset: span.offset,
                        length: span.length,
                    });
                }
                None => textures[binding.binding as usize] = array_bytes[which].clone(),
            }
        }
        if let Some(layout) = &shared {
            layout
                .bytes(layout.vertices, vertices.len())
                .copy_from_slice(&vertices);
            shared_drawing.vertices = Some(layout.span(layout.vertices, vertices.len()));
            if !units.is_empty() {
                layout
                    .bytes(layout.units, units.len())
                    .copy_from_slice(&units);
                shared_drawing.instances = Some(layout.span(layout.units, units.len()));
            }
            if !index_bytes.is_empty() {
                layout
                    .bytes(layout.indices, index_bytes.len())
                    .copy_from_slice(&index_bytes);
                shared_drawing.indices = Some(layout.span(layout.indices, index_bytes.len()));
            }
            shared_drawing.target = Some(layout.span(layout.target, pixels * 4));
            if scene.with_depth {
                shared_drawing.depth = Some(layout.span(layout.depth, pixels * 4));
            }
        }
        // В общей памяти байты процессора не передаются вовсе.
        let mut no_target = Vec::new();
        let mut no_depth = Vec::new();
        let is_shared = shared.is_some();
        let trap = device
            .draw(
                program,
                DrawCall {
                    vertex_shader: &vertex.name,
                    fragment_shader: &fragment.name,
                    vertices: if is_shared { &[] } else { &vertices },
                    vertex_count: draw.corners.len() as u32,
                    instances: if is_shared { &[] } else { &units },
                    instance_count: if vertex.instance_stride > 0 {
                        draw.units.len() as u32
                    } else {
                        1
                    },
                    indices: (!draw.indices.is_empty()).then(|| {
                        (
                            if is_shared { &[][..] } else { &index_bytes[..] },
                            draw.indices.len() as u32,
                        )
                    }),
                    push_constants: &push,
                    blending,
                    faces,
                    width: scene.width,
                    height: scene.height,
                    float_target: false,
                    srgb_target: false,
                    target: if is_shared {
                        &mut no_target
                    } else {
                        &mut target
                    },
                    buffers: &textures,
                    images: &images,
                    depth: match (scene.with_depth, is_shared) {
                        (false, _) => None,
                        (true, false) => Some(&mut depth),
                        (true, true) => Some(&mut no_depth),
                    },
                    shared: shared_drawing,
                },
            )
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(trap, None);
    }
    if let Some(layout) = shared {
        // Цель и глубина живут картинками в памяти видеокарты: их точки возвращаются в
        // общую память, только когда о них просят.
        for offset in [layout.target, layout.depth] {
            device
                .download_resident(layout.span(offset, pixels * 4))
                .unwrap_or_else(|error| panic!("{error}"));
        }
        target.copy_from_slice(layout.bytes(layout.target, pixels * 4));
        for (value, chunk) in depth
            .iter_mut()
            .zip(layout.bytes(layout.depth, pixels * 4).chunks_exact(4))
        {
            *value = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        device.release_shared(layout.memory.id);
    }
    Some(
        (0..pixels)
            .map(|index| Point {
                color: [
                    target[index * 4],
                    target[index * 4 + 1],
                    target[index * 4 + 2],
                    target[index * 4 + 3],
                ],
                depth: (f64::from(depth[index]) * 1_000_000.0 + 0.5) as u32,
            })
            .collect(),
    )
}

/// Допуск глубины в миллионных.
const DEPTH_TOLERANCE: u32 = 200;

/// Сравнение с допусками: цвет — до `color_steps` ступеней, глубина — до `DEPTH_TOLERANCE`;
/// иначе точка должна лежать на границе (у эталона рядом есть точка другого цвета), и таких
/// точек не больше `edge_limit`.
fn compare(
    scene: &Scene,
    expected: &[Point],
    actual: &[Point],
    color_steps: u8,
    edge_limit: usize,
) {
    let width = scene.width as usize;
    let height = scene.height as usize;
    let close = |left: &Point, right: &Point| {
        left.color
            .iter()
            .zip(&right.color)
            .all(|(a, b)| a.abs_diff(*b) <= color_steps)
    };
    // Глубина — там, где цвет совпал (та же поверхность): видеокарта округляет вершины до
    // 1/256 точки, поэтому плоскость глубины чуть сдвинута — до наклона на 1/256 точки.
    let mut depth_difference = 0;
    for (left, right) in expected.iter().zip(actual) {
        if close(left, right) {
            depth_difference = depth_difference.max(left.depth.abs_diff(right.depth));
        }
    }
    eprintln!("depth differs by up to {depth_difference} millionths");
    assert!(
        depth_difference <= DEPTH_TOLERANCE,
        "the depth differs by {depth_difference} millionths (limit {DEPTH_TOLERANCE})"
    );
    let mut edge_points = Vec::new();
    let mut wrong = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let index = y * width + x;
            if close(&expected[index], &actual[index]) {
                continue;
            }
            let on_edge = [(-1i64, 0i64), (1, 0), (0, -1), (0, 1)]
                .iter()
                .any(|(dx, dy)| {
                    let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                    nx >= 0
                        && ny >= 0
                        && (nx as usize) < width
                        && (ny as usize) < height
                        && !close(
                            &expected[ny as usize * width + nx as usize],
                            &expected[index],
                        )
                });
            if on_edge {
                edge_points.push((x, y));
            } else {
                wrong.push(format!(
                    "({x}, {y}): processor {:?}, GPU {:?}",
                    expected[index], actual[index]
                ));
            }
        }
    }
    eprintln!(
        "{}×{}: {} edge points differ",
        scene.width,
        scene.height,
        edge_points.len()
    );
    assert!(
        wrong.is_empty(),
        "{} points differ inside triangles; first: {:#?}",
        wrong.len(),
        &wrong[..wrong.len().min(8)]
    );
    assert!(
        edge_points.len() <= edge_limit,
        "{} edge points differ (limit {edge_limit}): {:?}",
        edge_points.len(),
        &edge_points[..edge_points.len().min(16)]
    );
}

/// Рисует сцену обоими путями и сравнивает.
fn check(scene: Scene, color_steps: u8, edge_limit: usize) {
    let text = program_text(&scene);
    let (module, program) = compile(&text);
    let expected = reference(&module, &scene);
    if std::env::var("FLICK_SHOW_REFERENCE").is_ok() {
        for row in expected.chunks(scene.width as usize) {
            let line: String = row
                .iter()
                .map(|point| match point.color {
                    [51, 102, 153, 204] => '.',
                    [r, g, b, _] if r >= g && r >= b => 'r',
                    [_, g, b, _] if g >= b => 'g',
                    _ => 'b',
                })
                .collect();
            eprintln!("{line}");
        }
    }
    if let Some(actual) = on_the_card(&program, &scene, false) {
        compare(&scene, &expected, &actual, color_steps, edge_limit);
        // Из общей памяти — те же команды видеокарты, поэтому ответ тот же до бита.
        let shared = on_the_card(&program, &scene, true).unwrap_or_default();
        assert!(
            shared == actual,
            "drawing from shared memory differs from drawing from copies"
        );
        eprintln!("shared memory: the same points");
    }
}

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const BACKGROUND: [f32; 4] = [0.2, 0.4, 0.6, 0.8];

/// Цветные треугольники с перспективой (разные `w`), сдвиг вершинным значением, лишняя
/// вершина в конце (не рисуется).
#[test]
fn colored_triangles_match_the_processor() {
    let corners = vec![
        corner(-0.9, -0.8, 0.5, 1.0, RED, 0),
        corner(0.7, -0.6, 0.5, 3.0, GREEN, 0),
        corner(-0.4, 0.9, 0.5, 1.5, BLUE, 0),
        corner(0.1, 0.1, 0.2, 1.0, [0.5, 0.25, 0.75, 1.0], 0),
        corner(0.95, 0.3, 0.2, 2.0, [0.1, 0.9, 0.3, 0.6], 0),
        corner(0.6, 0.95, 0.2, 1.0, [1.0, 1.0, 0.0, 0.2], 0),
        corner(0.0, 0.0, 0.2, 1.0, RED, 0),
    ];
    let mut shifted = Draw::new(
        "Fill",
        vec![
            corner(-1.0, -1.0, 0.3, 1.0, [0.3, 0.3, 0.3, 1.0], 0),
            corner(-0.5, -1.0, 0.3, 1.0, [0.6, 0.6, 0.6, 1.0], 0),
            corner(-1.0, -0.5, 0.3, 1.0, [0.9, 0.9, 0.9, 1.0], 0),
        ],
    );
    shifted.shift = [0.25, 1.1];
    check(
        Scene {
            width: 40,
            height: 30,
            background: BACKGROUND,
            with_depth: false,
            picture: None,
            heights: None,
            offsets: Vec::new(),
            weights: Vec::new(),
            draws: vec![Draw::new("Fill", corners), shifted],
        },
        2,
        24,
    );
}

/// Константы обоих шейдеров, целое поле от первой вершины, `position` пиксельного шейдера
/// (место точки и глубина).
#[test]
fn shader_values_and_flat_fields_match_the_processor() {
    let mut draw = Draw::new(
        "Describe",
        vec![
            corner(-1.0, -1.0, 0.25, 1.0, RED, 3),
            corner(1.0, -1.0, 0.5, 2.0, GREEN, 5),
            corner(-1.0, 1.0, 0.75, 1.0, BLUE, 7),
        ],
    );
    draw.scale = 0.0625;
    draw.shift = [0.0, 0.0];
    check(
        Scene {
            width: 16,
            height: 16,
            background: [0.0; 4],
            with_depth: false,
            picture: None,
            heights: None,
            offsets: Vec::new(),
            weights: Vec::new(),
            draws: vec![draw],
        },
        2,
        8,
    );
}

/// Буфер глубины: дальний треугольник после ближнего не виден; глубина записывается.
#[test]
fn depth_testing_matches_the_processor() {
    let near = Draw::new(
        "Fill",
        vec![
            corner(-1.0, -1.0, 0.25, 1.0, RED, 0),
            corner(0.8, -1.0, 0.75, 1.0, RED, 0),
            corner(-1.0, 0.8, 0.5, 1.0, RED, 0),
        ],
    );
    let far = Draw::new(
        "Fill",
        vec![
            corner(1.0, 1.0, 0.4, 1.0, GREEN, 0),
            corner(-1.6, 1.0, 0.4, 1.0, GREEN, 0),
            corner(1.0, -1.6, 0.4, 1.0, GREEN, 0),
        ],
    );
    check(
        Scene {
            width: 24,
            height: 24,
            background: BACKGROUND,
            with_depth: true,
            picture: None,
            heights: None,
            offsets: Vec::new(),
            weights: Vec::new(),
            draws: vec![near, far],
        },
        2,
        24,
    );
}

/// Прозрачность и сложение поверх фона и друг друга; лицевые стороны: треугольник по
/// часовой стрелке на экране не рисуется, против — рисуется.
#[test]
fn blending_and_faces_match_the_processor() {
    let glass = Draw::new(
        "Glass",
        vec![
            corner(-1.0, -1.0, 0.5, 1.0, [1.0, 0.0, 0.0, 0.5], 0),
            corner(1.0, -1.0, 0.5, 1.0, [1.0, 0.0, 0.0, 0.25], 0),
            corner(-1.0, 1.0, 0.5, 1.0, [1.0, 0.0, 0.0, 0.75], 0),
        ],
    );
    let glow = Draw::new(
        "Glow",
        vec![
            corner(1.0, 1.0, 0.5, 1.0, [0.1, 0.2, 0.3, 0.1], 0),
            corner(-1.0, 1.0, 0.5, 1.0, [0.1, 0.2, 0.3, 0.1], 0),
            corner(1.0, -1.0, 0.5, 1.0, [0.1, 0.2, 0.3, 0.1], 0),
        ],
    );
    // На экране `y` растёт вниз: (−0.9, −0.9) → (−0.1, −0.9) → (−0.9, −0.1) — по часовой.
    let clockwise = Draw::new(
        "Solid",
        vec![
            corner(-0.9, -0.9, 0.5, 1.0, GREEN, 0),
            corner(-0.1, -0.9, 0.5, 1.0, GREEN, 0),
            corner(-0.9, -0.1, 0.5, 1.0, GREEN, 0),
        ],
    );
    let counter_clockwise = Draw::new(
        "Solid",
        vec![
            corner(0.1, 0.1, 0.5, 1.0, BLUE, 0),
            corner(0.1, 0.9, 0.5, 1.0, BLUE, 0),
            corner(0.9, 0.1, 0.5, 1.0, BLUE, 0),
        ],
    );
    check(
        Scene {
            width: 20,
            height: 20,
            background: BACKGROUND,
            with_depth: false,
            picture: None,
            heights: None,
            offsets: Vec::new(),
            weights: Vec::new(),
            draws: vec![glass, glow, clockwise, counter_clockwise],
        },
        2,
        24,
    );
}

/// Пол, уходящий за камеру: вершина с `w < 0` отсекается ближней плоскостью.
#[test]
fn clipping_at_the_camera_matches_the_processor() {
    let floor = Draw::new(
        "Fill",
        vec![
            Corner {
                place: [-1.0, 1.0, 1.578_947_4, 2.0],
                tint: RED,
                layer: 0,
            },
            Corner {
                place: [1.0, 1.0, 1.578_947_4, 2.0],
                tint: GREEN,
                layer: 0,
            },
            Corner {
                place: [0.0, 1.0, -2.631_579, -2.0],
                tint: BLUE,
                layer: 0,
            },
        ],
    );
    check(
        Scene {
            width: 16,
            height: 16,
            background: BACKGROUND,
            with_depth: true,
            picture: None,
            heights: None,
            offsets: Vec::new(),
            weights: Vec::new(),
            draws: vec![floor],
        },
        2,
        16,
    );
}

/// Текстура в пиксельном шейдере: сглаженное чтение с повтором за краем и точное чтение.
#[test]
fn textures_in_shaders_match_the_processor() {
    let points: Vec<[u8; 4]> = (0..16u8)
        .map(|index| {
            let (x, y) = (index % 4, index / 4);
            [x * 60, y * 60, (x + y) * 30, 255]
        })
        .collect();
    // Координаты текстуры — в цвете вершин: от (−0.3, −0.2) до (1.7, 1.8), за краем повтор.
    let surface = |u: f32, v: f32| [u, v, 0.0, 1.0];
    let draw = Draw::new(
        "Textured",
        vec![
            corner(-1.0, -1.0, 0.5, 1.0, surface(-0.3, -0.2), 0),
            corner(3.0, -1.0, 0.5, 1.0, surface(3.7, -0.2), 0),
            corner(-1.0, 3.0, 0.5, 1.0, surface(-0.3, 3.8), 0),
        ],
    );
    check(
        Scene {
            width: 24,
            height: 20,
            background: BACKGROUND,
            with_depth: false,
            picture: Some((4, 4, points)),
            heights: None,
            offsets: Vec::new(),
            weights: Vec::new(),
            draws: vec![draw],
        },
        3,
        0,
    );
}

/// Текстура в вершинном шейдере: вершины поднимаются по точным точкам текстуры `heights`,
/// цвет берут сглаженным чтением; второе рисование читает ещё и текстуру пиксельного
/// шейдера — у шейдеров свои привязки, текстуры не путаются.
#[test]
fn textures_in_vertex_shaders_match_the_processor() {
    let heights: Vec<[u8; 4]> = (0..8u8)
        .map(|index| [index * 32 + 16, 255 - index * 30, index * 20, 255])
        .collect();
    let picture: Vec<[u8; 4]> = (0..16u8)
        .map(|index| {
            let (x, y) = (index % 4, index / 4);
            [x * 60, y * 60, (x + y) * 30, 255]
        })
        .collect();
    let surface = |u: f32, v: f32| [u, v, 0.0, 1.0];
    let mut lifted = Draw::new(
        "Fill",
        vec![
            corner(-0.9, -0.6, 0.5, 1.0, surface(0.1, 0.2), 0),
            corner(0.1, -0.6, 0.5, 1.0, surface(0.9, 0.2), 3),
            corner(-0.9, 0.4, 0.5, 1.0, surface(0.4, 0.8), 5),
        ],
    );
    lifted.vertex = "Lifted";
    let mut both = Draw::new(
        "Textured",
        vec![
            corner(0.0, 0.0, 0.5, 1.0, surface(0.2, 0.3), 6),
            corner(0.9, 0.0, 0.5, 1.0, surface(0.7, 0.6), 1),
            corner(0.0, 0.9, 0.5, 1.0, surface(0.3, 0.9), 2),
        ],
    );
    both.vertex = "Lifted";
    check(
        Scene {
            width: 32,
            height: 24,
            background: BACKGROUND,
            with_depth: false,
            picture: Some((4, 4, picture)),
            heights: Some((4, 2, heights)),
            offsets: Vec::new(),
            weights: Vec::new(),
            draws: vec![lifted, both],
        },
        3,
        4,
    );
}

/// Массивы в шейдерах: вершины сдвигаются по массиву вершинного шейдера, цвет умножается на
/// вес из массива пиксельного (вместе с текстурой); номер слоя выбирает элемент.
#[test]
fn arrays_in_shaders_match_the_processor() {
    let picture: Vec<[u8; 4]> = (0..16u8)
        .map(|index| [index * 15, 255 - index * 15, index * 8, 255])
        .collect();
    let mut first = Draw::new(
        "Weighted",
        vec![
            corner(-0.9, -0.9, 0.5, 1.0, [1.0, 0.5, 0.25, 1.0], 0),
            corner(0.2, -0.9, 0.5, 1.0, [0.2, 1.0, 0.0, 1.0], 0),
            corner(-0.9, 0.2, 0.5, 1.0, [0.5, 0.5, 1.0, 1.0], 0),
        ],
    );
    first.vertex = "Offset";
    let mut second = Draw::new(
        "Weighted",
        vec![
            corner(-0.4, -0.4, 0.5, 1.0, [0.9, 0.9, 0.1, 1.0], 2),
            corner(0.6, -0.4, 0.5, 1.0, [0.3, 0.6, 0.9, 1.0], 2),
            corner(-0.4, 0.6, 0.5, 1.0, [0.6, 0.3, 0.6, 1.0], 2),
        ],
    );
    second.vertex = "Offset";
    check(
        Scene {
            width: 32,
            height: 24,
            background: BACKGROUND,
            with_depth: false,
            picture: Some((4, 4, picture)),
            heights: None,
            offsets: vec![
                [0.0, 0.0, 0.0, 0.0],
                [0.5, 0.5, 0.0, 0.0],
                [0.25, 0.3, 0.0, 0.0],
            ],
            weights: vec![0.25, 0.5, 1.0],
            draws: vec![first, second],
        },
        3,
        4,
    );
}

/// Рисование копиями: один треугольник, четыре копии со своими сдвигом, яркостью и слоем;
/// с буфером глубины копии перекрываются по порядку и по глубине.
#[test]
fn copies_match_the_processor() {
    let mut copies = Draw::new(
        "Describe",
        vec![
            corner(-0.9, -0.9, 0.4, 1.0, [0.8, 0.6, 0.2, 1.0], 1),
            corner(-0.3, -0.9, 0.6, 1.0, [0.4, 1.0, 0.6, 1.0], 1),
            corner(-0.9, -0.3, 0.5, 1.0, [1.0, 0.2, 0.9, 1.0], 1),
        ],
    );
    copies.vertex = "Copied";
    copies.scale = 0.5;
    copies.units = vec![
        Unit {
            offset: [0.0, 0.0],
            shade: 1.0,
            layer: 0,
        },
        Unit {
            offset: [0.5, 0.1],
            shade: 0.5,
            layer: 2,
        },
        Unit {
            offset: [0.2, 0.6],
            shade: 0.25,
            layer: 4,
        },
        Unit {
            offset: [0.9, 0.9],
            shade: 0.75,
            layer: 6,
        },
    ];
    let mut none = Draw::new("Fill", copies.corners.clone());
    none.vertex = "Copied";
    check(
        Scene {
            width: 32,
            height: 32,
            background: BACKGROUND,
            with_depth: true,
            picture: None,
            heights: None,
            offsets: Vec::new(),
            weights: Vec::new(),
            draws: vec![copies, none],
        },
        3,
        6,
    );
}

/// Вершины по номерам: общие вершины четырёхугольников и копий, лишний номер в конце
/// (не рисуется), — как у процессора.
#[test]
fn indexed_drawing_matches_the_processor() {
    let corners = vec![
        corner(-0.9, -0.9, 0.4, 1.0, [0.8, 0.6, 0.2, 1.0], 1),
        corner(0.7, -0.8, 0.6, 1.0, [0.4, 1.0, 0.6, 1.0], 2),
        corner(0.8, 0.9, 0.5, 1.0, [1.0, 0.2, 0.9, 1.0], 3),
        corner(-0.8, 0.7, 0.3, 1.0, [0.2, 0.3, 1.0, 1.0], 4),
        corner(0.0, 0.0, 0.2, 1.0, [1.0, 1.0, 1.0, 1.0], 5),
    ];
    let mut square = Draw::new("Describe", corners.clone());
    square.indices = vec![0, 1, 2, 0, 2, 3, 4];
    let mut fan = Draw::new("Fill", corners.clone());
    fan.indices = vec![4, 0, 1, 4, 1, 2, 4, 2, 3, 4, 3, 0];
    fan.shift = [0.1, -0.05];
    let mut copies = Draw::new("Describe", corners);
    copies.vertex = "Copied";
    copies.indices = vec![0, 1, 4, 2, 3, 4];
    copies.units = vec![
        Unit {
            offset: [0.0, 0.0],
            shade: 1.0,
            layer: 0,
        },
        Unit {
            offset: [0.3, 0.2],
            shade: 0.5,
            layer: 2,
        },
    ];
    check(
        Scene {
            width: 32,
            height: 32,
            background: BACKGROUND,
            with_depth: true,
            picture: None,
            heights: None,
            offsets: Vec::new(),
            weights: Vec::new(),
            draws: vec![square, fan, copies],
        },
        3,
        6,
    );
}
