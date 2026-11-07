//! `flick run` с ядрами: `Gpu.Run` на видеокарте (если она есть) против `--cpu`.
//!
//! Программа печатает всё, что посчитали её ядра: массивы чисел и структур, значения
//! разных типов в константах запуска, сетку из двух измерений, неделимые счётчики, обмен
//! внутри группы, текстуры. Вывод `flick run` (видеокарта) и `flick run --cpu` (циклы на
//! процессоре) должен совпасть. Без видеокарты оба запуска идут на процессоре;
//! `FLICK_REQUIRE_GPU=1` требует видеокарту (`--gpu`).

use std::path::PathBuf;
use std::process::{Command, Output};

const PROGRAM: &str = r#"module game

public struct Particle
{
    vector3_float32 place
    float32 mass
    uint32 tag
}

public struct Wind
{
    vector3_float32 force
    float32 time
}

/// Числа: множитель, сдвиг-вектор и знак — константы запуска разных типов.
kernel(64) function void Scale(GpuThread thread, exclusive GpuArray<float32> numbers, float32 factor, vector2_float32 shift, boolean negate)
{
    mutable float32 value = numbers[thread.index] * factor + shift.x - shift.y
    if (negate)
    {
        value = -value
    }
    numbers[thread.index] = value
}

/// Структуры в массиве и структура-значение.
kernel(32) function void Blow(GpuThread thread, exclusive GpuArray<Particle> particles, Wind wind)
{
    let particle = particles[thread.index]
    let strength = wind.time * particle.mass
    let push = vector3_float32{x: wind.force.x * strength, y: wind.force.y * strength, z: wind.force.z * strength}
    particles[thread.index] = Particle{place: particle.place + push, mass: particle.mass, tag: particle.tag * 3 + 1}
}

/// Сетка 2D: каждый поток пишет свои номера.
kernel(4, 2) function void Codes(GpuThread thread, exclusive GpuArray<uint32> codes)
{
    codes[thread.index] = thread.x + 100 * thread.y + 10000 * thread.localIndex + 1000000 * thread.groupIndex
}

/// Неделимые счётчики.
kernel(64) function void Count(GpuThread thread, shared GpuArray<uint32> values, shared GpuArrayAtomic<uint32> histogram)
{
    histogram.AddWrapping(values[thread.index] % 8, 1)
}

/// Итог группы — у потока 0 группы.
kernel(4, 2) function void GroupTotals(GpuThread thread, shared GpuArray<uint32> values, exclusive GpuArray<uint32> sums)
{
    let all = thread.ShareWithGroup(values[thread.index])
    if (thread.localIndex == 0)
    {
        mutable uint32 total = 0
        for (let i in 0..all.Count())
        {
            total = total + all[i]
        }
        sums[thread.groupIndex] = total
    }
}

/// Текстура: ядро пишет точки, второе читает их и пишет в массив.
kernel(8, 8) function void Paint(GpuThread thread, exclusive GpuTexture image)
{
    // Ровно ступени 16·x / 255: без ничьих при округлении к 1/255 (их видеокарта вправе
    // округлить иначе, чем процессор).
    let red = float32.FromNearest(thread.x * 16) / 255.0
    let green = float32.FromNearest(thread.y * 16) / 255.0
    image.Write(thread.x, thread.y, vector4_float32{x: red, y: green, z: 0.2, w: 1.0})
}

kernel(8, 8) function void Measure(GpuThread thread, shared GpuTexture image, exclusive GpuArray<float32> sums)
{
    let color = image.Read(thread.x, thread.y)
    sums[thread.index] = color.x + color.y * 2.0 + color.z * 4.0
}

/// Остановка на видеокарте: поток `bad` читает за границей массива.
kernel(16) function void Faulty(GpuThread thread, shared GpuArray<uint32> source, exclusive GpuArray<uint32> values, uint32 bad)
{
    mutable uint32 position = thread.index
    if (thread.index == bad)
    {
        position = position + 1000
    }
    values[thread.index] = source[position]
}

may_block function Result<uint32, GpuError> Compute()
{
    uint32 hundred = 100
    uint32 forty = 40
    uint32 thirtyTwo = 32
    uint32 twoHundred = 200
    uint32 eight = 8
    uint32 four = 4
    uint32 pixels = 256
    var numbers = try Gpu.NewArray(100, 0.0)
    for (let i in 0..hundred)
    {
        numbers.Write(i, float32.FromNearest(i) * 0.25 - 3.0)
    }
    try Gpu.Run(Scale, 100, numbers, 1.5, vector2_float32{x: 0.75, y: 0.125}, true)
    for (let i in 0..hundred)
    {
        Console.Print(numbers.Read(i))
        Console.Print(" ")
    }
    Console.PrintLine()

    let first = Particle{place: vector3_float32{x: 0.0, y: 1.0, z: 2.0}, mass: 1.0, tag: 0}
    var particles = try Gpu.NewArray(40, first)
    for (let i in 0..forty)
    {
        let step = float32.FromNearest(i)
        particles.Write(i, Particle{place: vector3_float32{x: step, y: 1.0 - step, z: step * 0.5}, mass: 1.0 + step, tag: i})
    }
    try Gpu.Run(Blow, 40, particles, Wind{force: vector3_float32{x: 2.0, y: -1.0, z: 0.5}, time: 0.5})
    for (let i in 0..forty)
    {
        let particle = particles.Read(i)
        Console.Print(particle.place)
        Console.Print(" ")
        Console.Print(particle.tag)
        Console.Print(" ")
    }
    Console.PrintLine()

    uint32 zero = 0
    var codes = try Gpu.NewArray(32, zero)
    try Gpu.Run(Codes, 8, 4, codes)
    for (let i in 0..thirtyTwo)
    {
        Console.Print(codes.Read(i))
        Console.Print(" ")
    }
    Console.PrintLine()

    var values = try Gpu.NewArray(200, zero)
    for (let i in 0..twoHundred)
    {
        values.Write(i, i * 7 % 101)
    }
    let histogram = try Gpu.NewArrayAtomic(8, zero)
    try Gpu.Run(Count, 200, values, histogram)
    for (let bucket in 0..eight)
    {
        Console.Print(histogram.Load(bucket))
        Console.Print(" ")
    }
    Console.PrintLine()

    var grid = try Gpu.NewArray(32, zero)
    for (let i in 0..thirtyTwo)
    {
        grid.Write(i, i * 3 + 1)
    }
    var sums = try Gpu.NewArray(4, zero)
    try Gpu.Run(GroupTotals, 8, 4, grid, sums)
    for (let i in 0..four)
    {
        Console.Print(sums.Read(i))
        Console.Print(" ")
    }
    Console.PrintLine()

    var image = try Gpu.NewTexture(16, 16, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0})
    try Gpu.Run(Paint, 16, 16, image)
    var measured = try Gpu.NewArray(256, 0.0)
    try Gpu.Run(Measure, 16, 16, image, measured)
    mutable float32 total = 0.0
    for (let i in 0..pixels)
    {
        total = total + measured.Read(i)
    }
    Console.PrintLine(total)

    // Дробные текстуры (HDR): значения вне 0…1 — как есть; рисование во всю цель со
    // сложением цветов — без обрезки.
    var light = try Gpu.NewTextureFloat(4, 4, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 0.0})
    try Gpu.Run(Bright, 4, 4, light)
    var glow = try Gpu.NewTextureFloat(4, 4, vector4_float32{x: 0.5, y: -2.0, z: 100.0, w: 1.0})
    var cover = try Gpu.NewArray(3, Corner{place: vector4_float32{x: -1.0, y: -1.0, z: 0.5, w: 1.0}, tint: vector4_float32{x: 3.0, y: 0.25, z: -1.5, w: 8.0}})
    cover.Write(1, Corner{place: vector4_float32{x: 3.0, y: -1.0, z: 0.5, w: 1.0}, tint: vector4_float32{x: 3.0, y: 0.25, z: -1.5, w: 8.0}})
    cover.Write(2, Corner{place: vector4_float32{x: -1.0, y: 3.0, z: 0.5, w: 1.0}, tint: vector4_float32{x: 3.0, y: 0.25, z: -1.5, w: 8.0}})
    try Gpu.Draw(Pass, Shine, cover, glow, 0.0, light)
    uint32 side = 4
    for (let y in 0..side)
    {
        for (let x in 0..side)
        {
            Console.PrintLine(glow.Read(x, y))
        }
    }

    // Видеокарта и процессор одновременно: ядро — в своей задаче блока `parallel`.
    var doubled = try Gpu.NewArray(4096, 1.5)
    uint64 none = 0
    region work capacity 64 * 1024
    {
        var tripled = match (work.NewArray(4096, none))
        {
            Ok(array) => array
            Error(_) => return ok(98)
        }
        parallel
        {
            DoubleOnCard(doubled)
            CountOnProcessor(tripled)
        }
        Console.PrintLine(doubled.Read(4095))
        Console.PrintLine(tripled[4095])
    }
    return ok(0)
}

may_block task void DoubleOnCard(exclusive GpuArray<float32> numbers)
{
    match (Gpu.Run(Scale, 4096, numbers, 2.0, vector2_float32{x: 0.0, y: 0.0}, false))
    {
        Ok(_) => {}
        Error(_) => numbers.Write(0, -1.0)
    }
}

task void CountOnProcessor(exclusive Array<uint64> sums)
{
    for (let place in 0..sums.count)
    {
        sums[place] = uint64.From(uint32.FromWrapping(place)) * 3
    }
}

kernel(4, 4) function void Bright(GpuThread thread, exclusive GpuTextureFloat light)
{
    let x = float32.FromNearest(thread.x)
    let y = float32.FromNearest(thread.y)
    light.Write(thread.x, thread.y, vector4_float32{x: x * 2.5, y: y - 1.5, z: x * y * 10.0, w: 2.0})
}

/// Цвет вершин плюс точка дробной текстуры под пикселем — поверх прежнего цвета.
fragment(blend: add) function vector4_float32 Shine(Painted pixel, shared GpuTextureFloat light)
{
    // Центр пикселя — центр точки текстуры того же размера: сглаживание берёт её одну.
    let point = vector2_float32{x: pixel.position.x / 4.0, y: pixel.position.y / 4.0}
    return pixel.tint + light.Sample(point)
}

may_block function uint32 Report()
{
    return match (Compute())
    {
        Ok(code) => code
        Error(_) => 99
    }
}

may_block function Result<uint32, GpuError> Fail(uint32 bad)
{
    uint32 zero = 0
    let source = try Gpu.NewArray(16, zero)
    var values = try Gpu.NewArray(16, zero)
    try Gpu.Run(Faulty, 16, source, values, bad)
    return ok(values.Read(0))
}

/// Номер вершины за концом вершин: программа останавливается, как на процессоре.
may_block function uint32 BadIndex()
{
    return match (DrawBadIndex())
    {
        Ok(value) => value
        Error(_) => 99
    }
}

may_block function Result<uint32, GpuError> DrawBadIndex()
{
    let red = vector4_float32{x: 1.0, y: 0.0, z: 0.0, w: 1.0}
    var frame = try Gpu.NewTexture(8, 8, red)
    var corners = try Gpu.NewArray(3, At(-1.0, -1.0, 0.5, 1.0, red))
    corners.Write(1, At(1.0, -1.0, 0.5, 1.0, red))
    corners.Write(2, At(0.0, 1.0, 0.5, 1.0, red))
    uint32 firstIndex = 0
    var numbers = try Gpu.NewArray(3, firstIndex)
    numbers.Write(1, 1)
    numbers.Write(2, 7)
    try Gpu.DrawIndexed(Pass, Fill, corners, numbers, frame, 0.0)
    return ok(0)
}

may_block function uint32 Stop(uint32 bad)
{
    return match (Fail(bad))
    {
        Ok(value) => value
        Error(_) => 99
    }
}
public struct Corner
{
    vector4_float32 place
    vector4_float32 tint
}

public struct Painted
{
    vector4_float32 position
    vector4_float32 tint
}

vertex function Painted Pass(Corner corner, float32 lift)
{
    let place = corner.place
    return Painted{position: vector4_float32{x: place.x, y: place.y - lift * place.w, z: place.z, w: place.w}, tint: corner.tint}
}

fragment function vector4_float32 Fill(Painted pixel)
{
    return pixel.tint
}

fragment(blend: alpha) function vector4_float32 Glass(Painted pixel, float32 strength)
{
    return vector4_float32{x: pixel.tint.x, y: pixel.tint.y, z: pixel.tint.z, w: pixel.tint.w * strength}
}

struct Unit
{
    vector2_float32 offset
    vector4_float32 tint
}

/// Копии одного треугольника: сдвиг и цвет — из данных копии.
vertex(instance: unit) function Painted Stamp(Corner corner, Unit unit, float32 size)
{
    let place = corner.place
    return Painted{position: vector4_float32{x: place.x * size + unit.offset.x * place.w, y: place.y * size + unit.offset.y * place.w, z: place.z, w: place.w}, tint: unit.tint}
}

/// Подъём из массива вершинного шейдера (длина массива — из привязки).
vertex function Painted Moved(Corner corner, shared GpuArray<float32> lifts)
{
    let place = corner.place
    let lift = lifts[lifts.Count() - 1]
    return Painted{position: vector4_float32{x: place.x + lift * place.w, y: place.y - lift * place.w, z: place.z, w: place.w}, tint: corner.tint}
}

/// Подъём из текстуры вершинного шейдера (у него свои привязки текстур).
vertex function Painted Raised(Corner corner, shared GpuTexture heights)
{
    let place = corner.place
    let lift = heights.Read(1, 2).x * 0.5
    return Painted{position: vector4_float32{x: place.x, y: place.y - lift * place.w, z: place.z, w: place.w}, tint: corner.tint}
}

fragment function vector4_float32 Pattern(Painted pixel, shared GpuTexture picture)
{
    return picture.SampleClamped(vector2_float32{x: pixel.tint.x, y: pixel.tint.y})
}

function Corner At(float32 x, float32 y, float32 z, float32 w, vector4_float32 tint)
{
    return Corner{place: vector4_float32{x: x * w, y: y * w, z: z * w, w: w}, tint: tint}
}

function uint32 Byte(float32 value)
{
    return match (uint32.FromChecked(value * 255.0 + 0.5))
    {
        Some(number) => number
        None => 0
    }
}

/// Сцена 48×32: треугольники с перспективой и глубиной, прозрачный поверх, текстура в
/// углу. Печатаются байты всех точек.
may_block function Result<uint32, GpuError> Scene()
{
    uint32 width = 48
    uint32 height = 32
    let red = vector4_float32{x: 1.0, y: 0.0, z: 0.0, w: 1.0}
    let green = vector4_float32{x: 0.0, y: 1.0, z: 0.0, w: 1.0}
    let blue = vector4_float32{x: 0.0, y: 0.0, z: 1.0, w: 1.0}
    // Цель sRGB: смешивание — в линейной яркости, запись кодирует.
    var frame = try Gpu.NewTextureSrgb(width, height, vector4_float32{x: 0.2, y: 0.4, z: 0.6, w: 0.8})
    var depth = try Gpu.NewDepthBuffer(width, height)
    var near = try Gpu.NewArray(3, At(-1.0, -1.0, 0.25, 1.0, red))
    near.Write(1, At(0.9, -0.8, 0.75, 3.0, green))
    near.Write(2, At(-0.7, 0.95, 0.5, 1.5, blue))
    try Gpu.DrawWithDepth(Pass, Fill, near, frame, depth, 0.0)
    var far = try Gpu.NewArray(3, At(1.0, 1.0, 0.4, 1.0, green))
    far.Write(1, At(-1.6, 1.0, 0.4, 1.0, green))
    far.Write(2, At(1.0, -1.6, 0.4, 1.0, blue))
    try Gpu.DrawWithDepth(Pass, Fill, far, frame, depth, 0.1)
    // Процессор между рисованиями: картинки живут у видеокарты, а процессор пишет точку
    // цели, заливает глубину и читает её — каждый раз с точками, которые нарисованы.
    frame.Write(0, 0, vector4_float32{x: 1.0, y: 1.0, z: 1.0, w: 1.0})
    depth.Clear()
    try Gpu.DrawWithDepth(Pass, Fill, far, frame, depth, 0.1)
    mutable uint32 covered = 0
    for (let y in 0..height)
    {
        for (let x in 0..width)
        {
            if (depth.Read(x, y) < 1.0)
            {
                covered = covered + 1
            }
        }
    }
    Console.PrintLine(covered)
    // По номерам: квадрат из четырёх вершин — то же, что шесть вершин подряд.
    var byIndex = try Gpu.NewTexture(width, height, blue)
    var byOrder = try Gpu.NewTexture(width, height, blue)
    var square = try Gpu.NewArray(4, At(-0.8, -0.8, 0.3, 1.0, red))
    square.Write(1, At(0.6, -0.7, 0.3, 1.0, green))
    square.Write(2, At(0.7, 0.8, 0.3, 1.0, blue))
    square.Write(3, At(-0.7, 0.6, 0.3, 1.0, red))
    uint32 firstIndex = 0
    var numbers = try Gpu.NewArray(7, firstIndex)
    numbers.Write(1, 1)
    numbers.Write(2, 2)
    numbers.Write(3, 0)
    numbers.Write(4, 2)
    numbers.Write(5, 3)
    numbers.Write(6, 3)
    uint32 six = 6
    var ordered = try Gpu.NewArray(6, square.Read(0))
    for (let i in 0..six)
    {
        ordered.Write(i, square.Read(numbers.Read(i)))
    }
    try Gpu.DrawIndexed(Pass, Fill, square, numbers, byIndex, 0.0)
    try Gpu.Draw(Pass, Fill, ordered, byOrder, 0.0)
    mutable uint32 differences = 0
    mutable uint32 painted = 0
    for (let y in 0..height)
    {
        for (let x in 0..width)
        {
            let color = byIndex.Read(x, y)
            if (color != byOrder.Read(x, y))
            {
                differences = differences + 1
            }
            if (color != blue)
            {
                painted = painted + 1
            }
        }
    }
    Console.PrintLine(differences)
    Console.PrintLine(painted)
    var glass = try Gpu.NewArray(3, At(-0.5, -0.5, 0.1, 1.0, vector4_float32{x: 1.0, y: 1.0, z: 1.0, w: 0.6}))
    glass.Write(1, At(0.8, -0.2, 0.1, 1.0, vector4_float32{x: 0.0, y: 1.0, z: 1.0, w: 0.3}))
    glass.Write(2, At(0.1, 0.9, 0.1, 1.0, vector4_float32{x: 1.0, y: 0.0, z: 1.0, w: 0.9}))
    try Gpu.Draw(Pass, Glass, glass, frame, 0.0, 0.8)
    var picture = try Gpu.NewTextureSrgb(4, 4, red)
    uint32 side = 4
    for (let y in 0..side)
    {
        for (let x in 0..side)
        {
            let level = float32.FromNearest((x + y * side) * 16) / 255.0
            picture.Write(x, y, vector4_float32{x: level, y: 1.0 - level, z: 0.2, w: 1.0})
        }
    }
    var corner = try Gpu.NewArray(3, At(0.3, 0.3, 0.05, 1.0, vector4_float32{x: -0.2, y: -0.3, z: 0.0, w: 1.0}))
    corner.Write(1, At(1.0, 0.3, 0.05, 1.0, vector4_float32{x: 1.7, y: -0.3, z: 0.0, w: 1.0}))
    corner.Write(2, At(0.3, 1.0, 0.05, 1.0, vector4_float32{x: -0.2, y: 1.6, z: 0.0, w: 1.0}))
    try Gpu.Draw(Pass, Pattern, corner, frame, 0.0, picture)
    var heights = try Gpu.NewTexture(2, 3, vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 1.0})
    heights.Write(1, 2, vector4_float32{x: 0.6, y: 0.0, z: 0.0, w: 1.0})
    var raised = try Gpu.NewArray(3, At(-0.9, 0.5, 0.02, 1.0, vector4_float32{x: 0.1, y: 0.1, z: 0.0, w: 1.0}))
    raised.Write(1, At(-0.3, 0.9, 0.02, 1.0, vector4_float32{x: 0.9, y: 0.2, z: 0.0, w: 1.0}))
    raised.Write(2, At(-0.9, 0.9, 0.02, 1.0, vector4_float32{x: 0.3, y: 0.8, z: 0.0, w: 1.0}))
    try Gpu.Draw(Raised, Pattern, raised, frame, heights, picture)
    var lifts = try Gpu.NewArray(3, 0.0)
    lifts.Write(2, 0.3)
    var moved = try Gpu.NewArray(3, At(0.2, -0.9, 0.01, 1.0, vector4_float32{x: 0.9, y: 0.8, z: 0.1, w: 1.0}))
    moved.Write(1, At(0.6, -0.9, 0.01, 1.0, vector4_float32{x: 0.1, y: 0.8, z: 0.9, w: 1.0}))
    moved.Write(2, At(0.2, -0.5, 0.01, 1.0, vector4_float32{x: 0.5, y: 0.2, z: 0.5, w: 1.0}))
    try Gpu.Draw(Moved, Fill, moved, frame, lifts)
    var stamps = try Gpu.NewArray(3, Unit{offset: vector2_float32{x: -0.6, y: 0.6}, tint: vector4_float32{x: 1.0, y: 1.0, z: 0.0, w: 1.0}})
    stamps.Write(1, Unit{offset: vector2_float32{x: -0.2, y: 0.7}, tint: vector4_float32{x: 0.0, y: 1.0, z: 1.0, w: 1.0}})
    stamps.Write(2, Unit{offset: vector2_float32{x: 0.3, y: 0.5}, tint: vector4_float32{x: 1.0, y: 0.0, z: 1.0, w: 1.0}})
    var shape = try Gpu.NewArray(3, At(0.0, 0.0, 0.03, 1.0, red))
    shape.Write(1, At(0.5, 0.0, 0.03, 1.0, red))
    shape.Write(2, At(0.0, 0.5, 0.03, 1.0, red))
    try Gpu.DrawInstances(Stamp, Fill, shape, stamps, frame, 0.4)
    // Пол в перспективе с клетчатой текстурой sRGB и уровнями детализации: уровень —
    // по сжатию (`tiles.Sample(pixel.surface)`), к горизонту — всё мельче.
    var tiles = try Gpu.NewTextureSrgb(32, 32, red)
    uint32 tileSide = 32
    for (let y in 0..tileSide)
    {
        for (let x in 0..tileSide)
        {
            if ((x / 4 + y / 4) % 2 == 0)
            {
                tiles.Write(x, y, vector4_float32{x: 0.9, y: 0.85, z: 0.7, w: 1.0})
            }
            else
            {
                tiles.Write(x, y, vector4_float32{x: 0.05, y: 0.1, z: 0.3, w: 1.0})
            }
        }
    }
    try tiles.BuildMipmaps()
    let farLeft = Spot(-1.0, 0.3, 4.0, 0.0, 0.0)
    let farRight = Spot(1.0, 0.3, 4.0, 1.5, 0.0)
    let nearLeft = Spot(-1.0, 1.0, 1.0, 0.0, 2.0)
    let nearRight = Spot(1.0, 1.0, 1.0, 1.5, 2.0)
    var floor = try Gpu.NewArray(6, farLeft)
    floor.Write(1, farRight)
    floor.Write(2, nearLeft)
    floor.Write(3, farRight)
    floor.Write(4, nearRight)
    floor.Write(5, nearLeft)
    try Gpu.Draw(Lay, Tiles, floor, frame, tiles)
    for (let y in 0..height)
    {
        for (let x in 0..width)
        {
            // Ступени sRGB, как они лежат в цели (одна ступень — одна единица).
            let color = frame.Read(x, y)
            Console.Print(Byte(Encoded(color.x)))
            Console.Print(" ")
            Console.Print(Byte(Encoded(color.y)))
            Console.Print(" ")
            Console.Print(Byte(Encoded(color.z)))
            Console.Print(" ")
            Console.PrintLine(Byte(color.w))
        }
    }
    return ok(0)
}

public struct Ground
{
    vector4_float32 place
    vector2_float32 surface
}

public struct Grounded
{
    vector4_float32 position
    vector2_float32 surface
}

/// Вершина пола: точка экрана `(x, y)`, глубина `w` и место на текстуре.
function Ground Spot(float32 x, float32 y, float32 w, float32 u, float32 v)
{
    return Ground{place: vector4_float32{x: x * w, y: y * w, z: 0.001 * w, w: w}, surface: vector2_float32{x: u, y: v}}
}

vertex function Grounded Lay(Ground ground)
{
    return Grounded{position: ground.place, surface: ground.surface}
}

/// Уровень детализации — по тому, как `surface` меняется от пикселя к пикселю.
fragment function vector4_float32 Tiles(Grounded pixel, shared GpuTexture tiles)
{
    return tiles.Sample(pixel.surface)
}

/// Линейная яркость → ступень sRGB (0…1); кубический корень — шагами Ньютона.
function float32 Encoded(float32 value)
{
    if (value <= 0.0031308)
    {
        return value * 12.92
    }
    mutable float32 root = 1.0
    for (let _ in 0..12)
    {
        root = (2.0 * root + value / (root * root)) / 3.0
    }
    return 1.055 * (value * root * root).SquareRoot().SquareRoot() - 0.055
}

may_block function uint32 Draw()
{
    return match (Scene())
    {
        Ok(code) => code
        Error(_) => 99
    }
}
"#;

/// Пишет программу во временную папку и запускает `flick run` с её функцией.
fn run(test_name: &str, options: &[&str], function: &str, arguments: &[&str]) -> Output {
    let folder: PathBuf =
        std::env::temp_dir().join(format!("flick-gpu-run-{test_name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let file = folder.join("main.flick");
    std::fs::write(&file, PROGRAM).expect("файл программы пишется");
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("run")
        .args(options)
        .arg(&file)
        .arg(function)
        .args(arguments)
        .output()
        .expect("flick запускается");
    let _ = std::fs::remove_dir_all(&folder);
    output
}

fn requires_gpu() -> bool {
    std::env::var("FLICK_REQUIRE_GPU").as_deref() == Ok("1")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Ядра на видеокарте печатают то же, что на процессоре.
#[test]
fn kernels_on_the_video_card_print_what_the_processor_prints() {
    let processor = run("processor", &["--cpu"], "game.Report", &[]);
    assert!(processor.status.success(), "{}", text(&processor.stderr));
    let options: &[&str] = if requires_gpu() {
        &["--gpu", "--time"]
    } else {
        &["--time"]
    };
    let card = run("card", options, "game.Report", &[]);
    let card_errors = text(&card.stderr);
    assert!(card.status.success(), "{card_errors}");
    if requires_gpu() {
        assert!(card_errors.contains("video card:"), "{card_errors}");
    }
    eprintln!(
        "{}",
        card_errors
            .lines()
            .find(|line| line.starts_with("video card"))
            .unwrap_or("no video card: the kernels ran on the processor")
    );
    let expected = text(&processor.stdout);
    let actual = text(&card.stdout);
    for (number, (left, right)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(left, right, "line {number} differs");
    }
    assert_eq!(expected.lines().count(), actual.lines().count());
    assert!(expected.lines().count() >= 6, "{expected}");
}

/// Остановка ядра на видеокарте останавливает программу с той же причиной.
#[test]
fn a_kernel_that_stops_stops_the_program() {
    let options: &[&str] = if requires_gpu() { &["--gpu"] } else { &[] };
    let output = run("stop", options, "game.Stop", &["5"]);
    assert_eq!(output.status.code(), Some(101), "{}", text(&output.stderr));
    let errors = text(&output.stderr);
    assert!(errors.contains("index"), "{errors}");
    if requires_gpu() {
        assert!(errors.contains("video card, thread 5"), "{errors}");
    }
}

/// Номер вершины за концом вершин останавливает программу (видеокарта такой рисунок не
/// рисует: его повторяет процессор и останавливается с местом в коде).
#[test]
fn an_index_past_the_vertices_stops_the_program() {
    let options: &[&str] = if requires_gpu() { &["--gpu"] } else { &[] };
    let output = run("bad-index", options, "game.BadIndex", &[]);
    assert_eq!(output.status.code(), Some(101), "{}", text(&output.stderr));
    let errors = text(&output.stderr);
    assert!(errors.contains("index"), "{errors}");
}

/// Рисование на видеокарте совпадает с эталоном на процессоре: цвет — до двух ступеней
/// (смешивание в точности видеокарты), точки на самой границе треугольников — не больше 2%.
#[test]
fn drawing_on_the_video_card_matches_the_processor() {
    let processor = run("draw-processor", &["--cpu"], "game.Draw", &[]);
    assert!(processor.status.success(), "{}", text(&processor.stderr));
    let options: &[&str] = if requires_gpu() { &["--gpu"] } else { &[] };
    let card = run("draw-card", options, "game.Draw", &[]);
    assert!(card.status.success(), "{}", text(&card.stderr));
    let points = |output: &Output| -> Vec<Vec<u32>> {
        text(&output.stdout)
            .lines()
            .filter(|line| line.contains(' '))
            .map(|line| line.split(' ').map(|part| part.parse().unwrap()).collect())
            .collect()
    };
    let expected = points(&processor);
    let actual = points(&card);
    assert_eq!(expected.len(), 48 * 32);
    assert_eq!(actual.len(), expected.len());
    let different = expected
        .iter()
        .zip(&actual)
        .filter(|(left, right)| left.iter().zip(*right).any(|(a, b)| a.abs_diff(*b) > 2))
        .count();
    eprintln!("{different} of {} points differ", expected.len());
    for (place, (left, right)) in expected.iter().zip(&actual).enumerate() {
        if left.iter().zip(right).any(|(a, b)| a.abs_diff(*b) > 2) && place % 7 == 0 {
            eprintln!(
                "  ({}, {}): processor {left:?}, card {right:?}",
                place % 48,
                place / 48
            );
        }
    }
    assert!(
        different * 50 <= expected.len(),
        "{different} points differ"
    );
}
