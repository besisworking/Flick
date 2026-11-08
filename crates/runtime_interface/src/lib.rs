//! Связь машинного кода Flick со средой выполнения: имена функций среды, которые вызывает
//! код (`flick_runtime_*`), и номера остановок. Общая часть двух генераторов кода —
//! Cranelift (`machine_code`) и своего (`x86_code`), — и среды выполнения
//! (`native_execution`), которая эти функции даёт.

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
