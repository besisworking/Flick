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
kernel(64) function void Count(GpuThread thread, shared GpuArray<uint32> values, shared GpuAtomicArray<uint32> histogram)
{
    histogram.WrappingAdd(values[thread.index] % 8, 1)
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
    let red = float32.NearestFrom(thread.x * 16) / 255.0
    let green = float32.NearestFrom(thread.y * 16) / 255.0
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
        numbers.Write(i, float32.NearestFrom(i) * 0.25 - 3.0)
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
        let step = float32.NearestFrom(i)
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
    let histogram = try Gpu.NewAtomicArray(8, zero)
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
    return ok(0)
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

may_block function uint32 Stop(uint32 bad)
{
    return match (Fail(bad))
    {
        Ok(value) => value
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
