//! Свёртка констант: операции над известными заранее значениями вычисляются при компиляции.
//!
//! Правила вычисления — те же, что у интерпретатора (`intermediate_representation::arithmetic`),
//! поэтому результат не может разойтись. Операция, которая остановила бы программу
//! (`200 + 100` в `uint8`), не сворачивается: остановка должна случиться во время работы.
//!
//! Здесь же `branch` с известным условием или с веткой в `unreachable` становится `jump`.

use std::collections::HashMap;

use intermediate_representation::arithmetic::{self, Number};
use intermediate_representation::{
    ArithmeticMode, BlockId, Comparison, Constant, ConversionMode, Function, IrType, Operation,
    Terminator, UnaryOperator, ValueId,
};

/// Возвращает `true`, если что-то изменилось.
pub fn fold_constants(function: &mut Function) -> bool {
    let mut constants: HashMap<ValueId, Constant> = HashMap::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            if let Operation::Constant(constant) = &instruction.operation {
                constants.insert(instruction.result, constant.clone());
            }
        }
    }

    let mut is_changed = false;
    // Новые константы сразу участвуют в следующих свёртках; блоки идут в порядке, где
    // определения стоят раньше использований (кроме параметров циклов).
    for block_index in 0..function.blocks.len() {
        for instruction_index in 0..function.blocks[block_index].instructions.len() {
            let instruction = &function.blocks[block_index].instructions[instruction_index];
            if matches!(instruction.operation, Operation::Constant(_)) {
                continue;
            }
            let result_type = function.value_type(instruction.result).clone();
            let Some(folded) = fold(function, &instruction.operation, &result_type, &constants)
            else {
                continue;
            };
            let result = instruction.result;
            constants.insert(result, folded.clone());
            function.blocks[block_index].instructions[instruction_index].operation =
                Operation::Constant(folded);
            is_changed = true;
        }
        let Terminator::Branch {
            condition,
            if_true,
            if_false,
        } = function.blocks[block_index].terminator
        else {
            continue;
        };
        // Ветка, ведущая в `unreachable`, по обещанию компилятора не выбирается никогда
        // (например, проверка последнего варианта полного `match`): переход идёт сразу в другую.
        let is_unreachable = |block: BlockId| {
            let block = &function.blocks[block.0];
            block.instructions.is_empty() && matches!(block.terminator, Terminator::Unreachable)
        };
        let target = match constants.get(&condition) {
            Some(Constant::Boolean(true)) => Some(if_true),
            Some(Constant::Boolean(false)) => Some(if_false),
            _ if is_unreachable(if_false) => Some(if_true),
            _ if is_unreachable(if_true) => Some(if_false),
            _ => None,
        };
        if let Some(target) = target {
            function.blocks[block_index].terminator = Terminator::Jump {
                target,
                arguments: Vec::new(),
            };
            is_changed = true;
        }
    }
    is_changed
}

fn number(constant: &Constant) -> Option<Number> {
    match constant {
        Constant::Integer(value) => Some(Number::Integer(*value)),
        Constant::Float(value) => Some(Number::Float(*value)),
        _ => None,
    }
}

fn constant_of(number: Number) -> Constant {
    match number {
        Number::Integer(value) => Constant::Integer(value),
        Number::Float(value) => Constant::Float(value),
    }
}

fn fold(
    function: &Function,
    operation: &Operation,
    result_type: &IrType,
    constants: &HashMap<ValueId, Constant>,
) -> Option<Constant> {
    match operation {
        Operation::Select {
            condition,
            if_true,
            if_false,
        } => match constants.get(condition)? {
            Constant::Boolean(true) => constants.get(if_true).cloned(),
            Constant::Boolean(false) => constants.get(if_false).cloned(),
            _ => None,
        },
        Operation::Unary { operator, operand } => {
            match (operator, constants.get(operand)?, result_type) {
                (UnaryOperator::LogicalNot, Constant::Boolean(value), _) => {
                    Some(Constant::Boolean(!value))
                }
                (_, Constant::Integer(value), IrType::Integer(integer)) => {
                    arithmetic::integer_unary(*operator, *value, *integer)
                        .ok()
                        .map(Constant::Integer)
                }
                (UnaryOperator::Negate, Constant::Float(value), _) => Some(Constant::Float(-value)),
                _ => None,
            }
        }
        Operation::Binary {
            operator,
            mode,
            left,
            right,
        } => match (
            constants.get(left)?,
            constants.get(right)?,
            function.value_type(*left),
        ) {
            (Constant::Integer(left), Constant::Integer(right), IrType::Integer(integer)) => {
                // `Optional` даёт вариант `Option`; его свёртка — отдельная задача.
                if matches!(mode, ArithmeticMode::Optional(_)) {
                    return None;
                }
                arithmetic::integer_binary(*operator, *mode, *left, *right, *integer)
                    .ok()
                    .flatten()
                    .map(Constant::Integer)
            }
            (Constant::Float(left), Constant::Float(right), float_type) => {
                // Значения констант `float32` уже округлены при чтении; округляем так же.
                let left = arithmetic::round_float(float_type, *left);
                let right = arithmetic::round_float(float_type, *right);
                arithmetic::float_binary(*operator, left, right, float_type).map(Constant::Float)
            }
            _ => None,
        },
        Operation::Compare {
            comparison,
            left,
            right,
        } => {
            let left_type = function.value_type(*left);
            let result = match (constants.get(left)?, constants.get(right)?) {
                (Constant::Integer(left), Constant::Integer(right)) => {
                    arithmetic::compare_ordered(*comparison, left, right)
                }
                (Constant::Float(left), Constant::Float(right)) => arithmetic::compare_ordered(
                    *comparison,
                    arithmetic::round_float(left_type, *left),
                    arithmetic::round_float(left_type, *right),
                ),
                (Constant::Boolean(left), Constant::Boolean(right)) => match comparison {
                    Comparison::Equal => left == right,
                    Comparison::NotEqual => left != right,
                    _ => return None,
                },
                _ => return None,
            };
            Some(Constant::Boolean(result))
        }
        Operation::Convert {
            value,
            mode: ConversionMode::Exact,
        } => {
            let source_type = function.value_type(*value);
            let mut source = number(constants.get(value)?)?;
            if let Number::Float(float) = source {
                source = Number::Float(arithmetic::round_float(source_type, float));
            }
            arithmetic::convert_number(source, source_type, result_type).map(constant_of)
        }
        _ => None,
    }
}
