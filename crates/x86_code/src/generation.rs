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
//! - **`boolean`** — 0 или 1.
//! - **Вызовы своих функций**: аргументы — в области вызова на дне кадра вызывающего
//!   (`[rsp + 8·i]`, у вызываемой — `[rbp + 16 + 8·i]`), результат — в `rax`. Все регистры
//!   может менять вызываемая функция; `rbp` — указатель кадра (по цепочке кадров остановка
//!   выводит цепочку вызовов).
//! - **Функции среды выполнения** вызываются по соглашению системы (System V или Windows) —
//!   через ячейку с их адресом, которую заполняет загрузчик.
//! - **Вход** (`entry`) — переходник по соглашению системы: `fn(аргументы: *const u64,
//!   результат: *mut u64)`, как у Cranelift (`machine_code`). Он сохраняет регистры,
//!   которые система требует сохранить.

use std::collections::HashMap;

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, BlockId, Comparison, Constant, ConversionMode, Function,
    FunctionId, IntegerType, IrType, Module, Operation, SourcePosition, Terminator, TrapCode,
    UnaryOperator, ValueId,
};
use runtime_interface::{RuntimeTrap, TRAP_HANDLER_NAME};

use crate::encoding::{
    ArithmeticOperation, Assembler, Condition, FloatKind, Label, Memory, Register, ShiftOperation,
    Symbol, UnaryOperation, VectorRegister, Width,
};

/// Соглашение о вызовах системы: так вызываются функции среды выполнения и вход.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemConvention {
    /// Linux и другие Unix: аргументы в `rdi, rsi, rdx, rcx, r8, r9`.
    SystemV,
    /// Windows: аргументы в `rcx, rdx, r8, r9` и 32 байта «теневого места» под ними.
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
    fn argument_registers(self) -> &'static [Register] {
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
    let reachable = module.reachable_from(&[entry]);
    let functions: Vec<FunctionId> = (0..module.functions.len())
        .filter(|index| reachable[*index])
        .map(FunctionId)
        .collect();
    let mut program = ProgramState {
        convention,
        function_symbols: functions
            .iter()
            .enumerate()
            .map(|(number, id)| (*id, number as u32))
            .collect(),
        externals: Vec::new(),
        trap_sites: Vec::new(),
    };
    let mut pieces = Vec::new();
    for id in &functions {
        let function = &module.functions[id.0];
        let piece = FunctionGenerator::new(&mut program, module, function)
            .and_then(FunctionGenerator::generate)
            .map_err(|message| GenerationError {
                function: function.name.clone(),
                message,
            })?;
        pieces.push(piece);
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
    pieces.push(trampoline);
    link(program, pieces).map_err(|message| GenerationError {
        function: entry_function.name.clone(),
        message,
    })
}

/// Общее для всех функций программы.
struct ProgramState {
    convention: SystemConvention,
    function_symbols: HashMap<FunctionId, u32>,
    /// Имена функций среды выполнения по номеру ячейки.
    externals: Vec<&'static str>,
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
}

/// Кусок кода одной функции.
struct Piece {
    code: crate::encoding::AssembledCode,
    /// `(начало, конец, номер места)` — от начала куска.
    call_sites: Vec<(u32, u32, u32)>,
}

/// Раскладывает куски подряд, за ними — ячейки функций среды, и разрешает ссылки.
fn link(program: ProgramState, pieces: Vec<Piece>) -> GenerationResult<GeneratedProgram> {
    let mut bytes = Vec::new();
    let mut starts = Vec::new();
    for piece in &pieces {
        while !bytes.len().is_multiple_of(16) {
            bytes.push(0xCC);
        }
        starts.push(bytes.len());
        bytes.extend_from_slice(&piece.code.bytes);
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
    let mut call_sites = Vec::new();
    for (piece, start) in pieces.iter().zip(&starts) {
        for relocation in &piece.code.relocations {
            let target = match relocation.symbol {
                Symbol::Function(number) => starts[number as usize],
                Symbol::External(number) => external_slots[number as usize].0 as usize,
                Symbol::Data(_) => return Err("program data is not supported yet".to_string()),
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
        entry: *starts.last().expect("the entry piece") as u32,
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
        other => return Err(format!("values of type `{other:?}` are not supported yet")),
    })
}

/// Регистры, через которые идут значения при переходе (параллельное копирование).
const COPY_REGISTERS: [Register; 9] = [
    Register::Rax,
    Register::Rcx,
    Register::Rdx,
    Register::Rsi,
    Register::Rdi,
    Register::R8,
    Register::R9,
    Register::R10,
    Register::R11,
];

/// Наименьшая область вызова: «теневое место» Windows и запас для аргументов среды.
const MINIMUM_CALL_AREA: u32 = 64;

/// Размер страницы: кадр больше страницы трогается по странице (пробы стека).
const PAGE_SIZE: u32 = 4096;

struct FunctionGenerator<'a> {
    program: &'a mut ProgramState,
    function: &'a Function,
    assembler: Assembler,
    /// Ячейка каждого значения: смещение от `rbp`.
    homes: Vec<Option<i32>>,
    classes: Vec<ValueClass>,
    blocks: Vec<Label>,
    /// Остановки, собранные в конце функции: метка, причина, номер места.
    traps: Vec<(Label, RuntimeTrap, u32)>,
    call_sites: Vec<(u32, u32, u32)>,
    position: Option<SourcePosition>,
    frame_size: u32,
}

impl<'a> FunctionGenerator<'a> {
    fn new(
        program: &'a mut ProgramState,
        _module: &'a Module,
        function: &'a Function,
    ) -> GenerationResult<FunctionGenerator<'a>> {
        let classes = function
            .value_types
            .iter()
            .map(class_of)
            .collect::<GenerationResult<Vec<_>>>()?;
        let mut homes = vec![None; classes.len()];
        // Параметры лежат там, куда их положил вызывающий.
        let mut incoming = 16;
        for parameter in &function.parameters {
            if classes[parameter.0] != ValueClass::Unit {
                homes[parameter.0] = Some(incoming);
                incoming += 8;
            }
        }
        class_of(&function.return_type)?;
        let mut used = 0i32;
        for (index, class) in classes.iter().enumerate() {
            if *class != ValueClass::Unit && homes[index].is_none() {
                used += 8;
                homes[index] = Some(-used);
            }
        }
        let mut call_area = MINIMUM_CALL_AREA;
        for block in &function.blocks {
            for instruction in &block.instructions {
                if let Operation::Call { arguments, .. } = &instruction.operation {
                    call_area = call_area.max(8 * (arguments.len() as u32 + 1));
                }
            }
        }
        let frame_size = (used as u32 + call_area).next_multiple_of(16);
        let mut assembler = Assembler::new();
        let blocks = function
            .blocks
            .iter()
            .map(|_| assembler.new_label())
            .collect();
        Ok(FunctionGenerator {
            program,
            function,
            assembler,
            homes,
            classes,
            blocks,
            traps: Vec::new(),
            call_sites: Vec::new(),
            position: None,
            frame_size,
        })
    }

    fn generate(mut self) -> GenerationResult<Piece> {
        self.emit_prologue();
        for (index, block) in self.function.blocks.iter().enumerate() {
            self.assembler.bind(self.blocks[index]);
            for instruction in &block.instructions {
                if instruction.position.is_some() {
                    self.position = instruction.position;
                }
                self.generate_operation(instruction.result, &instruction.operation)?;
            }
            if block.position.is_some() {
                self.position = block.position;
            }
            self.generate_terminator(index, &block.terminator)?;
        }
        // Остановки — в конце функции, вне пути выполнения.
        for (label, trap, site) in std::mem::take(&mut self.traps) {
            self.assembler.bind(label);
            self.emit_trap_call(trap, site);
        }
        let code = self.assembler.finish()?;
        Ok(Piece {
            code,
            call_sites: self.call_sites,
        })
    }

    /// `push rbp; mov rbp, rsp; sub rsp, кадр` — с пробами стека, если кадр больше страницы.
    fn emit_prologue(&mut self) {
        let assembler = &mut self.assembler;
        assembler.push(Register::Rbp);
        assembler.move_register(Width::Quad, Register::Rbp, Register::Rsp);
        let mut remaining = self.frame_size;
        while remaining > PAGE_SIZE {
            assembler.arithmetic_immediate(
                ArithmeticOperation::Subtract,
                Width::Quad,
                Register::Rsp,
                PAGE_SIZE as i32,
            );
            assembler.arithmetic_immediate(
                ArithmeticOperation::Or,
                Width::Quad,
                Memory::at(Register::Rsp, 0),
                0,
            );
            remaining -= PAGE_SIZE;
        }
        if remaining > 0 {
            assembler.arithmetic_immediate(
                ArithmeticOperation::Subtract,
                Width::Quad,
                Register::Rsp,
                remaining as i32,
            );
        }
    }

    fn emit_epilogue(&mut self) {
        self.assembler
            .move_register(Width::Quad, Register::Rsp, Register::Rbp);
        self.assembler.pop(Register::Rbp);
        self.assembler.return_from_function();
    }

    // ----- Ячейки -----

    fn home(&self, value: ValueId) -> GenerationResult<Memory> {
        self.homes[value.0]
            .map(|offset| Memory::at(Register::Rbp, offset))
            .ok_or_else(|| format!("v{} has no place", value.0))
    }

    fn load(&mut self, register: Register, value: ValueId) -> GenerationResult<()> {
        let home = self.home(value)?;
        self.assembler.load(Width::Quad, register, home);
        Ok(())
    }

    fn store(&mut self, value: ValueId, register: Register) -> GenerationResult<()> {
        let home = self.home(value)?;
        self.assembler.store(Width::Quad, home, register);
        Ok(())
    }

    /// Расширяет младшие биты регистра до 64 по типу (знаком или нулями).
    fn normalize(&mut self, register: Register, integer: IntegerType) {
        let width = Width::of_bits(integer.bits).expect("checked in class_of");
        if width == Width::Quad {
            return;
        }
        if integer.is_signed {
            self.assembler.sign_extend(width, register, register);
        } else {
            self.assembler.zero_extend(width, register, register);
        }
    }

    /// Остановка, если выполнено условие флагов.
    fn trap_if(&mut self, condition: Condition, trap: RuntimeTrap) {
        let label = self.assembler.new_label();
        self.assembler.jump_if(condition, label);
        let site = self.program.site(self.position);
        self.traps.push((label, trap, site));
    }

    /// Вызов `flick_runtime_trap(код, место, кадр)`; не возвращается.
    fn emit_trap_call(&mut self, trap: RuntimeTrap, site: u32) {
        let registers = self.program.convention.argument_registers();
        self.assembler.move_immediate(registers[0], trap as i64);
        self.assembler.move_immediate(registers[1], i64::from(site));
        self.assembler
            .move_register(Width::Quad, registers[2], Register::Rbp);
        let handler = self.program.external(TRAP_HANDLER_NAME);
        self.assembler.call_indirect(Memory::symbol(handler, 0));
        self.assembler.undefined_instruction();
    }

    // ----- Команды -----

    fn generate_operation(
        &mut self,
        result: ValueId,
        operation: &Operation,
    ) -> GenerationResult<()> {
        match operation {
            Operation::Constant(constant) => self.generate_constant(result, constant),
            Operation::Unary { operator, operand } => {
                self.generate_unary(result, *operator, *operand)
            }
            Operation::Binary {
                operator,
                mode,
                left,
                right,
            } => self.generate_binary(result, *operator, *mode, *left, *right),
            Operation::Compare {
                comparison,
                left,
                right,
            } => self.generate_compare(result, *comparison, *left, *right),
            Operation::Convert { value, mode } => self.generate_conversion(result, *value, *mode),
            Operation::Select {
                condition,
                if_true,
                if_false,
            } => {
                if self.classes[result.0] == ValueClass::Unit {
                    return Ok(());
                }
                self.load(Register::Rax, *if_false)?;
                self.load(Register::Rcx, *if_true)?;
                let condition = self.home(*condition)?;
                self.assembler.arithmetic_immediate(
                    ArithmeticOperation::Compare,
                    Width::Byte,
                    condition,
                    0,
                );
                self.assembler.conditional_move(
                    Condition::NotEqual,
                    Width::Quad,
                    Register::Rax,
                    Register::Rcx,
                );
                self.store(result, Register::Rax)
            }
            Operation::Call {
                function,
                arguments,
            } => self.generate_call(result, *function, arguments),
            other => Err(format!(
                "the operation `{}` is not supported yet",
                operation_name(other)
            )),
        }
    }

    fn generate_constant(&mut self, result: ValueId, constant: &Constant) -> GenerationResult<()> {
        let bits: i64 = match (constant, self.classes[result.0]) {
            (Constant::Unit, _) | (_, ValueClass::Unit) => return Ok(()),
            (Constant::Boolean(value), _) => i64::from(*value),
            (Constant::Integer(value), ValueClass::Integer(integer)) => {
                // В ячейке — 64 бита, расширенные по типу; `u64` больше `i64::MAX` — те же биты.
                let wrapped = integer.wrap(*value);
                if integer.bits == 64 && !integer.is_signed {
                    wrapped as u64 as i64
                } else {
                    wrapped as i64
                }
            }
            (Constant::Float(value), ValueClass::Float32) => i64::from((*value as f32).to_bits()),
            (Constant::Float(value), ValueClass::Float64) => value.to_bits() as i64,
            (constant, class) => {
                return Err(format!("a constant {constant:?} of class {class:?}"));
            }
        };
        let home = self.home(result)?;
        match i32::try_from(bits) {
            Ok(short) => self.assembler.store_immediate(Width::Quad, home, short),
            Err(_) => {
                self.assembler.move_immediate(Register::Rax, bits);
                self.assembler.store(Width::Quad, home, Register::Rax);
            }
        }
        Ok(())
    }

    fn generate_unary(
        &mut self,
        result: ValueId,
        operator: UnaryOperator,
        operand: ValueId,
    ) -> GenerationResult<()> {
        self.load(Register::Rax, operand)?;
        match (operator, self.classes[result.0]) {
            (UnaryOperator::Negate, ValueClass::Integer(integer)) => {
                if integer.is_signed {
                    self.assembler
                        .unary(UnaryOperation::Negate, Width::Quad, Register::Rax);
                    if integer.bits == 64 {
                        self.trap_if(Condition::Overflow, RuntimeTrap::Overflow);
                    } else {
                        self.check_fits(Register::Rax, integer);
                    }
                } else {
                    // `-x` без знака помещается, только если `x` — ноль.
                    self.assembler
                        .test(Width::Quad, Register::Rax, Register::Rax);
                    self.trap_if(Condition::NotEqual, RuntimeTrap::Overflow);
                }
            }
            (UnaryOperator::BitwiseNot, ValueClass::Integer(integer)) => {
                self.assembler
                    .unary(UnaryOperation::Not, Width::Quad, Register::Rax);
                self.normalize(Register::Rax, integer);
            }
            (UnaryOperator::LogicalNot, ValueClass::Boolean) => {
                self.assembler.arithmetic_immediate(
                    ArithmeticOperation::Xor,
                    Width::Double,
                    Register::Rax,
                    1,
                );
            }
            (operator, class) => {
                return Err(format!(
                    "`{operator:?}` of class {class:?} is not supported yet"
                ));
            }
        }
        self.store(result, Register::Rax)
    }

    /// Остановка «переполнение», если 64-битное число в регистре не помещается в тип
    /// (не равно расширению своих младших битов). Портит `r11`.
    fn check_fits(&mut self, register: Register, integer: IntegerType) {
        self.assembler
            .move_register(Width::Quad, Register::R11, register);
        self.normalize(Register::R11, integer);
        self.assembler.arithmetic(
            ArithmeticOperation::Compare,
            Width::Quad,
            Register::R11,
            register,
        );
        self.trap_if(Condition::NotEqual, RuntimeTrap::Overflow);
    }

    fn generate_binary(
        &mut self,
        result: ValueId,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<()> {
        let integer = match self.classes[left.0] {
            ValueClass::Integer(integer) => integer,
            // `boolean` в побитовых действиях — целое из одного бита: те же команды.
            ValueClass::Boolean
                if matches!(
                    operator,
                    BinaryOperator::BitwiseAnd
                        | BinaryOperator::BitwiseOr
                        | BinaryOperator::BitwiseXor
                ) =>
            {
                IntegerType::UINT8
            }
            class => {
                return Err(format!(
                    "arithmetic on class {class:?} is not supported yet"
                ));
            }
        };
        self.load(Register::Rax, left)?;
        self.load(Register::Rcx, right)?;
        match operator {
            BinaryOperator::Add | BinaryOperator::Subtract | BinaryOperator::Multiply => {
                self.generate_overflowing(operator, mode, integer)?;
            }
            BinaryOperator::Divide | BinaryOperator::Remainder => {
                self.generate_division(operator, integer);
            }
            BinaryOperator::BitwiseAnd | BinaryOperator::BitwiseOr | BinaryOperator::BitwiseXor => {
                let operation = match operator {
                    BinaryOperator::BitwiseAnd => ArithmeticOperation::And,
                    BinaryOperator::BitwiseOr => ArithmeticOperation::Or,
                    _ => ArithmeticOperation::Xor,
                };
                self.assembler
                    .arithmetic(operation, Width::Quad, Register::Rax, Register::Rcx);
            }
            BinaryOperator::ShiftLeft | BinaryOperator::ShiftRight => {
                // Величина сдвига — любое целое; отрицательная как число без знака огромна.
                self.assembler.arithmetic_immediate(
                    ArithmeticOperation::Compare,
                    Width::Quad,
                    Register::Rcx,
                    integer.bits as i32,
                );
                self.trap_if(Condition::AboveOrEqual, RuntimeTrap::ShiftTooLarge);
                let shift = match (operator, integer.is_signed) {
                    (BinaryOperator::ShiftLeft, _) => ShiftOperation::ShiftLeft,
                    (_, true) => ShiftOperation::ShiftRightArithmetic,
                    (_, false) => ShiftOperation::ShiftRightLogical,
                };
                self.assembler.shift(shift, Width::Quad, Register::Rax);
                self.normalize(Register::Rax, integer);
            }
        }
        self.store(result, Register::Rax)
    }

    /// `+ − ×` над `rax` и `rcx`; результат — в `rax`.
    fn generate_overflowing(
        &mut self,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        integer: IntegerType,
    ) -> GenerationResult<()> {
        let is_wide = integer.bits == 64;
        let unsigned_wide_multiply =
            operator == BinaryOperator::Multiply && is_wide && !integer.is_signed;
        // Насыщение 64-битного: границу выбирают по знакам операндов — до действия.
        if mode == ArithmeticMode::Saturating && is_wide {
            self.saturation_bound_wide(operator, integer);
        }
        match operator {
            BinaryOperator::Add => self.assembler.arithmetic(
                ArithmeticOperation::Add,
                Width::Quad,
                Register::Rax,
                Register::Rcx,
            ),
            BinaryOperator::Subtract => self.assembler.arithmetic(
                ArithmeticOperation::Subtract,
                Width::Quad,
                Register::Rax,
                Register::Rcx,
            ),
            _ if unsigned_wide_multiply => {
                // `mul`: OF — если старшая половина произведения не нулевая.
                self.assembler
                    .unary(UnaryOperation::MultiplyUnsigned, Width::Quad, Register::Rcx);
            }
            _ => self
                .assembler
                .multiply(Width::Quad, Register::Rax, Register::Rcx),
        }
        // Флаг переполнения 64-битного действия.
        let wide_overflow = match (operator, integer.is_signed) {
            (BinaryOperator::Add | BinaryOperator::Subtract, false) => Condition::Below,
            _ => Condition::Overflow,
        };
        match mode {
            ArithmeticMode::Wrapping => self.normalize(Register::Rax, integer),
            ArithmeticMode::Checked if is_wide => {
                self.trap_if(wide_overflow, RuntimeTrap::Overflow);
            }
            ArithmeticMode::Checked => self.check_fits(Register::Rax, integer),
            ArithmeticMode::Saturating if is_wide => {
                // Граница — в `r10`; берётся, если было переполнение.
                self.assembler.conditional_move(
                    wide_overflow,
                    Width::Quad,
                    Register::Rax,
                    Register::R10,
                );
            }
            ArithmeticMode::Saturating => self.saturate_narrow(operator, integer),
            ArithmeticMode::Optional(_) => {
                return Err(
                    "`…Checked` arithmetic (an `Option` result) is not supported yet".to_string(),
                );
            }
        }
        Ok(())
    }

    /// Граница насыщения 64-битного действия — в `r10` (по `rax` и `rcx` до действия).
    fn saturation_bound_wide(&mut self, operator: BinaryOperator, integer: IntegerType) {
        let assembler = &mut self.assembler;
        if !integer.is_signed {
            let bound = if operator == BinaryOperator::Subtract {
                0
            } else {
                -1
            };
            assembler.move_immediate(Register::R10, bound);
            return;
        }
        // Вверх: сложение с неотрицательным, вычитание отрицательного, произведение чисел
        // одного знака. `r10 = i64::MAX + (вниз ? 1 : 0)` — то есть MAX или MIN.
        let goes_down = match operator {
            BinaryOperator::Add => {
                assembler.move_register(Width::Quad, Register::R10, Register::Rcx);
                Register::R10
            }
            BinaryOperator::Subtract => {
                assembler.move_register(Width::Quad, Register::R10, Register::Rcx);
                assembler.unary(UnaryOperation::Not, Width::Quad, Register::R10);
                Register::R10
            }
            _ => {
                assembler.move_register(Width::Quad, Register::R10, Register::Rax);
                assembler.arithmetic(
                    ArithmeticOperation::Xor,
                    Width::Quad,
                    Register::R10,
                    Register::Rcx,
                );
                Register::R10
            }
        };
        // Знаковый бит → 0 или 1.
        assembler.shift_immediate(
            ShiftOperation::ShiftRightLogical,
            Width::Quad,
            goes_down,
            63,
        );
        assembler.move_immediate(Register::R11, i64::MAX);
        assembler.arithmetic(
            ArithmeticOperation::Add,
            Width::Quad,
            Register::R10,
            Register::R11,
        );
    }

    /// Насыщение узкого типа: 64-битный результат в `rax` точный (у `u32 × u32` — точный
    /// как число без знака), его зажимают в границы типа.
    fn saturate_narrow(&mut self, operator: BinaryOperator, integer: IntegerType) {
        let assembler = &mut self.assembler;
        if integer.is_signed {
            assembler.move_immediate(Register::R11, integer.maximum() as i64);
            assembler.arithmetic(
                ArithmeticOperation::Compare,
                Width::Quad,
                Register::Rax,
                Register::R11,
            );
            assembler.conditional_move(
                Condition::Greater,
                Width::Quad,
                Register::Rax,
                Register::R11,
            );
            assembler.move_immediate(Register::R11, integer.minimum() as i64);
            assembler.arithmetic(
                ArithmeticOperation::Compare,
                Width::Quad,
                Register::Rax,
                Register::R11,
            );
            assembler.conditional_move(Condition::Less, Width::Quad, Register::Rax, Register::R11);
        } else if operator == BinaryOperator::Subtract {
            // Ниже нуля — ноль.
            assembler.arithmetic(
                ArithmeticOperation::Xor,
                Width::Double,
                Register::R11,
                Register::R11,
            );
            assembler.test(Width::Quad, Register::Rax, Register::Rax);
            assembler.conditional_move(Condition::Sign, Width::Quad, Register::Rax, Register::R11);
        } else {
            assembler.move_immediate(Register::R11, integer.maximum() as i64);
            assembler.arithmetic(
                ArithmeticOperation::Compare,
                Width::Quad,
                Register::Rax,
                Register::R11,
            );
            assembler.conditional_move(Condition::Above, Width::Quad, Register::Rax, Register::R11);
        }
    }

    /// `/` и `%` над `rax` и `rcx`; результат — в `rax`.
    fn generate_division(&mut self, operator: BinaryOperator, integer: IntegerType) {
        self.assembler
            .test(Width::Quad, Register::Rcx, Register::Rcx);
        self.trap_if(Condition::Equal, RuntimeTrap::DivisionByZero);
        if !integer.is_signed {
            self.assembler.arithmetic(
                ArithmeticOperation::Xor,
                Width::Double,
                Register::Rdx,
                Register::Rdx,
            );
            self.assembler
                .unary(UnaryOperation::DivideUnsigned, Width::Quad, Register::Rcx);
        } else if operator == BinaryOperator::Remainder {
            // `x % -1 == 0`; делитель 1 даёт тот же ответ без особого случая процессора
            // (`i64::MIN % -1` — исключение).
            self.assembler.arithmetic_immediate(
                ArithmeticOperation::Compare,
                Width::Quad,
                Register::Rcx,
                -1,
            );
            self.assembler.move_immediate(Register::Rdx, 1);
            self.assembler.conditional_move(
                Condition::Equal,
                Width::Quad,
                Register::Rcx,
                Register::Rdx,
            );
            self.assembler.sign_extend_accumulator(Width::Quad);
            self.assembler
                .unary(UnaryOperation::DivideSigned, Width::Quad, Register::Rcx);
        } else {
            if integer.bits == 64 {
                // `i64::MIN / -1` не помещается (и процессор бы упал).
                let normal = self.assembler.new_label();
                self.assembler.arithmetic_immediate(
                    ArithmeticOperation::Compare,
                    Width::Quad,
                    Register::Rcx,
                    -1,
                );
                self.assembler.jump_if(Condition::NotEqual, normal);
                self.assembler.move_immediate(Register::Rdx, i64::MIN);
                self.assembler.arithmetic(
                    ArithmeticOperation::Compare,
                    Width::Quad,
                    Register::Rax,
                    Register::Rdx,
                );
                self.trap_if(Condition::Equal, RuntimeTrap::Overflow);
                self.assembler.bind(normal);
            }
            self.assembler.sign_extend_accumulator(Width::Quad);
            self.assembler
                .unary(UnaryOperation::DivideSigned, Width::Quad, Register::Rcx);
            if integer.bits < 64 {
                // Наименьшее / −1 узкого типа не помещается в тип.
                self.check_fits(Register::Rax, integer);
            }
        }
        if operator == BinaryOperator::Remainder {
            self.assembler
                .move_register(Width::Quad, Register::Rax, Register::Rdx);
        }
    }

    fn generate_compare(
        &mut self,
        result: ValueId,
        comparison: Comparison,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<()> {
        let is_signed = match self.classes[left.0] {
            ValueClass::Integer(integer) => integer.is_signed,
            ValueClass::Boolean | ValueClass::Address => false,
            class => {
                return Err(format!(
                    "comparison of class {class:?} is not supported yet"
                ));
            }
        };
        let condition = match (comparison, is_signed) {
            (Comparison::Equal, _) => Condition::Equal,
            (Comparison::NotEqual, _) => Condition::NotEqual,
            (Comparison::Less, true) => Condition::Less,
            (Comparison::LessOrEqual, true) => Condition::LessOrEqual,
            (Comparison::Greater, true) => Condition::Greater,
            (Comparison::GreaterOrEqual, true) => Condition::GreaterOrEqual,
            (Comparison::Less, false) => Condition::Below,
            (Comparison::LessOrEqual, false) => Condition::BelowOrEqual,
            (Comparison::Greater, false) => Condition::Above,
            (Comparison::GreaterOrEqual, false) => Condition::AboveOrEqual,
        };
        self.load(Register::Rax, left)?;
        let right = self.home(right)?;
        self.assembler.arithmetic_from(
            ArithmeticOperation::Compare,
            Width::Quad,
            Register::Rax,
            right,
        );
        self.assembler.set_condition(condition, Register::Rax);
        self.assembler
            .zero_extend(Width::Byte, Register::Rax, Register::Rax);
        self.store(result, Register::Rax)
    }

    fn generate_conversion(
        &mut self,
        result: ValueId,
        value: ValueId,
        mode: ConversionMode,
    ) -> GenerationResult<()> {
        match (self.classes[value.0], self.classes[result.0], mode) {
            // Значение помещается (проверил компилятор): расширенное по типу — то же число.
            (
                ValueClass::Integer(_) | ValueClass::Boolean,
                ValueClass::Integer(_),
                ConversionMode::Exact,
            ) => {
                self.load(Register::Rax, value)?;
                self.store(result, Register::Rax)
            }
            (ValueClass::Integer(_), ValueClass::Integer(target), ConversionMode::Wrapping) => {
                self.load(Register::Rax, value)?;
                self.normalize(Register::Rax, target);
                self.store(result, Register::Rax)
            }
            (from, to, mode) => Err(format!(
                "a conversion {from:?} → {to:?} ({mode:?}) is not supported yet"
            )),
        }
    }

    /// Вызов своей функции: аргументы — в область вызова, результат — из `rax`.
    fn generate_call(
        &mut self,
        result: ValueId,
        function: FunctionId,
        arguments: &[ValueId],
    ) -> GenerationResult<()> {
        let symbol = *self
            .program
            .function_symbols
            .get(&function)
            .ok_or_else(|| format!("function {} is not in the program", function.0))?;
        let mut slot = 0;
        for argument in arguments {
            if self.classes[argument.0] == ValueClass::Unit {
                continue;
            }
            self.load(Register::Rax, *argument)?;
            self.assembler.store(
                Width::Quad,
                Memory::at(Register::Rsp, slot * 8),
                Register::Rax,
            );
            slot += 1;
        }
        let site = self.program.site(self.position);
        let start = self.assembler.position();
        self.assembler.call(Symbol::Function(symbol));
        let end = self.assembler.position();
        self.call_sites.push((start, end, site));
        if self.classes[result.0] != ValueClass::Unit {
            self.store(result, Register::Rax)?;
        }
        Ok(())
    }

    // ----- Переходы -----

    fn generate_terminator(
        &mut self,
        index: usize,
        terminator: &Terminator,
    ) -> GenerationResult<()> {
        let next = self.blocks.get(index + 1).copied();
        match terminator {
            Terminator::Jump { target, arguments } => {
                self.copy_block_arguments(*target, arguments)?;
                if next != Some(self.blocks[target.0]) {
                    self.assembler.jump(self.blocks[target.0]);
                }
            }
            Terminator::Branch {
                condition,
                if_true,
                if_false,
            } => {
                let condition = self.home(*condition)?;
                self.assembler.arithmetic_immediate(
                    ArithmeticOperation::Compare,
                    Width::Byte,
                    condition,
                    0,
                );
                let (if_true, if_false) = (self.blocks[if_true.0], self.blocks[if_false.0]);
                if next == Some(if_true) {
                    self.assembler.jump_if(Condition::Equal, if_false);
                } else {
                    self.assembler.jump_if(Condition::NotEqual, if_true);
                    if next != Some(if_false) {
                        self.assembler.jump(if_false);
                    }
                }
            }
            Terminator::Return(value) => {
                if let Some(value) = value
                    && self.classes[value.0] != ValueClass::Unit
                {
                    self.load(Register::Rax, *value)?;
                }
                self.emit_epilogue();
            }
            Terminator::Unreachable => {
                let site = self.program.site(self.position);
                self.emit_trap_call(RuntimeTrap::UnreachableReached, site);
            }
            Terminator::Trap(code) => {
                let trap = match code {
                    TrapCode::IterationLimitExceeded => RuntimeTrap::IterationLimitExceeded,
                    TrapCode::BitFieldOverflow => RuntimeTrap::BitFieldOverflow,
                    TrapCode::ExpectationFailed => RuntimeTrap::ExpectationFailed,
                    TrapCode::DeviceAccessOutOfBounds => RuntimeTrap::DeviceAccessOutOfBounds,
                    TrapCode::PointOutsideTexture => RuntimeTrap::PointOutsideTexture,
                    TrapCode::RegionFull => RuntimeTrap::RegionFull,
                    TrapCode::SplitLengthsDiffer => RuntimeTrap::SplitLengthsDiffer,
                };
                let site = self.program.site(self.position);
                self.emit_trap_call(trap, site);
            }
        }
        Ok(())
    }

    /// Аргументы перехода — в параметры блока, все сразу: сначала все читаются, потом все
    /// пишутся (иначе `jump b(y, x)` записал бы новое `x` раньше, чем прочитал старое).
    fn copy_block_arguments(
        &mut self,
        target: BlockId,
        arguments: &[ValueId],
    ) -> GenerationResult<()> {
        let parameters = &self.function.blocks[target.0].parameters;
        let moves: Vec<(ValueId, ValueId)> = arguments
            .iter()
            .zip(parameters)
            .filter(|(argument, parameter)| {
                argument != parameter && self.classes[parameter.0] != ValueClass::Unit
            })
            .map(|(argument, parameter)| (*argument, *parameter))
            .collect();
        if moves.len() <= COPY_REGISTERS.len() {
            for ((argument, _), register) in moves.iter().zip(COPY_REGISTERS) {
                self.load(register, *argument)?;
            }
            for ((_, parameter), register) in moves.iter().zip(COPY_REGISTERS) {
                self.store(*parameter, register)?;
            }
        } else {
            for (argument, _) in &moves {
                let home = self.home(*argument)?;
                self.assembler.push_memory(home);
            }
            for (_, parameter) in moves.iter().rev() {
                let home = self.home(*parameter)?;
                self.assembler.pop_memory(home);
            }
        }
        Ok(())
    }
}

/// Имя команды IR для сообщений (`Operation::Load { .. }` → `Load`).
fn operation_name(operation: &Operation) -> String {
    let text = format!("{operation:?}");
    text.split([' ', '(', '{'])
        .next()
        .unwrap_or_default()
        .to_string()
}

// ----- Вход -----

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

/// Переходник входа: `extern "C" fn(аргументы: *const u64, результат: *mut u64)`.
/// Аргументы — по слову (у текста — два: адрес байтов и их число); `float32` приходит и
/// уходит как `float64`.
fn generate_entry(
    program: &mut ProgramState,
    function: &Function,
    symbol: u32,
) -> GenerationResult<Piece> {
    let convention = program.convention;
    let mut assembler = Assembler::new();
    let parameters: Vec<ValueClass> = function
        .parameters
        .iter()
        .map(|parameter| class_of(function.value_type(*parameter)))
        .collect::<GenerationResult<Vec<_>>>()
        .map_err(|_| {
            "only numbers and booleans can be passed to a function started from outside".to_string()
        })?;
    let result = class_of(&function.return_type)
        .map_err(|_| "only numbers and booleans can be returned to the outside".to_string())?;
    // Кадр: [область вызова][адрес аргументов][адрес результата][xmm6–xmm15 у Windows].
    let call_area = (8 * parameters.len() as u32)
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
    let frame = (call_area + 16 + 16 * saved_vectors + 8).next_multiple_of(16) + 8;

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
    let registers = convention.argument_registers();
    let (arguments, results) = (registers[0], registers[1]);
    assembler.store(Width::Quad, Memory::at(Register::Rsp, pointers), arguments);
    assembler.store(
        Width::Quad,
        Memory::at(Register::Rsp, pointers + 8),
        results,
    );

    let mut slot = 0;
    for (index, class) in parameters.iter().enumerate() {
        let source = Memory::at(Register::R10, 8 * index as i32);
        assembler.load(
            Width::Quad,
            Register::R10,
            Memory::at(Register::Rsp, pointers),
        );
        match class {
            ValueClass::Unit => continue,
            ValueClass::Float32 => {
                assembler.load_float(FloatKind::Double, VectorRegister(0), source);
                assembler.convert_float(FloatKind::Double, VectorRegister(0), VectorRegister(0));
                assembler.move_from_vector(Width::Double, Register::Rax, VectorRegister(0));
            }
            // Целые приходят расширенными до 64 бит по типу — как и лежат в ячейках.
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
    assembler.load(
        Width::Quad,
        Register::Rcx,
        Memory::at(Register::Rsp, pointers + 8),
    );
    match result {
        ValueClass::Unit => {}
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
    for number in 0..saved_vectors {
        assembler.load_vector(
            VectorRegister(6 + number as u8),
            Memory::at(Register::Rsp, vector_saves + 16 * number as i32),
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
    Ok(Piece {
        code: assembler.finish()?,
        call_sites: Vec::new(),
    })
}
