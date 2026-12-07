//! Запуск программы Flick машинным кодом прямо в памяти (JIT).
//!
//! Функция и всё, что она вызывает, переводятся в машинный код (`machine_code`), код
//! размещается в памяти и вызывается через «переходник» с одним простым видом:
//! `extern "C" fn(аргументы: *const u64, результат: *mut u64)`.
//!
//! **Небезопасный код** (решение 23) — только в этом крейте и только в маленьких функциях
//! с объяснением `SAFETY`: вызов функции по адресу, который компилятор Rust проверить не
//! может, и чтение или запись памяти, адрес которой дала программа (текст, регионы, задачи
//! `parallel`). Всё остальное — обычный безопасный Rust.
//!
//! **Остановка программы** (переполнение, выход за границы...) вызывает
//! `flick_runtime_trap`: она печатает причину и завершает процесс с кодом 101. Вернуться в
//! Rust через кадры машинного кода нельзя, поэтому остановка проверяется тестами в
//! отдельном процессе (`flick run --native`).

#[cfg(feature = "compiler")]
use cranelift_codegen::settings::{self, Configurable};
#[cfg(feature = "compiler")]
use cranelift_jit::{JITBuilder, JITModule};
#[cfg(feature = "compiler")]
use cranelift_module::default_libcall_names;
#[cfg(feature = "compiler")]
use intermediate_representation::{FunctionId, Module};
use intermediate_representation::{IrType, text_format};
#[cfg(feature = "compiler")]
use machine_code::{
    CodeGenerationError, compile_functions, define_entry_trampoline, reachable_functions,
};
use runtime_interface::{
    AUDIO_CLOSE_NAME, AUDIO_FRAMES_WANTED_NAME, AUDIO_IS_OPEN_NAME, AUDIO_OPEN_NAME,
    AUDIO_WRITE_NAME, CLOCK_READ_NAME, CLOCK_SLEEP_NAME, DMA_ALLOCATE_NAME, DMA_RELEASE_NAME,
    FILE_CHANGE_NAME, FILE_EXISTS_NAME, FILE_READ_NAME, FILE_WRITE_NAME, FLOAT32_REMAINDER_NAME,
    FLOAT64_REMAINDER_NAME, GAMEPAD_AXIS_NAME, GAMEPAD_QUERY_NAME, GAMEPAD_VIBRATE_NAME,
    KEEP_VALUE_NAME, NETWORK_RESOLVE_NAME, NETWORK_RESOLVED_ADDRESS_NAME, NETWORK_UDP_CLOSE_NAME,
    NETWORK_UDP_OPEN_NAME, NETWORK_UDP_PORT_NAME, NETWORK_UDP_RECEIVE_NAME, NETWORK_UDP_SEND_NAME,
    NETWORK_UDP_SENDER_NAME, PAUSE_PROCESSOR_NAME, PORT_READ_NAME, PORT_WRITE_NAME,
    PRINT_BOOLEAN_NAME, PRINT_FLOAT_NAME, PRINT_INTEGER_NAME, PRINT_NEWLINE_NAME, PRINT_TEXT_NAME,
    PRINT_VECTOR_NAME, PROCESSOR_FEATURES_NAME, READ_TIMESTAMP_COUNTER_NAME, REGION_CREATE_NAME,
    REGION_PARTITION_NAME, REGION_RELEASE_NAME, RUN_PARALLEL_NAME, RuntimeTrap, SCREEN_CLOSE_NAME,
    SCREEN_MOUSE_NAME, SCREEN_OPEN_NAME, SCREEN_QUERY_NAME, SCREEN_SHOW_NAME,
    SCREEN_TYPED_TEXT_NAME, TEXT_CONCATENATE_NAME, TEXT_FORMAT_NAME, TEXT_FROM_BYTES_NAME,
    TEXT_HASH_NAME, TEXT_ORDER_NAME, TEXT_PARSE_NAME, TEXT_TEMPORARY_MARK_NAME,
    TEXT_TEMPORARY_RELEASE_NAME, TIMESTAMP_COUNTER_FREQUENCY_NAME, TRAP_HANDLER_NAME,
};

mod code_memory;
mod gpu_runtime;
mod image_bytes;
mod program_image;

pub use gpu_runtime::{GpuRunner, GpuSetup, attach_gpu, detach_gpu};

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};

/// Код завершения процесса при остановке программы Flick.
pub const TRAP_EXIT_CODE: i32 = 101;

/// Значение, которое передаётся в функцию или возвращается из неё.
#[derive(Debug, Clone, PartialEq)]
pub enum NativeValue {
    Unit,
    Boolean(bool),
    Integer(i128),
    Float(f64),
    Text(String),
    /// `Array<Text>` — аргументы командной строки для `Main`.
    Texts(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionError {
    /// Какие-то функции пока нельзя перевести в машинный код.
    #[cfg(feature = "compiler")]
    Compilation(Vec<CodeGenerationError>),
    /// Процессор не поддерживается или аргументы не подходят.
    Setup(String),
    /// Свой генератор кода (`x86_code`) пока не умеет перевести программу.
    #[cfg(feature = "compiler")]
    OwnGeneration(x86_code::GenerationError),
}

/// Чем переводить IR в машинный код.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeGenerator {
    /// Cranelift (`machine_code`): для сравнения и там, где своего генератора нет.
    Cranelift,
    /// Свой генератор x86-64 (`x86_code`) — основной.
    Own,
}

impl CodeGenerator {
    /// Основной генератор для этой машины: свой — на x86-64 (Linux, Windows) с процессором
    /// не старше x86-64-v3 (AVX2, FMA, BMI1, LZCNT, POPCNT), иначе Cranelift.
    pub fn default_for_this_machine() -> CodeGenerator {
        if own_code_runs_here() {
            CodeGenerator::Own
        } else {
            CodeGenerator::Cranelift
        }
    }
}

/// Может ли здесь работать код своего генератора.
pub fn own_code_runs_here() -> bool {
    #[cfg(all(
        target_arch = "x86_64",
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
            && std::arch::is_x86_feature_detected!("bmi1")
            && std::arch::is_x86_feature_detected!("lzcnt")
            && std::arch::is_x86_feature_detected!("popcnt")
    }
    #[cfg(not(all(
        target_arch = "x86_64",
        any(target_os = "linux", target_os = "windows")
    )))]
    {
        false
    }
}

impl std::fmt::Display for ExecutionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(feature = "compiler")]
            ExecutionError::Compilation(errors) => {
                let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
                write!(
                    formatter,
                    "cannot compile to machine code:\n  {}",
                    lines.join("\n  ")
                )
            }
            ExecutionError::Setup(message) => write!(formatter, "{message}"),
            #[cfg(feature = "compiler")]
            ExecutionError::OwnGeneration(error) => {
                write!(formatter, "the own code generator cannot compile {error}")
            }
        }
    }
}

/// Обработчик остановки для машинного кода. Не возвращается: возврат в код, который
/// нарушил правило языка, невозможен.
extern "C" fn flick_runtime_trap(code: i32, site: i32, frame: *const u64) -> ! {
    let reason = RuntimeTrap::from_code(code).map_or("an unknown reason", RuntimeTrap::message);
    let place = usize::try_from(site)
        .ok()
        .and_then(|site| site.checked_sub(1))
        .and_then(|site| {
            TRAP_SITES
                .lock()
                .ok()
                .and_then(|sites| sites.get(site).cloned())
        })
        .map(|place| format!(" at {place}"))
        .unwrap_or_default();
    eprintln!("the program stopped: {reason}{place}");
    for line in calls_from(frame) {
        eprintln!("    called from {line}");
    }
    std::process::exit(TRAP_EXIT_CODE)
}

/// Места вызовов по цепочке кадров машинного кода, начиная с кадра `frame`: в кадре по
/// указателю — указатель кадра вызывающего, за ним — адрес возврата. Идти дальше можно,
/// только пока адрес возврата — внутри нашего кода (там кадры точно с указателями);
/// одинаковые подряд (рекурсия) — одной строкой с числом.
#[allow(unsafe_code)]
fn calls_from(frame: *const u64) -> Vec<String> {
    let Ok(calls) = CALL_SITES.lock() else {
        return Vec::new();
    };
    let Ok(sites) = TRAP_SITES.lock() else {
        return Vec::new();
    };
    let mut places: Vec<String> = Vec::new();
    let mut current = frame;
    for _ in 0..10_000 {
        if current.is_null() || !(current as usize).is_multiple_of(8) {
            break;
        }
        // SAFETY: `current` — указатель кадра функции нашего машинного кода (первый — от
        // самой остановки, следующие — только после проверки, что адрес возврата ведёт в
        // наш код): по нему лежат два слова — прежний указатель кадра и адрес возврата.
        let (previous, return_address) = unsafe { (*current, *current.add(1)) };
        let at = return_address.wrapping_sub(1) as usize;
        let place = calls
            .partition_point(|(start, _, _)| *start <= at)
            .checked_sub(1)
            .map(|index| calls[index])
            .filter(|(_, end, _)| at < *end);
        let Some((_, _, site)) = place else {
            break;
        };
        if let Some(text) = (site as usize)
            .checked_sub(1)
            .and_then(|index| sites.get(index))
        {
            places.push(text.clone());
        }
        current = previous as *const u64;
    }
    let mut lines = Vec::new();
    let mut index = 0;
    while index < places.len() {
        let repeats = places[index..]
            .iter()
            .take_while(|place| **place == places[index])
            .count();
        if repeats > 1 {
            lines.push(format!("{} ({repeats} times)", places[index]));
        } else {
            lines.push(places[index].clone());
        }
        index += repeats;
    }
    lines
}

/// Вызовы в машинном коде выполняемой программы: `(начало, конец, номер места)` —
/// адреса, по возрастанию.
static CALL_SITES: std::sync::Mutex<Vec<(usize, usize, u32)>> = std::sync::Mutex::new(Vec::new());

/// Места остановок выполняемой программы (`файл:строка:столбец`) — их ставит `run` перед
/// вызовом: обработчик остановки — функция без контекста.
static TRAP_SITES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

// ----- Регионы -----

/// Регион среды выполнения: память и заголовок, который читает и пишет машинный код.
struct RuntimeRegion {
    /// `[адрес памяти, занято, ёмкость]` — раскладка, которую ожидает `machine_code`.
    header: Box<[u64; 3]>,
    /// Память региона. Её адрес хранится в заголовке; сама память живёт здесь.
    memory: RegionMemory,
}

/// Блок памяти региона: выровнен по 64 байтам, а большой (от 2 МБ) — по 2 МБ, чтобы
/// система могла отдать его большими страницами (правило B): меньше промахов TLB.
struct RegionMemory {
    start: *mut u8,
    layout: std::alloc::Layout,
}

impl RegionMemory {
    fn len(&self) -> usize {
        self.layout.size()
    }
}

impl Drop for RegionMemory {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `start` выделен `std::alloc::alloc` с этой же раскладкой и освобождается
        // ровно один раз — здесь.
        unsafe { std::alloc::dealloc(self.start, self.layout) };
    }
}

/// Размер большой страницы x86-64.
const LARGE_PAGE_SIZE: usize = 2 * 1024 * 1024;

/// Просит Linux отдать память большими страницами (`madvise(MADV_HUGEPAGE)`). Если
/// система не может — память остаётся обычной, это не ошибка.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn advise_large_pages(start: *mut u8, size: usize) {
    unsafe extern "C" {
        fn madvise(address: *mut std::ffi::c_void, length: usize, advice: i32) -> i32;
    }
    const MADV_HUGEPAGE: i32 = 14;
    // SAFETY: `[start, start + size)` — наша выделенная память, выровненная по странице;
    // совет не меняет её содержимое и не освобождает её.
    unsafe {
        madvise(start.cast(), size, MADV_HUGEPAGE);
    }
}

#[cfg(not(target_os = "linux"))]
fn advise_large_pages(_start: *mut u8, _size: usize) {}

thread_local! {
    /// Живые регионы по адресу их заголовка. Освобождение удаляет запись.
    static REGIONS: std::cell::RefCell<std::collections::HashMap<usize, RuntimeRegion>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// Память освобождённых регионов, готовая к повторному использованию. Регион кадра,
    /// создаваемый каждый кадр, берёт уже «прогретую» память отсюда: создание становится
    /// почти бесплатным, а система не тратит время на выдачу и возврат страниц.
    static FREE_MEMORY: std::cell::RefCell<Vec<RegionMemory>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Начало данных региона выровнено по строке кэша процессора: выравнивание внутри региона
/// (до 16 байт у векторов SIMD) считается от начала, поэтому оно становится настоящим.
const REGION_ALIGNMENT: usize = 64;
/// Сколько освобождённых блоков памяти держать про запас.
const FREE_MEMORY_LIMIT: usize = 16;
/// Блок запаса не больше этого отдаётся и маленькому региону: касаться его заново дёшево.
const SMALL_BLOCK: usize = 64 * 1024;

/// Память для региона: из запаса, если там есть подходящий блок, иначе новая.
#[allow(unsafe_code)]
fn region_memory(capacity: usize) -> RegionMemory {
    let size = capacity.max(1);
    // Из запаса — наименьший подходящий блок, и не больше чем вчетверо: иначе маленький
    // регион забирал бы большой блок, и следующий большой регион брал бы память у системы
    // заново (и заново её касался).
    let reused = FREE_MEMORY.with(|free| {
        let mut free = free.borrow_mut();
        let position = free
            .iter()
            .enumerate()
            .filter(|(_, memory)| {
                memory.len() >= size && (memory.len() / 4 <= size || memory.len() <= SMALL_BLOCK)
            })
            .min_by_key(|(_, memory)| memory.len())
            .map(|(position, _)| position)?;
        Some(free.swap_remove(position))
    });
    if let Some(memory) = reused {
        return memory;
    }
    let is_large = size >= LARGE_PAGE_SIZE;
    let (size, alignment) = if is_large {
        // Ёмкость больше адресного пространства — нехватка памяти, а не переполнение.
        let Some(size) = size.checked_next_multiple_of(LARGE_PAGE_SIZE) else {
            flick_runtime_trap(RuntimeTrap::OutOfMemory as i32, 0, std::ptr::null());
        };
        (size, LARGE_PAGE_SIZE)
    } else {
        (size, REGION_ALIGNMENT)
    };
    let Ok(layout) = std::alloc::Layout::from_size_align(size, alignment) else {
        flick_runtime_trap(RuntimeTrap::OutOfMemory as i32, 0, std::ptr::null());
    };
    // SAFETY: размер не нулевой; память освобождает `RegionMemory::drop` с этой раскладкой.
    let start = unsafe { std::alloc::alloc(layout) };
    if start.is_null() {
        flick_runtime_trap(RuntimeTrap::OutOfMemory as i32, 0, std::ptr::null());
    }
    if is_large {
        advise_large_pages(start, size);
    }
    // Правило B: память отображается заранее — первое касание каждой страницы происходит
    // здесь, а не посреди кадра. (Память из запаса не обнуляется: язык не даёт прочитать
    // байты региона, которые программа не записала.)
    // SAFETY: `[start, start + size)` выделен выше и принадлежит только этому блоку.
    unsafe {
        std::ptr::write_bytes(start, 0, size);
    }
    RegionMemory { start, layout }
}

extern "C" fn flick_runtime_region_create(capacity: u64) -> *mut u64 {
    let capacity = usize::try_from(capacity).unwrap_or(usize::MAX);
    let memory = region_memory(capacity);
    let start = memory.start;
    let mut header = Box::new([start as u64, 0, capacity as u64]);
    let address = header.as_mut_ptr();
    REGIONS.with(|regions| {
        regions
            .borrow_mut()
            .insert(address as usize, RuntimeRegion { header, memory });
    });
    address
}

/// Раздел региона: заголовок `[начало, занято, ёмкость]` (выравнивание 8) и память
/// (выравнивание 64) — в самом регионе. 1 и адрес заголовка в `out`, или 0, если места нет.
#[allow(unsafe_code)]
extern "C" fn flick_runtime_region_partition(header: *mut u64, capacity: u64, out: *mut u64) -> i8 {
    // SAFETY: `header` — заголовок живого региона (как в `place_text_in_region`); регион
    // принадлежит одной задаче, поэтому одновременной записи нет.
    let parent = unsafe { &mut *header.cast::<[u64; 3]>() };
    let [start, used, parent_capacity] = *parent;
    let header_offset = used.div_ceil(8) * 8;
    let memory_offset = (header_offset + 24).div_ceil(64) * 64;
    let Some(end) = memory_offset
        .checked_add(capacity)
        .filter(|end| *end <= parent_capacity)
    else {
        return 0;
    };
    parent[1] = end;
    let partition = (start + header_offset) as *mut u64;
    // SAFETY: `[start + header_offset, start + end)` лежит внутри памяти региона и только
    // что выделен: никто другой на него не указывает. Заголовок выровнен по 8.
    unsafe {
        partition.write(start + memory_offset);
        partition.add(1).write(0);
        partition.add(2).write(capacity);
        out.write(partition as u64);
    }
    1
}

/// Выданная память устройств: адрес → размер (для возврата). Общая для всех потоков:
/// память могут вернуть в другой задаче.
fn device_memory() -> &'static Mutex<std::collections::HashMap<u64, usize>> {
    static DEVICE_MEMORY: OnceLock<Mutex<std::collections::HashMap<u64, usize>>> = OnceLock::new();
    DEVICE_MEMORY.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Память устройства: страницы, заполненные нулями, выровненные по 4096. В Clutch OS её
/// выдаст ядро (с адресом для устройства через IOMMU); здесь адрес для устройства совпадает
/// с обычным. 0 — памяти нет.
#[allow(unsafe_code)]
extern "C" fn flick_runtime_dma_allocate(byte_count: u64) -> u64 {
    let size = usize::try_from(byte_count).unwrap_or(usize::MAX).max(1);
    let Ok(layout) = std::alloc::Layout::from_size_align(size, 4096) else {
        return 0;
    };
    // SAFETY: размер не нулевой; память возвращается `flick_runtime_dma_release` с той же
    // раскладкой.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return 0;
    }
    device_memory()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(memory as u64, size);
    memory as u64
}

/// Модель портов ввода-вывода в процессе: запись запоминается, чтение отдаёт последнее
/// записанное. В Clutch OS вместо этих функций — команды `in` и `out`.
fn ports() -> &'static Mutex<std::collections::HashMap<u16, u64>> {
    static PORTS: OnceLock<Mutex<std::collections::HashMap<u16, u64>>> = OnceLock::new();
    PORTS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

extern "C" fn flick_runtime_port_read(port: u16) -> u64 {
    ports()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&port)
        .copied()
        .unwrap_or(0)
}

extern "C" fn flick_runtime_port_write(port: u16, value: u64) {
    ports()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(port, value);
}

#[allow(unsafe_code)]
extern "C" fn flick_runtime_dma_release(address: u64) {
    let size = device_memory()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&address);
    if let Some(size) = size
        && let Ok(layout) = std::alloc::Layout::from_size_align(size, 4096)
    {
        // SAFETY: память выдана `flick_runtime_dma_allocate` с этой раскладкой и ещё не
        // возвращена (запись удалена из таблицы только сейчас).
        unsafe { std::alloc::dealloc(address as *mut u8, layout) };
    }
}

extern "C" fn flick_runtime_region_release(header: *mut u64) {
    if gpu_runtime::release_shared_region(header) {
        return;
    }
    let released = REGIONS.with(|regions| regions.borrow_mut().remove(&(header as usize)));
    if let Some(region) = released {
        drop(region.header);
        FREE_MEMORY.with(|free| {
            let mut free = free.borrow_mut();
            if free.len() < FREE_MEMORY_LIMIT {
                free.push(region.memory);
                return;
            }
            // Запас полон: большой блок дороже взять у системы заново (его надо коснуться
            // целиком), поэтому он вытесняет самый маленький.
            let smallest = free
                .iter()
                .enumerate()
                .min_by_key(|(_, memory)| memory.len())
                .map(|(position, memory)| (position, memory.len()));
            if let Some((position, length)) = smallest
                && length < region.memory.len()
            {
                free[position] = region.memory;
            }
        });
    }
}

// ----- Вывод -----

thread_local! {
    /// Если задано — вывод программы собирается сюда, а не на экран (для тестов сверки).
    static CAPTURED_OUTPUT: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

fn write_output(text: &str) {
    let captured = CAPTURED_OUTPUT.with(|captured| {
        if let Some(buffer) = captured.borrow_mut().as_mut() {
            buffer.push_str(text);
            true
        } else {
            false
        }
    });
    if !captured {
        use std::io::Write;
        // Ошибку вывода (закрытый канал) программе не сообщить; продолжаем.
        let _ = std::io::stdout().lock().write_all(text.as_bytes());
    }
}

extern "C" fn flick_runtime_print_integer(value: i64, is_signed: i8) {
    let number = if is_signed != 0 {
        i128::from(value)
    } else {
        i128::from(value as u64)
    };
    write_output(&text_format::format_integer(number));
}

/// `flags`: младший бит — `float32`, выше — цифры после точки + 1 (0 — самый короткий вид).
extern "C" fn flick_runtime_print_float(value: f64, flags: i8) {
    let flags = flags as u8;
    write_output(&text_format::format_float_digits(
        value,
        flags & 1 != 0,
        fraction_digits_of(u64::from(flags >> 1)),
    ));
}

/// Цифры после точки из кода «цифры + 1» (0 — не заданы).
fn fraction_digits_of(code: u64) -> Option<u8> {
    code.checked_sub(1)
        .and_then(|digits| u8::try_from(digits).ok())
}

extern "C" fn flick_runtime_print_boolean(value: i8) {
    write_output(&text_format::format_boolean(value != 0));
}

extern "C" fn flick_runtime_print_text(address: *const u8, count: u64) {
    write_output(&read_returned_text(address as u64, count));
}

/// `lanes`: число мест, с восьмого бита — цифры после точки + 1.
extern "C" fn flick_runtime_print_vector(lanes: u64, x: f64, y: f64, z: f64, w: f64) {
    let all = [x, y, z, w];
    let count = usize::try_from(lanes & 0xFF).unwrap_or(4).min(4);
    write_output(&text_format::format_vector_digits(
        &all[..count],
        fraction_digits_of(lanes >> 8),
    ));
}

extern "C" fn flick_runtime_print_newline() {
    write_output("\n");
}

// ----- Текст в регионе -----

/// Кладёт байты в регион (выравнивание 1) и пишет ручку текста `[адрес, число байтов]` по
/// адресу `out`. Возвращает 1, или 0, если места нет — тогда регион не меняется.
#[allow(unsafe_code)]
fn place_text_in_region(header: *mut u64, bytes: &[u8], out: *mut u64) -> i8 {
    // SAFETY: `header` — заголовок `[начало, занято, ёмкость]` живого региона: машинный код
    // получает его только от `flick_runtime_region_create`, а проверка памяти не даёт
    // использовать регион после освобождения. Регион принадлежит одному потоку (правило C
    // для `parallel`), поэтому одновременной записи в заголовок нет.
    let header = unsafe { &mut *header.cast::<[u64; 3]>() };
    let [start, used, capacity] = *header;
    let count = bytes.len() as u64;
    let Some(end) = used.checked_add(count).filter(|end| *end <= capacity) else {
        return 0;
    };
    let address = start + used;
    if count != 0 {
        // SAFETY: `[address, address + count)` лежит внутри памяти региона (`end <= capacity`,
        // память выделена на `capacity` байтов от `start`) и ещё никем не занята.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), address as *mut u8, bytes.len());
        }
    }
    header[1] = end;
    // SAFETY: `out` — место в памяти вызывающей функции под ручку текста (16 байтов,
    // выравнивание 8), созданное перед вызовом.
    unsafe {
        out.write(address);
        out.add(1).write(count);
    }
    1
}

/// Байты текста по ручке. Текст живёт в данных модуля, в регионе или в аргументах.
#[allow(unsafe_code)]
fn text_bytes<'a>(address: u64, count: u64) -> &'a [u8] {
    if count == 0 {
        return &[];
    }
    // SAFETY: как в `read_returned_text`: ручка текста всегда указывает на `count` живых
    // байтов; проверка памяти не даёт тексту пережить свой регион. Срез используется только
    // во время вызова функции среды выполнения.
    unsafe { std::slice::from_raw_parts(address as *const u8, count as usize) }
}

extern "C" fn flick_runtime_text_hash(address: u64, count: u64) -> u64 {
    text_format::text_hash(text_bytes(address, count))
}

/// Порядок двух текстов по байтам: −1, 0 или 1.
extern "C" fn flick_runtime_text_order(
    first_address: u64,
    first_count: u64,
    second_address: u64,
    second_count: u64,
) -> i64 {
    let first = text_bytes(first_address, first_count);
    let second = text_bytes(second_address, second_count);
    match first.cmp(second) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// Состояние функции файлов для ошибки системы (см. `machine_code::FILE_READ_NAME`).
fn file_error_status(error: &std::io::Error) -> i8 {
    match error.kind() {
        std::io::ErrorKind::NotFound => 3,
        std::io::ErrorKind::PermissionDenied => 4,
        _ => 5,
    }
}

/// Путь файла: байты текста — UTF-8 (так их проверил язык).
fn file_path(address: u64, count: u64) -> &'static str {
    std::str::from_utf8(text_bytes(address, count)).unwrap_or("")
}

/// `frame.ReadFile(path)` / `frame.ReadFileText(path)`: байты файла в регион. Массив
/// байтов и текст устроены одинаково (`[адрес, число]`, выравнивание 1).
extern "C" fn flick_runtime_file_read(
    header: *mut u64,
    path_address: u64,
    path_count: u64,
    contents: i8,
    out: *mut u64,
) -> i8 {
    let path = file_path(path_address, path_count);
    // 0 — байты, 1 — текст, 2 — имена в папке (`FileContents::number`).
    let read = if contents == 2 {
        intermediate_representation::folder_listing(path).map(String::into_bytes)
    } else {
        std::fs::read(path)
    };
    let bytes = match read {
        Ok(bytes) => bytes,
        Err(error) => return file_error_status(&error),
    };
    if contents == 1 && std::str::from_utf8(&bytes).is_err() {
        return 2;
    }
    place_text_in_region(header, &bytes, out)
}

extern "C" fn flick_runtime_file_write(
    path_address: u64,
    path_count: u64,
    data_address: u64,
    data_count: u64,
) -> i8 {
    let data = text_bytes(data_address, data_count);
    match std::fs::write(file_path(path_address, path_count), data) {
        Ok(()) => 1,
        Err(error) => file_error_status(&error),
    }
}

extern "C" fn flick_runtime_file_exists(path_address: u64, path_count: u64, folder: i8) -> i8 {
    let path = std::path::Path::new(file_path(path_address, path_count));
    i8::from(if folder != 0 {
        path.is_dir()
    } else {
        path.is_file()
    })
}

extern "C" fn flick_runtime_file_change(
    change: i8,
    path_address: u64,
    path_count: u64,
    other_address: u64,
    other_count: u64,
) -> i8 {
    let Some(change) = intermediate_representation::FileChange::of_number(change) else {
        return 5;
    };
    let path = file_path(path_address, path_count);
    match change.apply(path, file_path(other_address, other_count)) {
        Ok(()) => 1,
        Err(error) => file_error_status(&error),
    }
}

/// Показание часов по номеру `ClockReading` (у монотонных — биты `uint64`).
extern "C" fn flick_runtime_clock_read(reading: u8) -> i64 {
    system_clock::ClockReading::of_number(reading).map_or(0, system_clock::ClockReading::read)
}

extern "C" fn flick_runtime_clock_sleep(microseconds: u64) {
    std::thread::sleep(std::time::Duration::from_micros(microseconds));
}

/// Ошибка сети как ответ: −2 − номер варианта `NetworkError`.
fn network_failure(error: network::NetworkError) -> i64 {
    -2 - error.number()
}

/// Сеть для машинного кода (`NETWORK_UDP_OPEN_NAME`…): ответы — как у `NetworkRequest`.
extern "C" fn flick_runtime_network_udp_open(port: u32) -> i64 {
    match network::udp_open(u16::try_from(port).unwrap_or(u16::MAX)) {
        Ok(socket) => socket as i64,
        Err(error) => network_failure(error),
    }
}

extern "C" fn flick_runtime_network_udp_port(socket: u64) -> i64 {
    match network::udp_port(socket) {
        Ok(port) => i64::from(port),
        Err(error) => network_failure(error),
    }
}

#[allow(unsafe_code)]
extern "C" fn flick_runtime_network_udp_send(
    socket: u64,
    high: u64,
    low: u64,
    port: u32,
    address: u64,
    count: u64,
) -> i64 {
    let bytes: &[u8] = if count == 0 {
        &[]
    } else {
        // SAFETY: ручка массива `uint8` указывает на `count` живых байтов; срез живёт только
        // во время вызова.
        unsafe { std::slice::from_raw_parts(address as *const u8, count as usize) }
    };
    let to = network::Address::from_halves(high, low, port as u16);
    match network::udp_send(socket, to, bytes) {
        Ok(sent) => sent as i64,
        Err(error) => network_failure(error),
    }
}

#[allow(unsafe_code)]
extern "C" fn flick_runtime_network_udp_receive(
    socket: u64,
    buffer: u64,
    buffer_count: u64,
) -> i64 {
    let bytes: &mut [u8] = if buffer_count == 0 {
        &mut []
    } else {
        // SAFETY: буфер — массив `uint8` на `buffer_count` байтов, отданный `exclusive`:
        // других ссылок на него во время вызова нет.
        unsafe { std::slice::from_raw_parts_mut(buffer as *mut u8, buffer_count as usize) }
    };
    match network::udp_receive(socket, bytes) {
        Ok(Some((count, _))) => count.min(buffer_count as usize) as i64,
        Ok(None) => -1,
        Err(error) => network_failure(error),
    }
}

extern "C" fn flick_runtime_network_udp_sender(part: u32) -> u64 {
    network::last_sender().part(u64::from(part))
}

extern "C" fn flick_runtime_network_udp_close(socket: u64) {
    network::udp_close(socket);
}

#[allow(unsafe_code)]
extern "C" fn flick_runtime_network_resolve(name: u64, name_count: u64) -> i64 {
    let name: &[u8] = if name_count == 0 {
        &[]
    } else {
        // SAFETY: текст — `name_count` живых байтов UTF-8.
        unsafe { std::slice::from_raw_parts(name as *const u8, name_count as usize) }
    };
    let Ok(name) = std::str::from_utf8(name) else {
        return network_failure(network::NetworkError::NotFound);
    };
    match network::resolve_and_keep(name) {
        Ok(count) => count as i64,
        Err(error) => network_failure(error),
    }
}

extern "C" fn flick_runtime_network_resolved_address(number: u32, part: u32) -> u64 {
    network::resolved(number as usize).map_or(0, |address| address.part(u64::from(part)))
}

/// TCP для машинного кода (`NETWORK_TCP_NAME`): `network::tcp_call`.
#[allow(unsafe_code)]
extern "C" fn flick_runtime_network_tcp(
    request: u32,
    handle: u64,
    first: u64,
    second: u64,
    third: u64,
    bytes: u64,
    count: u64,
) -> i64 {
    let bytes: &mut [u8] = if count == 0 || bytes == 0 {
        &mut []
    } else {
        // SAFETY: массив `uint8` на `count` живых байтов: для приёма он отдан `exclusive`
        // (других ссылок нет), для отправки только читается; срез живёт во время вызова.
        unsafe { std::slice::from_raw_parts_mut(bytes as *mut u8, count as usize) }
    };
    network::tcp_call(request, handle, [first, second, third], bytes)
}

/// Вывод звука для машинного кода (`AUDIO_OPEN_NAME`): состояние — как у экрана.
extern "C" fn flick_runtime_audio_open(sample_rate: u32) -> i8 {
    match audio_output::open(sample_rate) {
        Ok(()) => 1,
        Err(audio_output::AudioError::Unavailable) => 0,
        Err(audio_output::AudioError::AlreadyOpen) => 2,
        Err(audio_output::AudioError::NotOpen) => 3,
        Err(audio_output::AudioError::Failed) => 4,
    }
}

extern "C" fn flick_runtime_audio_frames_wanted() -> u64 {
    audio_output::frames_wanted() as u64
}

#[allow(unsafe_code)]
extern "C" fn flick_runtime_audio_write(address: u64, count: u64) -> u64 {
    let samples: &[f32] = if count == 0 {
        &[]
    } else {
        // SAFETY: ручка массива `float32` указывает на `count` живых чисел; срез живёт
        // только во время вызова.
        unsafe { std::slice::from_raw_parts(address as *const f32, count as usize) }
    };
    audio_output::write(samples) as u64
}

extern "C" fn flick_runtime_audio_is_open() -> i8 {
    i8::from(audio_output::is_open())
}

extern "C" fn flick_runtime_audio_close() {
    audio_output::close();
}

/// Состояние экрана для машинного кода (`SCREEN_OPEN_NAME`): 1 — удалось, иначе — ошибка.
fn screen_status(outcome: Result<(), screen::ScreenError>) -> i8 {
    match outcome {
        Ok(()) => 1,
        Err(screen::ScreenError::Unavailable) => 0,
        Err(screen::ScreenError::AlreadyOpen) => 2,
        Err(screen::ScreenError::NotOpen) => 3,
        Err(screen::ScreenError::Failed) => 4,
    }
}

extern "C" fn flick_runtime_screen_open(
    width: u32,
    height: u32,
    title_address: u64,
    title_count: u64,
) -> i8 {
    let title = std::str::from_utf8(text_bytes(title_address, title_count)).unwrap_or("Flick");
    screen_status(screen::open(width, height, title))
}

#[allow(unsafe_code)]
extern "C" fn flick_runtime_screen_show(
    address: u64,
    count: u64,
    width: u32,
    height: u32,
    srgb: i8,
) -> i8 {
    if let Some(shown) = gpu_runtime::present_frame(address, width, height, srgb != 0) {
        return screen_status(shown);
    }
    // Кадр, нарисованный видеокартой, — сначала в память программы.
    gpu_runtime::read_points(address as *const u8, count * 4);
    let texels: &[u32] = if count == 0 {
        &[]
    } else {
        // SAFETY: ручка массива точек текстуры указывает на `count` живых чисел `u32`
        // (регион выравнивает элементы); срез живёт только во время вызова.
        unsafe { std::slice::from_raw_parts(address as *const u32, count as usize) }
    };
    screen_status(screen::show(texels, width, height, srgb != 0))
}

extern "C" fn flick_runtime_screen_query(question: u32, key: u32) -> i8 {
    i8::from(match question {
        0 => screen::is_open(),
        1 => screen::is_key_down(key),
        2 => screen::was_key_pressed(key),
        3 => screen::is_in_background(),
        _ => {
            screen::capture_mouse(key != 0);
            false
        }
    })
}

extern "C" fn flick_runtime_screen_mouse(question: i8) -> f32 {
    match question {
        0 => screen::mouse(false),
        1 => screen::mouse(true),
        2 => screen::mouse_wheel(),
        3 => screen::mouse_movement(false),
        _ => screen::mouse_movement(true),
    }
}

extern "C" fn flick_runtime_gamepad_query(question: u32, player: u32, button: u32) -> i8 {
    i8::from(match question {
        0 => screen::gamepad_connected(player),
        1 => screen::gamepad_button_down(player, button),
        _ => screen::gamepad_button_pressed(player, button),
    })
}

extern "C" fn flick_runtime_gamepad_axis(player: u32, axis: u32) -> f32 {
    screen::gamepad_axis(player, axis)
}

extern "C" fn flick_runtime_gamepad_vibrate(player: u32, low: f32, high: f32) {
    screen::gamepad_vibrate(player, low, high);
}

/// Набранный текст: адрес и длина байтов UTF-8 в ручку `out`. Байты лежат в запасе потока
/// до следующего вызова — машинный код сразу копирует их в регион.
#[allow(unsafe_code)]
extern "C" fn flick_runtime_screen_typed_text(out: *mut u64) {
    thread_local! {
        static TYPED: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    }
    TYPED.with(|typed| {
        let mut typed = typed.borrow_mut();
        *typed = screen::typed_text();
        // SAFETY: `out` — ручка текста (два слова) в кадре вызывающего.
        unsafe {
            out.write(typed.as_ptr() as u64);
            out.add(1).write(typed.len() as u64);
        }
    });
}

extern "C" fn flick_runtime_screen_close() {
    gpu_runtime::forget_presenter();
    screen::close();
}

/// `frame.TextFromBytes(bytes)`: 1 — текст в регионе, 0 — места нет, 2 — байты не UTF-8.
extern "C" fn flick_runtime_text_from_bytes(
    header: *mut u64,
    address: u64,
    count: u64,
    out: *mut u64,
) -> i8 {
    let bytes = text_bytes(address, count);
    if std::str::from_utf8(bytes).is_err() {
        return 2;
    }
    place_text_in_region(header, bytes, out)
}

extern "C" fn flick_runtime_text_concatenate(
    header: *mut u64,
    first_address: u64,
    first_count: u64,
    second_address: u64,
    second_count: u64,
    out: *mut u64,
) -> i8 {
    let first = text_bytes(first_address, first_count);
    let second = text_bytes(second_address, second_count);
    let mut joined = Vec::with_capacity(first.len() + second.len());
    joined.extend_from_slice(first);
    joined.extend_from_slice(second);
    place_text_in_region(header, &joined, out)
}

thread_local! {
    /// Части текста `frame.TextOf($"…{value}…")`, показанные до последней: текст ложится в
    /// регион один раз, целиком.
    static PENDING_TEXT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Одно значение текстом (`kind`: 0 — целое со знаком, 1 — без знака, 2 — `float32`,
/// 3 — `float64`, 4 — `boolean`, 5 — текст по адресу `integer` длины `extra`, 6 — вектор из
/// `extra` чисел). Части копятся; у последней (`is_last`) весь текст кладётся в регион.
#[allow(clippy::too_many_arguments)]
extern "C" fn flick_runtime_text_format(
    header: *mut u64,
    kind: u64,
    extra: u64,
    integer: i64,
    x: f64,
    y: f64,
    z: f64,
    w: f64,
    out: *mut u64,
    is_last: i8,
) -> i8 {
    PENDING_TEXT.with_borrow_mut(|pending| {
        match kind {
            0 => pending
                .extend_from_slice(text_format::format_integer(i128::from(integer)).as_bytes()),
            1 => pending.extend_from_slice(
                text_format::format_integer(i128::from(integer as u64)).as_bytes(),
            ),
            2 | 3 => pending.extend_from_slice(
                text_format::format_float_digits(x, kind == 2, fraction_digits_of(extra))
                    .as_bytes(),
            ),
            4 => pending.extend_from_slice(text_format::format_boolean(integer != 0).as_bytes()),
            5 => pending.extend_from_slice(text_bytes(integer as u64, extra)),
            _ => {
                let count = usize::try_from(extra & 0xFF).unwrap_or(4).min(4);
                let digits = fraction_digits_of(extra >> 8);
                pending.extend_from_slice(
                    text_format::format_vector_digits(&[x, y, z, w][..count], digits).as_bytes(),
                );
            }
        }
        if is_last == 0 {
            return 1;
        }
        let status = if header.is_null() {
            place_temporary_text(pending, out);
            1
        } else {
            place_text_in_region(header, pending, out)
        };
        pending.clear();
        status
    })
}

/// Временная память текстов со значениями, переданных в параметр `Text`: куски по 64 КиБ,
/// которые не двигаются (ручки прежних текстов остаются верными). Возврат к месту ничего не
/// освобождает у системы, поэтому повторные вызовы памяти не берут.
#[derive(Default)]
struct TemporaryTexts {
    chunks: Vec<Box<[u8]>>,
    /// Кусок, в который сейчас пишется, и сколько в нём занято.
    current: usize,
    used: usize,
}

const TEMPORARY_CHUNK_SIZE: usize = 64 * 1024;

thread_local! {
    static TEMPORARY_TEXTS: std::cell::RefCell<TemporaryTexts> =
        std::cell::RefCell::new(TemporaryTexts::default());
}

/// Кладёт байты во временную память и пишет ручку `[адрес, число байтов]` по адресу `out`.
#[allow(unsafe_code)]
fn place_temporary_text(bytes: &[u8], out: *mut u64) {
    let address = TEMPORARY_TEXTS.with_borrow_mut(|texts| {
        let fits = |texts: &TemporaryTexts| {
            texts
                .chunks
                .get(texts.current)
                .is_some_and(|chunk| chunk.len() - texts.used >= bytes.len())
        };
        if !fits(texts) {
            // Следующий кусок (свободный — всё, что после текущего места).
            if !texts.chunks.is_empty() {
                texts.current += 1;
            }
            texts.used = 0;
            let size = bytes.len().max(TEMPORARY_CHUNK_SIZE);
            if texts
                .chunks
                .get(texts.current)
                .is_none_or(|chunk| chunk.len() < size)
            {
                let chunk = vec![0u8; size].into_boxed_slice();
                if texts.current < texts.chunks.len() {
                    texts.chunks[texts.current] = chunk;
                } else {
                    texts.chunks.push(chunk);
                }
            }
        }
        let start = texts.used;
        let chunk = &mut texts.chunks[texts.current];
        chunk[start..start + bytes.len()].copy_from_slice(bytes);
        texts.used = start + bytes.len();
        chunk[start..].as_ptr() as u64
    });
    // SAFETY: `out` — место для ручки текста (16 байтов, выравнивание 8) в памяти
    // вызывающей функции, созданное перед вызовом.
    unsafe {
        out.write(address);
        out.add(1).write(bytes.len() as u64);
    }
}

/// Место во временной памяти текстов: номер куска в старших 32 битах, занятое — в младших.
extern "C" fn flick_runtime_text_temporary_mark() -> u64 {
    TEMPORARY_TEXTS.with_borrow(|texts| ((texts.current as u64) << 32) | texts.used as u64)
}

/// Возвращает временную память текстов к месту `mark`: тексты после него больше не нужны.
extern "C" fn flick_runtime_text_temporary_release(mark: u64) {
    TEMPORARY_TEXTS.with_borrow_mut(|texts| {
        let current = (mark >> 32) as usize;
        let used = (mark & 0xFFFF_FFFF) as usize;
        if current < texts.current || (current == texts.current && used < texts.used) {
            texts.current = current;
            texts.used = used;
        }
    });
}

#[allow(unsafe_code)]
extern "C" fn flick_runtime_text_parse(
    address: u64,
    count: u64,
    kind: u64,
    bits: u64,
    out_integer: *mut i64,
    out_float: *mut f64,
) -> i8 {
    use intermediate_representation::{IntegerType, arithmetic::Number};
    let text = String::from_utf8_lossy(text_bytes(address, count));
    let target = match kind {
        0 | 1 => IrType::Integer(IntegerType {
            bits: u32::try_from(bits).unwrap_or(64),
            is_signed: kind == 0,
        }),
        2 => IrType::Float32,
        _ => IrType::Float64,
    };
    let Some(number) = text_format::parse_number(&text, &target) else {
        return 0;
    };
    // SAFETY: `out_integer` и `out_float` — места в памяти вызывающей функции по 8 байтов
    // с выравниванием 8, созданные перед вызовом.
    unsafe {
        match number {
            Number::Integer(value) => out_integer.write(value as i64),
            Number::Float(value) => out_float.write(value),
        }
    }
    1
}

// ----- Задачи `parallel` -----

/// Задача в очереди: адрес переходника, адрес буфера аргументов (числами — так их можно
/// отдать другому потоку) и счётчик незаконченных задач её блока `parallel`.
struct QueuedTask {
    thunk: usize,
    arguments: usize,
    remaining: Arc<AtomicUsize>,
}

/// Потоки-исполнители: по одному на каждое ядро, кроме текущего. В Clutch OS это будут
/// ядра аренды игры, без переключений и без вызовов системы.
struct TaskPool {
    queue: Mutex<VecDeque<QueuedTask>>,
    available: Condvar,
}

static TASK_POOL: OnceLock<Arc<TaskPool>> = OnceLock::new();

fn task_pool() -> &'static Arc<TaskPool> {
    TASK_POOL.get_or_init(|| {
        let pool = Arc::new(TaskPool {
            queue: Mutex::new(VecDeque::new()),
            available: Condvar::new(),
        });
        let workers = std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .saturating_sub(1)
            .max(1);
        for index in 0..workers {
            let pool = Arc::clone(&pool);
            // Если поток не создался, его задачи выполнит ожидающий поток (см. ниже).
            let _ = std::thread::Builder::new()
                .name(format!("flick-task-{index}"))
                .spawn(move || run_worker(&pool));
        }
        pool
    })
}

fn run_worker(pool: &TaskPool) {
    loop {
        let task = {
            let mut queue = pool.queue.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(task) = queue.pop_front() {
                    break task;
                }
                queue = pool
                    .available
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        run_queued_task(task);
    }
}

fn run_queued_task(task: QueuedTask) {
    call_task_thunk(task.thunk, task.arguments);
    task.remaining.fetch_sub(1, Ordering::Release);
}

/// `parallel`: первая задача — на текущем потоке, остальные — исполнителям. Пока задачи
/// идут, текущий поток сам берёт задачи из очереди: так вложенные `parallel` не ждут
/// друг друга вечно, а при нехватке потоков работа всё равно делается.
extern "C" fn flick_runtime_run_parallel(entries: *const u64, count: u64) {
    let entries = read_task_entries(entries, usize::try_from(count).unwrap_or(0));
    let Some((&(first_thunk, first_arguments), rest)) = entries.split_first() else {
        return;
    };
    if rest.is_empty() {
        call_task_thunk(first_thunk, first_arguments);
        return;
    }
    let remaining = Arc::new(AtomicUsize::new(rest.len()));
    let pool = task_pool();
    {
        let mut queue = pool.queue.lock().unwrap_or_else(PoisonError::into_inner);
        for &(thunk, arguments) in rest {
            queue.push_back(QueuedTask {
                thunk,
                arguments,
                remaining: Arc::clone(&remaining),
            });
        }
    }
    pool.available.notify_all();
    call_task_thunk(first_thunk, first_arguments);
    while remaining.load(Ordering::Acquire) != 0 {
        let next = pool
            .queue
            .try_lock()
            .ok()
            .and_then(|mut queue| queue.pop_front());
        match next {
            Some(task) => run_queued_task(task),
            None => std::hint::spin_loop(),
        }
    }
}

/// Записи `parallel`: пары «адрес переходника, адрес буфера».
#[allow(unsafe_code)]
fn read_task_entries(entries: *const u64, count: usize) -> Vec<(usize, usize)> {
    if count == 0 || entries.is_null() {
        return Vec::new();
    }
    // SAFETY: машинный код (`translate_parallel`) передаёт адрес места в своей памяти, где
    // подряд лежат `count` записей по два слова; место живо, пока идёт этот вызов.
    let words = unsafe { std::slice::from_raw_parts(entries, count * 2) };
    words
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| (pair[0] as usize, pair[1] as usize))
        .collect()
}

/// Вызов переходника задачи.
#[allow(unsafe_code)]
fn call_task_thunk(thunk: usize, arguments: usize) {
    type TaskThunk = extern "C" fn(*const u8);
    // SAFETY: `thunk` — адрес переходника, созданного `define_task_thunks` с подписью «один
    // адрес, без результата», то есть ровно `extern "C" fn(*const u8)`; код принадлежит
    // модулю JIT, живому всё время выполнения программы. `arguments` — буфер, который
    // заполнил вызывающий и который жив до конца его `parallel` (он ждёт все задачи).
    // Задачи одного блока не трогают данные друг друга — это проверено при компиляции.
    let thunk: TaskThunk = unsafe { std::mem::transmute::<usize, TaskThunk>(thunk) };
    thunk(arguments as *const u8);
}

// ----- Процессор -----

/// Счётчик тактов процессора. На x86-64 — команда `rdtsc`; на других процессорах —
/// наносекунды с первого обращения (тоже только растут).
#[cfg(target_arch = "x86_64")]
#[allow(unsafe_code)]
extern "C" fn flick_runtime_read_timestamp_counter() -> u64 {
    // SAFETY: `rdtsc` есть у каждого процессора x86-64 и ничего не меняет: она только
    // читает счётчик. Функция `unsafe` лишь потому, что так объявлены все команды
    // `core::arch`.
    unsafe { core::arch::x86_64::_rdtsc() }
}

#[cfg(not(target_arch = "x86_64"))]
extern "C" fn flick_runtime_read_timestamp_counter() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let start = START.get_or_init(std::time::Instant::now);
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Возможности процессора (`Processor.Features()`): узнаются один раз.
extern "C" fn flick_runtime_processor_features() -> u64 {
    static FEATURES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *FEATURES.get_or_init(intermediate_representation::processor_features::of_this_processor)
}

/// Тактов счётчика в секунду. Измеряется один раз: 5 мс по часам системы. В Clutch OS
/// частоту измерит ядро при загрузке.
extern "C" fn flick_runtime_timestamp_counter_frequency() -> u64 {
    static FREQUENCY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *FREQUENCY.get_or_init(|| {
        let started = std::time::Instant::now();
        let first = flick_runtime_read_timestamp_counter();
        while started.elapsed() < std::time::Duration::from_millis(5) {
            std::hint::spin_loop();
        }
        let ticks = flick_runtime_read_timestamp_counter().saturating_sub(first);
        let nanoseconds = started.elapsed().as_nanos().max(1);
        u64::try_from(u128::from(ticks) * 1_000_000_000 / nanoseconds)
            .unwrap_or(u64::MAX)
            .max(1)
    })
}

extern "C" fn flick_runtime_keep_value(value: u64) {
    std::hint::black_box(value);
}

extern "C" fn flick_runtime_pause_processor() {
    std::hint::spin_loop();
}

extern "C" fn flick_runtime_float32_remainder(left: f32, right: f32) -> f32 {
    left % right
}

extern "C" fn flick_runtime_float64_remainder(left: f64, right: f64) -> f64 {
    left % right
}

/// Кто владеет памятью с кодом (значение только держит её, пока жива программа).
#[allow(dead_code)]
enum CodeOwner {
    #[cfg(feature = "compiler")]
    Cranelift(Box<JITModule>),
    Own(code_memory::ExecutableMemory),
}

/// Функция, переведённая в машинный код и готовая к запуску.
pub struct CompiledProgram {
    /// Владелец памяти с кодом: пока он жив, адрес переходника действителен.
    _code: CodeOwner,
    trampoline: *const u8,
    parameter_types: Vec<IrType>,
    return_type: IrType,
    name: String,
    /// Места остановок (по номеру из машинного кода).
    trap_sites: Vec<String>,
    /// Вызовы машинного кода: адреса и номер места.
    call_sites: Vec<(usize, usize, u32)>,
}

impl CompiledProgram {
    #[cfg(feature = "compiler")]
    /// Переводит функцию и всё, что она вызывает, в машинный код.
    pub fn compile(
        module: &Module,
        function: FunctionId,
    ) -> Result<CompiledProgram, ExecutionError> {
        let ir_function = &module.functions[function.0];
        let mut jit = create_jit_module()?;
        let functions = reachable_functions(module, function);
        let compiled =
            compile_functions(&mut jit, module, &functions).map_err(ExecutionError::Compilation)?;
        let trampoline = define_entry_trampoline(&mut jit, module, &compiled, function)
            .map_err(|error| ExecutionError::Compilation(vec![error]))?;
        jit.finalize_definitions()
            .map_err(|error| ExecutionError::Setup(error.to_string()))?;
        let address = jit.get_finalized_function(trampoline);
        // Адреса вызовов: начало функции в памяти плюс смещения из перевода.
        let mut call_sites: Vec<(usize, usize, u32)> = compiled
            .call_sites
            .iter()
            .flat_map(|(id, calls)| {
                let start = jit.get_finalized_function(*id) as usize;
                calls.iter().map(move |(from, to, site)| {
                    (start + *from as usize, start + *to as usize, *site)
                })
            })
            .collect();
        call_sites.sort_unstable();
        Ok(CompiledProgram {
            _code: CodeOwner::Cranelift(Box::new(jit)),
            trampoline: address,
            parameter_types: ir_function
                .parameters
                .iter()
                .map(|parameter| ir_function.value_type(*parameter).clone())
                .collect(),
            return_type: ir_function.return_type.clone(),
            name: ir_function.name.clone(),
            call_sites,
            trap_sites: compiled
                .trap_sites
                .iter()
                .map(|position| module.describe_position(*position).unwrap_or_default())
                .collect(),
        })
    }

    #[cfg(feature = "compiler")]
    /// Переводит функцию выбранным генератором кода.
    pub fn compile_with(
        module: &Module,
        function: FunctionId,
        generator: CodeGenerator,
    ) -> Result<CompiledProgram, ExecutionError> {
        match generator {
            CodeGenerator::Cranelift => CompiledProgram::compile(module, function),
            CodeGenerator::Own => CompiledProgram::compile_own(module, function),
        }
    }

    #[cfg(feature = "compiler")]
    /// Переводит функцию своим генератором (`x86_code`).
    fn compile_own(
        module: &Module,
        function: FunctionId,
    ) -> Result<CompiledProgram, ExecutionError> {
        CompiledProgram::load(own_parts(module, function)?)
    }

    #[cfg(feature = "compiler")]
    /// Программа своего генератора байтами — для готового исполняемого файла
    /// (`flick build`); обратно — `from_image`.
    /// `gpu` — план видеокарты, если у программы есть ядра или шейдеры.
    pub fn image(
        module: &Module,
        function: FunctionId,
        gpu: Option<&GpuSetup>,
    ) -> Result<Vec<u8>, ExecutionError> {
        let mut parts = own_parts(module, function)?;
        parts.gpu = gpu
            .map(GpuSetup::encode)
            .transpose()
            .map_err(ExecutionError::Setup)?;
        program_image::encode(&parts)
    }

    /// Программа из байтов `image` (из исполняемого файла), готовая к запуску, и план
    /// видеокарты, если он там есть.
    pub fn from_image(image: &[u8]) -> Result<(CompiledProgram, Option<GpuSetup>), ExecutionError> {
        let mut parts = program_image::decode(image).map_err(ExecutionError::Setup)?;
        let gpu = match parts.gpu.take() {
            Some(bytes) => Some(GpuSetup::decode(&bytes).map_err(ExecutionError::Setup)?),
            None => None,
        };
        Ok((CompiledProgram::load(parts)?, gpu))
    }

    /// Код в исполняемую память, адреса функций среды — в таблицу.
    fn load(parts: OwnProgram) -> Result<CompiledProgram, ExecutionError> {
        let functions = runtime_functions();
        let slots = parts
            .external_slots
            .iter()
            .map(|(offset, name)| {
                functions
                    .iter()
                    .find(|(known, _)| known == name)
                    .map(|(_, address)| (*offset as usize, *address as u64))
                    .ok_or_else(|| ExecutionError::Setup(format!("no runtime function `{name}`")))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let absolute: Vec<usize> = parts
            .absolute_addresses
            .iter()
            .map(|offset| *offset as usize)
            .collect();
        let memory = code_memory::ExecutableMemory::new(&parts.bytes, &slots, &absolute)
            .map_err(ExecutionError::Setup)?;
        let start = memory.address(0) as usize;
        Ok(CompiledProgram {
            trampoline: memory.address(parts.entry as usize),
            _code: CodeOwner::Own(memory),
            parameter_types: parts.parameter_types,
            return_type: parts.return_type,
            name: parts.name,
            call_sites: parts
                .call_sites
                .iter()
                .map(|(from, to, site)| (start + *from as usize, start + *to as usize, *site))
                .collect(),
            trap_sites: parts.trap_sites,
        })
    }

    /// Принимает ли программа слова командной строки (`Main(Array<Text> arguments)`).
    pub fn takes_texts(&self) -> bool {
        matches!(self.parameter_types.as_slice(), [IrType::Array(element)] if **element == IrType::Text)
    }

    /// Выполняет функцию и возвращает её результат вместе со всем, что она вывела
    /// (`Console.Print`), вместо вывода на экран.
    pub fn run_capturing_output(
        &self,
        arguments: &[NativeValue],
    ) -> Result<(NativeValue, String), ExecutionError> {
        CAPTURED_OUTPUT.with(|captured| *captured.borrow_mut() = Some(String::new()));
        let result = self.run(arguments);
        let output = CAPTURED_OUTPUT
            .with(|captured| captured.borrow_mut().take())
            .unwrap_or_default();
        result.map(|value| (value, output))
    }

    /// Выполняет функцию. Остановка программы завершает процесс (см. описание модуля).
    pub fn run(&self, arguments: &[NativeValue]) -> Result<NativeValue, ExecutionError> {
        if arguments.len() != self.parameter_types.len() {
            return Err(ExecutionError::Setup(format!(
                "`{}` takes {} argument(s), got {}",
                self.name,
                self.parameter_types.len(),
                arguments.len()
            )));
        }
        let mut encoded: Vec<u64> = Vec::new();
        // Ручки текстов массива-аргумента: живут, пока идёт вызов.
        let mut kept: Vec<Vec<u64>> = Vec::new();
        for (argument, parameter_type) in arguments.iter().zip(&self.parameter_types) {
            encode_argument(argument, parameter_type, &mut encoded, &mut kept)?;
        }
        if let Ok(mut sites) = TRAP_SITES.lock() {
            sites.clone_from(&self.trap_sites);
        }
        if let Ok(mut calls) = CALL_SITES.lock() {
            calls.clone_from(&self.call_sites);
        }
        let mut result = [0u64; 2];
        call_trampoline(self.trampoline, &encoded, &mut result);
        Ok(decode_result(result, &self.return_type))
    }
}

/// Программа своего генератора до загрузки в память: всё, что нужно, чтобы её запустить,
/// без IR (так её можно сохранить в исполняемый файл).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct OwnProgram {
    pub(crate) bytes: Vec<u8>,
    pub(crate) entry: u32,
    pub(crate) external_slots: Vec<(u32, String)>,
    pub(crate) absolute_addresses: Vec<u32>,
    pub(crate) call_sites: Vec<(u32, u32, u32)>,
    pub(crate) trap_sites: Vec<String>,
    pub(crate) parameter_types: Vec<IrType>,
    pub(crate) return_type: IrType,
    pub(crate) name: String,
    /// План видеокарты (`GpuSetup::encode`) — у готовой программы с ядрами или шейдерами.
    pub(crate) gpu: Option<Vec<u8>>,
}

#[cfg(feature = "compiler")]
/// Переводит функцию и всё, что она вызывает, своим генератором.
fn own_parts(module: &Module, function: FunctionId) -> Result<OwnProgram, ExecutionError> {
    let generated = x86_code::generate_program(
        module,
        function,
        x86_code::SystemConvention::of_this_system(),
    )
    .map_err(ExecutionError::OwnGeneration)?;
    // Для разработки генератора: байты программы в файл (смотреть `objdump -D -b binary
    // -m i386:x86-64`).
    if let Some(path) = std::env::var_os("FLICK_OWN_CODE_DUMP") {
        let _ = std::fs::write(path, &generated.bytes);
    }
    let ir_function = &module.functions[function.0];
    Ok(OwnProgram {
        entry: generated.entry,
        external_slots: generated
            .external_slots
            .iter()
            .map(|(offset, name)| (*offset, (*name).to_string()))
            .collect(),
        absolute_addresses: generated.absolute_addresses.clone(),
        call_sites: generated.call_sites.clone(),
        trap_sites: generated
            .trap_sites
            .iter()
            .map(|position| module.describe_position(*position).unwrap_or_default())
            .collect(),
        parameter_types: ir_function
            .parameters
            .iter()
            .map(|parameter| ir_function.value_type(*parameter).clone())
            .collect(),
        return_type: ir_function.return_type.clone(),
        name: ir_function.name.clone(),
        bytes: generated.bytes,
        gpu: None,
    })
}

#[cfg(feature = "compiler")]
/// Переводит функцию в машинный код и сразу выполняет её.
pub fn run_function(
    module: &Module,
    function: FunctionId,
    arguments: &[NativeValue],
) -> Result<NativeValue, ExecutionError> {
    CompiledProgram::compile(module, function)?.run(arguments)
}

#[cfg(feature = "compiler")]
fn create_jit_module() -> Result<JITModule, ExecutionError> {
    let mut flags = settings::builder();
    let setup = |error: String| ExecutionError::Setup(error);
    // Цель Flick — скорость: оптимизации Cranelift включены.
    flags
        .set("opt_level", "speed")
        .map_err(|error| setup(error.to_string()))?;
    flags
        .set("use_colocated_libcalls", "false")
        .map_err(|error| setup(error.to_string()))?;
    flags
        .set("is_pic", "false")
        .map_err(|error| setup(error.to_string()))?;
    // Маленькие структуры возвращаются полями; если полей больше, чем регистров результата,
    // остальные Cranelift сам кладёт в скрытую область памяти.
    flags
        .set("enable_multi_ret_implicit_sret", "true")
        .map_err(|error| setup(error.to_string()))?;
    // Указатель кадра в каждой функции: по нему остановка проходит цепочку вызовов.
    flags
        .set("preserve_frame_pointers", "true")
        .map_err(|error| setup(error.to_string()))?;
    // Пробы стека: кадр больше страницы трогает каждую страницу по порядку. Windows выделяет
    // стек потока по странице за защитной страницей: кадр, который её перепрыгивает, падает
    // с `ACCESS_VIOLATION`, хотя место в стеке есть (так падал `examples/model`). Пробы — в
    // самой функции (`inline`): вызывать ничего не нужно, а в маленьких кадрах их нет.
    flags
        .set("enable_probestack", "true")
        .map_err(|error| setup(error.to_string()))?;
    flags
        .set("probestack_strategy", "inline")
        .map_err(|error| setup(error.to_string()))?;
    let isa = cranelift_native::builder()
        .map_err(|error| setup(format!("this processor is not supported: {error}")))?
        .finish(settings::Flags::new(flags))
        .map_err(|error| setup(error.to_string()))?;
    let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
    for (name, address) in runtime_functions() {
        builder.symbol(name, address);
    }
    Ok(JITModule::new(builder))
}

/// Функции среды выполнения, которые вызывает машинный код: имя и адрес.
fn runtime_functions() -> Vec<(&'static str, *const u8)> {
    vec![
        (TRAP_HANDLER_NAME, flick_runtime_trap as *const u8),
        (
            FLOAT32_REMAINDER_NAME,
            flick_runtime_float32_remainder as *const u8,
        ),
        (
            FLOAT64_REMAINDER_NAME,
            flick_runtime_float64_remainder as *const u8,
        ),
        (REGION_CREATE_NAME, flick_runtime_region_create as *const u8),
        (DMA_ALLOCATE_NAME, flick_runtime_dma_allocate as *const u8),
        (DMA_RELEASE_NAME, flick_runtime_dma_release as *const u8),
        (PORT_READ_NAME, flick_runtime_port_read as *const u8),
        (PORT_WRITE_NAME, flick_runtime_port_write as *const u8),
        (FILE_READ_NAME, flick_runtime_file_read as *const u8),
        (FILE_WRITE_NAME, flick_runtime_file_write as *const u8),
        (FILE_EXISTS_NAME, flick_runtime_file_exists as *const u8),
        (FILE_CHANGE_NAME, flick_runtime_file_change as *const u8),
        (CLOCK_READ_NAME, flick_runtime_clock_read as *const u8),
        (CLOCK_SLEEP_NAME, flick_runtime_clock_sleep as *const u8),
        (SCREEN_OPEN_NAME, flick_runtime_screen_open as *const u8),
        (SCREEN_SHOW_NAME, flick_runtime_screen_show as *const u8),
        (SCREEN_QUERY_NAME, flick_runtime_screen_query as *const u8),
        (SCREEN_MOUSE_NAME, flick_runtime_screen_mouse as *const u8),
        (SCREEN_CLOSE_NAME, flick_runtime_screen_close as *const u8),
        (GAMEPAD_QUERY_NAME, flick_runtime_gamepad_query as *const u8),
        (
            SCREEN_TYPED_TEXT_NAME,
            flick_runtime_screen_typed_text as *const u8,
        ),
        (GAMEPAD_AXIS_NAME, flick_runtime_gamepad_axis as *const u8),
        (
            GAMEPAD_VIBRATE_NAME,
            flick_runtime_gamepad_vibrate as *const u8,
        ),
        (AUDIO_OPEN_NAME, flick_runtime_audio_open as *const u8),
        (
            AUDIO_FRAMES_WANTED_NAME,
            flick_runtime_audio_frames_wanted as *const u8,
        ),
        (AUDIO_WRITE_NAME, flick_runtime_audio_write as *const u8),
        (AUDIO_IS_OPEN_NAME, flick_runtime_audio_is_open as *const u8),
        (AUDIO_CLOSE_NAME, flick_runtime_audio_close as *const u8),
        (
            NETWORK_UDP_OPEN_NAME,
            flick_runtime_network_udp_open as *const u8,
        ),
        (
            NETWORK_UDP_PORT_NAME,
            flick_runtime_network_udp_port as *const u8,
        ),
        (
            NETWORK_UDP_SEND_NAME,
            flick_runtime_network_udp_send as *const u8,
        ),
        (
            NETWORK_UDP_RECEIVE_NAME,
            flick_runtime_network_udp_receive as *const u8,
        ),
        (
            NETWORK_UDP_SENDER_NAME,
            flick_runtime_network_udp_sender as *const u8,
        ),
        (
            NETWORK_RESOLVED_ADDRESS_NAME,
            flick_runtime_network_resolved_address as *const u8,
        ),
        (
            NETWORK_UDP_CLOSE_NAME,
            flick_runtime_network_udp_close as *const u8,
        ),
        (
            NETWORK_RESOLVE_NAME,
            flick_runtime_network_resolve as *const u8,
        ),
        (
            runtime_interface::NETWORK_TCP_NAME,
            flick_runtime_network_tcp as *const u8,
        ),
        (
            REGION_PARTITION_NAME,
            flick_runtime_region_partition as *const u8,
        ),
        (
            READ_TIMESTAMP_COUNTER_NAME,
            flick_runtime_read_timestamp_counter as *const u8,
        ),
        (RUN_PARALLEL_NAME, flick_runtime_run_parallel as *const u8),
        (PRINT_INTEGER_NAME, flick_runtime_print_integer as *const u8),
        (PRINT_FLOAT_NAME, flick_runtime_print_float as *const u8),
        (PRINT_BOOLEAN_NAME, flick_runtime_print_boolean as *const u8),
        (PRINT_TEXT_NAME, flick_runtime_print_text as *const u8),
        (PRINT_VECTOR_NAME, flick_runtime_print_vector as *const u8),
        (PRINT_NEWLINE_NAME, flick_runtime_print_newline as *const u8),
        (
            TEXT_CONCATENATE_NAME,
            flick_runtime_text_concatenate as *const u8,
        ),
        (TEXT_FORMAT_NAME, flick_runtime_text_format as *const u8),
        (
            TEXT_TEMPORARY_MARK_NAME,
            flick_runtime_text_temporary_mark as *const u8,
        ),
        (
            TEXT_TEMPORARY_RELEASE_NAME,
            flick_runtime_text_temporary_release as *const u8,
        ),
        (TEXT_PARSE_NAME, flick_runtime_text_parse as *const u8),
        (TEXT_HASH_NAME, flick_runtime_text_hash as *const u8),
        (TEXT_ORDER_NAME, flick_runtime_text_order as *const u8),
        (
            TEXT_FROM_BYTES_NAME,
            flick_runtime_text_from_bytes as *const u8,
        ),
        (
            TIMESTAMP_COUNTER_FREQUENCY_NAME,
            flick_runtime_timestamp_counter_frequency as *const u8,
        ),
        (KEEP_VALUE_NAME, flick_runtime_keep_value as *const u8),
        (
            PROCESSOR_FEATURES_NAME,
            flick_runtime_processor_features as *const u8,
        ),
        (
            runtime_interface::GPU_RUN_NAME,
            gpu_runtime::flick_runtime_gpu_run as *const u8,
        ),
        (
            runtime_interface::GPU_REGION_CREATE_NAME,
            gpu_runtime::flick_runtime_gpu_region_create as *const u8,
        ),
        (
            runtime_interface::GPU_DRAW_NAME,
            gpu_runtime::flick_runtime_gpu_draw as *const u8,
        ),
        (
            runtime_interface::GPU_HOST_ACCESS_NAME,
            gpu_runtime::flick_runtime_gpu_host_access as *const u8,
        ),
        (
            PAUSE_PROCESSOR_NAME,
            flick_runtime_pause_processor as *const u8,
        ),
        (
            REGION_RELEASE_NAME,
            flick_runtime_region_release as *const u8,
        ),
    ]
}

/// Дописывает аргумент в буфер переходника: одно слово, у текста — два (адрес байтов
/// и количество). Байты текста принадлежат `argument` и живы, пока идёт вызов.
fn encode_argument(
    argument: &NativeValue,
    parameter_type: &IrType,
    encoded: &mut Vec<u64>,
    kept: &mut Vec<Vec<u64>>,
) -> Result<(), ExecutionError> {
    let mismatch = || {
        ExecutionError::Setup(format!(
            "{argument:?} does not fit a parameter of type {parameter_type:?}"
        ))
    };
    match (argument, parameter_type) {
        (NativeValue::Boolean(value), IrType::Boolean) => encoded.push(u64::from(*value)),
        (NativeValue::Integer(value), IrType::Integer(integer)) if integer.contains(*value) => {
            // Битовый вид: отрицательные числа — в дополнительном коде.
            encoded.push(*value as i64 as u64);
        }
        (NativeValue::Float(value), IrType::Float32 | IrType::Float64) => {
            encoded.push(value.to_bits());
        }
        (NativeValue::Text(text), IrType::Text) => {
            encoded.push(text.as_ptr() as u64);
            encoded.push(text.len() as u64);
        }
        // Массив текстов: элементы — ручки `[адрес, число байтов]` подряд, сама ручка
        // массива — `[адрес элементов, их число]`, как у текста.
        (NativeValue::Texts(texts), IrType::Array(element)) if **element == IrType::Text => {
            let handles: Vec<u64> = texts
                .iter()
                .flat_map(|text| [text.as_ptr() as u64, text.len() as u64])
                .collect();
            encoded.push(handles.as_ptr() as u64);
            encoded.push(texts.len() as u64);
            kept.push(handles);
        }
        _ => return Err(mismatch()),
    }
    Ok(())
}

fn decode_result(words: [u64; 2], return_type: &IrType) -> NativeValue {
    let bits = words[0];
    match return_type {
        IrType::Boolean => NativeValue::Boolean(bits != 0),
        IrType::Integer(integer) if integer.is_signed => {
            NativeValue::Integer(i128::from(bits as i64))
        }
        IrType::Integer(_) => NativeValue::Integer(i128::from(bits)),
        IrType::Float32 | IrType::Float64 => NativeValue::Float(f64::from_bits(bits)),
        IrType::Text => NativeValue::Text(read_returned_text(words[0], words[1])),
        _ => NativeValue::Unit,
    }
}

/// Байты текста, который вернула программа.
#[allow(unsafe_code)]
fn read_returned_text(address: u64, count: u64) -> String {
    if count == 0 {
        return String::new();
    }
    // SAFETY: во Flick текст создаётся из констант (данные модуля JIT, который живёт
    // в `CompiledProgram`), в регионах (проверка памяти не даёт тексту пережить регион; в
    // переходник текст из региона не возвращается — регион не может пережить `run`) или
    // приходит параметром (строки аргументов, живые до конца `run`), поэтому `address` указывает на `count` байтов, которые ещё не освобождены. Байты
    // копируются в `String` сразу: до возврата из `run` или из функции вывода.
    let bytes = unsafe { std::slice::from_raw_parts(address as *const u8, count as usize) };
    String::from_utf8_lossy(bytes).into_owned()
}

/// Единственный небезопасный вызов компилятора.
#[allow(unsafe_code)]
fn call_trampoline(address: *const u8, arguments: &[u64], result: &mut [u64; 2]) {
    type Trampoline = extern "C" fn(*const u64, *mut u64);
    // SAFETY: `address` — начало переходника, созданного `define_entry_trampoline` (Cranelift)
    // или `x86_code::generate_program` (свой генератор) с подписью «два адреса, без
    // результата» в соглашении о вызовах этой системы, то есть ровно
    // `extern "C" fn(*const u64, *mut u64)`. Память кода принадлежит `CompiledProgram`,
    // который жив во время вызова, поэтому она не освобождена. Переходник читает
    // `arguments.len()` слов (их заполнил `encode_argument` по типам параметров функции,
    // число параметров проверено в `run`) и пишет не больше двух слов в `result`.
    let trampoline: Trampoline = unsafe { std::mem::transmute::<*const u8, Trampoline>(address) };
    trampoline(arguments.as_ptr(), result.as_mut_ptr());
}

/// Переходник входа по соглашению Windows проверяется и на Linux: Rust умеет вызывать
/// функции `extern "win64"`. Так ошибка в сохранении регистров Windows видна до запуска на
/// Windows.
#[cfg(all(test, feature = "compiler", target_arch = "x86_64", not(windows)))]
mod windows_convention_tests {
    use super::*;
    use intermediate_representation::{
        ArithmeticMode, BinaryOperator, Block, Comparison, Constant, Function, Instruction,
        IntegerType, Operation, Terminator, ValueId,
    };

    /// `function int64 Steps(int64 value)`: `value < 0 ? 7 : value * 3 + 1`.
    fn module() -> Module {
        let integer = IrType::Integer(IntegerType {
            bits: 64,
            is_signed: true,
        });
        let instruction = |result: usize, operation| Instruction {
            result: ValueId(result),
            operation,
            position: None,
        };
        let function = Function {
            name: "game.Steps".to_string(),
            parameters: vec![ValueId(0)],
            return_type: integer.clone(),
            blocks: vec![
                Block {
                    parameters: vec![ValueId(0)],
                    instructions: vec![
                        instruction(1, Operation::Constant(Constant::Integer(0))),
                        instruction(
                            2,
                            Operation::Compare {
                                comparison: Comparison::Less,
                                left: ValueId(0),
                                right: ValueId(1),
                            },
                        ),
                    ],
                    terminator: Terminator::Branch {
                        condition: ValueId(2),
                        if_true: intermediate_representation::BlockId(1),
                        if_false: intermediate_representation::BlockId(2),
                    },
                    position: None,
                },
                Block {
                    parameters: vec![],
                    instructions: vec![instruction(3, Operation::Constant(Constant::Integer(7)))],
                    terminator: Terminator::Return(Some(ValueId(3))),
                    position: None,
                },
                Block {
                    parameters: vec![],
                    instructions: vec![
                        instruction(4, Operation::Constant(Constant::Integer(3))),
                        instruction(
                            5,
                            Operation::Binary {
                                operator: BinaryOperator::Multiply,
                                mode: ArithmeticMode::Wrapping,
                                left: ValueId(0),
                                right: ValueId(4),
                            },
                        ),
                        instruction(6, Operation::Constant(Constant::Integer(1))),
                        instruction(
                            7,
                            Operation::Binary {
                                operator: BinaryOperator::Add,
                                mode: ArithmeticMode::Wrapping,
                                left: ValueId(5),
                                right: ValueId(6),
                            },
                        ),
                    ],
                    terminator: Terminator::Return(Some(ValueId(7))),
                    position: None,
                },
            ],
            value_types: vec![
                integer.clone(),
                integer.clone(),
                IrType::Boolean,
                integer.clone(),
                integer.clone(),
                integer.clone(),
                integer.clone(),
                integer,
            ],
            constructs: Vec::new(),
        };
        Module {
            functions: vec![function],
            ..Module::default()
        }
    }

    #[test]
    #[allow(unsafe_code)]
    fn the_windows_entry_keeps_the_registers_windows_needs() {
        let generated = x86_code::generate_program(
            &module(),
            FunctionId(0),
            x86_code::SystemConvention::Windows,
        )
        .expect("the function is supported");
        let functions = runtime_functions();
        let slots: Vec<(usize, u64)> = generated
            .external_slots
            .iter()
            .map(|(offset, name)| {
                let (_, address) = functions.iter().find(|(known, _)| known == name).unwrap();
                (*offset as usize, *address as u64)
            })
            .collect();
        let memory = code_memory::ExecutableMemory::new(&generated.bytes, &slots, &[]).unwrap();
        type Entry = extern "win64" fn(*const u64, *mut u64);
        // SAFETY: переходник создан для соглашения Windows с подписью
        // `fn(*const u64, *mut u64)`; память кода жива до конца проверки; функция читает
        // одно слово аргументов и пишет одно слово результата.
        let entry: Entry = unsafe {
            std::mem::transmute::<*const u8, Entry>(memory.address(generated.entry as usize))
        };
        for (argument, expected) in [(5i64, 16i64), (-2, 7), (0, 1)] {
            let arguments = [argument as u64];
            let mut result = [0u64; 2];
            entry(arguments.as_ptr(), result.as_mut_ptr());
            assert_eq!(result[0] as i64, expected);
        }
    }
}
