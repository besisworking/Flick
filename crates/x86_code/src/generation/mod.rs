//! Перевод функций IR в команды x86-64 и сборка программы в один кусок памяти.
//!
//! ## Первый способ: значение — в своей ячейке кадра
//!
//! Каждое значение SSA живёт в своей 8-байтной ячейке кадра функции (`[rbp − n]`).
//! Команда читает операнды из ячеек в регистры, считает и пишет результат в свою ячейку.
//! Это медленнее, чем раскладка по регистрам, зато заведомо верно — от этого основания
//! считаются все следующие шаги (`docs/codegen-v1.md`).
//!
//! - **Целые** в ячейке всегда расширены до 64 бит по своему типу (со знаком — знаком, без
//!   знака — нулями). Поэтому сравнение — всегда одна 64-битная команда, а точное
//!   преобразование между целыми ничего не стоит. Переполнение узких типов (8–32 бита)
//!   видно по тому, что 64-битный результат не равен своему расширению из младших битов.
//! - **`boolean`** — 0 или 1. **`float32`** — младшие 4 байта ячейки (старшие не важны),
//!   **`float64`** — все 8.
//! - **Составные значения** (структуры, перечисления, ручки текста и массивов) — как у
//!   Cranelift: содержимое лежит в памяти кадра, в ячейке — его адрес. Каждая команда,
//!   которая создаёт составное значение, получает своё место (`Frame::storage`); поле
//!   составного значения — адрес внутри него.
//! - **Вызовы своих функций**: аргументы — в области вызова на дне кадра вызывающего
//!   (`[rsp + 8·i]`, у вызываемой — `[rbp + 16 + 8·i]`), составные — адресом; составной
//!   результат вызывающий принимает в своё место, адрес которого передаёт первым скрытым
//!   аргументом. Результат — в `rax`. Все регистры может менять вызываемая функция;
//!   `rbp` — указатель кадра (по цепочке кадров остановка выводит цепочку вызовов).
//! - **Функции среды выполнения** вызываются по соглашению системы (System V или Windows) —
//!   через ячейку с их адресом, которую заполняет загрузчик.
//! - **Вход** (`entry`) — переходник по соглашению системы: `fn(аргументы: *const u64,
//!   результат: *mut u64)`, как у Cranelift (`machine_code`). Он сохраняет регистры,
//!   которые система требует сохранить.

mod allocation;
mod arrays;
mod assembly;
mod clobbers;
mod function;
mod loop_holes;
mod loop_registers;
mod numbers;
mod services;
mod values;
mod vectors;

use std::collections::HashMap;

use intermediate_representation::{
    DataLayout, Function, FunctionId, IntegerType, IrType, Module, Operation, SourcePosition,
};

use crate::encoding::{
    ArithmeticOperation, AssembledCode, Assembler, FloatKind, Memory, Register, Symbol,
    VectorRegister, Width,
};
use function::FunctionGenerator;

/// Соглашение о вызовах системы: так вызываются функции среды выполнения и вход.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemConvention {
    /// Linux и другие Unix: целые аргументы в `rdi, rsi, rdx, rcx, r8, r9`, дробные — в
    /// `xmm0`–`xmm7`, каждые по своему счёту.
    SystemV,
    /// Windows: аргумент номер `i` (до 4) — в `rcx, rdx, r8, r9` или `xmm0`–`xmm3` по месту,
    /// под ними 32 байта «теневого места».
    Windows,
}

impl SystemConvention {
    pub fn of_this_system() -> SystemConvention {
        if cfg!(windows) {
            SystemConvention::Windows
        } else {
            SystemConvention::SystemV
        }
    }

    /// Регистры целых аргументов по порядку.
    fn integer_registers(self) -> &'static [Register] {
        match self {
            SystemConvention::SystemV => &[
                Register::Rdi,
                Register::Rsi,
                Register::Rdx,
                Register::Rcx,
                Register::R8,
                Register::R9,
            ],
            SystemConvention::Windows => {
                &[Register::Rcx, Register::Rdx, Register::R8, Register::R9]
            }
        }
    }

    /// Сколько регистров дробных аргументов.
    fn float_register_count(self) -> usize {
        match self {
            SystemConvention::SystemV => 8,
            SystemConvention::Windows => 4,
        }
    }

    /// Сколько байт под аргументами в регистрах занимает вызывающий («теневое место»).
    fn shadow_space(self) -> i32 {
        match self {
            SystemConvention::SystemV => 0,
            SystemConvention::Windows => 32,
        }
    }
}

/// Готовая программа: байты кода и данных и то, что должен сделать загрузчик.
#[derive(Debug, Clone, Default)]
pub struct GeneratedProgram {
    pub bytes: Vec<u8>,
    /// Смещение переходника входа.
    pub entry: u32,
    /// Ячейки по 8 байт, куда загрузчик пишет адрес функции среды выполнения с этим именем.
    pub external_slots: Vec<(u32, &'static str)>,
    /// Ячейки по 8 байт со смещением от начала программы: загрузчик прибавляет к ним адрес
    /// начала.
    pub absolute_addresses: Vec<u32>,
    /// Места остановок и вызовов в тексте программы (номер места — индекс + 1).
    pub trap_sites: Vec<SourcePosition>,
    /// Вызовы: `(начало, конец, номер места)` — смещения от начала программы, по возрастанию.
    pub call_sites: Vec<(u32, u32, u32)>,
}

/// Переходник после функций программы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Helper {
    /// Задача `parallel`: аргументы из таблицы среды — в область вызова.
    Task(FunctionId),
    /// Вход обработчика прерывания: сохранить всё, вызвать тело, `iretq`.
    Interrupt(FunctionId),
}

/// Почему программу не удалось перевести.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationError {
    pub function: String,
    pub message: String,
}

impl std::fmt::Display for GenerationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "in `{}`: {}", self.function, self.message)
    }
}

type GenerationResult<T> = Result<T, String>;

/// Переводит функцию `entry` и всё, что она вызывает, и собирает программу.
pub fn generate_program(
    module: &Module,
    entry: FunctionId,
    convention: SystemConvention,
) -> Result<GeneratedProgram, GenerationError> {
    let functions = reachable_functions(module, entry);
    let layout = DataLayout::new(module);
    let mut program = ProgramState {
        convention,
        function_symbols: functions
            .iter()
            .enumerate()
            .map(|(number, id)| (*id, number as u32))
            .collect(),
        externals: Vec::new(),
        data: Vec::new(),
        texts: HashMap::new(),
        data_addresses: Vec::new(),
        helpers: Vec::new(),
        trap_sites: Vec::new(),
    };
    let mut pieces = Vec::new();
    for id in &functions {
        let function = &module.functions[id.0];
        pieces.push(generate_function(&mut program, module, &layout, function)?);
    }
    let entry_function = &module.functions[entry.0];
    let entry_symbol = program.function_symbols[&entry];
    let trampoline =
        generate_entry(&mut program, entry_function, entry_symbol).map_err(|message| {
            GenerationError {
                function: entry_function.name.clone(),
                message,
            }
        })?;
    let entry_piece = pieces.len();
    pieces.push(trampoline);
    let mut index = 0;
    while index < program.helpers.len() {
        let helper = program.helpers[index];
        let (Helper::Task(function) | Helper::Interrupt(function)) = helper;
        let target = &module.functions[function.0];
        let symbol = program.function_symbols[&function];
        let piece = match helper {
            Helper::Task(_) => generate_task_thunk(&mut program, target, symbol),
            Helper::Interrupt(_) => generate_interrupt_entry(&layout, target, symbol),
        }
        .map_err(|message| GenerationError {
            function: target.name.clone(),
            message,
        })?;
        pieces.push(piece);
        index += 1;
    }
    link(program, pieces, entry_piece).map_err(|message| GenerationError {
        function: entry_function.name.clone(),
        message,
    })
}

/// Код одной функции. Если код места писал рабочий регистр, которого нет в таблице
/// (`clobbers`), — это ошибка таблицы: в отладочной сборке (и с `FLICK_STRICT_REGISTERS`)
/// — ошибка вывода, иначе место получает эти регистры и функция раскладывается и выводится
/// заново (а после нескольких попыток — без рабочих регистров у значений).
fn generate_function(
    program: &mut ProgramState,
    module: &Module,
    layout: &DataLayout,
    function: &Function,
) -> Result<Piece, GenerationError> {
    let failed = |message: String| GenerationError {
        function: function.name.clone(),
        message,
    };
    let strict = cfg!(debug_assertions) || std::env::var_os("FLICK_STRICT_REGISTERS").is_some();
    let mut extra_clobbers: Vec<u8> = Vec::new();
    for attempt in 0.. {
        let (piece, unexpected) =
            FunctionGenerator::new(program, module, layout, function, &extra_clobbers)
                .and_then(FunctionGenerator::generate)
                .map_err(failed)?;
        if unexpected.is_empty() {
            return Ok(piece);
        }
        if strict {
            let places: Vec<String> = unexpected
                .iter()
                .map(|(position, registers)| {
                    format!(
                        "{} writes {registers:#05b}",
                        describe_position(function, *position)
                    )
                })
                .collect();
            return Err(failed(format!(
                "places write scratch registers missing from their table: {}",
                places.join("; ")
            )));
        }
        let positions = function
            .blocks
            .iter()
            .map(|block| 2 + block.instructions.len())
            .sum();
        extra_clobbers.resize(positions, 0);
        for (position, registers) in unexpected {
            extra_clobbers[position] |= registers;
        }
        if attempt >= 3 {
            extra_clobbers.fill(clobbers::ALL_SCRATCH);
        }
    }
    unreachable!("the attempts above end with a function without scratch values")
}

/// Место функции по номеру (как у раскладки) — для сообщений об ошибках.
fn describe_position(function: &Function, position: usize) -> String {
    let mut start = 0;
    for (index, block) in function.blocks.iter().enumerate() {
        let end = start + 1 + block.instructions.len();
        if position == start {
            return format!("entry of block {index}");
        }
        if position < end {
            let instruction = &block.instructions[position - start - 1];
            return format!(
                "block {index}, v{} = {:?}",
                instruction.result.0, instruction.operation
            );
        }
        if position == end {
            return format!("block {index}, {:?}", block.terminator);
        }
        start = end + 1;
    }
    format!("place {position}")
}

/// Функции, до которых можно дойти из `entry` вызовами, адресами функций и задачами
/// `parallel` (ядра видеокарты сюда не входят: их переводит `gpu_code`).
fn reachable_functions(module: &Module, entry: FunctionId) -> Vec<FunctionId> {
    let mut seen = vec![false; module.functions.len()];
    seen[entry.0] = true;
    let mut order = vec![entry];
    let mut index = 0;
    while index < order.len() {
        let function = &module.functions[order[index].0];
        index += 1;
        for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
            let callees: Vec<FunctionId> = match &instruction.operation {
                Operation::Call { function, .. }
                | Operation::FunctionAddress { function }
                | Operation::InterruptEntry { function } => vec![*function],
                Operation::Parallel { calls } => calls.iter().map(|call| call.function).collect(),
                _ => Vec::new(),
            };
            for callee in callees {
                if !seen[callee.0] {
                    seen[callee.0] = true;
                    order.push(callee);
                }
            }
        }
    }
    order.sort_unstable();
    order
}

/// Общее для всех функций программы.
struct ProgramState {
    convention: SystemConvention,
    function_symbols: HashMap<FunctionId, u32>,
    /// Имена функций среды выполнения по номеру ячейки.
    externals: Vec<&'static str>,
    /// Куски данных (только чтение): байты и выравнивание.
    data: Vec<(Vec<u8>, u32)>,
    /// Номер куска данных каждой текстовой константы (одинаковые хранятся один раз).
    texts: HashMap<String, u32>,
    /// Адреса в данных: `(кусок, смещение в нём, кусок, адрес которого там лежит)`.
    data_addresses: Vec<(u32, u32, u32)>,
    /// Переходники (по порядку символов после входа): задачи `parallel` и входы
    /// обработчиков прерываний.
    helpers: Vec<Helper>,
    trap_sites: Vec<SourcePosition>,
}

impl ProgramState {
    fn external(&mut self, name: &'static str) -> Symbol {
        let number = match self.externals.iter().position(|known| *known == name) {
            Some(number) => number,
            None => {
                self.externals.push(name);
                self.externals.len() - 1
            }
        };
        Symbol::External(number as u32)
    }

    /// Переходник задачи `parallel` для функции: символы — после всех функций и входа.
    fn task_thunk(&mut self, function: FunctionId) -> Symbol {
        self.helper(Helper::Task(function))
    }

    /// Вход обработчика прерывания (для процессора), тоже после функций и входа.
    fn interrupt_entry(&mut self, function: FunctionId) -> Symbol {
        self.helper(Helper::Interrupt(function))
    }

    fn helper(&mut self, helper: Helper) -> Symbol {
        let number = match self.helpers.iter().position(|known| *known == helper) {
            Some(number) => number,
            None => {
                self.helpers.push(helper);
                self.helpers.len() - 1
            }
        };
        Symbol::Function((self.function_symbols.len() + 1 + number) as u32)
    }

    /// Номер места для сообщения об остановке (0 — место неизвестно).
    fn site(&mut self, position: Option<SourcePosition>) -> u32 {
        match position {
            Some(position) => {
                self.trap_sites.push(position);
                self.trap_sites.len() as u32
            }
            None => 0,
        }
    }

    /// Байты текстовой константы в данных программы.
    fn text(&mut self, text: &str) -> Symbol {
        let number = match self.texts.get(text) {
            Some(number) => *number,
            None => {
                self.data.push((text.as_bytes().to_vec(), 1));
                let number = self.data.len() as u32 - 1;
                self.texts.insert(text.to_string(), number);
                number
            }
        };
        Symbol::Data(number)
    }
}

/// Кусок кода одной функции.
struct Piece {
    code: AssembledCode,
    /// `(начало, конец, номер места)` — от начала куска.
    call_sites: Vec<(u32, u32, u32)>,
}

/// Раскладывает куски подряд, за ними — данные и ячейки функций среды, и разрешает ссылки.
fn link(
    program: ProgramState,
    pieces: Vec<Piece>,
    entry_piece: usize,
) -> GenerationResult<GeneratedProgram> {
    // Для замеров генератора: `FLICK_OWN_CODE_SHIFT=N` сдвигает начало каждой функции на
    // N байт от границы 16 — так видно, сколько времени зависит от места кода в памяти
    // (предсказатель переходов и кеш команд процессора чувствительны к адресам).
    let shift: usize = std::env::var("FLICK_OWN_CODE_SHIFT")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(0);
    let mut bytes = Vec::new();
    let mut starts = Vec::new();
    for piece in &pieces {
        while !bytes.len().is_multiple_of(16) {
            bytes.push(0xCC);
        }
        bytes.resize(bytes.len() + shift, 0xCC);
        starts.push(bytes.len());
        bytes.extend_from_slice(&piece.code.bytes);
    }
    let mut data_starts = Vec::new();
    for (data, alignment) in &program.data {
        while !bytes.len().is_multiple_of(*alignment as usize) {
            bytes.push(0);
        }
        data_starts.push(bytes.len());
        bytes.extend_from_slice(data);
    }
    while !bytes.len().is_multiple_of(8) {
        bytes.push(0);
    }
    let mut external_slots = Vec::new();
    for name in &program.externals {
        external_slots.push((bytes.len() as u32, *name));
        bytes.extend_from_slice(&[0; 8]);
    }
    let mut absolute_addresses = Vec::new();
    for (data, offset, target) in &program.data_addresses {
        let at = data_starts[*data as usize] + *offset as usize;
        let address = data_starts[*target as usize] as u64;
        bytes[at..at + 8].copy_from_slice(&address.to_le_bytes());
        absolute_addresses.push(at as u32);
    }
    let mut call_sites = Vec::new();
    for (piece, start) in pieces.iter().zip(&starts) {
        for relocation in &piece.code.relocations {
            let target = match relocation.symbol {
                Symbol::Function(number) => starts[number as usize],
                Symbol::External(number) => external_slots[number as usize].0 as usize,
                Symbol::Data(number) => data_starts[number as usize],
            };
            let from = start + relocation.end as usize;
            let relative = target as i64 + i64::from(relocation.displacement) - from as i64;
            let relative =
                i32::try_from(relative).map_err(|_| "the program is too large".to_string())?;
            let at = start + relocation.position as usize;
            bytes[at..at + 4].copy_from_slice(&relative.to_le_bytes());
        }
        for position in &piece.code.absolute_labels {
            let at = start + *position as usize;
            let mut word = [0; 8];
            word.copy_from_slice(&bytes[at..at + 8]);
            let shifted = u64::from_le_bytes(word) + *start as u64;
            bytes[at..at + 8].copy_from_slice(&shifted.to_le_bytes());
            absolute_addresses.push(at as u32);
        }
        for (from, to, site) in &piece.call_sites {
            call_sites.push((*start as u32 + from, *start as u32 + to, *site));
        }
    }
    call_sites.sort_unstable();
    Ok(GeneratedProgram {
        bytes,
        entry: starts[entry_piece] as u32,
        external_slots,
        absolute_addresses,
        trap_sites: program.trap_sites,
        call_sites,
    })
}

// ----- Значения -----

/// Как значение хранится в своей ячейке.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValueClass {
    /// Нет значения (`unit`): ячейки нет.
    Unit,
    Boolean,
    Integer(IntegerType),
    Float32,
    Float64,
    /// Адрес: указатель, регион, функция.
    Address,
    /// Структура, перечисление, ручка текста или массива: в ячейке — адрес содержимого.
    Composite,
    /// Вектор из 2–4 `float32`: ячейка — 16 байт, сами числа (лишние места — нули).
    Vector(u8),
}

impl ValueClass {
    /// Ширина значения в памяти (поле структуры, элемент массива); `None` у составных.
    fn memory_width(self) -> Option<Width> {
        Some(match self {
            ValueClass::Boolean => Width::Byte,
            ValueClass::Integer(integer) => Width::of_bits(integer.bits)?,
            ValueClass::Float32 => Width::Double,
            ValueClass::Float64 | ValueClass::Address => Width::Quad,
            ValueClass::Unit | ValueClass::Composite | ValueClass::Vector(_) => return None,
        })
    }
}

fn class_of(value_type: &IrType) -> GenerationResult<ValueClass> {
    Ok(match value_type {
        IrType::Unit => ValueClass::Unit,
        IrType::Boolean => ValueClass::Boolean,
        IrType::Integer(integer) => {
            if Width::of_bits(integer.bits).is_none() {
                return Err(format!("an integer of {} bits", integer.bits));
            }
            ValueClass::Integer(*integer)
        }
        IrType::Float32 => ValueClass::Float32,
        IrType::Float64 => ValueClass::Float64,
        IrType::Pointer(_) | IrType::Region | IrType::Function(_) => ValueClass::Address,
        IrType::Struct(_) | IrType::Enum(_) | IrType::Text | IrType::Array(_) => {
            ValueClass::Composite
        }
        IrType::Vector(lanes) => ValueClass::Vector(*lanes),
    })
}

/// Наименьшая область вызова: «теневое место» Windows и запас для аргументов среды.
const MINIMUM_CALL_AREA: u32 = 96;

// ----- Вход и переходники задач -----

/// Регистры, которые обе системы требуют сохранить (у System V `rsi`/`rdi` не обязательны,
/// но сохранять их дёшево и проще).
const SAVED_REGISTERS: [Register; 7] = [
    Register::Rbx,
    Register::Rsi,
    Register::Rdi,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];

/// Кадр функции «по соглашению системы» (вход, переходник задачи): сохранённые регистры,
/// область вызова своей функции и две ячейки для аргументов-адресов.
struct PlatformFrame {
    /// Смещение от `rsp` двух ячеек для адресов, пришедших в регистрах.
    pointers: i32,
    vector_saves: i32,
    saved_vectors: u32,
}

/// Пролог: `rbp`, регистры, которые система требует сохранить (у Windows — и
/// `xmm6`–`xmm15`), кадр с областью вызова на `slots` аргументов. Первые два целых
/// аргумента системы кладутся в ячейки `pointers` и `pointers + 8`.
fn emit_platform_prologue(
    assembler: &mut Assembler,
    convention: SystemConvention,
    slots: usize,
) -> PlatformFrame {
    let call_area = (8 * (slots as u32 + 1))
        .max(MINIMUM_CALL_AREA)
        .next_multiple_of(16);
    let pointers = call_area as i32;
    let vector_saves = pointers + 16;
    let saved_vectors: u32 = if convention == SystemConvention::Windows {
        10
    } else {
        0
    };
    // После `push rbp` и семи регистров `rsp` ≡ 8 (mod 16): кадр ≡ 8, чтобы выровнять.
    let frame = (call_area + 16 + 16 * saved_vectors).next_multiple_of(16) + 8;
    assembler.push(Register::Rbp);
    assembler.move_register(Width::Quad, Register::Rbp, Register::Rsp);
    for register in SAVED_REGISTERS {
        assembler.push(register);
    }
    assembler.arithmetic_immediate(
        ArithmeticOperation::Subtract,
        Width::Quad,
        Register::Rsp,
        frame as i32,
    );
    for number in 0..saved_vectors {
        assembler.store_vector(
            Memory::at(Register::Rsp, vector_saves + 16 * number as i32),
            VectorRegister(6 + number as u8),
        );
    }
    let registers = convention.integer_registers();
    assembler.store(
        Width::Quad,
        Memory::at(Register::Rsp, pointers),
        registers[0],
    );
    assembler.store(
        Width::Quad,
        Memory::at(Register::Rsp, pointers + 8),
        registers[1],
    );
    PlatformFrame {
        pointers,
        vector_saves,
        saved_vectors,
    }
}

/// Эпилог к `emit_platform_prologue`.
fn emit_platform_epilogue(assembler: &mut Assembler, frame: &PlatformFrame) {
    for number in 0..frame.saved_vectors {
        assembler.load_vector(
            VectorRegister(6 + number as u8),
            Memory::at(Register::Rsp, frame.vector_saves + 16 * number as i32),
        );
    }
    assembler.load_address(
        Register::Rsp,
        Memory::at(Register::Rbp, -8 * SAVED_REGISTERS.len() as i32),
    );
    for register in SAVED_REGISTERS.iter().rev() {
        assembler.pop(*register);
    }
    assembler.pop(Register::Rbp);
    assembler.return_from_function();
}

/// Переходник входа: `extern "C" fn(аргументы: *const u64, результат: *mut u64)`.
/// Аргументы — по слову; у текста и массива — два (адрес и число), передаётся их адрес;
/// `float32` приходит и уходит как `float64`; текстовый результат пишется прямо в буфер
/// результата (его два слова — это и есть ручка текста).
fn generate_entry(
    program: &mut ProgramState,
    function: &Function,
    symbol: u32,
) -> GenerationResult<Piece> {
    let mut assembler = Assembler::new();
    let parameters: Vec<&IrType> = function
        .parameters
        .iter()
        .map(|parameter| function.value_type(*parameter))
        .collect();
    let returns_text = function.return_type == IrType::Text;
    let result = class_of(&function.return_type)?;
    if (result == ValueClass::Composite && !returns_text) || matches!(result, ValueClass::Vector(_))
    {
        return Err("only numbers, booleans and texts can be returned to the outside".to_string());
    }
    let frame = emit_platform_prologue(&mut assembler, program.convention, parameters.len());
    let pointers = frame.pointers;
    let mut slot = 0;
    if returns_text {
        assembler.load(
            Width::Quad,
            Register::Rax,
            Memory::at(Register::Rsp, pointers + 8),
        );
        assembler.store(Width::Quad, Memory::at(Register::Rsp, 0), Register::Rax);
        slot += 1;
    }
    let mut offset = 0;
    for parameter_type in parameters {
        assembler.load(
            Width::Quad,
            Register::R10,
            Memory::at(Register::Rsp, pointers),
        );
        let source = Memory::at(Register::R10, offset);
        match parameter_type {
            IrType::Unit => continue,
            IrType::Text | IrType::Array(_) => {
                assembler.load_address(Register::Rax, source);
                offset += 16;
            }
            IrType::Float32 => {
                assembler.load_float(FloatKind::Double, VectorRegister(0), source);
                assembler.convert_float(FloatKind::Double, VectorRegister(0), VectorRegister(0));
                assembler.move_from_vector(Width::Double, Register::Rax, VectorRegister(0));
                offset += 8;
            }
            // Целые приходят расширенными до 64 бит по типу — как и лежат в ячейках.
            IrType::Boolean | IrType::Integer(_) | IrType::Float64 => {
                assembler.load(Width::Quad, Register::Rax, source);
                offset += 8;
            }
            _ => {
                return Err(
                    "only numbers, booleans and texts can be passed to a function started from outside"
                        .to_string(),
                );
            }
        }
        assembler.store(
            Width::Quad,
            Memory::at(Register::Rsp, 8 * slot),
            Register::Rax,
        );
        slot += 1;
    }
    assembler.call(Symbol::Function(symbol));
    assembler.load(
        Width::Quad,
        Register::Rcx,
        Memory::at(Register::Rsp, pointers + 8),
    );
    match result {
        ValueClass::Unit | ValueClass::Composite | ValueClass::Vector(_) => {}
        ValueClass::Float32 => {
            assembler.move_to_vector(Width::Double, VectorRegister(0), Register::Rax);
            assembler.convert_float(FloatKind::Single, VectorRegister(0), VectorRegister(0));
            assembler.store_float(
                FloatKind::Double,
                Memory::at(Register::Rcx, 0),
                VectorRegister(0),
            );
        }
        _ => assembler.store(Width::Quad, Memory::at(Register::Rcx, 0), Register::Rax),
    }
    emit_platform_epilogue(&mut assembler, &frame);
    Ok(Piece {
        code: assembler.finish()?,
        call_sites: Vec::new(),
    })
}

/// Переходник задачи `parallel`: `extern "C" fn(буфер: *const u8)` по соглашению системы.
/// В буфере — по 16 байт на аргумент: значение ячейки (у составных — адрес) или вектор
/// целиком (передаётся его адрес).
/// Вход обработчика прерывания. Процессор положил на стек (выровненный им по 16)
/// `ss, rsp, rflags, cs, rip` и, у некоторых исключений, код ошибки. Вход сохраняет все
/// регистры общего назначения и `ymm0`–`ymm15` целиком (тело — обычная функция Flick и
/// может менять любые), вызывает тело с адресом рамки (`InterruptFrame` — те же пять
/// слов по порядку) и кодом ошибки, всё восстанавливает и возвращается `iretq`.
fn generate_interrupt_entry(
    layout: &DataLayout,
    function: &Function,
    symbol: u32,
) -> GenerationResult<Piece> {
    const GENERAL: [Register; 14] = [
        Register::Rax,
        Register::Rcx,
        Register::Rdx,
        Register::Rbx,
        Register::Rsi,
        Register::Rdi,
        Register::R8,
        Register::R9,
        Register::R10,
        Register::R11,
        Register::R12,
        Register::R13,
        Register::R14,
        Register::R15,
    ];
    const VECTOR_SAVES: i32 = 16 * 32;
    // Область вызова тела — как у других вызовов (кратна 32: сохранения `ymm` выровнены).
    const CALL_AREA: i32 = MINIMUM_CALL_AREA as i32;
    let has_error_code = match function.parameters.as_slice() {
        [frame] => {
            check_interrupt_frame(layout, function.value_type(*frame))?;
            false
        }
        [frame, code] => {
            check_interrupt_frame(layout, function.value_type(*frame))?;
            if !matches!(function.value_type(*code), IrType::Integer(integer) if integer.bits == 64)
            {
                return Err("the error code of an interrupt handler is not `uint64`".to_string());
            }
            true
        }
        _ => return Err("an interrupt handler takes the frame and the error code".to_string()),
    };
    let mut assembler = Assembler::new();
    assembler.push(Register::Rbp);
    assembler.move_register(Width::Quad, Register::Rbp, Register::Rsp);
    for register in GENERAL {
        assembler.push(register);
    }
    assembler.arithmetic_immediate(ArithmeticOperation::And, Width::Quad, Register::Rsp, -32);
    assembler.arithmetic_immediate(
        ArithmeticOperation::Subtract,
        Width::Quad,
        Register::Rsp,
        VECTOR_SAVES + CALL_AREA,
    );
    for number in 0..16u8 {
        assembler.store_wide_vector(
            Memory::at(Register::Rsp, CALL_AREA + 32 * i32::from(number)),
            VectorRegister(number),
        );
    }
    // Рамка — над кодом ошибки (если он есть) и сохранённым `rbp`.
    let frame_offset = if has_error_code { 16 } else { 8 };
    assembler.load_address(Register::Rax, Memory::at(Register::Rbp, frame_offset));
    assembler.store(Width::Quad, Memory::at(Register::Rsp, 0), Register::Rax);
    if has_error_code {
        assembler.load(Width::Quad, Register::Rax, Memory::at(Register::Rbp, 8));
        assembler.store(Width::Quad, Memory::at(Register::Rsp, 8), Register::Rax);
    }
    assembler.clear_direction();
    assembler.call(Symbol::Function(symbol));
    for number in 0..16u8 {
        assembler.load_wide_vector(
            VectorRegister(number),
            Memory::at(Register::Rsp, CALL_AREA + 32 * i32::from(number)),
        );
    }
    assembler.load_address(
        Register::Rsp,
        Memory::at(Register::Rbp, -8 * GENERAL.len() as i32),
    );
    for register in GENERAL.iter().rev() {
        assembler.pop(*register);
    }
    assembler.pop(Register::Rbp);
    if has_error_code {
        assembler.arithmetic_immediate(ArithmeticOperation::Add, Width::Quad, Register::Rsp, 8);
    }
    assembler.interrupt_return();
    Ok(Piece {
        code: assembler.finish()?,
        call_sites: Vec::new(),
    })
}

/// `InterruptFrame` лежит в памяти так же, как его кладёт процессор: пять слов подряд.
fn check_interrupt_frame(layout: &DataLayout, frame: &IrType) -> GenerationResult<()> {
    let IrType::Struct(id) = frame else {
        return Err(
            "the first parameter of an interrupt handler is not `InterruptFrame`".to_string(),
        );
    };
    if layout.structs[id.0].field_offsets != [0, 8, 16, 24, 32] {
        return Err("`InterruptFrame` is not five words in the processor's order".to_string());
    }
    Ok(())
}

fn generate_task_thunk(
    program: &mut ProgramState,
    function: &Function,
    symbol: u32,
) -> GenerationResult<Piece> {
    let mut assembler = Assembler::new();
    if class_of(&function.return_type)? == ValueClass::Composite {
        return Err("a task that returns a composite value".to_string());
    }
    let frame = emit_platform_prologue(
        &mut assembler,
        program.convention,
        function.parameters.len(),
    );
    let mut slot = 0;
    for parameter in &function.parameters {
        let source = Memory::at(Register::R10, 16 * slot);
        assembler.load(
            Width::Quad,
            Register::R10,
            Memory::at(Register::Rsp, frame.pointers),
        );
        match class_of(function.value_type(*parameter))? {
            ValueClass::Unit => continue,
            ValueClass::Vector(_) => assembler.load_address(Register::Rax, source),
            _ => assembler.load(Width::Quad, Register::Rax, source),
        }
        assembler.store(
            Width::Quad,
            Memory::at(Register::Rsp, 8 * slot),
            Register::Rax,
        );
        slot += 1;
    }
    assembler.call(Symbol::Function(symbol));
    emit_platform_epilogue(&mut assembler, &frame);
    Ok(Piece {
        code: assembler.finish()?,
        call_sites: Vec::new(),
    })
}
