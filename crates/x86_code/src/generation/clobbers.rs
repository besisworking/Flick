//! Рабочие регистры `rsi`, `rdi` и `r11` тоже держат значения — там, где их не трогает код.
//!
//! Команды пишут рабочие регистры по ходу дела: `rsi` и `rdi` — адреса копий составных
//! значений, `r11` — большие числа и проверки узких типов. Значение получает рабочий
//! регистр, только если ни одно место на его отрезках этот регистр не пишет (свой результат
//! место писать может). Здесь — какие рабочие регистры пишет код каждого места функции.
//! Частые простые команды (целые действия, сравнения, выбор, чтение и запись чисел, адреса
//! элементов, переходы с простыми аргументами) их не трогают или трогают только `r11`;
//! остальные (вызовы, составные значения, тексты, атомарные действия...) считаются
//! пишущими все три.
//!
//! Таблицу проверяет вывод: сборщик замечает каждый записанный регистр, и запись рабочего
//! регистра, которой нет в таблице, — ошибка таблицы. В отладочной сборке она останавливает
//! компилятор (так её находят тесты), иначе место получает и эти регистры, а функция
//! раскладывается и выводится заново.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Constant, ConversionMode, DataLayout, Function, IrType,
    MathFunction, Operation, Terminator, UnaryOperator, ValueId,
};

use super::ValueClass;
use crate::encoding::Register;

/// Рабочие регистры, которые могут держать значения (бит в маске — место в этом списке).
pub(super) const SCRATCH_ALLOCATABLE: [Register; 3] = [Register::Rsi, Register::Rdi, Register::R11];

const R11: u8 = 0b100;
/// Все три рабочих регистра.
pub(super) const ALL_SCRATCH: u8 = 0b111;

/// Бит рабочего регистра в маске (0 — регистр не рабочий из `SCRATCH_ALLOCATABLE`).
pub(super) fn scratch_bit(register: Register) -> u8 {
    SCRATCH_ALLOCATABLE
        .iter()
        .position(|scratch| *scratch == register)
        .map_or(0, |place| 1 << place)
}

/// Рабочие регистры среди записанных (биты по номерам регистров, как у сборщика).
pub(super) fn scratch_of_written(written: u16) -> u8 {
    SCRATCH_ALLOCATABLE
        .iter()
        .enumerate()
        .filter(|(_, register)| written & (1 << register.number()) != 0)
        .fold(0, |mask, (place, _)| mask | 1 << place)
}

/// Что известно о функции до раскладки.
pub(super) struct Inputs<'a> {
    pub(super) function: &'a Function,
    pub(super) layout: &'a DataLayout,
    pub(super) classes: &'a [ValueClass],
    /// Целые и `boolean`-константы (число — прямо в команде).
    pub(super) constants: &'a [Option<i64>],
    /// Сравнения, слитые с ветвлением или выбором после них.
    pub(super) fused: &'a [bool],
    /// Адреса элементов, слитые с чтением или записью после них.
    pub(super) folded: &'a [Option<(ValueId, ValueId, bool)>],
    /// Произведения, которые выводит сложение после них.
    pub(super) scaled: &'a [Option<(ValueId, u8)>],
}

/// Маска рабочих регистров, которые пишет код каждого места (номера мест — как у
/// `live_intervals`: вход блока, его команды, его переход).
pub(super) fn position_clobbers(inputs: &Inputs) -> Vec<u8> {
    let function = inputs.function;
    let mut clobbers = Vec::new();
    for block in &function.blocks {
        // Вход блока: кода нет.
        clobbers.push(0);
        let first = clobbers.len();
        for instruction in &block.instructions {
            clobbers.push(instruction_clobbers(
                inputs,
                instruction.result,
                &instruction.operation,
            ));
        }
        clobbers.push(terminator_clobbers(inputs, &block.terminator));
        // Слитое сравнение и слитый адрес выводятся там, где их берут (следующая команда
        // или переход блока), но их операнды живы только до своего места: место получает
        // рабочие регистры того, кто его берёт (и место между ними — тоже).
        for (number, instruction) in block.instructions.iter().enumerate().rev() {
            let result = instruction.result.0;
            if !inputs.fused[result]
                && inputs.folded[result].is_none()
                && inputs.scaled[result].is_none()
            {
                continue;
            }
            let at = first + number;
            let user = (number + 1..block.instructions.len())
                .find(|later| {
                    block.instructions[*later]
                        .operation
                        .operands()
                        .contains(&instruction.result)
                })
                .map_or(first + block.instructions.len(), |later| first + later);
            let mask = clobbers[at..=user]
                .iter()
                .fold(0, |mask, clobber| mask | clobber);
            for clobber in &mut clobbers[at..=user] {
                *clobber |= mask;
            }
        }
    }
    clobbers
}

/// Число, которое не помещается в 32-битное поле команды: его кладут в `r11`.
fn is_long_constant(inputs: &Inputs, value: ValueId) -> bool {
    inputs.constants[value.0].is_some_and(|bits| i32::try_from(bits).is_err())
}

/// Рабочие регистры слитого сравнения (`cmp` с числом — через `r11`, если оно длинное).
fn compare_clobbers(inputs: &Inputs, condition: ValueId) -> u8 {
    let compare = inputs
        .function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .find(|instruction| instruction.result == condition);
    match compare.map(|instruction| &instruction.operation) {
        Some(Operation::Compare { left, right, .. }) => match inputs.classes[left.0] {
            ValueClass::Integer(_) | ValueClass::Boolean | ValueClass::Address => {
                if is_long_constant(inputs, *left) || is_long_constant(inputs, *right) {
                    R11
                } else {
                    0
                }
            }
            ValueClass::Float32 | ValueClass::Float64 => 0,
            _ => ALL_SCRATCH,
        },
        // `branch (not (a < b))`: то же сравнение с обратным условием.
        Some(Operation::Unary {
            operator: UnaryOperator::LogicalNot,
            operand,
        }) if inputs.fused[operand.0] => compare_clobbers(inputs, *operand),
        _ => ALL_SCRATCH,
    }
}

fn instruction_clobbers(inputs: &Inputs, result: ValueId, operation: &Operation) -> u8 {
    let classes = inputs.classes;
    let is_simple = |class: ValueClass| {
        matches!(
            class,
            ValueClass::Integer(_)
                | ValueClass::Boolean
                | ValueClass::Address
                | ValueClass::Float32
                | ValueClass::Float64
                | ValueClass::Unit
        )
    };
    match operation {
        Operation::Constant(Constant::Text(_)) => ALL_SCRATCH,
        Operation::Constant(_) => 0,
        Operation::Unary { operator, .. } => match (operator, classes[result.0]) {
            (UnaryOperator::Negate | UnaryOperator::BitwiseNot, ValueClass::Integer(_))
            | (UnaryOperator::LogicalNot, ValueClass::Boolean)
            | (UnaryOperator::Negate, ValueClass::Float32 | ValueClass::Float64) => 0,
            _ => ALL_SCRATCH,
        },
        Operation::Binary {
            operator,
            mode,
            left,
            right,
        } => {
            let integer = match classes[left.0] {
                ValueClass::Integer(integer) => integer,
                ValueClass::Boolean => intermediate_representation::IntegerType::UINT8,
                _ => return ALL_SCRATCH,
            };
            if !matches!(mode, ArithmeticMode::Checked | ArithmeticMode::Wrapping) {
                return ALL_SCRATCH;
            }
            let mut mask = 0;
            // Длинное число — через `r11`; остаток от деления со знаком на степень двойки —
            // маской в `r11`.
            if is_long_constant(inputs, *left) || is_long_constant(inputs, *right) {
                mask |= R11;
            }
            if *operator == BinaryOperator::Remainder && integer.is_signed {
                mask |= R11;
            }
            mask
        }
        Operation::Compare { left, right, .. } => match classes[left.0] {
            ValueClass::Integer(_) | ValueClass::Boolean | ValueClass::Address => {
                if is_long_constant(inputs, *left) || is_long_constant(inputs, *right) {
                    R11
                } else {
                    0
                }
            }
            _ => ALL_SCRATCH,
        },
        Operation::Select { condition, .. } => match classes[result.0] {
            ValueClass::Integer(_) | ValueClass::Boolean | ValueClass::Address => {
                if inputs.fused[condition.0] {
                    compare_clobbers(inputs, *condition)
                } else {
                    0
                }
            }
            _ => ALL_SCRATCH,
        },
        Operation::Convert { value, mode } => match (mode, classes[value.0], classes[result.0]) {
            (
                ConversionMode::Exact | ConversionMode::Wrapping,
                ValueClass::Integer(_) | ValueClass::Boolean,
                ValueClass::Integer(_),
            ) => 0,
            (ConversionMode::Bits, from, to) if is_simple(from) && is_simple(to) => 0,
            // Целое со знаком (или узкое) → дробное: одна команда из регистра в регистр.
            (
                ConversionMode::Exact | ConversionMode::Nearest,
                ValueClass::Integer(from),
                ValueClass::Float32 | ValueClass::Float64,
            ) if from.bits < 64 || from.is_signed => 0,
            _ => ALL_SCRATCH,
        },
        Operation::Math {
            function,
            arguments,
        } => match (function, arguments.first().map(|first| classes[first.0])) {
            (
                MathFunction::CountOnes
                | MathFunction::LeadingZeros
                | MathFunction::TrailingZeros
                | MathFunction::Minimum
                | MathFunction::Maximum,
                Some(ValueClass::Integer(_)),
            ) => 0,
            _ => ALL_SCRATCH,
        },
        Operation::ArrayCount { .. }
        | Operation::TextByteCount { .. }
        | Operation::PointerCast { .. }
        | Operation::FieldAddress { .. }
        | Operation::StackSlot { .. } => 0,
        Operation::ArrayElementAddress { array, .. }
        | Operation::ArrayElementAddressInside { array, .. } => {
            // Размер элемента больше 32-битного числа умножается через `r11`.
            let IrType::Array(element_type) = inputs.function.value_type(*array) else {
                return ALL_SCRATCH;
            };
            if i32::try_from(inputs.layout.layout_of(element_type).size).is_ok() {
                0
            } else {
                R11
            }
        }
        Operation::ReadBytes { .. } | Operation::WriteBytes { .. } => 0,
        Operation::Load { .. } if is_simple(classes[result.0]) => 0,
        Operation::Store { value, .. } if is_simple(classes[value.0]) => 0,
        Operation::ExtractField { .. }
            if is_simple(classes[result.0]) || classes[result.0] == ValueClass::Composite =>
        {
            0
        }
        _ => ALL_SCRATCH,
    }
}

fn terminator_clobbers(inputs: &Inputs, terminator: &Terminator) -> u8 {
    let function = inputs.function;
    // Пересылки в параметры блока: составные копируются через `rsi` и `rdi`.
    let moves = |target: usize, arguments: &[ValueId]| {
        let copies_composite = arguments
            .iter()
            .zip(&function.blocks[target].parameters)
            .any(|(argument, parameter)| {
                argument != parameter && inputs.classes[parameter.0] == ValueClass::Composite
            });
        if copies_composite { ALL_SCRATCH } else { 0 }
    };
    match terminator {
        Terminator::Jump { target, arguments } => moves(target.0, arguments),
        Terminator::Branch {
            condition,
            if_true,
            if_false,
        } => {
            let mut mask = if inputs.fused[condition.0] {
                compare_clobbers(inputs, *condition)
            } else {
                0
            };
            // Пересылки обратного перехода цикла могут стоять перед сравнением.
            for edge in [if_true, if_false] {
                if let Terminator::Jump { target, arguments } = &function.blocks[edge.0].terminator
                {
                    mask |= moves(target.0, arguments);
                }
            }
            mask
        }
        Terminator::Return(Some(value)) => match inputs.classes[value.0] {
            ValueClass::Composite => ALL_SCRATCH,
            _ => 0,
        },
        Terminator::Return(None) => 0,
        Terminator::Unreachable | Terminator::Trap(_) => ALL_SCRATCH,
    }
}
