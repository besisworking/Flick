//! Перевод IR в машинный код через Cranelift (решения 22 и 24).
//!
//! Этот модуль только *создаёт* код: он работает с любым `cranelift_module::Module` — с
//! модулем, который сразу запускает код в памяти (`native_execution`), или (позже) с
//! модулем, который пишет объектный файл для сборки программы и ядра.
//!
//! ## Как значения IR живут в машинном коде
//!
//! - **Простые значения** (числа, `boolean`, адреса) — в регистрах. `boolean` — байт 0 или 1.
//! - **Составные значения** (структуры, перечисления, ручки массивов и текста) — в памяти
//!   функции; в регистре лежит их адрес. Значение SSA не меняется, поэтому каждой команде,
//!   которая создаёт составное значение, отведено своё место. Раскладка — `DataLayout`.
//! - **Параметр блока составного типа** получает своё место; при переходе значение
//!   копируется туда (через промежуточное место, чтобы переходы вида `jump b(y, x)` не
//!   портили друг друга).
//! - **Вызовы.** Маленькая структура (до 4 полей-чисел, `register_fields`) передаётся и
//!   возвращается полями в регистрах (решение 24). Остальные составные аргументы — адресом;
//!   такой составной результат вызывающий принимает в своё место, адрес которого передаёт
//!   первым скрытым аргументом.
//! - **Текст.** Каждая текстовая константа — неизменяемые данные модуля (байты UTF-8);
//!   значение `Text` — ручка «адрес байтов + количество байтов», как у массива.
//!   Одинаковые константы хранятся один раз.
//! - **Остановки.** Переполнение, деление на ноль, выход за границы и другие остановки —
//!   вызов функции среды выполнения `flick_runtime_trap(код)`, которая не возвращается.

mod translate;

use std::collections::{HashMap, HashSet};

use cranelift_codegen::ir::{AbiParam, InstBuilder, Signature, UserFuncName, types};
use cranelift_frontend::FunctionBuilderContext;
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module as CodeModule};
use intermediate_representation::{
    Constant, DataLayout, FunctionId, IrType, Module, Operation, ValueId,
};

/// Имя функции среды выполнения, которую вызывает остановленная программа.
/// Аргумент — `RuntimeTrap as i32`. Функция не возвращается.
pub const TRAP_HANDLER_NAME: &str = "flick_runtime_trap";

/// Функции среды выполнения для остатка от деления дробных чисел (`a % b` как `fmod` в C):
/// `fn(f32, f32) -> f32` и `fn(f64, f64) -> f64`. Своя среда выполнения, а не libc: ядро
/// Clutch OS работает без libc.
pub const FLOAT32_REMAINDER_NAME: &str = "flick_runtime_float32_remainder";
pub const FLOAT64_REMAINDER_NAME: &str = "flick_runtime_float64_remainder";

/// Регионы памяти. `create(capacity: u64) -> *mut Header` берёт память у системы, заранее
/// «прогревает» её и возвращает заголовок `[адрес памяти, занято, ёмкость]` (по 8 байт);
/// при нехватке памяти у системы программа останавливается (`OutOfMemory`).
/// `release(*mut Header)` возвращает память системе.
pub const REGION_CREATE_NAME: &str = "flick_runtime_region_create";
pub const REGION_PARTITION_NAME: &str = "flick_runtime_region_partition";
pub const DMA_ALLOCATE_NAME: &str = "flick_runtime_dma_allocate";
pub const DMA_RELEASE_NAME: &str = "flick_runtime_dma_release";
/// Порты ввода-вывода: в процессе — модель (запись запоминается), в Clutch OS — команды
/// `in` и `out`.
pub const PORT_READ_NAME: &str = "flick_runtime_port_read";
pub const PORT_WRITE_NAME: &str = "flick_runtime_port_write";
pub const REGION_RELEASE_NAME: &str = "flick_runtime_region_release";
/// Файлы и время — службы системы. Состояние файловых функций: 1 — удалось, 0 — регион
/// полон, 2 — не UTF-8, 3 — файла нет, 4 — нет доступа, 5 — другая ошибка.
/// `read(заголовок, адрес пути, длина пути, текстом ли, *ручка) -> i8`,
/// `write(адрес пути, длина, адрес байтов, число байтов) -> i8`, `exists(…) -> i8`,
/// `delete(…) -> i8`, `nanoseconds() -> u64`, `sleep(микросекунды)`.
pub const FILE_READ_NAME: &str = "flick_runtime_file_read";
pub const FILE_WRITE_NAME: &str = "flick_runtime_file_write";
pub const FILE_EXISTS_NAME: &str = "flick_runtime_file_exists";
/// Изменение файлов: `(FileChange::number, путь, длина, второй путь, длина)` → состояние.
pub const FILE_CHANGE_NAME: &str = "flick_runtime_file_change";
pub const CLOCK_READ_NAME: &str = "flick_runtime_clock_read";
pub const CLOCK_SLEEP_NAME: &str = "flick_runtime_clock_sleep";

/// Экран и ввод (`Screen`). Состояние открытия и показа: 1 — удалось, 0 — показать негде,
/// 2 — уже открыт, 3 — не открыт, 4 — система отказала.
/// `open(ширина u32, высота u32, адрес заголовка, длина) -> i8`,
/// `show(адрес точек, число точек, ширина, высота, sRGB ли: i8) -> i8`,
/// `query(вопрос: 0 — открыт ли, 1 — нажата ли, 2 — нажималась ли, 3 — в фоне ли, 4 — захват
/// мыши (клавиша — 1 или 0); клавиша u32) -> i8`,
/// `mouse(вопрос: 0 — x, 1 — y, 2 — колесо, 3 — движение x, 4 — движение y) -> f32`, `close()`.
pub const SCREEN_OPEN_NAME: &str = "flick_runtime_screen_open";
pub const SCREEN_SHOW_NAME: &str = "flick_runtime_screen_show";
pub const SCREEN_QUERY_NAME: &str = "flick_runtime_screen_query";
pub const SCREEN_MOUSE_NAME: &str = "flick_runtime_screen_mouse";
pub const SCREEN_CLOSE_NAME: &str = "flick_runtime_screen_close";
/// Геймпады: `gamepad_query(вопрос: 0 — подключён ли, 1 — нажата ли, 2 — нажималась ли;
/// игрок u32; кнопка u32) -> i8`, `gamepad_axis(игрок, ось) -> f32`,
/// `gamepad_vibrate(игрок, низкий f32, высокий f32)`.
pub const GAMEPAD_QUERY_NAME: &str = "flick_runtime_gamepad_query";
pub const GAMEPAD_AXIS_NAME: &str = "flick_runtime_gamepad_axis";
pub const GAMEPAD_VIBRATE_NAME: &str = "flick_runtime_gamepad_vibrate";
/// Набранный текст: `typed_text(*ручка)` пишет адрес и длину (байты живут до следующего кадра).
pub const SCREEN_TYPED_TEXT_NAME: &str = "flick_runtime_screen_typed_text";

/// Вывод звука (`AudioOutput`). `open(частота u32) -> i8` (состояние — как у экрана: 1 —
/// удалось, 0 — выводить некуда, 2 — уже открыт, 4 — система отказала),
/// `frames_wanted() -> u64`, `write(адрес отсчётов, число отсчётов) -> u64` (моментов взято),
/// `is_open() -> i8`, `close()`.
pub const AUDIO_OPEN_NAME: &str = "flick_runtime_audio_open";
pub const AUDIO_FRAMES_WANTED_NAME: &str = "flick_runtime_audio_frames_wanted";
pub const AUDIO_WRITE_NAME: &str = "flick_runtime_audio_write";
pub const AUDIO_IS_OPEN_NAME: &str = "flick_runtime_audio_is_open";
pub const AUDIO_CLOSE_NAME: &str = "flick_runtime_audio_close";

/// Сеть (`Network`). Ответ — `i64`: не меньше 0 — успех, −1 — данных нет, −2 − n — ошибка n.
/// `udp_open(порт u32)`, `udp_port(сокет)`, `udp_send(сокет, старшая, младшая, порт, адрес
/// байтов, число)`, `udp_receive(сокет, адрес буфера, длина)`, `udp_sender(часть u32) -> u64`,
/// `udp_close(сокет)`, `resolve(адрес имени, длина)`, `resolved_address(номер u32, часть u32)
/// -> u64`.
pub const NETWORK_UDP_OPEN_NAME: &str = "flick_runtime_network_udp_open";
pub const NETWORK_UDP_PORT_NAME: &str = "flick_runtime_network_udp_port";
pub const NETWORK_UDP_SEND_NAME: &str = "flick_runtime_network_udp_send";
pub const NETWORK_UDP_RECEIVE_NAME: &str = "flick_runtime_network_udp_receive";
pub const NETWORK_UDP_SENDER_NAME: &str = "flick_runtime_network_udp_sender";
pub const NETWORK_UDP_CLOSE_NAME: &str = "flick_runtime_network_udp_close";
pub const NETWORK_RESOLVE_NAME: &str = "flick_runtime_network_resolve";
pub const NETWORK_RESOLVED_ADDRESS_NAME: &str = "flick_runtime_network_resolved_address";
/// TCP одной функцией: `(просьба: i32, сокет: i64, три числа: i64, адрес байтов, байтов: i64)`
/// → `i64` (`network::tcp_call`).
pub const NETWORK_TCP_NAME: &str = "flick_runtime_network_tcp";

/// Функции среды выполнения для `Processor`: счётчик тактов (`u64`) и пауза в цикле
/// ожидания. В ядре Clutch OS это будут команды `rdtsc` и `pause` прямо в коде.
pub const READ_TIMESTAMP_COUNTER_NAME: &str = "flick_runtime_read_timestamp_counter";
pub const PAUSE_PROCESSOR_NAME: &str = "flick_runtime_pause_processor";
/// `Gpu.Run` на видеокарте: `flick_runtime_gpu_run(ядро, x, y, z, адреса аргументов)` →
/// `i8` (1 — выполнено; 0 — видеокарты нет, ядро выполняется на процессоре). Ядро — номер
/// функции IR; адреса — по одному на аргумент ядра после `GpuThread`: где лежит значение в
/// раскладке `DataLayout` (у составных и адресов — само значение, у чисел — место в стеке).
pub const GPU_RUN_NAME: &str = "flick_runtime_gpu_run";
/// Регион `GpuArray`: `flick_runtime_gpu_region_create(ёмкость)` → заголовок, как у
/// `REGION_CREATE_NAME`, но память — общая с видеокартой, если программа к ней подключена.
pub const GPU_REGION_CREATE_NAME: &str = "flick_runtime_gpu_region_create";
/// `Gpu.Draw` на видеокарте: `flick_runtime_gpu_draw(вершинный, пиксельный, есть ли
/// глубина, адреса аргументов)` → `i8` (как `GPU_RUN_NAME`; аргументы — вершины, цель,
/// буфер глубины, значения шейдеров).
pub const GPU_DRAW_NAME: &str = "flick_runtime_gpu_draw";
/// Процессор обращается к точкам текстуры: `flick_runtime_gpu_host_access(адрес, байтов,
/// зачем)` → `i8` (`HostAccess`: 0 — чтение, 1 — запись, 2 — заливка глубины; ответ 1 —
/// заливку сделает видеокарта).
pub const GPU_HOST_ACCESS_NAME: &str = "flick_runtime_gpu_host_access";
/// `Benchmark.Keep(value)`: пустая функция, через которую значение «уходит» из кода.
pub const KEEP_VALUE_NAME: &str = "flick_runtime_keep_value";
pub const TIMESTAMP_COUNTER_FREQUENCY_NAME: &str = "flick_runtime_timestamp_counter_frequency";
/// `Processor.Features()`: биты возможностей процессора (`u64`).
pub const PROCESSOR_FEATURES_NAME: &str = "flick_runtime_processor_features";

/// Запуск задач `parallel`: `flick_runtime_run_parallel(записи, число)`. Каждая запись —
/// два слова: адрес «переходника» задачи (`extern "C" fn(*const u8)`) и адрес буфера её
/// аргументов. Функция возвращается, когда закончены все задачи.
pub const RUN_PARALLEL_NAME: &str = "flick_runtime_run_parallel";

/// Вывод (`Console.Print`): по функции среды выполнения на каждый вид значения.
/// Целое — 64 бита и признак «со знаком»; дробное — `float64` и признак «это `float32`»;
/// текст — адрес байтов и их число; вектор — число мест и четыре числа `float64`.
pub const PRINT_INTEGER_NAME: &str = "flick_runtime_print_integer";
pub const PRINT_FLOAT_NAME: &str = "flick_runtime_print_float";
pub const PRINT_BOOLEAN_NAME: &str = "flick_runtime_print_boolean";
pub const PRINT_TEXT_NAME: &str = "flick_runtime_print_text";
pub const PRINT_VECTOR_NAME: &str = "flick_runtime_print_vector";
pub const PRINT_NEWLINE_NAME: &str = "flick_runtime_print_newline";

/// Текст в регионе. Обе функции пишут ручку нового текста (адрес байтов, число байтов) по
/// адресу `out` и возвращают 1, или 0, если в регионе нет места.
/// `concatenate(регион, адрес₁, число₁, адрес₂, число₂, out)`;
/// `format(регион, вид, доп, целое, x, y, z, w, out)` — вид: 0 целое со знаком, 1 без знака,
/// 2 `float32` (в `x`), 3 `float64`, 4 `boolean` (в `целое`), 5 текст (адрес в `целое`,
/// число байтов в `доп`), 6 вектор (число мест в `доп`, числа в `x..w`).
pub const TEXT_CONCATENATE_NAME: &str = "flick_runtime_text_concatenate";
pub const TEXT_FORMAT_NAME: &str = "flick_runtime_text_format";
/// Число из текста: `parse(адрес, число байтов, вид, бит, out_целое, out_дробное)` → 1 или 0;
/// вид: 0 целое со знаком, 1 без знака, 2 `float32`, 3 `float64`.
pub const TEXT_PARSE_NAME: &str = "flick_runtime_text_parse";
/// Временная память текстов со значениями в аргументах: место и возврат к месту.
pub const TEXT_TEMPORARY_MARK_NAME: &str = "flick_runtime_text_temporary_mark";
pub const TEXT_TEMPORARY_RELEASE_NAME: &str = "flick_runtime_text_temporary_release";
/// Отпечаток текста: `hash(адрес, число байтов) → u64`.
pub const TEXT_HASH_NAME: &str = "flick_runtime_text_hash";
pub const TEXT_ORDER_NAME: &str = "flick_runtime_text_order";
pub const TEXT_FROM_BYTES_NAME: &str = "flick_runtime_text_from_bytes";

/// Причина остановки программы в машинном коде; коды совпадают с аргументом
/// `flick_runtime_trap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum RuntimeTrap {
    Overflow = 1,
    DivisionByZero = 2,
    ShiftTooLarge = 3,
    IndexOutOfBounds = 4,
    IterationLimitExceeded = 5,
    UnreachableReached = 6,
    OutOfMemory = 7,
    BitFieldOverflow = 8,
    SliceOutOfBounds = 9,
    ExpectationFailed = 10,
    TextSplitsCharacter = 11,
    DeviceAccessOutOfBounds = 12,
    PointOutsideTexture = 13,
    RegionFull = 14,
    SplitLengthsDiffer = 15,
}

impl RuntimeTrap {
    pub fn from_code(code: i32) -> Option<RuntimeTrap> {
        Some(match code {
            1 => RuntimeTrap::Overflow,
            2 => RuntimeTrap::DivisionByZero,
            3 => RuntimeTrap::ShiftTooLarge,
            4 => RuntimeTrap::IndexOutOfBounds,
            5 => RuntimeTrap::IterationLimitExceeded,
            6 => RuntimeTrap::UnreachableReached,
            7 => RuntimeTrap::OutOfMemory,
            8 => RuntimeTrap::BitFieldOverflow,
            9 => RuntimeTrap::SliceOutOfBounds,
            10 => RuntimeTrap::ExpectationFailed,
            11 => RuntimeTrap::TextSplitsCharacter,
            12 => RuntimeTrap::DeviceAccessOutOfBounds,
            13 => RuntimeTrap::PointOutsideTexture,
            14 => RuntimeTrap::RegionFull,
            15 => RuntimeTrap::SplitLengthsDiffer,
            _ => return None,
        })
    }

    pub fn message(self) -> &'static str {
        match self {
            RuntimeTrap::Overflow => "integer overflow",
            RuntimeTrap::DivisionByZero => "division by zero",
            RuntimeTrap::ShiftTooLarge => "a shift by too many bits",
            RuntimeTrap::IndexOutOfBounds => "an array index out of bounds",
            RuntimeTrap::IterationLimitExceeded => {
                "a loop ran more times than its `maximum_iterations`"
            }
            RuntimeTrap::UnreachableReached => "unreachable code was reached (a compiler bug)",
            RuntimeTrap::OutOfMemory => "the system has no memory for a new region",
            RuntimeTrap::BitFieldOverflow => {
                "a number does not fit a bit field of a device register"
            }
            RuntimeTrap::SliceOutOfBounds => "a slice outside its array",
            RuntimeTrap::ExpectationFailed => "an expectation of a test failed",
            RuntimeTrap::TextSplitsCharacter => "a text part starts or ends inside a character",
            RuntimeTrap::DeviceAccessOutOfBounds => "an access outside the device memory",
            RuntimeTrap::PointOutsideTexture => "a point outside a texture or a depth buffer",
            RuntimeTrap::SplitLengthsDiffer => {
                "the arrays split between the pieces of a `parallel` task have different lengths"
            }
            RuntimeTrap::RegionFull => {
                "an inner region does not fit into the rest of its parent region"
            }
        }
    }
}

/// Почему функцию не удалось перевести.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeGenerationError {
    pub function: String,
    pub message: String,
}

impl std::fmt::Display for CodeGenerationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "in `{}`: {}", self.function, self.message)
    }
}

/// Переведённые функции: номер в модуле Cranelift для каждой функции IR.
#[derive(Debug, Clone)]
pub struct CompiledFunctions {
    pub functions: HashMap<FunctionId, FuncId>,
    /// Переходник для каждой задачи, которую запускает `parallel`: принимает адрес буфера
    /// аргументов, достаёт их и вызывает задачу.
    pub task_thunks: HashMap<FunctionId, FuncId>,
    /// Данные модуля для каждой текстовой константы (по её содержимому).
    pub texts: HashMap<String, DataId>,
    /// Элементы каждой постоянной таблицы (`constant_array`): функция и значение.
    pub constant_arrays: HashMap<(FunctionId, ValueId), DataId>,
    /// Места остановок в тексте программы: обработчик остановки получает номер места
    /// (с единицы; 0 — место неизвестно).
    pub trap_sites: Vec<intermediate_representation::SourcePosition>,
    /// Вызовы в машинном коде каждой функции: `(начало, конец, номер места)` — смещения от
    /// начала функции; номер — в `trap_sites` (с единицы).
    pub call_sites: HashMap<FuncId, Vec<(u32, u32, u32)>>,
}

/// Функции, до которых можно дойти вызовами из `entry` (включая её саму).
pub fn reachable_functions(module: &Module, entry: FunctionId) -> Vec<FunctionId> {
    let mut seen = HashSet::from([entry]);
    let mut order = vec![entry];
    let mut index = 0;
    while index < order.len() {
        let function = &module.functions[order[index].0];
        index += 1;
        for block in &function.blocks {
            for instruction in &block.instructions {
                for callee in called_functions(&instruction.operation) {
                    if seen.insert(callee) {
                        order.push(callee);
                    }
                }
            }
        }
    }
    order
}

/// Функции, которые вызывает команда: `call` или задачи `parallel`.
pub(crate) fn called_functions(operation: &Operation) -> Vec<FunctionId> {
    match operation {
        Operation::Call { function, .. } | Operation::FunctionAddress { function } => {
            vec![*function]
        }
        Operation::Parallel { calls } => calls.iter().map(|call| call.function).collect(),
        _ => Vec::new(),
    }
}

/// Размер места одного аргумента в буфере задачи: хватает и для вектора SIMD.
pub(crate) const TASK_ARGUMENT_SLOT: u32 = 16;

/// Составной тип: в машинном коде значение лежит в памяти, в регистре — его адрес.
pub(crate) fn is_aggregate(value_type: &IrType) -> bool {
    matches!(
        value_type,
        IrType::Struct(_) | IrType::Enum(_) | IrType::Array(_) | IrType::Text
    )
}

/// Тип Cranelift для значения IR; `None` — у значения нет представления (`unit`).
pub(crate) fn machine_type(value_type: &IrType, pointer: types::Type) -> Option<types::Type> {
    Some(match value_type {
        IrType::Unit => return None,
        IrType::Boolean => types::I8,
        IrType::Integer(integer) => match integer.bits {
            8 => types::I8,
            16 => types::I16,
            32 => types::I32,
            _ => types::I64,
        },
        IrType::Float32 => types::F32,
        IrType::Float64 => types::F64,
        // Все векторы — один регистр SIMD на 4 числа (у `vector2` и `vector3` лишние места
        // не используются).
        IrType::Vector(_) => types::F32X4,
        IrType::Pointer(_)
        | IrType::Region
        | IrType::Function(_)
        | IrType::Struct(_)
        | IrType::Enum(_)
        | IrType::Array(_)
        | IrType::Text => pointer,
    })
}

/// Наибольшее число полей структуры, которая передаётся в регистрах.
const MAXIMUM_REGISTER_FIELDS: usize = 4;

/// Поля маленькой структуры, которая при вызове передаётся и возвращается в регистрах
/// процессора, а не через память: не больше `MAXIMUM_REGISTER_FIELDS` полей, каждое —
/// число, `boolean` или вектор SIMD. Возвращает `(смещение, тип)` каждого поля.
/// Так `Vector3` уходит в функцию тремя регистрами, без записи в память и чтения обратно.
pub(crate) fn register_fields(
    module: &Module,
    layout: &DataLayout,
    value_type: &IrType,
) -> Option<Vec<(u64, IrType)>> {
    let IrType::Struct(id) = value_type else {
        return None;
    };
    let fields = &module.structs[id.0].fields;
    let is_small = !fields.is_empty()
        && fields.len() <= MAXIMUM_REGISTER_FIELDS
        && fields.iter().all(|(_, field_type)| {
            matches!(
                field_type,
                IrType::Boolean
                    | IrType::Integer(_)
                    | IrType::Float32
                    | IrType::Float64
                    | IrType::Vector(_)
            )
        });
    is_small.then(|| {
        fields
            .iter()
            .zip(&layout.structs[id.0].field_offsets)
            .map(|((_, field_type), offset)| (*offset, field_type.clone()))
            .collect()
    })
}

/// Подпись функции IR в машинном коде (см. описание модуля: маленькая структура — полями
/// в регистрах; другой составной результат — через скрытый первый аргумент).
pub(crate) fn function_signature<M: CodeModule>(
    target: &M,
    module: &Module,
    layout: &DataLayout,
    function: FunctionId,
) -> Signature {
    let function = &module.functions[function.0];
    let parameter_types: Vec<IrType> = function
        .parameters
        .iter()
        .map(|parameter| function.value_type(*parameter).clone())
        .collect();
    signature_of_types(
        target.target_config(),
        module,
        layout,
        &parameter_types,
        &function.return_type,
    )
}

/// Подпись машинного кода для параметров и результата IR — одна и та же у самой функции
/// и у её вызова через значение.
pub(crate) fn signature_of_types(
    frontend: cranelift_codegen::isa::TargetFrontendConfig,
    module: &Module,
    layout: &DataLayout,
    parameter_types: &[IrType],
    return_type: &IrType,
) -> Signature {
    let pointer = frontend.pointer_type();
    let mut signature = Signature::new(frontend.default_call_conv);
    let machine = |value_type: &IrType| machine_type(value_type, pointer).expect("простой тип");
    if let Some(fields) = register_fields(module, layout, return_type) {
        for (_, field_type) in fields {
            signature.returns.push(AbiParam::new(machine(&field_type)));
        }
    } else if is_aggregate(return_type) {
        signature.params.push(AbiParam::new(pointer));
    } else if let Some(machine_return) = machine_type(return_type, pointer) {
        signature.returns.push(AbiParam::new(machine_return));
    }
    for parameter_type in parameter_types {
        if let Some(fields) = register_fields(module, layout, parameter_type) {
            for (_, field_type) in fields {
                signature.params.push(AbiParam::new(machine(&field_type)));
            }
        } else if let Some(machine_parameter) = machine_type(parameter_type, pointer) {
            signature.params.push(AbiParam::new(machine_parameter));
        }
    }
    signature
}

/// Переводит функции `functions` модуля IR в `target`. Ошибки собираются по всем функциям.
pub fn compile_functions<M: CodeModule>(
    target: &mut M,
    module: &Module,
    functions: &[FunctionId],
) -> Result<CompiledFunctions, Vec<CodeGenerationError>> {
    let layout = DataLayout::new(module);
    let module_error = |function: &str, error: cranelift_module::ModuleError| CodeGenerationError {
        function: function.to_string(),
        message: error.to_string(),
    };

    let mut trap_signature = target.make_signature();
    trap_signature.params.push(AbiParam::new(types::I32));
    trap_signature.params.push(AbiParam::new(types::I32));
    trap_signature
        .params
        .push(AbiParam::new(target.target_config().pointer_type()));
    let trap_handler = target
        .declare_function(TRAP_HANDLER_NAME, Linkage::Import, &trap_signature)
        .map_err(|error| vec![module_error(TRAP_HANDLER_NAME, error)])?;

    let mut compiled = CompiledFunctions {
        functions: HashMap::new(),
        task_thunks: HashMap::new(),
        texts: HashMap::new(),
        constant_arrays: HashMap::new(),
        trap_sites: Vec::new(),
        call_sites: HashMap::new(),
    };
    define_text_constants(target, module, functions, &mut compiled)
        .map_err(|error| vec![module_error("text constants", *error)])?;
    define_constant_arrays(target, module, &layout, functions, &mut compiled)?;
    for function in functions {
        let signature = function_signature(target, module, &layout, *function);
        // Имена IR (`engine.math.Max<float32>`) не годятся для компоновщика: функции
        // получают простые имена, а имя IR остаётся для сообщений.
        let name = format!("flick_function_{}", function.0);
        let id = target
            .declare_function(&name, Linkage::Local, &signature)
            .map_err(|error| vec![module_error(&module.functions[function.0].name, error)])?;
        compiled.functions.insert(*function, id);
    }

    let mut errors = Vec::new();
    let mut context = target.make_context();
    define_task_thunks(
        target,
        module,
        &layout,
        functions,
        &mut compiled,
        &mut context,
    )
    .map_err(|error| vec![error])?;
    for function in functions {
        let id = compiled.functions[function];
        let ir_function = &module.functions[function.0];
        context.func.signature = function_signature(target, module, &layout, *function);
        context.func.name = UserFuncName::user(0, id.as_u32());
        // Новый контекст построителя для каждой функции: после ошибки перевода старый мог
        // остаться в середине функции.
        let mut builder_context = FunctionBuilderContext::new();
        let mut trap_sites = std::mem::take(&mut compiled.trap_sites);
        let result = translate::translate_function(
            target,
            module,
            &layout,
            &compiled,
            trap_handler,
            *function,
            &mut context,
            &mut builder_context,
            &mut trap_sites,
        );
        compiled.trap_sites = trap_sites;
        match result {
            Ok(()) => {
                if let Err(error) = target.define_function(id, &mut context) {
                    errors.push(module_error(&ir_function.name, error));
                } else if let Some(code) = context.compiled_code() {
                    let calls: Vec<(u32, u32, u32)> = code
                        .buffer
                        .get_srclocs_sorted()
                        .iter()
                        .filter(|place| !place.loc.is_default())
                        .map(|place| (place.start, place.end, place.loc.bits()))
                        .collect();
                    if !calls.is_empty() {
                        compiled.call_sites.insert(id, calls);
                    }
                }
            }
            Err(message) => errors.push(CodeGenerationError {
                function: ir_function.name.clone(),
                message,
            }),
        }
        target.clear_context(&mut context);
    }
    if errors.is_empty() {
        Ok(compiled)
    } else {
        Err(errors)
    }
}

/// Переходники задач `parallel`. Буфер аргументов — места по `TASK_ARGUMENT_SLOT` байт с
/// аргументами в том виде, в каком их принимает задача (после раскладки маленьких
/// структур по полям). Переходник читает их и вызывает задачу.
fn define_task_thunks<M: CodeModule>(
    target: &mut M,
    module: &Module,
    layout: &DataLayout,
    functions: &[FunctionId],
    compiled: &mut CompiledFunctions,
    context: &mut cranelift_codegen::Context,
) -> Result<(), CodeGenerationError> {
    let mut tasks: Vec<FunctionId> = Vec::new();
    for function in functions {
        for block in &module.functions[function.0].blocks {
            for instruction in &block.instructions {
                if let Operation::Parallel { calls } = &instruction.operation {
                    for call in calls {
                        if !tasks.contains(&call.function) {
                            tasks.push(call.function);
                        }
                    }
                }
            }
        }
    }
    let pointer = target.target_config().pointer_type();
    for task in tasks {
        let name = &module.functions[task.0].name;
        let error = |message: String| CodeGenerationError {
            function: name.clone(),
            message,
        };
        let task_signature = function_signature(target, module, layout, task);
        let mut thunk_signature = target.make_signature();
        thunk_signature.params.push(AbiParam::new(pointer));
        let thunk = target
            .declare_function(
                &format!("flick_task_thunk_{}", task.0),
                Linkage::Local,
                &thunk_signature,
            )
            .map_err(|module_error| error(module_error.to_string()))?;
        let callee_id = *compiled
            .functions
            .get(&task)
            .ok_or_else(|| error("the task was not compiled".to_string()))?;
        context.func.signature = thunk_signature;
        context.func.name = UserFuncName::user(0, thunk.as_u32());
        let callee = target.declare_func_in_func(callee_id, &mut context.func);
        let frontend = target.target_config();
        let mut builder_context = FunctionBuilderContext::new();
        let mut builder =
            cranelift_frontend::FunctionBuilder::new(&mut context.func, &mut builder_context);
        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);
        let buffer = builder.block_params(entry)[0];
        let mut arguments = Vec::new();
        for (index, parameter) in task_signature.params.iter().enumerate() {
            let offset = i32::try_from(index as u32 * TASK_ARGUMENT_SLOT)
                .map_err(|_| error("too many arguments".to_string()))?;
            arguments.push(builder.ins().load(
                parameter.value_type,
                cranelift_codegen::ir::MemFlagsData::new().with_notrap(),
                buffer,
                offset,
            ));
        }
        builder.ins().call(callee, &arguments);
        builder.ins().return_(&[]);
        builder.seal_all_blocks();
        builder.finalize(frontend);
        target
            .define_function(thunk, context)
            .map_err(|module_error| error(module_error.to_string()))?;
        target.clear_context(context);
        compiled.task_thunks.insert(task, thunk);
    }
    Ok(())
}

/// Кладёт байты всех текстовых констант функций `functions` в данные модуля.
fn define_text_constants<M: CodeModule>(
    target: &mut M,
    module: &Module,
    functions: &[FunctionId],
    compiled: &mut CompiledFunctions,
) -> Result<(), Box<cranelift_module::ModuleError>> {
    for function in functions {
        for block in &module.functions[function.0].blocks {
            for instruction in &block.instructions {
                let Operation::Constant(Constant::Text(text)) = &instruction.operation else {
                    continue;
                };
                if compiled.texts.contains_key(text) {
                    continue;
                }
                let id = target
                    .declare_anonymous_data(false, false)
                    .map_err(Box::new)?;
                let mut description = DataDescription::new();
                // У пустого текста нет байтов, но у данных модуля должен быть хотя бы один.
                let bytes: Box<[u8]> = if text.is_empty() {
                    Box::new([0])
                } else {
                    text.as_bytes().into()
                };
                description.define(bytes);
                target.define_data(id, &description).map_err(Box::new)?;
                compiled.texts.insert(text.clone(), id);
            }
        }
    }
    Ok(())
}

/// Кладёт элементы каждой постоянной таблицы в данные модуля (только для чтения).
/// Элементы — значения, известные при компиляции: после оптимизаций это константы и
/// собранные из них структуры, варианты, векторы и вложенные таблицы.
fn define_constant_arrays<M: CodeModule>(
    target: &mut M,
    module: &Module,
    layout: &DataLayout,
    functions: &[FunctionId],
    compiled: &mut CompiledFunctions,
) -> Result<(), Vec<CodeGenerationError>> {
    for function_id in functions {
        let function = &module.functions[function_id.0];
        let definitions: HashMap<ValueId, &Operation> = function
            .blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .map(|instruction| (instruction.result, &instruction.operation))
            .collect();
        let mut writer = ConstantDataWriter {
            target: &mut *target,
            module,
            layout,
            function,
            definitions: &definitions,
            compiled: &mut *compiled,
            function_id: *function_id,
        };
        for block in &function.blocks {
            for instruction in &block.instructions {
                if let Operation::ConstantArray { .. } = instruction.operation {
                    writer.array_data(instruction.result).map_err(|message| {
                        vec![CodeGenerationError {
                            function: function.name.clone(),
                            message,
                        }]
                    })?;
                }
            }
        }
    }
    Ok(())
}

/// Байты одного значения и ссылки из них на другие данные модуля.
struct ConstantBytes {
    bytes: Vec<u8>,
    /// Смещение в байтах и данные, адрес которых там лежит.
    addresses: Vec<(u32, DataId)>,
}

struct ConstantDataWriter<'a, M: CodeModule> {
    target: &'a mut M,
    module: &'a Module,
    layout: &'a DataLayout,
    function: &'a intermediate_representation::Function,
    definitions: &'a HashMap<ValueId, &'a Operation>,
    compiled: &'a mut CompiledFunctions,
    function_id: FunctionId,
}

impl<M: CodeModule> ConstantDataWriter<'_, M> {
    /// Данные элементов таблицы `value` (создаются один раз).
    fn array_data(&mut self, value: ValueId) -> Result<DataId, String> {
        if let Some(id) = self
            .compiled
            .constant_arrays
            .get(&(self.function_id, value))
        {
            return Ok(*id);
        }
        let Some(Operation::ConstantArray { elements }) = self.definitions.get(&value).copied()
        else {
            return Err("a constant array element is not known at compile time".to_string());
        };
        let IrType::Array(element_type) = self.function.value_type(value).clone() else {
            return Err("a constant array that is not an array".to_string());
        };
        let element = self.layout.layout_of(&element_type);
        let mut data = ConstantBytes {
            bytes: vec![0; (element.size as usize * elements.len()).max(1)],
            addresses: Vec::new(),
        };
        for (index, element_value) in elements.iter().enumerate() {
            self.write_value(
                &mut data,
                index as u64 * element.size,
                *element_value,
                &element_type,
            )?;
        }
        let id = self
            .target
            .declare_anonymous_data(false, false)
            .map_err(|error| error.to_string())?;
        let mut description = DataDescription::new();
        description.set_align(element.alignment.max(1));
        let addresses = std::mem::take(&mut data.addresses);
        description.define(data.bytes.into_boxed_slice());
        for (offset, target_data) in addresses {
            let global = self
                .target
                .declare_data_in_data(target_data, &mut description);
            description.write_data_addr(offset, global, 0);
        }
        self.target
            .define_data(id, &description)
            .map_err(|error| error.to_string())?;
        self.compiled
            .constant_arrays
            .insert((self.function_id, value), id);
        Ok(id)
    }

    fn write_value(
        &mut self,
        data: &mut ConstantBytes,
        offset: u64,
        value: ValueId,
        value_type: &IrType,
    ) -> Result<(), String> {
        let not_known = || "a constant array element is not known at compile time".to_string();
        let operation = self
            .definitions
            .get(&value)
            .copied()
            .ok_or_else(not_known)?;
        let at = offset as usize;
        match (operation, value_type) {
            (Operation::Constant(Constant::Integer(number)), IrType::Integer(integer)) => {
                let width = (integer.bits / 8) as usize;
                data.bytes[at..at + width].copy_from_slice(&number.to_le_bytes()[..width]);
            }
            (Operation::Constant(Constant::Boolean(flag)), _) => data.bytes[at] = u8::from(*flag),
            (Operation::Constant(Constant::Float(number)), IrType::Float32) => {
                data.bytes[at..at + 4].copy_from_slice(&(*number as f32).to_le_bytes());
            }
            (Operation::Constant(Constant::Float(number)), _) => {
                data.bytes[at..at + 8].copy_from_slice(&number.to_le_bytes());
            }
            (Operation::Constant(Constant::Text(text)), _) => {
                let bytes = *self.compiled.texts.get(text).ok_or_else(not_known)?;
                data.addresses.push((offset as u32, bytes));
                data.bytes[at + 8..at + 16].copy_from_slice(&(text.len() as u64).to_le_bytes());
            }
            (Operation::ConstantArray { elements }, _) => {
                let count = elements.len() as u64;
                let nested = self.array_data(value)?;
                data.addresses.push((offset as u32, nested));
                data.bytes[at + 8..at + 16].copy_from_slice(&count.to_le_bytes());
            }
            (Operation::MakeStruct { fields, .. }, IrType::Struct(layout)) => {
                let field_types: Vec<IrType> = self.module.structs[layout.0]
                    .fields
                    .iter()
                    .map(|(_, field_type)| field_type.clone())
                    .collect();
                let offsets = self.layout.structs[layout.0].field_offsets.clone();
                for ((field, field_type), field_offset) in
                    fields.iter().zip(&field_types).zip(offsets)
                {
                    self.write_value(data, offset + field_offset, *field, field_type)?;
                }
            }
            (
                Operation::MakeVariant {
                    variant, payload, ..
                },
                IrType::Enum(layout),
            ) => {
                let placement = self.layout.enums[layout.0].clone();
                let tag_size = placement.tag_size as usize;
                data.bytes[at..at + tag_size]
                    .copy_from_slice(&(*variant as u64).to_le_bytes()[..tag_size]);
                let field_types = self.module.enums[layout.0].variants[*variant]
                    .payload
                    .clone();
                for ((field, field_type), field_offset) in payload
                    .iter()
                    .zip(&field_types)
                    .zip(&placement.variant_field_offsets[*variant])
                {
                    self.write_value(data, offset + field_offset, *field, field_type)?;
                }
            }
            (Operation::MakeVector { lanes }, IrType::Vector(_)) => {
                for (lane, lane_value) in lanes.iter().enumerate() {
                    self.write_value(
                        data,
                        offset + 4 * lane as u64,
                        *lane_value,
                        &IrType::Float32,
                    )?;
                }
            }
            _ => return Err(not_known()),
        }
        Ok(())
    }
}

/// Создаёт «переходник» для запуска функции из Rust: `extern "C" fn(аргументы: *const u64,
/// результат: *mut u64)`. Каждый аргумент — 64 бита (целые расширены, `float32` хранится
/// как `float64`), результат записывается так же. Текст занимает два слова: адрес байтов
/// и их количество. Только для функций с числами, `boolean` и текстом.
pub fn define_entry_trampoline<M: CodeModule>(
    target: &mut M,
    module: &Module,
    compiled: &CompiledFunctions,
    function: FunctionId,
) -> Result<FuncId, CodeGenerationError> {
    let ir_function = &module.functions[function.0];
    let error = |message: String| CodeGenerationError {
        function: ir_function.name.clone(),
        message,
    };
    let pointer = target.target_config().pointer_type();
    let mut signature = target.make_signature();
    signature.params.push(AbiParam::new(pointer));
    signature.params.push(AbiParam::new(pointer));
    let id = target
        .declare_function("flick_entry_trampoline", Linkage::Local, &signature)
        .map_err(|module_error| error(module_error.to_string()))?;

    let callee = compiled
        .functions
        .get(&function)
        .copied()
        .ok_or_else(|| error("the function was not compiled".to_string()))?;
    let mut context = target.make_context();
    context.func.signature = signature;
    context.func.name = UserFuncName::user(0, id.as_u32());
    let mut builder_context = FunctionBuilderContext::new();
    translate::build_trampoline(
        target,
        ir_function,
        callee,
        &mut context,
        &mut builder_context,
    )
    .map_err(error)?;
    target
        .define_function(id, &mut context)
        .map_err(|module_error| error(module_error.to_string()))?;
    Ok(id)
}
