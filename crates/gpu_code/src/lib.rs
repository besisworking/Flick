//! Свой генератор SPIR-V для видеокарты (`docs/gpu-v1.md`).
//!
//! На входе — IR программы до оптимизаций (с его структурой ветвлений,
//! `Function::constructs`) и список ядер. На выходе — модуль SPIR-V 1.3 для Vulkan: по
//! точке входа на ядро (`GLCompute`), функции, которые ядра вызывают, и описание того,
//! что ядру передаёт программа (массивы, числа).
//!
//! Как устроено:
//!
//! - **Массивы `GpuArray<T>`** — буферы хранения (`StorageBuffer`): набор 0, привязка —
//!   номер массива среди параметров ядра; `shared` помечен `NonWritable`. Раскладка
//!   элементов — та же, что на процессоре (`DataLayout`), поэтому байты передаются как есть.
//! - **Числа и структуры** — константы запуска (push constants): сначала число потоков по
//!   трём измерениям, затем значения в порядке параметров, с раскладкой процессора.
//! - **`GpuThread`** собирается в начале ядра из встроенных номеров потока; потоки за
//!   пределами сетки сразу выходят.
//! - **Ловушки** — как на процессоре: переполнение, деление на ноль, выход за границы…
//!   Поток записывает код ловушки и свой номер в буфер ловушек (набор 1, привязка 0) и
//!   выходит; после каждого вызова функции проверяется, не было ли ловушки. Программа на
//!   процессоре видит запись и останавливается с той же причиной.
//! - **Точность.** Сложение, вычитание, умножение, сравнения, преобразования — точно как
//!   на процессоре (умножение со сложением не склеиваются: `NoContraction`). Деление и
//!   корень — с точностью, которую даёт видеокарта (Vulkan допускает до 2,5 единиц
//!   последнего разряда).

mod generator;
pub mod simulator;
mod spirv;

use intermediate_representation::{FunctionId, GroupKernel, IrType, Module, ShaderStage};

/// Коды ловушек. Запись ловушки — одно число `номер потока · 16 + код` в начале буфера
/// ловушек (набор 1, привязка 0); `0xFFFFFFFF` — ловушки не было (`decode_trap`).
pub mod trap_codes {
    pub const OVERFLOW: u32 = 1;
    pub const DIVISION_BY_ZERO: u32 = 2;
    pub const SHIFT_TOO_LARGE: u32 = 3;
    pub const INDEX_OUT_OF_BOUNDS: u32 = 4;
    pub const ITERATION_LIMIT_EXCEEDED: u32 = 5;
    pub const UNREACHABLE: u32 = 6;
    pub const OTHER: u32 = 7;
    pub const POINT_OUTSIDE_TEXTURE: u32 = 8;
}

/// Ловушка из первых четырёх байтов буфера ловушек: `None`, если её не было.
pub fn decode_trap(record: [u8; 4]) -> Option<simulator::GpuTrap> {
    let key = u32::from_le_bytes(record);
    (key != u32::MAX).then_some(simulator::GpuTrap {
        code: key & 15,
        thread: key >> 4,
    })
}

/// Начальные байты буфера ловушек: «ловушки не было».
pub const NO_TRAP: [u8; 8] = [0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0];

/// Готовый модуль SPIR-V и описание его ядер.
#[derive(Debug, Clone)]
pub struct GpuProgram {
    /// Слова модуля SPIR-V (порядок байтов — как у процессора; файл `.spv` пишется так же).
    pub words: Vec<u32>,
    pub kernels: Vec<KernelInterface>,
    pub shaders: Vec<ShaderInterface>,
    /// Константы рисунка: значения вершинных шейдеров — в байтах `0..shader_push_split`,
    /// пиксельных — в `shader_push_split..shader_push_end`.
    pub shader_push_split: u32,
    pub shader_push_end: u32,
}

/// Что шейдер берёт и отдаёт.
#[derive(Debug, Clone)]
pub struct ShaderInterface {
    /// Имя точки входа — полное имя шейдера.
    pub name: String,
    pub stage: ShaderStage,
    /// Входы — поля первого параметра; выходы — поля результата (у пиксельного — цвет).
    pub inputs: Vec<ShaderSlot>,
    pub outputs: Vec<ShaderSlot>,
    /// Текстуры и массивы (набор 0) — по порядку параметров, привязки нумеруются вместе
    /// (у вершинного шейдера — с `VERTEX_TEXTURE_FIRST_BINDING`). Массивы шейдер только
    /// читает.
    pub textures: Vec<TextureBinding>,
    pub arrays: Vec<ArrayBinding>,
    /// Константы рисунка (остальные параметры): конец блока и смещения значений. Значения
    /// вершинного шейдера — с байта 0, пиксельного — с `GpuProgram::shader_push_split`.
    pub push_constant_size: u32,
    pub value_offsets: Vec<u32>,
    /// Размер структуры входа в раскладке процессора — шаг массива вершин.
    pub input_stride: u32,
    /// Данные копии (`vertex(instance: …)`, `Gpu.DrawInstances`): поля второго параметра —
    /// входы со своими местами после входов вершины, смещения — в элементе массива копий;
    /// шаг массива копий. Пусто и 0 — шейдер без копий.
    pub instance_inputs: Vec<ShaderSlot>,
    pub instance_stride: u32,
}

/// Больше байтов констант рисунка (вершинный и пиксельный вместе) не бывает ни у одной
/// видеокарты ПК; у конкретной — `maxPushConstantsSize` (не меньше 128).
pub const SHADER_PUSH_LIMIT: u64 = 256;

/// Текстуры и массивы шейдеров в одном наборе 0 конвейера: пиксельного — привязки 0…15,
/// вершинного — 16…31, чтобы они не делили привязки.
pub const VERTEX_TEXTURE_FIRST_BINDING: u32 = 16;
pub const SHADER_RESOURCE_LIMIT: usize = 16;

/// Вход или выход шейдера: место (`None` — встроенное положение на экране: `Position` у
/// вершинного, `FragCoord` у пиксельного), поле и тип.
#[derive(Debug, Clone)]
pub struct ShaderSlot {
    pub location: Option<u32>,
    pub field: String,
    pub value_type: IrType,
    /// Смещение поля во входе (раскладка процессора: так лежат элементы массива вершин).
    pub offset: u32,
}

/// Что программа передаёт ядру при запуске.
#[derive(Debug, Clone)]
pub struct KernelInterface {
    /// Имя точки входа — полное имя ядра (`game.Scale`).
    pub name: String,
    pub group_size: [u32; 3],
    /// Массивы (набор 0): привязка, тип элемента и пишет ли в него ядро.
    pub arrays: Vec<ArrayBinding>,
    /// Текстуры (набор 0, те же номера привязок по порядку параметров).
    pub textures: Vec<TextureBinding>,
    /// Константы запуска: размер блока и смещения значений (после трёх чисел потоков).
    pub push_constant_size: u32,
    pub value_offsets: Vec<u32>,
    /// Общая память группы (байты) — у ядра, которое делит значения с группой.
    pub group_memory: u32,
    /// Смещение слова «какие записываемые текстуры — sRGB» в константах запуска: бит `n` —
    /// `n`-я по порядку `exclusive`-текстура `GpuTexture`. Картинка хранения sRGB у
    /// видеокарт не бывает, поэтому ядро само кодирует и раскодирует такие точки. `None` —
    /// у ядра нет записываемых текстур.
    pub srgb_mask_offset: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct ArrayBinding {
    /// Привязка в наборе 0 (массивы и текстуры нумеруются вместе, по порядку параметров).
    pub binding: u32,
    pub element: IrType,
    /// Размер элемента в байтах (шаг массива).
    pub stride: u32,
    pub is_written: bool,
    /// `GpuArrayAtomic`: потоки меняют элементы неделимыми операциями.
    pub is_atomic: bool,
}

/// Текстура `GpuTexture` в привязке набора 0: `shared` — картинка со сэмплером
/// (`COMBINED_IMAGE_SAMPLER`: билинейный, `repeat`), `exclusive` — картинка хранения
/// (`STORAGE_IMAGE`). Формат — `R8G8B8A8_UNORM` или, у `GpuTextureFloat` (`is_float`),
/// `R32G32B32A32_SFLOAT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureBinding {
    pub binding: u32,
    pub is_written: bool,
    pub is_float: bool,
    /// Сэмплер привязки: как ядро или шейдер читает её по координатам (`Sample…`).
    pub sampling: Sampling,
}

/// Сэмплер текстуры: билинейный или ближайшая точка, за краем — повтор или крайняя точка.
/// Один на текстуру в ядре или шейдере (`Sample`, `SampleNearest`, `SampleClamped`,
/// `SampleNearestClamped`), без уровней детализации.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Sampling {
    pub nearest: bool,
    pub clamped: bool,
}

impl Sampling {
    /// Имя метода Flick, который читает так.
    pub fn method(self) -> &'static str {
        match (self.nearest, self.clamped) {
            (false, false) => "Sample",
            (true, false) => "SampleNearest",
            (false, true) => "SampleClamped",
            (true, true) => "SampleNearestClamped",
        }
    }
}

/// Переводит ядра (функция и размер группы) и шейдеры в модуль SPIR-V. Ошибка — словами:
/// что в коде видеокарта пока не умеет.
pub fn generate(
    module: &Module,
    kernels: &[(FunctionId, [u32; 3])],
    shaders: &[(FunctionId, ShaderStage, bool)],
    groups: &[GroupKernel],
) -> Result<GpuProgram, String> {
    generator::Generator::new(module).generate(kernels, shaders, groups)
}
