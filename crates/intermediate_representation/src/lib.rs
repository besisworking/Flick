//! Промежуточное представление Flick (IR), версия 1.
//!
//! Программа после проверок переводится в простую форму, удобную для оптимизаций и для
//! перевода в машинный код:
//!
//! - **Типизированное SSA.** Каждое значение (`v7`) вычисляется ровно один раз и имеет тип.
//!   Изменяемые переменные живут в памяти (`stack_slot`, `load`, `store`).
//! - **Базовые блоки с параметрами.** Блок — команды без ветвлений и один переход в конце.
//!   Вместо φ-функций значения передаются в блоки как аргументы перехода (как в Cranelift и MLIR).
//! - **Без обобщений.** Каждая обобщённая функция и тип развёрнуты в отдельную копию
//!   для каждого набора типов (`Max<float32>`).
//! - **Определённое поведение.** Переполнение, деление на ноль, выход за границы массива
//!   останавливают программу (`trap`), а не дают «что получится».

pub mod arithmetic;
mod builder;
mod cleanup;
mod layout;
mod printer;
mod structure;
pub mod text_format;
mod types;
mod verifier;

use std::collections::HashMap;

pub use builder::FunctionBuilder;

/// Служебные функции текстур видеокарты (`GpuTexture`): их тела — эталон на процессоре,
/// генератор SPIR-V заменяет вызовы командами картинок. Имена без модуля, поэтому с
/// функциями программы не совпадают.
/// Биты ответа `Processor.Features()`: номер бита — возможность процессора. Сейчас ответ
/// даёт система, где запущена программа; в ядре Clutch OS — команды `cpuid` и `xgetbv`.
pub mod processor_features {
    pub const SSE42: u32 = 0;
    pub const POPCNT: u32 = 1;
    pub const AVX: u32 = 2;
    pub const AVX2: u32 = 3;
    pub const FMA: u32 = 4;
    pub const BMI1: u32 = 5;
    pub const BMI2: u32 = 6;
    pub const F16C: u32 = 7;
    pub const AVX512_FOUNDATION: u32 = 8;
    pub const AVX512_VECTOR_LENGTH: u32 = 9;
    pub const AVX512_BYTE_WORD: u32 = 10;
    pub const AVX512_DOUBLE_QUAD: u32 = 11;
    pub const AVX512_NEURAL_NETWORK: u32 = 12;
    pub const VECTOR_AES: u32 = 13;

    /// Возможности процессора, на котором идёт сборка или исполнение.
    pub fn of_this_processor() -> u64 {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::is_x86_feature_detected as has;
            let found = [
                (SSE42, has!("sse4.2")),
                (POPCNT, has!("popcnt")),
                (AVX, has!("avx")),
                (AVX2, has!("avx2")),
                (FMA, has!("fma")),
                (BMI1, has!("bmi1")),
                (BMI2, has!("bmi2")),
                (F16C, has!("f16c")),
                (AVX512_FOUNDATION, has!("avx512f")),
                (AVX512_VECTOR_LENGTH, has!("avx512vl")),
                (AVX512_BYTE_WORD, has!("avx512bw")),
                (AVX512_DOUBLE_QUAD, has!("avx512dq")),
                (AVX512_NEURAL_NETWORK, has!("avx512vnni")),
                (VECTOR_AES, has!("vaes")),
            ];
            found
                .iter()
                .filter(|(_, present)| *present)
                .fold(0, |bits, (bit, _)| bits | (1 << bit))
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            0
        }
    }
}

pub mod texture_functions {
    pub const READ: &str = "GpuTexture.Read";
    pub const WRITE: &str = "GpuTexture.Write";
    pub const SAMPLE: &str = "GpuTexture.Sample";
    pub const SAMPLE_NEAREST: &str = "GpuTexture.SampleNearest";
    pub const SAMPLE_CLAMPED: &str = "GpuTexture.SampleClamped";
    pub const SAMPLE_NEAREST_CLAMPED: &str = "GpuTexture.SampleNearestClamped";
    pub const WIDTH: &str = "GpuTexture.Width";
    pub const HEIGHT: &str = "GpuTexture.Height";
    /// Цвет → четыре байта (только на процессоре: запись и заливка).
    pub const PACK: &str = "GpuTexture.Pack";

    /// То же для `GpuTextureFloat` (точка — четыре `float32`, формат `R32G32B32A32_SFLOAT`).
    pub const FLOAT_READ: &str = "GpuTextureFloat.Read";
    pub const FLOAT_WRITE: &str = "GpuTextureFloat.Write";
    pub const FLOAT_SAMPLE: &str = "GpuTextureFloat.Sample";
    pub const FLOAT_SAMPLE_NEAREST: &str = "GpuTextureFloat.SampleNearest";
    pub const FLOAT_SAMPLE_CLAMPED: &str = "GpuTextureFloat.SampleClamped";
    pub const FLOAT_SAMPLE_NEAREST_CLAMPED: &str = "GpuTextureFloat.SampleNearestClamped";
    pub const FLOAT_WIDTH: &str = "GpuTextureFloat.Width";
    pub const FLOAT_HEIGHT: &str = "GpuTextureFloat.Height";

    /// Уровни детализации (mipmap): все уровни лежат в массиве точек подряд — уровень 0,
    /// затем вдвое меньший и так до 1×1. `Sample…Level(point, level)` — чтение уровня
    /// (дробный — смесь двух соседних), `Levels()` — сколько уровней, `BuildMipmaps()` —
    /// уровни из уровня 0 (только на процессоре).
    pub const SAMPLE_LEVEL: &str = "GpuTexture.SampleLevel";
    pub const SAMPLE_NEAREST_LEVEL: &str = "GpuTexture.SampleNearestLevel";
    pub const SAMPLE_CLAMPED_LEVEL: &str = "GpuTexture.SampleClampedLevel";
    pub const SAMPLE_NEAREST_CLAMPED_LEVEL: &str = "GpuTexture.SampleNearestClampedLevel";
    pub const LEVELS: &str = "GpuTexture.Levels";
    pub const BUILD_MIPMAPS: &str = "GpuTexture.BuildMipmaps";
    pub const FLOAT_SAMPLE_LEVEL: &str = "GpuTextureFloat.SampleLevel";
    pub const FLOAT_SAMPLE_NEAREST_LEVEL: &str = "GpuTextureFloat.SampleNearestLevel";
    pub const FLOAT_SAMPLE_CLAMPED_LEVEL: &str = "GpuTextureFloat.SampleClampedLevel";
    pub const FLOAT_SAMPLE_NEAREST_CLAMPED_LEVEL: &str =
        "GpuTextureFloat.SampleNearestClampedLevel";
    pub const FLOAT_LEVELS: &str = "GpuTextureFloat.Levels";
    pub const FLOAT_BUILD_MIPMAPS: &str = "GpuTextureFloat.BuildMipmaps";
    /// Точка уровня по номерам (эталон: без проверки — номера считает сам эталон).
    pub const READ_LEVEL: &str = "GpuTexture.ReadLevel";
    pub const WRITE_LEVEL: &str = "GpuTexture.WriteLevel";
    pub const FLOAT_READ_LEVEL: &str = "GpuTextureFloat.ReadLevel";
    pub const FLOAT_WRITE_LEVEL: &str = "GpuTextureFloat.WriteLevel";
    /// Сглаженное чтение одного уровня (номер — `uint32`) каждым способом.
    pub const SAMPLE_AT: [&str; 4] = [
        "GpuTexture.SampleAt",
        "GpuTexture.SampleNearestAt",
        "GpuTexture.SampleClampedAt",
        "GpuTexture.SampleNearestClampedAt",
    ];
    pub const FLOAT_SAMPLE_AT: [&str; 4] = [
        "GpuTextureFloat.SampleAt",
        "GpuTextureFloat.SampleNearestAt",
        "GpuTextureFloat.SampleClampedAt",
        "GpuTextureFloat.SampleNearestClampedAt",
    ];
    /// Начало уровня в массиве точек: `(ширина, высота, уровень) → index`.
    pub const MIP_OFFSET: &str = "GpuMip.Offset";
    /// Уровень детализации по сжатию: `(ширина, высота, d(точка)/dx, d(точка)/dy) → λ`
    /// (`log₂` большего из растяжений по `x` и `y` в точках текстуры). Обычная функция:
    /// видеокарта считает её тем же кодом.
    pub const MIP_LOD: &str = "GpuMip.Lod";

    /// Имя служебной функции текстуры по операции и виду.
    pub fn named(operation: &str, float: bool) -> Option<&'static str> {
        const PLAIN: [&str; 16] = [
            READ,
            WRITE,
            SAMPLE,
            SAMPLE_NEAREST,
            SAMPLE_CLAMPED,
            SAMPLE_NEAREST_CLAMPED,
            WIDTH,
            HEIGHT,
            SAMPLE_LEVEL,
            SAMPLE_NEAREST_LEVEL,
            SAMPLE_CLAMPED_LEVEL,
            SAMPLE_NEAREST_CLAMPED_LEVEL,
            LEVELS,
            BUILD_MIPMAPS,
            READ_LEVEL,
            WRITE_LEVEL,
        ];
        const FLOAT: [&str; 16] = [
            FLOAT_READ,
            FLOAT_WRITE,
            FLOAT_SAMPLE,
            FLOAT_SAMPLE_NEAREST,
            FLOAT_SAMPLE_CLAMPED,
            FLOAT_SAMPLE_NEAREST_CLAMPED,
            FLOAT_WIDTH,
            FLOAT_HEIGHT,
            FLOAT_SAMPLE_LEVEL,
            FLOAT_SAMPLE_NEAREST_LEVEL,
            FLOAT_SAMPLE_CLAMPED_LEVEL,
            FLOAT_SAMPLE_NEAREST_CLAMPED_LEVEL,
            FLOAT_LEVELS,
            FLOAT_BUILD_MIPMAPS,
            FLOAT_READ_LEVEL,
            FLOAT_WRITE_LEVEL,
        ];
        let list = if float { FLOAT } else { PLAIN };
        list.into_iter()
            .find(|name| operation_of(name) == Some(operation))
    }

    fn operation_of(name: &str) -> Option<&str> {
        operation(name).map(|(operation, _)| operation)
    }

    /// Цвета sRGB (`Gpu.NewTextureSrgb`): ступени красного, зелёного и синего → линейная
    /// яркость и обратно (прозрачность не меняется). Имена — не текстурные: генератор
    /// SPIR-V переводит их как обычные функции. Алгоритм — `srgb` ниже: тот же в эталоне,
    /// в коде видеокарты и в исполнителе SPIR-V, поэтому они совпадают до бита.
    pub const SRGB_DECODE: &str = "GpuSrgb.Decode";
    pub const SRGB_ENCODE: &str = "GpuSrgb.Encode";
    /// Цвет → четыре байта текстуры sRGB (только на процессоре, из `Write`): тот же байт,
    /// что `Pack(Encode(цвет))`, по порогам `srgb::encode_thresholds`.
    pub const SRGB_PACK: &str = "GpuSrgb.Pack";

    /// Операция служебной функции текстуры любого вида (`Read`, `Write`, `Sample`, `Width`,
    /// `Height`, `Pack`) и дробная ли текстура; `None` — это не функция текстуры.
    pub fn operation(name: &str) -> Option<(&str, bool)> {
        if let Some(operation) = name.strip_prefix("GpuTexture.") {
            return Some((operation, false));
        }
        name.strip_prefix("GpuTextureFloat.")
            .map(|operation| (operation, true))
    }

    /// Способ чтения по координатам: (ближайшая точка, край без повтора); `None` — это не
    /// чтение по координатам.
    pub fn sampling(name: &str) -> Option<(bool, bool)> {
        let operation = operation(name)?.0;
        match operation.strip_suffix("Level").unwrap_or(operation) {
            "Sample" => Some((false, false)),
            "SampleNearest" => Some((true, false)),
            "SampleClamped" => Some((false, true)),
            "SampleNearestClamped" => Some((true, true)),
            _ => None,
        }
    }

    /// Чтение по координатам с явным уровнем (`Sample…Level`).
    pub fn has_level(name: &str) -> bool {
        sampling(name).is_some() && name.ends_with("Level")
    }
}
/// Переход sRGB ↔ линейная яркость без степеней и таблиц: корни — по 10 шагов Ньютона от
/// единицы, порядок действий записан здесь и повторяется буквально в эталоне (IR), в коде
/// видеокарты (SPIR-V) и в исполнителе SPIR-V. Ошибка — меньше 5·10⁻⁷ от точной формулы.
pub mod srgb {
    /// Шагов Ньютона у корня пятой степени (раскодирование) и кубического (кодирование).
    pub const ROOT_STEPS: usize = 10;
    pub const OFFSET: f32 = 0.055;
    pub const SCALE: f32 = 1.055;
    pub const LINEAR_SLOPE: f32 = 12.92;
    /// Граница прямого участка: ступень (раскодирование) и яркость (кодирование).
    pub const DECODE_EDGE: f32 = 0.04045;
    pub const ENCODE_EDGE: f32 = 0.003_130_8;

    /// Ступень `c` (0…1) → яркость: `((c + 0,055) / 1,055)^2,4`, у тёмных — `c / 12,92`.
    /// `a^2,4 = a² · (a²)^(1/5)`; корень пятой степени `y ← (4y + s / y⁴) / 5`.
    pub fn decode(c: f32) -> f32 {
        let a = (c + OFFSET) / SCALE;
        let s = a * a;
        let mut y = 1.0f32;
        for _ in 0..ROOT_STEPS {
            let square = y * y;
            let fourth = square * square;
            y = (4.0 * y + s / fourth) / 5.0;
        }
        let curve = s * y;
        let linear = c / LINEAR_SLOPE;
        if c <= DECODE_EDGE { linear } else { curve }
    }

    /// Яркость → ступень (0…1): сначала ограничивается 0…1 (NaN — 0), затем
    /// `1,055 · x^(1/2,4) − 0,055`, у тёмных — `12,92 · x`. `x^(5/12) = √√(x · ∛x²)`,
    /// кубический корень `y ← (2y + x / y²) / 3`.
    pub fn encode(x: f32) -> f32 {
        let below_one = if x < 1.0 { x } else { 1.0 };
        let v = if x > 0.0 { below_one } else { 0.0 };
        let mut y = 1.0f32;
        for _ in 0..ROOT_STEPS {
            let square = y * y;
            y = (2.0 * y + v / square) / 3.0;
        }
        let square = y * y;
        let curve = SCALE * (v * square).sqrt().sqrt() - OFFSET;
        let linear = LINEAR_SLOPE * v;
        if v <= ENCODE_EDGE { linear } else { curve }
    }

    /// Байт записи в текстуру sRGB: `encode`, затем как `GpuTexture.Pack` — умножить на
    /// 255, ограничить 0…255 и округлить до ближайшего (посередине — к чётному).
    pub fn encoded_byte(x: f32) -> u32 {
        let scaled = encode(x) * 255.0;
        let limited = if scaled < 255.0 { scaled } else { 255.0 };
        let clamped = if scaled > 0.0 { limited } else { 0.0 };
        clamped.round_ties_even() as u32
    }

    /// Пороги записи: `[k]` — наименьшая яркость, у которой `encoded_byte` не меньше `k`
    /// (`k` от 1 до 255; `[0]` — 0). Байт не убывает с яркостью и не перескакивает ступеней
    /// (проверено на всех числах `float32` от 0 до 1), поэтому байт — число порогов `[1…255]`,
    /// не больших яркости, ровно как у `encoded_byte` при любом числе (меньше нуля и NaN — 0,
    /// больше 1 — 255). Так запись в текстуру sRGB на процессоре — 8 сравнений вместо
    /// 10 шагов Ньютона с делениями, а ответ тот же до бита.
    pub fn encode_thresholds() -> &'static [f32; 256] {
        static TABLE: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
        TABLE.get_or_init(|| {
            let mut table = [0.0f32; 256];
            let top = 1.0f32.to_bits();
            for (step, threshold) in table.iter_mut().enumerate().skip(1) {
                // Порядок битов неотрицательных чисел — порядок чисел.
                let (mut low, mut high) = (0u32, top);
                while low < high {
                    let middle = low + (high - low) / 2;
                    if encoded_byte(f32::from_bits(middle)) as usize >= step {
                        high = middle;
                    } else {
                        low = middle + 1;
                    }
                }
                *threshold = f32::from_bits(low);
            }
            table
        })
    }

    /// Яркость ступени `n` (0…255) текстуры sRGB: `decode(n / 255)` — как чтение точки.
    pub fn decode_table() -> &'static [f32; 256] {
        static TABLE: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
        TABLE.get_or_init(|| {
            let mut table = [0.0f32; 256];
            for (step, value) in table.iter_mut().enumerate() {
                *value = decode(step as f32 / 255.0);
            }
            table
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Пороги дают байт эталона: у самих порогов, у соседних чисел и у особых чисел.
        #[test]
        fn thresholds_give_the_bytes_of_the_reference() {
            let thresholds = encode_thresholds();
            let byte_by_thresholds = |x: f32| {
                thresholds[1..]
                    .iter()
                    .filter(|threshold| x >= **threshold)
                    .count() as u32
            };
            let mut checked = vec![
                0.0,
                -0.0,
                -1.0,
                1.0,
                2.0,
                f32::NAN,
                f32::INFINITY,
                f32::NEG_INFINITY,
                f32::MIN_POSITIVE,
                ENCODE_EDGE,
            ];
            for threshold in &thresholds[1..] {
                let bits = threshold.to_bits();
                for near in bits.saturating_sub(3)..=bits + 3 {
                    checked.push(f32::from_bits(near));
                }
            }
            // Равномерно по битам от 0 до 1.
            let mut bits = 0u32;
            while bits <= 1.0f32.to_bits() {
                checked.push(f32::from_bits(bits));
                bits += 99_991;
            }
            for x in checked {
                assert_eq!(byte_by_thresholds(x), encoded_byte(x), "x = {x:e}");
            }
            // Ступени по одной: пороги растут.
            assert!(thresholds[1..].windows(2).all(|pair| pair[0] < pair[1]));
        }
    }
}

pub use cleanup::{simplify_control_flow, simplify_module};
pub use layout::{
    DataLayout, EnumPlacement, POINTER_SIZE, StructPlacement, TypeLayout, VECTOR3_BYTES,
};
pub use printer::{render_module, render_type};
pub use structure::{Dominators, check_structure, successors};
pub use system_clock::ClockReading;
pub use types::{FunctionPointerType, IntegerType, IrType};
pub use verifier::{VerificationError, verify_function, verify_functions, verify_module};

/// Номер функции в `Module::functions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FunctionId(pub usize);

/// Номер раскладки структуры в `Module::structs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StructId(pub usize);

/// Номер раскладки перечисления в `Module::enums`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EnumId(pub usize);

/// Значение внутри функции: `v0`, `v1`...
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ValueId(pub usize);

/// Блок внутри функции: `block0` — вход.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId(pub usize);

/// Место в тексте программы, откуда взялась команда: номер файла в `Module::source_files`
/// и байт от начала файла. По нему остановка сообщает, где она случилась.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourcePosition {
    pub file: u32,
    pub offset: u32,
}

/// Файл программы для сообщений: имя и начала строк (строка и столбец по байту).
#[derive(Debug, Clone, Default)]
pub struct SourceIndex {
    pub name: String,
    pub line_starts: Vec<u32>,
}

impl SourceIndex {
    pub fn new(name: String, text: &str) -> Self {
        let mut line_starts = vec![0];
        for (offset, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                line_starts.push(u32::try_from(offset + 1).unwrap_or(u32::MAX));
            }
        }
        SourceIndex { name, line_starts }
    }
}

/// Вся программа.
#[derive(Debug, Clone, Default)]
pub struct Module {
    pub functions: Vec<Function>,
    pub structs: Vec<StructLayout>,
    pub enums: Vec<EnumLayout>,
    /// Файлы программы (по номеру из `SourcePosition`).
    pub source_files: Vec<SourceIndex>,
}

impl Module {
    /// `файл:строка:столбец` (с единицы), если место известно.
    pub fn describe_position(&self, position: SourcePosition) -> Option<String> {
        let file = self.source_files.get(position.file as usize)?;
        let line = file
            .line_starts
            .partition_point(|start| *start <= position.offset)
            .max(1);
        let column = position.offset - file.line_starts[line - 1] + 1;
        Some(format!("{}:{line}:{column}", file.name))
    }

    /// Какие функции нужны, если программа начинается с `roots`: сами корни и всё, до чего
    /// от них дойти вызовом, адресом функции, задачей `parallel`, ядром или шейдером.
    pub fn reachable_from(&self, roots: &[FunctionId]) -> Vec<bool> {
        let mut reachable = vec![false; self.functions.len()];
        let mut pending: Vec<FunctionId> = Vec::new();
        let mut visit = |function: FunctionId, pending: &mut Vec<FunctionId>| {
            if !reachable[function.0] {
                reachable[function.0] = true;
                pending.push(function);
            }
        };
        for &root in roots {
            visit(root, &mut pending);
        }
        while let Some(function) = pending.pop() {
            for block in &self.functions[function.0].blocks {
                for instruction in &block.instructions {
                    match &instruction.operation {
                        Operation::Call { function, .. }
                        | Operation::FunctionAddress { function }
                        | Operation::InterruptEntry { function } => visit(*function, &mut pending),
                        Operation::Parallel { calls } => {
                            for call in calls {
                                visit(call.function, &mut pending);
                            }
                        }
                        Operation::GpuRun { kernel, .. } => visit(*kernel, &mut pending),
                        Operation::GpuDraw {
                            vertex, fragment, ..
                        } => {
                            visit(*vertex, &mut pending);
                            visit(*fragment, &mut pending);
                        }
                        _ => {}
                    }
                }
            }
        }
        reachable
    }

    pub fn function_by_name(&self, name: &str) -> Option<FunctionId> {
        self.functions
            .iter()
            .position(|function| function.name == name)
            .map(FunctionId)
    }
}

/// Структура: поля в порядке объявления (порядок в памяти — тот же, без перестановок).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructLayout {
    pub name: String,
    pub fields: Vec<(String, IrType)>,
}

/// Перечисление с данными: номер варианта и его значения.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumLayout {
    pub name: String,
    pub variants: Vec<VariantLayout>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantLayout {
    pub name: String,
    pub payload: Vec<IrType>,
}

#[derive(Debug, Clone)]
pub struct Function {
    /// Полное имя: `engine.math.Max<float32>`, `game.input.ControllerState.Press`.
    pub name: String,
    /// Параметры — это параметры входного блока.
    pub parameters: Vec<ValueId>,
    pub return_type: IrType,
    /// `blocks[0]` — вход.
    pub blocks: Vec<Block>,
    /// Тип каждого значения: `value_types[v.0]`.
    pub value_types: Vec<IrType>,
    /// Структура ветвлений и циклов, как её построил перевод (до оптимизаций): нужна
    /// генератору кода видеокарты (SPIR-V требует явных точек слияния). Оптимизации
    /// меняют блоки и очищают этот список.
    pub constructs: Vec<(BlockId, Construct)>,
}

/// Вид шейдера видеокарты (`vertex function`, `fragment function`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShaderStage {
    Vertex,
    Fragment,
}

/// Чем является блок в структуре функции.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Construct {
    /// Блок кончается условным переходом; ветки сходятся в `merge`.
    Selection { merge: BlockId },
    /// Заголовок цикла: безусловный переход в тело; выход из цикла — в `merge`, следующий
    /// шаг — через `continue_target` (единственный блок, который переходит в заголовок).
    Loop {
        merge: BlockId,
        continue_target: BlockId,
    },
}

impl Function {
    pub fn value_type(&self, value: ValueId) -> &IrType {
        &self.value_types[value.0]
    }
}

#[derive(Debug, Clone)]
pub struct Block {
    pub parameters: Vec<ValueId>,
    pub instructions: Vec<Instruction>,
    pub terminator: Terminator,
    /// Откуда переход блока (для остановки `trap`: предел повторов цикла...).
    pub position: Option<SourcePosition>,
}

/// Команда всегда даёт значение; у команд «ради действия» (`store`) его тип — `unit`.
#[derive(Debug, Clone)]
pub struct Instruction {
    pub result: ValueId,
    pub operation: Operation,
    /// Место в тексте программы (у команд, созданных оптимизациями, может не быть).
    pub position: Option<SourcePosition>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Constant {
    Unit,
    Boolean(bool),
    /// Значение целого; ширину и знак задаёт тип результата.
    Integer(i128),
    Float(f64),
    Text(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOperator {
    /// Смена знака; для целых — с проверкой переполнения (`-int8.min`).
    Negate,
    BitwiseNot,
    LogicalNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOperator {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    BitwiseAnd,
    BitwiseOr,
    BitwiseXor,
    ShiftLeft,
    ShiftRight,
}

/// Что делать с переполнением целых.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithmeticMode {
    /// Остановить программу (обычные `+ - *`).
    Checked,
    /// Завернуть по модулю (`AddWrapping`).
    Wrapping,
    /// Остановиться на границе типа (`AddSaturating`).
    Saturating,
    /// Вернуть `Option`: `None` при переполнении (`AddChecked`). Раскладка — этот `Option`.
    Optional(EnumId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

/// Один вызов задачи внутри `parallel`.
#[derive(Debug, Clone)]
pub struct ParallelCall {
    pub function: FunctionId,
    pub arguments: Vec<ValueId>,
}

/// Математическая функция дробных чисел. Для векторов (`f32xN`) — по каждому числу,
/// кроме `Dot`, которая даёт одно число.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MathFunction {
    SquareRoot,
    Absolute,
    /// Вниз до целого.
    Floor,
    /// Вверх до целого.
    Ceiling,
    /// До ближайшего целого; ровно посередине — до чётного (как команда процессора).
    Round,
    /// Отбросить дробную часть.
    Truncate,
    /// Меньшее из двух; если одно из чисел NaN — NaN; `-0.0` меньше `0.0`.
    Minimum,
    /// Большее из двух; если одно из чисел NaN — NaN; `0.0` больше `-0.0`.
    Maximum,
    /// Скалярное произведение векторов: `((x·x′ + y·y′) + z·z′) + w·w′` — именно в этом
    /// порядке, чтобы результат не зависел от процессора.
    Dot,
    /// Целые: число единичных битов (`popcnt`). Результат — того же типа.
    CountOnes,
    /// Целые: нулевых битов перед старшей единицей (`lzcnt`); у нуля — ширина типа.
    LeadingZeros,
    /// Целые: нулевых битов после младшей единицы (`tzcnt`); у нуля — ширина типа.
    TrailingZeros,
}

impl MathFunction {
    pub fn name(self) -> &'static str {
        match self {
            MathFunction::SquareRoot => "square_root",
            MathFunction::Absolute => "absolute",
            MathFunction::Floor => "floor",
            MathFunction::Ceiling => "ceiling",
            MathFunction::Round => "round",
            MathFunction::Truncate => "truncate",
            MathFunction::Minimum => "minimum",
            MathFunction::Maximum => "maximum",
            MathFunction::Dot => "dot",
            MathFunction::CountOnes => "count_ones",
            MathFunction::LeadingZeros => "leading_zeros",
            MathFunction::TrailingZeros => "trailing_zeros",
        }
    }

    /// Только для целых: подсчёт битов.
    pub fn is_bit_counting(self) -> bool {
        matches!(
            self,
            MathFunction::CountOnes | MathFunction::LeadingZeros | MathFunction::TrailingZeros
        )
    }

    /// Сколько значений принимает функция.
    pub fn argument_count(self) -> usize {
        match self {
            MathFunction::Minimum | MathFunction::Maximum | MathFunction::Dot => 2,
            _ => 1,
        }
    }
}

/// Преобразование числа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversionMode {
    /// Без потерь — проверено компилятором (`int64.From`).
    Exact,
    /// Те же биты в другом типе той же ширины: `float32` ↔ `uint32`, `float64` ↔ `uint64`
    /// (`float32.FromBits(raw)`, `value.Bits()`).
    Bits,
    /// С проверкой: `Option` с этой раскладкой, `None`, если не помещается (`int8.FromChecked`).
    Checked(EnumId),
    /// Целое → целое: младшие биты (`uint8.FromWrapping`), по модулю 2ⁿ.
    Wrapping,
    /// Число → дробное: ближайшее представимое (`float32.FromNearest`); слишком большое —
    /// бесконечность.
    Nearest,
}

/// Что просят у вывода звука (`Operation::Audio`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioRequest {
    /// `[sampleRate: u32]` → `Result<unit, AudioError>`.
    Open,
    /// `[]` → `index`: сколько моментов нужно сейчас.
    FramesWanted,
    /// `[samples: Array<f32>]` → `index`: сколько моментов взято.
    Write,
    /// `[]` → `bool`.
    IsOpen,
    /// `[]` → `unit`.
    Close,
}

impl AudioRequest {
    /// Имя для печати IR.
    pub fn name(self) -> &'static str {
        match self {
            AudioRequest::Open => "open",
            AudioRequest::FramesWanted => "frames_wanted",
            AudioRequest::Write => "write",
            AudioRequest::IsOpen => "is_open",
            AudioRequest::Close => "close",
        }
    }
}

/// Что просят у сети (`Operation::Network`). Ответ — `i64`: не меньше 0 — успех; −1 — данных
/// нет; −2 − n — ошибка n (`NetworkError`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkRequest {
    /// `[port: u32]` → `i64`: номер сокета.
    UdpOpen,
    /// `[socket: u64]` → `i64`: порт.
    UdpPort,
    /// `[socket: u64, high: u64, low: u64, port: u32, bytes: Array<u8>]` → `i64`: отправлено.
    UdpSend,
    /// `[socket: u64, buffer: Array<u8>]` → `i64`: принято байтов.
    UdpReceive,
    /// `[part: u32]` → `u64`: отправитель последнего принятого потоком пакета — 0: старшая
    /// половина адреса, 1: младшая, 2: порт.
    UdpSender,
    /// `[socket: u64]` → `unit`.
    UdpClose,
    /// `[name: Text]` → `i64`: сколько адресов нашлось (ждёт ответа DNS).
    Resolve,
    /// `[number: u32, part: u32]` → `u64`: найденный потоком адрес — 0: старшая половина,
    /// 1: младшая (нет такого — 0).
    ResolvedAddress,
    /// TCP (`network::tcp_call`, номера — `network::tcp_requests`). `[port: u32]` → `i64`:
    /// номер слушателя.
    TcpListen,
    /// `[listener: u64]` → `i64`: номер пришедшего соединения, −1 — никого.
    TcpAccept,
    /// `[high: u64, low: u64, port: u32]` → `i64`: номер соединения (устанавливается в фоне).
    TcpConnect,
    /// `[connection: u64]` → `i64`: 0 — устанавливается, 1 — готово.
    TcpState,
    /// `[connection: u64, bytes: Array<u8>]` → `i64`: сколько байтов взяла очередь.
    TcpSend,
    /// `[connection: u64, buffer: Array<u8>]` → `i64`: принято байтов, −1 — ничего.
    TcpReceive,
    /// `[socket: u64]` → `i64`: порт слушателя или своей стороны соединения.
    TcpPort,
    /// `[connection: u64, part: u32]` → `u64`: адрес другой стороны (как `UdpSender`).
    TcpPeer,
    /// `[socket: u64]` → `unit`.
    TcpClose,
}

impl NetworkRequest {
    /// Имя для печати IR.
    pub fn name(self) -> &'static str {
        match self {
            NetworkRequest::UdpOpen => "udp_open",
            NetworkRequest::UdpPort => "udp_port",
            NetworkRequest::UdpSend => "udp_send",
            NetworkRequest::UdpReceive => "udp_receive",
            NetworkRequest::UdpSender => "udp_sender",
            NetworkRequest::UdpClose => "udp_close",
            NetworkRequest::Resolve => "resolve",
            NetworkRequest::ResolvedAddress => "resolved_address",
            NetworkRequest::TcpListen => "tcp_listen",
            NetworkRequest::TcpAccept => "tcp_accept",
            NetworkRequest::TcpConnect => "tcp_connect",
            NetworkRequest::TcpState => "tcp_state",
            NetworkRequest::TcpSend => "tcp_send",
            NetworkRequest::TcpReceive => "tcp_receive",
            NetworkRequest::TcpPort => "tcp_port",
            NetworkRequest::TcpPeer => "tcp_peer",
            NetworkRequest::TcpClose => "tcp_close",
        }
    }

    /// Номер просьбы TCP (`network::tcp_requests`); не TCP — `None`.
    pub fn tcp_number(self) -> Option<u32> {
        Some(match self {
            NetworkRequest::TcpListen => 0,
            NetworkRequest::TcpAccept => 1,
            NetworkRequest::TcpConnect => 2,
            NetworkRequest::TcpState => 3,
            NetworkRequest::TcpSend => 4,
            NetworkRequest::TcpReceive => 5,
            NetworkRequest::TcpPort => 6,
            NetworkRequest::TcpPeer => 7,
            NetworkRequest::TcpClose => 8,
            _ => return None,
        })
    }
}

/// Что читает `Operation::FileRead`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileContents {
    Bytes,
    Text,
    /// Имена в папке — текстом.
    Folder,
}

impl FileContents {
    /// Номер для среды выполнения: 0, 1, 2.
    pub fn number(self) -> i8 {
        match self {
            FileContents::Bytes => 0,
            FileContents::Text => 1,
            FileContents::Folder => 2,
        }
    }
}

/// Изменение файлов (`Operation::FileChange`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChange {
    /// Удалить файл.
    Delete,
    /// Создать папку (и папки над ней); уже есть — успех.
    CreateFolder,
    /// Удалить пустую папку.
    DeleteFolder,
    /// Переименовать или перенести файл или папку (файл на новом месте заменяется).
    Rename,
}

impl FileChange {
    pub fn name(self) -> &'static str {
        match self {
            FileChange::Delete => "delete",
            FileChange::CreateFolder => "create_folder",
            FileChange::DeleteFolder => "delete_folder",
            FileChange::Rename => "rename",
        }
    }

    /// Номер для среды выполнения: 0…3.
    pub fn number(self) -> i8 {
        match self {
            FileChange::Delete => 0,
            FileChange::CreateFolder => 1,
            FileChange::DeleteFolder => 2,
            FileChange::Rename => 3,
        }
    }

    /// Изменение по номеру (`number`).
    pub fn of_number(number: i8) -> Option<FileChange> {
        Some(match number {
            0 => FileChange::Delete,
            1 => FileChange::CreateFolder,
            2 => FileChange::DeleteFolder,
            3 => FileChange::Rename,
            _ => return None,
        })
    }

    /// Выполняет изменение (интерпретатор и среда выполнения машинного кода — одно и то же).
    pub fn apply(self, path: &str, other: &str) -> std::io::Result<()> {
        match self {
            FileChange::Delete => std::fs::remove_file(path),
            FileChange::CreateFolder => std::fs::create_dir_all(path),
            FileChange::DeleteFolder => std::fs::remove_dir(path),
            FileChange::Rename => std::fs::rename(path, other),
        }
    }
}

/// Имена в папке текстом: имя на строке (после каждого — `\n`), папки — с `/` в конце, по
/// порядку байтов; имена не в UTF-8 пропускаются.
pub fn folder_listing(path: &str) -> std::io::Result<String> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let Ok(mut name) = entry.file_name().into_string() else {
            continue;
        };
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            name.push('/');
        }
        names.push(name);
    }
    names.sort();
    let mut listing = String::new();
    for name in names {
        listing.push_str(&name);
        listing.push('\n');
    }
    Ok(listing)
}

/// Зачем процессор обращается к точкам картинки видеокарты (`Operation::GpuHostAccess`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostAccess {
    /// Прочитать: точки, которые новее на видеокарте, сначала возвращаются в память.
    Read,
    /// Прочитать и изменить: дальше видеокарта берёт точки из памяти.
    Write,
    /// Залить буфер глубины единицами. `true` — заливку сделает видеокарта (картинка живёт
    /// у неё), процессору заливать не нужно.
    ClearDepth,
}

impl HostAccess {
    /// Имя для печати IR и номер для машинного кода.
    pub fn name(self) -> &'static str {
        match self {
            HostAccess::Read => "read",
            HostAccess::Write => "write",
            HostAccess::ClearDepth => "clear_depth",
        }
    }

    pub fn number(self) -> i32 {
        match self {
            HostAccess::Read => 0,
            HostAccess::Write => 1,
            HostAccess::ClearDepth => 2,
        }
    }
}

/// Что спрашивают у экрана (`Operation::Screen`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenRequest {
    /// `[width: u32, height: u32, title: Text]` → `Result<unit, ScreenError>`.
    Open,
    /// `[texels: Array<u32>, width: u32, height: u32, srgb: bool]` → `Result<unit, ScreenError>`.
    Show,
    /// `[]` → `bool`.
    IsOpen,
    /// `[]` → `bool`: окно свёрнуто или активно другое окно на том же мониторе.
    IsInBackground,
    /// `[key]` (тег варианта `Key`) → `bool`.
    IsKeyDown,
    /// `[key]` → `bool`: нажималась ли с прошлого кадра.
    WasKeyPressed,
    /// `[]` → `f32`.
    MouseX,
    /// `[]` → `f32`.
    MouseY,
    /// `[]` → `f32`: щелчки колеса с прошлого кадра.
    MouseWheel,
    /// `[]` → `f32`: движение мыши с прошлого кадра (единицы мыши).
    MouseMovementX,
    /// `[]` → `f32`.
    MouseMovementY,
    /// `[captured: bool]` → `unit`.
    CaptureMouse,
    /// `[]` → `Text`: набранное с прошлого кадра. Текст живёт до следующего кадра — его сразу
    /// копируют в регион (`TextConcatenate`).
    TypedText,
    /// `[player: u32]` → `bool` (`Gamepad.IsConnected`).
    GamepadConnected,
    /// `[player: u32, button]` (тег варианта `GamepadButton`) → `bool`.
    GamepadButtonDown,
    /// `[player: u32, button]` → `bool`: нажималась ли с прошлого кадра.
    GamepadButtonPressed,
    /// `[player: u32, axis: u32]` → `f32`: 0, 1 — левый стик, 2, 3 — правый, 4, 5 — курки.
    GamepadAxis,
    /// `[player: u32, low: f32, high: f32]` → `unit`.
    GamepadVibrate,
    /// `[]` → `unit`.
    Close,
}

impl ScreenRequest {
    /// Имя для печати IR.
    pub fn name(self) -> &'static str {
        match self {
            ScreenRequest::Open => "open",
            ScreenRequest::Show => "show",
            ScreenRequest::IsOpen => "is_open",
            ScreenRequest::IsInBackground => "is_in_background",
            ScreenRequest::IsKeyDown => "is_key_down",
            ScreenRequest::WasKeyPressed => "was_key_pressed",
            ScreenRequest::MouseX => "mouse_x",
            ScreenRequest::MouseY => "mouse_y",
            ScreenRequest::MouseWheel => "mouse_wheel",
            ScreenRequest::MouseMovementX => "mouse_movement_x",
            ScreenRequest::MouseMovementY => "mouse_movement_y",
            ScreenRequest::CaptureMouse => "capture_mouse",
            ScreenRequest::TypedText => "typed_text",
            ScreenRequest::GamepadConnected => "gamepad_connected",
            ScreenRequest::GamepadButtonDown => "gamepad_button_down",
            ScreenRequest::GamepadButtonPressed => "gamepad_button_pressed",
            ScreenRequest::GamepadAxis => "gamepad_axis",
            ScreenRequest::GamepadVibrate => "gamepad_vibrate",
            ScreenRequest::Close => "close",
        }
    }
}

#[derive(Debug, Clone)]
pub enum Operation {
    Constant(Constant),
    Unary {
        operator: UnaryOperator,
        operand: ValueId,
    },
    Binary {
        operator: BinaryOperator,
        mode: ArithmeticMode,
        left: ValueId,
        right: ValueId,
    },
    Compare {
        comparison: Comparison,
        left: ValueId,
        right: ValueId,
    },
    Convert {
        value: ValueId,
        mode: ConversionMode,
    },
    MakeStruct {
        layout: StructId,
        fields: Vec<ValueId>,
    },
    ExtractField {
        value: ValueId,
        field: usize,
    },
    MakeVariant {
        layout: EnumId,
        variant: usize,
        payload: Vec<ValueId>,
    },
    /// Номер варианта значения перечисления (`uint32`).
    VariantTag {
        value: ValueId,
    },
    /// Значение номер `field` варианта `variant` (вариант должен совпадать).
    ExtractVariantField {
        value: ValueId,
        variant: usize,
        field: usize,
    },
    /// Место в памяти функции для значения типа `slot_type`; результат — указатель.
    StackSlot {
        slot_type: IrType,
    },
    Load {
        pointer: ValueId,
    },
    Store {
        pointer: ValueId,
        value: ValueId,
    },
    /// Адрес поля структуры, на которую указывает `pointer`.
    FieldAddress {
        pointer: ValueId,
        field: usize,
    },
    /// Число элементов массива (`index`).
    ArrayCount {
        array: ValueId,
    },
    /// Адрес элемента; выход за границы останавливает программу.
    ArrayElementAddress {
        array: ValueId,
        index: ValueId,
    },
    /// Адрес элемента, номер которого заведомо меньше числа элементов (доказал
    /// оптимизатор: обращение стоит под условием `index < count(array)`). Без проверки.
    ArrayElementAddressInside {
        array: ValueId,
        index: ValueId,
    },
    /// Срез `array[start..end]`: ручка на элементы `start..end` тех же данных. Если
    /// `start > end` или `end` больше числа элементов — остановка программы.
    ArraySlice {
        array: ValueId,
        start: ValueId,
        end: ValueId,
    },
    /// Постоянная таблица `[a, b, c]`: элементы — значения, известные при компиляции
    /// (константы, структуры и векторы из них, вложенные таблицы). Данные лежат в
    /// программе и не меняются (проверка памяти запрещает запись).
    ConstantArray {
        elements: Vec<ValueId>,
    },
    Call {
        function: FunctionId,
        arguments: Vec<ValueId>,
    },
    /// Адрес функции как значение (`function boolean(int32, int32) less = IsLess`).
    FunctionAddress {
        function: FunctionId,
    },
    /// Обработчик прерывания как значение: адрес входа для процессора (таблица прерываний),
    /// а не тела. Вход сохраняет регистры, вызывает тело (`function`) с рамкой прерывания и
    /// кодом ошибки и возвращается командой `iretq`. Строит его только свой генератор.
    InterruptEntry {
        function: FunctionId,
    },
    /// `Processor.InterruptEntryAddress(handler)`: адрес входа (`InterruptEntry`) числом —
    /// для шлюза таблицы прерываний.
    InterruptEntryAddress {
        entry: ValueId,
    },
    /// Тот же адрес как указатель на другой тип: значение `dynamic` хранит адрес копии
    /// без типа (`ptr<unit>`), а переходник метода возвращает ему тип.
    PointerCast {
        pointer: ValueId,
    },
    /// Вызов функции-значения: какая функция — известно только во время выполнения.
    CallIndirect {
        callee: ValueId,
        arguments: Vec<ValueId>,
    },
    /// Новый регион ёмкостью `capacity` байт (`index`). Память берётся у системы сразу
    /// и «прогревается»; если система не дала память — остановка программы.
    RegionCreate {
        capacity: ValueId,
        /// Память `GpuArray`: если программа подключена к видеокарте, регион берётся из
        /// общей памяти (видна и процессору, и видеокарте) — ядра читают и пишут её без
        /// копирования. Иначе — обычный регион.
        for_gpu: bool,
    },
    /// Освобождает регион целиком. Данные региона после этого недоступны: проверка регионов
    /// гарантирует, что ссылок на них не осталось.
    RegionRelease {
        region: ValueId,
    },
    /// Память, видимая устройствам (правило F): `byte_count` байт, заполненных нулями,
    /// выровненных по странице. Результат — `Result<index, MemoryError>` с раскладкой
    /// `result`: адрес памяти или `Error(RegionFull)`, если система её не дала.
    DmaAllocate {
        byte_count: ValueId,
        result: EnumId,
    },
    /// Чтение порта ввода-вывода (`in`): ширина — тип результата (8, 16 или 32 бита).
    PortRead {
        port: ValueId,
    },
    /// Запись в порт ввода-вывода (`out`).
    PortWrite {
        port: ValueId,
        value: ValueId,
    },
    /// Файл целиком в регионе: байты (`Array<u8>`), текст (проверка UTF-8) или имена в
    /// папке (`FileContents::Folder`: текст, имя на строке, папки — с `/` в конце, по
    /// порядку байтов). `Result<…, FileError>` с раскладкой `result`.
    FileRead {
        region: ValueId,
        path: ValueId,
        contents: FileContents,
        result: EnumId,
    },
    /// Записывает байты массива или текста в файл (создаёт или заменяет его).
    /// `Result<unit, FileError>`.
    FileWrite {
        path: ValueId,
        data: ValueId,
        result: EnumId,
    },
    /// Есть ли файл (`folder` — папка) по пути (`bool`).
    FileExists {
        path: ValueId,
        folder: bool,
    },
    /// Меняет файлы (`FileChange`): `Result<unit, FileError>`. `other` — новый путь у
    /// `Rename`.
    FileChange {
        change: FileChange,
        path: ValueId,
        other: Option<ValueId>,
        result: EnumId,
    },
    /// Экран и ввод (`Screen`), см. `ScreenRequest`. `result` — раскладка
    /// `Result<unit, ScreenError>` у `Open` и `Show`.
    Screen {
        request: ScreenRequest,
        arguments: Vec<ValueId>,
        result: Option<EnumId>,
    },
    /// Вывод звука (`AudioOutput`), см. `AudioRequest`. `result` — раскладка
    /// `Result<unit, AudioError>` у `Open`.
    Audio {
        request: AudioRequest,
        arguments: Vec<ValueId>,
        result: Option<EnumId>,
    },
    /// Сеть (`Network`), см. `NetworkRequest`.
    Network {
        request: NetworkRequest,
        arguments: Vec<ValueId>,
    },
    /// Показание часов (`ClockReading`): монотонные наносекунды (`u64`), наносекунды от
    /// 1970 года (`i64`) или сдвиг местного времени в секундах (`i32`).
    ClockRead {
        reading: ClockReading,
    },
    /// Ждёт `microseconds` микросекунд.
    ClockSleep {
        microseconds: ValueId,
    },
    /// `Gpu.Run` на видеокарте, если программа к ней подключена: ядро `kernel` на сетке
    /// `counts` (три `uint32`) с аргументами ядра после `GpuThread`. `bool`: выполнено ли —
    /// если нет (видеокарты нет), то же ядро выполняется на процессоре циклами по потокам.
    /// Интерпретатор — эталон — всегда отвечает `false`.
    GpuRun {
        kernel: FunctionId,
        counts: Vec<ValueId>,
        arguments: Vec<ValueId>,
    },
    /// `Gpu.Draw` / `Gpu.DrawWithDepth` на видеокарте, если программа к ней подключена:
    /// аргументы — вершины, (копии), цель, буфер глубины (если `has_depth`), затем значения
    /// вершинного и пиксельного шейдеров; `float_target` — цель `GpuTextureFloat`. `bool`:
    /// выполнено ли — если нет, рисует эталонный растеризатор на процессоре. Интерпретатор
    /// всегда отвечает `false`.
    GpuDraw {
        vertex: FunctionId,
        fragment: FunctionId,
        has_depth: bool,
        float_target: bool,
        /// Вершины — по номерам (`Gpu.DrawIndexed…`): массив номеров — после вершин (и
        /// копий).
        indexed: bool,
        arguments: Vec<ValueId>,
    },
    /// Процессор обращается к точкам текстуры или буфера глубины (`texels` — их массив):
    /// картинка может жить в памяти видеокарты, и тогда её точки сначала возвращаются в
    /// память программы (`HostAccess`). `bool` — только у `ClearDepth`: заливку сделает
    /// видеокарта. Интерпретатор всегда отвечает `false` (видеокарты у него нет).
    GpuHostAccess {
        texels: ValueId,
        mode: HostAccess,
    },
    /// Возвращает память устройства системе.
    DmaRelease {
        address: ValueId,
    },
    /// Раздел региона (правило E): кусок `capacity` байт со своим счётчиком занятого.
    /// `Result<Region, MemoryError>` с раскладкой `result`. Заголовок раздела (24 байта,
    /// выравнивание 8) и его память (выравнивание 64) лежат в самом регионе.
    RegionPartition {
        region: ValueId,
        capacity: ValueId,
        result: EnumId,
    },
    /// Массив из `count` копий `initial` в регионе: `Result<Array<T>, MemoryError>` с
    /// раскладкой `result` (`Error(RegionFull)`, если в регионе не хватает места).
    RegionAllocateArray {
        region: ValueId,
        count: ValueId,
        initial: ValueId,
        result: EnumId,
    },
    /// Чтение атомарной ячейки (`Atomic<T>` — указатель на неё в регионе).
    AtomicLoad {
        pointer: ValueId,
        ordering: MemoryOrdering,
    },
    AtomicStore {
        pointer: ValueId,
        value: ValueId,
        ordering: MemoryOrdering,
    },
    /// Чтение, изменение и запись одной неделимой операцией; результат — прежнее значение.
    AtomicUpdate {
        pointer: ValueId,
        operation: AtomicOperation,
        value: ValueId,
        ordering: MemoryOrdering,
    },
    /// Только в ядре видеокарты, которое делит значения с группой: общая память группы
    /// номер `tile` — массив значений потоков (`GroupValues<T>`, тип результата — массив).
    GroupTile {
        tile: u32,
    },
    /// Только в ядре видеокарты: поток кладёт `value` в свою ячейку общей памяти `tile` и
    /// ждёт всю группу (барьер). `repeated` — обмен в цикле: прежде записи группа ждёт ещё
    /// раз, пока все дочитают прошлые значения.
    GroupShare {
        tile: u32,
        value: ValueId,
        repeated: bool,
    },
    /// Записывает `desired`, если в ячейке `expected`; результат — прежнее значение
    /// (равно `expected` — запись удалась).
    AtomicCompareExchange {
        pointer: ValueId,
        expected: ValueId,
        desired: ValueId,
    },
    /// Копия элементов массива в регионе: `Result<Array<T>, MemoryError>`.
    RegionCopyArray {
        region: ValueId,
        array: ValueId,
        result: EnumId,
    },
    /// `frame.GrowArray(array, count, filler)`: продлить массив на месте до `count` элементов,
    /// если он — последнее выделение региона и места хватает; новые элементы — копии `filler`.
    /// Иначе `Error(RegionFull)`: вызывающий выделяет новый блок и копирует сам.
    /// Результат — `Result<Array<T>, MemoryError>` с раскладкой `result`.
    RegionGrowArray {
        region: ValueId,
        array: ValueId,
        count: ValueId,
        initial: ValueId,
        result: EnumId,
    },
    /// Счётчик тактов процессора (`u64`): растёт с постоянной частотой, читается за
    /// несколько тактов. Каждое чтение — отдельное: оптимизатор их не склеивает.
    ReadTimestampCounter,
    /// Частота счётчика тактов: сколько тактов в секунде (`u64`). Не меняется.
    TimestampCounterFrequency,
    /// Что умеет процессор (`u64`, биты — `processor_features::*`): только то, что включила
    /// и система (у AVX — сохранение регистров). Не меняется за время работы программы.
    ProcessorFeatures,
    /// Подсказка процессору, что код ждёт в цикле (`pause` на x86-64): меньше энергии и
    /// помех соседнему потоку ядра. Ничего не вычисляет.
    PauseProcessor,
    /// Сколько байтов региона занято (`index`) — отметка, к которой его можно вернуть.
    RegionMark {
        region: ValueId,
    },
    /// Возвращает регион к отметке `RegionMark`: всё выделенное после неё свободно. Так
    /// кончается `region scratch capacity N in frame { ... }` — память `scratch` была
    /// куском `frame`.
    RegionRewind {
        region: ValueId,
        mark: ValueId,
    },
    /// `bytes.ReadLittleEndian32(at)`: `width` байтов (2, 4 или 8) массива `array<u8>` с
    /// номера `index` — числом без знака; младший байт первый, или старший при
    /// `big_endian`. Все байты должны быть в массиве — иначе остановка, как у номера.
    ReadBytes {
        array: ValueId,
        index: ValueId,
        width: u8,
        big_endian: bool,
    },
    /// `bytes.WriteBigEndian16(at, value)`: число `value` в `width` байтов массива.
    WriteBytes {
        array: ValueId,
        index: ValueId,
        value: ValueId,
        width: u8,
        big_endian: bool,
    },
    /// Выбор без перехода: `if_true`, если `condition`, иначе `if_false` (`cmov` на x86-64).
    /// Только числа и `boolean`. Появляется после оптимизаций (вместо ветвления, обе ветви
    /// которого лишь передают разные значения дальше): непредсказуемое ветвление стоит
    /// процессору ~15 тактов на каждой ошибке предсказания, выбор — один такт.
    Select {
        condition: ValueId,
        if_true: ValueId,
        if_false: ValueId,
    },
    /// Барьер памяти (`mfence` на x86-64): все чтения и записи до него видны другим ядрам и
    /// устройствам раньше любых после него. Оптимизатор не переносит обращения сквозь него.
    MemoryBarrier,
    /// Ассемблерная вставка (`assembly`; выполняет только свой генератор x86-64): входы
    /// кладутся в регистры (номера кодирования x86-64: 0 — `rax`, 15 — `r15`), выполняются
    /// команды (синтаксис Intel, проверены `x86_assembly`), затем регистры выходов пишутся
    /// по указателям на целые. `clobbers` — что команды ещё портят. Команды могут менять
    /// память и состояние процессора: оптимизатор вставку не переносит и не убирает.
    Assembly {
        commands: Vec<String>,
        inputs: Vec<(u8, ValueId)>,
        outputs: Vec<(u8, ValueId)>,
        clobbers: Vec<u8>,
    },
    /// `Benchmark.Keep(value)`: значение считается использованным — ни оптимизатор, ни
    /// генератор кода не убирают вычисления, которые его дали. Само по себе ничего не делает.
    KeepValue {
        value: ValueId,
    },
    /// Чтение регистра устройства по адресу `address + offset` (`address` — `u64`): ровно
    /// одно обращение к памяти шириной результата. Оптимизатор его не убирает, не повторяет
    /// и не переставляет относительно других обращений к памяти.
    DeviceRead {
        address: ValueId,
        offset: u64,
    },
    /// Запись регистра устройства: `value` — целое шириной регистра. Тоже ровно одно
    /// обращение, в порядке программы.
    DeviceWrite {
        address: ValueId,
        offset: u64,
        value: ValueId,
    },
    /// Число байтов текста (`index`).
    TextByteCount {
        text: ValueId,
    },
    /// Отпечаток байтов текста (`u64`, FNV-1a): для `Hash.Of(text)`.
    TextHash {
        text: ValueId,
    },
    /// Часть текста: байты `start..end` того же текста, без копирования. Если границы
    /// вне текста или делят символ — остановка `TextSplitsCharacter`/`SliceOutOfBounds`.
    TextPart {
        text: ValueId,
        start: ValueId,
        end: ValueId,
    },
    /// Байты текста как массив `uint8` — те же байты, без копирования. Проверка памяти
    /// не даёт их менять.
    TextBytes {
        text: ValueId,
    },
    /// Текст из копии байтов в регионе. `Result<Text, TextError>` с раскладкой `result`:
    /// `Error(InvalidUtf8)`, если байты — не UTF-8, `Error(RegionFull)`, если нет места.
    TextFromBytes {
        region: ValueId,
        bytes: ValueId,
        result: EnumId,
    },
    /// Новый текст в регионе: байты `first`, затем `second`. `Result<Text, MemoryError>` с
    /// раскладкой `result` (`Error(RegionFull)`, если в регионе нет места).
    TextConcatenate {
        region: ValueId,
        first: ValueId,
        second: ValueId,
        result: EnumId,
    },
    /// Значения текстом подряд — один новый текст в регионе (вид каждого — как у
    /// `Console.Print`, `text_format`): `frame.TextOf(value)` и `frame.TextOf($"…{value}…")`.
    TextFormat {
        region: ValueId,
        values: Vec<ValueId>,
        /// У каждого значения: сколько цифр после точки (`{time:2}`), `None` — как обычно.
        fraction_digits: Vec<Option<u8>>,
        result: EnumId,
    },
    /// Место во временной памяти текстов (`index`): до него `TextTemporaryRelease` её и
    /// вернёт.
    TextTemporaryMark,
    /// Значения текстом подряд — во временной памяти, без региона: текст со значениями,
    /// переданный в параметр `Text` (`builder.Append($"…{x}…")`). Живёт до
    /// `TextTemporaryRelease` после вызова.
    TextTemporary {
        values: Vec<ValueId>,
        fraction_digits: Vec<Option<u8>>,
    },
    /// Возвращает временную память текстов к месту `mark`.
    TextTemporaryRelease {
        mark: ValueId,
    },
    /// Число из текста: `Option` с раскладкой `result`, `None`, если не число или не
    /// помещается в тип.
    TextParse {
        text: ValueId,
        result: EnumId,
    },
    /// Вывод на экран: значение (число, `boolean`, текст, вектор) и/или перевод строки.
    Print {
        value: Option<ValueId>,
        /// Цифр после точки у дробного (`{time:2}`); `None` — самый короткий точный вид.
        fraction_digits: Option<u8>,
        newline: bool,
    },
    /// Отладочная отметка (`Trace.Hit()` / `Trace.Value(label, value)`, команда `flick trace`):
    /// `value: None` — «исполнение дошло сюда», `Some` — значение с текстовой подписью.
    /// Интерпретатор записывает отметки, машинный код и видеокарта их игнорируют:
    /// на вывод программы они не влияют. Результат — `unit`.
    Trace {
        label: ValueId,
        value: Option<ValueId>,
    },
    /// Вызовы задач, которые не мешают друг другу (`parallel`): выполняются одновременно
    /// на разных ядрах, команда заканчивается, когда закончены все. Задачи ничего не
    /// возвращают; проверка памяти гарантирует, что ни одна не меняет данные другой.
    Parallel {
        calls: Vec<ParallelCall>,
    },
    /// Математическая функция (`SquareRoot`, `Minimum`, `Dot`...).
    Math {
        function: MathFunction,
        arguments: Vec<ValueId>,
    },
    /// Вектор из чисел `float32`, по одному на каждое место.
    MakeVector {
        lanes: Vec<ValueId>,
    },
    /// Число вектора на месте `lane` (`position.y` — место 1).
    VectorLane {
        vector: ValueId,
        lane: usize,
    },
    /// Тот же вектор, но с числом `value` на месте `lane`.
    ReplaceVectorLane {
        vector: ValueId,
        lane: usize,
        value: ValueId,
    },
}

impl Operation {
    /// Значения, которые читает команда.
    pub fn operands(&self) -> Vec<ValueId> {
        let mut operands = Vec::new();
        let mut operation = self.clone();
        visit_operands_mut(&mut operation, |value| operands.push(*value));
        operands
    }
}

/// Обходит все значения, которые читает команда, с возможностью их заменить.
pub fn visit_operands_mut(operation: &mut Operation, mut visit: impl FnMut(&mut ValueId)) {
    match operation {
        Operation::Constant(_)
        | Operation::StackSlot { .. }
        | Operation::TextTemporaryMark
        | Operation::ReadTimestampCounter
        | Operation::TimestampCounterFrequency
        | Operation::ProcessorFeatures
        | Operation::PauseProcessor
        | Operation::MemoryBarrier => {}
        Operation::Unary { operand, .. } => visit(operand),
        Operation::ReadBytes { array, index, .. } => {
            visit(array);
            visit(index);
        }
        Operation::RegionMark { region } => visit(region),
        Operation::RegionRewind { region, mark } => {
            visit(region);
            visit(mark);
        }
        Operation::WriteBytes {
            array,
            index,
            value,
            ..
        } => {
            visit(array);
            visit(index);
            visit(value);
        }
        Operation::Select {
            condition,
            if_true,
            if_false,
        } => {
            visit(condition);
            visit(if_true);
            visit(if_false);
        }
        Operation::KeepValue { value } => visit(value),
        Operation::FunctionAddress { .. } | Operation::InterruptEntry { .. } => {}
        Operation::InterruptEntryAddress { entry } => visit(entry),
        Operation::PointerCast { pointer } => visit(pointer),
        Operation::CallIndirect { callee, arguments } => {
            visit(callee);
            arguments.iter_mut().for_each(visit);
        }
        Operation::Binary { left, right, .. } | Operation::Compare { left, right, .. } => {
            visit(left);
            visit(right);
        }
        Operation::Convert { value, .. }
        | Operation::ExtractField { value, .. }
        | Operation::VariantTag { value }
        | Operation::ExtractVariantField { value, .. } => visit(value),
        Operation::MakeStruct { fields: values, .. }
        | Operation::MakeVariant {
            payload: values, ..
        }
        | Operation::Call {
            arguments: values, ..
        }
        | Operation::Math {
            arguments: values, ..
        }
        | Operation::MakeVector { lanes: values } => values.iter_mut().for_each(visit),
        Operation::VectorLane { vector, .. } => visit(vector),
        Operation::Print { value, .. } => value.iter_mut().for_each(visit),
        Operation::Trace { label, value } => {
            visit(label);
            value.iter_mut().for_each(visit);
        }
        Operation::TextByteCount { text }
        | Operation::TextHash { text }
        | Operation::TextBytes { text }
        | Operation::TextParse { text, .. } => visit(text),
        Operation::TextFromBytes { region, bytes, .. } => {
            visit(region);
            visit(bytes);
        }
        Operation::TextPart { text, start, end } => {
            visit(text);
            visit(start);
            visit(end);
        }
        Operation::TextConcatenate {
            region,
            first,
            second,
            ..
        } => {
            visit(region);
            visit(first);
            visit(second);
        }
        Operation::TextFormat { region, values, .. } => {
            visit(region);
            values.iter_mut().for_each(visit);
        }
        Operation::TextTemporary { values, .. } => values.iter_mut().for_each(visit),
        Operation::TextTemporaryRelease { mark } => visit(mark),
        Operation::Parallel { calls } => calls
            .iter_mut()
            .flat_map(|call| call.arguments.iter_mut())
            .for_each(visit),
        Operation::DeviceRead { address, .. } => visit(address),
        Operation::DeviceWrite { address, value, .. } => {
            visit(address);
            visit(value);
        }
        Operation::ReplaceVectorLane { vector, value, .. } => {
            visit(vector);
            visit(value);
        }
        Operation::Load { pointer } | Operation::FieldAddress { pointer, .. } => visit(pointer),
        Operation::Store { pointer, value } => {
            visit(pointer);
            visit(value);
        }
        Operation::ArrayCount { array } => visit(array),
        Operation::GroupTile { .. } => {}
        Operation::GroupShare { value, .. } => visit(value),
        Operation::RegionCreate { capacity, .. } => visit(capacity),
        Operation::RegionRelease { region } => visit(region),
        Operation::DmaAllocate { byte_count, .. } => visit(byte_count),
        Operation::DmaRelease { address } => visit(address),
        Operation::PortRead { port } => visit(port),
        Operation::FileRead { region, path, .. } => {
            visit(region);
            visit(path);
        }
        Operation::FileWrite { path, data, .. } => {
            visit(path);
            visit(data);
        }
        Operation::FileExists { path, .. } => visit(path),
        Operation::FileChange { path, other, .. } => {
            visit(path);
            if let Some(other) = other {
                visit(other);
            }
        }
        Operation::ClockRead { .. } => {}
        Operation::ClockSleep { microseconds } => visit(microseconds),
        Operation::GpuHostAccess { texels, .. } => visit(texels),
        Operation::Screen { arguments, .. }
        | Operation::Audio { arguments, .. }
        | Operation::Network { arguments, .. } => {
            for value in arguments.iter_mut() {
                visit(value);
            }
        }
        Operation::GpuRun {
            counts, arguments, ..
        } => {
            for value in counts.iter_mut().chain(arguments.iter_mut()) {
                visit(value);
            }
        }
        Operation::GpuDraw { arguments, .. } => {
            for value in arguments {
                visit(value);
            }
        }
        Operation::PortWrite { port, value } => {
            visit(port);
            visit(value);
        }
        Operation::Assembly {
            inputs, outputs, ..
        } => {
            for (_, value) in inputs.iter_mut().chain(outputs.iter_mut()) {
                visit(value);
            }
        }
        Operation::RegionPartition {
            region, capacity, ..
        } => {
            visit(region);
            visit(capacity);
        }
        Operation::RegionAllocateArray {
            region,
            count,
            initial,
            ..
        } => {
            visit(region);
            visit(count);
            visit(initial);
        }
        Operation::ArrayElementAddress { array, index }
        | Operation::ArrayElementAddressInside { array, index } => {
            visit(array);
            visit(index);
        }
        Operation::ArraySlice { array, start, end } => {
            visit(array);
            visit(start);
            visit(end);
        }
        Operation::ConstantArray { elements } => elements.iter_mut().for_each(visit),
        Operation::AtomicLoad { pointer, .. } => visit(pointer),
        Operation::AtomicStore { pointer, value, .. }
        | Operation::AtomicUpdate { pointer, value, .. } => {
            visit(pointer);
            visit(value);
        }
        Operation::AtomicCompareExchange {
            pointer,
            expected,
            desired,
        } => {
            visit(pointer);
            visit(expected);
            visit(desired);
        }
        Operation::RegionCopyArray { region, array, .. } => {
            visit(region);
            visit(array);
        }
        Operation::RegionGrowArray {
            region,
            array,
            count,
            initial,
            ..
        } => {
            visit(region);
            visit(array);
            visit(count);
            visit(initial);
        }
    }
}

/// Переход в конце блока.
#[derive(Debug, Clone)]
pub enum Terminator {
    Jump {
        target: BlockId,
        arguments: Vec<ValueId>,
    },
    Branch {
        condition: ValueId,
        if_true: BlockId,
        if_false: BlockId,
    },
    Return(Option<ValueId>),
    /// Сюда выполнение не доходит (например, после полного `match`); если дошло — остановка.
    Unreachable,
    /// Остановка программы по правилу языка.
    Trap(TrapCode),
}

impl Terminator {
    /// Блоки, в которые ведёт переход.
    pub fn targets(&self) -> Vec<BlockId> {
        match self {
            Terminator::Jump { target, .. } => vec![*target],
            Terminator::Branch {
                if_true, if_false, ..
            } => vec![*if_true, *if_false],
            Terminator::Return(_) | Terminator::Unreachable | Terminator::Trap(_) => Vec::new(),
        }
    }

    pub fn targets_mut(&mut self) -> Vec<&mut BlockId> {
        match self {
            Terminator::Jump { target, .. } => vec![target],
            Terminator::Branch {
                if_true, if_false, ..
            } => vec![if_true, if_false],
            Terminator::Return(_) | Terminator::Unreachable | Terminator::Trap(_) => Vec::new(),
        }
    }

    /// Значения, которые читает переход.
    pub fn operands(&self) -> Vec<ValueId> {
        match self {
            Terminator::Jump { arguments, .. } => arguments.clone(),
            Terminator::Branch { condition, .. } => vec![*condition],
            Terminator::Return(value) => value.iter().copied().collect(),
            Terminator::Unreachable | Terminator::Trap(_) => Vec::new(),
        }
    }

    pub fn visit_operands_mut(&mut self, mut visit: impl FnMut(&mut ValueId)) {
        match self {
            Terminator::Jump { arguments, .. } => arguments.iter_mut().for_each(visit),
            Terminator::Branch { condition, .. } => visit(condition),
            Terminator::Return(Some(value)) => visit(value),
            Terminator::Return(None) | Terminator::Unreachable | Terminator::Trap(_) => {}
        }
    }
}

impl Function {
    /// Входы каждого блока: `predecessors[b]` — блоки, переходы которых ведут в `b`
    /// (блок встречается дважды, если обе ветки `branch` ведут в `b`).
    pub fn predecessors(&self) -> Vec<Vec<BlockId>> {
        let mut predecessors = vec![Vec::new(); self.blocks.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            for target in block.terminator.targets() {
                if let Some(list) = predecessors.get_mut(target.0) {
                    list.push(BlockId(index));
                }
            }
        }
        predecessors
    }

    /// Блоки в обратном порядке обхода в глубину от входа (недостижимых здесь нет).
    pub fn reverse_postorder(&self) -> Vec<BlockId> {
        let mut is_visited = vec![false; self.blocks.len()];
        let mut postorder = Vec::with_capacity(self.blocks.len());
        let mut stack = vec![(0usize, false)];
        while let Some((block, is_expanded)) = stack.pop() {
            if is_expanded {
                postorder.push(BlockId(block));
                continue;
            }
            if block >= self.blocks.len() || is_visited[block] {
                continue;
            }
            is_visited[block] = true;
            stack.push((block, true));
            for target in self.blocks[block].terminator.targets() {
                if target.0 < self.blocks.len() && !is_visited[target.0] {
                    stack.push((target.0, false));
                }
            }
        }
        postorder.reverse();
        postorder
    }

    /// Ближайший доминатор каждого блока: последний блок, через который проходит любой путь
    /// от входа к этому. У входа и недостижимых блоков его нет.
    /// Алгоритм Купера, Харви и Кеннеди (2001): простой и быстрый для графов функций.
    pub fn immediate_dominators(&self) -> Vec<Option<BlockId>> {
        let order = self.reverse_postorder();
        let mut position = vec![usize::MAX; self.blocks.len()];
        for (index, block) in order.iter().enumerate() {
            position[block.0] = index;
        }
        let predecessors = self.predecessors();
        let mut dominator: Vec<Option<usize>> = vec![None; self.blocks.len()];
        if self.blocks.is_empty() {
            return Vec::new();
        }
        dominator[0] = Some(0);
        let intersect = |dominator: &[Option<usize>], mut first: usize, mut second: usize| {
            while first != second {
                while position[first] > position[second] {
                    first = dominator[first].unwrap_or(0);
                }
                while position[second] > position[first] {
                    second = dominator[second].unwrap_or(0);
                }
            }
            first
        };
        let mut is_changed = true;
        while is_changed {
            is_changed = false;
            for block in order.iter().skip(1) {
                let mut new_dominator: Option<usize> = None;
                for predecessor in &predecessors[block.0] {
                    if dominator[predecessor.0].is_none() {
                        continue;
                    }
                    new_dominator = Some(match new_dominator {
                        None => predecessor.0,
                        Some(current) => intersect(&dominator, predecessor.0, current),
                    });
                }
                if new_dominator.is_some() && dominator[block.0] != new_dominator {
                    dominator[block.0] = new_dominator;
                    is_changed = true;
                }
            }
        }
        dominator[0] = None;
        dominator
            .into_iter()
            .map(|block| block.map(BlockId))
            .collect()
    }

    /// Добавляет новое значение типа `value_type` (ещё нигде не определённое).
    pub fn new_value(&mut self, value_type: IrType) -> ValueId {
        self.value_types.push(value_type);
        ValueId(self.value_types.len() - 1)
    }

    /// Перенумеровывает значения подряд в порядке определения (`v0`, `v1`, ...): после
    /// оптимизаций в номерах остаются дыры, а IR удобнее читать без них.
    pub fn renumber_values(&mut self) {
        let mut new_numbers: HashMap<ValueId, ValueId> = HashMap::new();
        let mut new_types = Vec::new();
        let mut assign = |value: &mut ValueId, value_types: &[IrType]| {
            let new_value = ValueId(new_types.len());
            new_types.push(value_types[value.0].clone());
            new_numbers.insert(*value, new_value);
            *value = new_value;
        };
        for block in &mut self.blocks {
            for parameter in &mut block.parameters {
                assign(parameter, &self.value_types);
            }
            for instruction in &mut block.instructions {
                assign(&mut instruction.result, &self.value_types);
            }
        }
        let rename = |value: &mut ValueId| {
            if let Some(new_value) = new_numbers.get(value) {
                *value = *new_value;
            }
        };
        for block in &mut self.blocks {
            for instruction in &mut block.instructions {
                visit_operands_mut(&mut instruction.operation, rename);
            }
            block.terminator.visit_operands_mut(rename);
        }
        self.parameters = self
            .blocks
            .first()
            .map(|entry| entry.parameters.clone())
            .unwrap_or_default();
        self.value_types = new_types;
    }

    /// Заменяет все использования значений по таблице. Замены применяются цепочкой:
    /// если `a → b` и `b → c`, то `a` станет `c`.
    pub fn replace_uses(&mut self, replacements: &HashMap<ValueId, ValueId>) {
        if replacements.is_empty() {
            return;
        }
        let resolve = |value: &mut ValueId| {
            let mut current = *value;
            // Цепочка не длиннее таблицы: так не зациклимся на ошибочной таблице.
            for _ in 0..=replacements.len() {
                match replacements.get(&current) {
                    Some(next) if *next != current => current = *next,
                    _ => break,
                }
            }
            *value = current;
        };
        for block in &mut self.blocks {
            for instruction in &mut block.instructions {
                visit_operands_mut(&mut instruction.operation, resolve);
            }
            block.terminator.visit_operands_mut(resolve);
        }
    }
}

/// Ядро видеокарты, которое делит значения с группой (`thread.ShareWithGroup`): функция
/// ядра, тип значений каждой общей памяти группы (по номеру `GroupTile`) и функции-отрезки,
/// которые ядро вызывает только у живых потоков.
#[derive(Debug, Clone)]
pub struct GroupKernel {
    pub kernel: FunctionId,
    pub tiles: Vec<IrType>,
    pub segments: Vec<FunctionId>,
}

/// Порядок памяти атомарной операции. Без особого указания — полный
/// (`SequentiallyConsistent`); остальные пишет только код с разрешением
/// `concurrency_primitives`. Генератор кода вправе дать более сильный порядок.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryOrdering {
    SequentiallyConsistent,
    Acquire,
    Release,
    Relaxed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AtomicOperation {
    /// Сложение по модулю 2ⁿ.
    WrappingAdd,
    WrappingSubtract,
    Exchange,
    /// Меньшее из прежнего и нового (знаковое или нет — по типу целого).
    Minimum,
    Maximum,
}

/// Почему программа останавливается командой `trap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrapCode {
    /// Цикл `while` прошёл больше раз, чем обещал `maximum_iterations`.
    IterationLimitExceeded,
    /// Число не помещается в битовое поле регистра устройства.
    BitFieldOverflow,
    /// Не сбылось ожидание проверки (`Test.Expect`); сообщение уже выведено.
    ExpectationFailed,
    /// Чтение или запись за пределами памяти устройства (`RegionDma`).
    DeviceAccessOutOfBounds,
    /// Точка за краем текстуры видеокарты.
    PointOutsideTexture,
    /// Внутренний регион (`region scratch capacity N in frame`) не поместился в остаток
    /// своего региона.
    RegionFull,
    /// Массивы `split` одной задачи `parallel` разной длины.
    SplitLengthsDiffer,
}
