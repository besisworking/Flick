//! Точный смысл операций над числами — одно место для всех, кто их вычисляет.
//!
//! Интерпретатор выполняет программу, свёртка констант вычисляет выражения заранее,
//! позже генератор кода будет сверяться с ними же. Если правила записаны в одном месте,
//! заранее вычисленный ответ не может разойтись с ответом во время работы.

use crate::{ArithmeticMode, BinaryOperator, Comparison, IntegerType, IrType, UnaryOperator};

/// Почему операция останавливает программу.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithmeticFailure {
    Overflow { operation: &'static str },
    DivisionByZero,
    ShiftTooLarge { amount: i128, bits: u32 },
}

pub fn operator_symbol(operator: BinaryOperator) -> &'static str {
    match operator {
        BinaryOperator::Add => "+",
        BinaryOperator::Subtract => "-",
        BinaryOperator::Multiply => "*",
        BinaryOperator::Divide => "/",
        BinaryOperator::Remainder => "%",
        BinaryOperator::BitwiseAnd => "&",
        BinaryOperator::BitwiseOr => "|",
        BinaryOperator::BitwiseXor => "^",
        BinaryOperator::ShiftLeft => "<<",
        BinaryOperator::ShiftRight => ">>",
    }
}

/// Операция над целыми типа `integer` в режиме `mode`.
/// `Ok(None)` бывает только в режиме `Optional`: переполнение даёт `None`.
pub fn integer_binary(
    operator: BinaryOperator,
    mode: ArithmeticMode,
    left: i128,
    right: i128,
    integer: IntegerType,
) -> Result<Option<i128>, ArithmeticFailure> {
    let exact = match operator {
        BinaryOperator::Add => left.checked_add(right),
        BinaryOperator::Subtract => left.checked_sub(right),
        BinaryOperator::Multiply => left.checked_mul(right),
        BinaryOperator::Divide | BinaryOperator::Remainder => {
            if right == 0 {
                return Err(ArithmeticFailure::DivisionByZero);
            }
            if operator == BinaryOperator::Divide {
                left.checked_div(right)
            } else {
                left.checked_rem(right)
            }
        }
        BinaryOperator::BitwiseAnd => Some(integer.wrap(left & right)),
        BinaryOperator::BitwiseOr => Some(integer.wrap(left | right)),
        BinaryOperator::BitwiseXor => Some(integer.wrap(left ^ right)),
        BinaryOperator::ShiftLeft | BinaryOperator::ShiftRight => {
            if right < 0 || right >= i128::from(integer.bits) {
                return Err(ArithmeticFailure::ShiftTooLarge {
                    amount: right,
                    bits: integer.bits,
                });
            }
            // Сдвиг отбрасывает вышедшие биты; проверяется только величина сдвига.
            Some(if operator == BinaryOperator::ShiftLeft {
                integer.wrap(left << right)
            } else {
                left >> right
            })
        }
    }
    // Числа до 64 бит не переполняют i128 ни при одной операции, кроме умножения 64-битных;
    // такой результат всё равно вне любого типа.
    .unwrap_or(i128::MAX);

    if integer.contains(exact) {
        return Ok(Some(exact));
    }
    match mode {
        ArithmeticMode::Checked => Err(ArithmeticFailure::Overflow {
            operation: operator_symbol(operator),
        }),
        ArithmeticMode::Wrapping => Ok(Some(integer.wrap(exact))),
        ArithmeticMode::Saturating => Ok(Some(if exact < integer.minimum() {
            integer.minimum()
        } else {
            integer.maximum()
        })),
        ArithmeticMode::Optional(_) => Ok(None),
    }
}

/// Операция над дробными числами; `None` — операция не для дробных (битовая).
pub fn float_binary(
    operator: BinaryOperator,
    left: f64,
    right: f64,
    float_type: &IrType,
) -> Option<f64> {
    let result = match operator {
        BinaryOperator::Add => left + right,
        BinaryOperator::Subtract => left - right,
        BinaryOperator::Multiply => left * right,
        BinaryOperator::Divide => left / right,
        BinaryOperator::Remainder => left % right,
        _ => return None,
    };
    Some(round_float(float_type, result))
}

/// `float32` хранит меньше знаков: после каждой операции значение округляется.
pub fn round_float(value_type: &IrType, value: f64) -> f64 {
    if *value_type == IrType::Float32 {
        f64::from(value as f32)
    } else {
        value
    }
}

/// Унарная операция над целым.
pub fn integer_unary(
    operator: UnaryOperator,
    value: i128,
    integer: IntegerType,
) -> Result<i128, ArithmeticFailure> {
    match operator {
        UnaryOperator::Negate => {
            let negated = -value;
            if integer.contains(negated) {
                Ok(negated)
            } else {
                Err(ArithmeticFailure::Overflow { operation: "-" })
            }
        }
        UnaryOperator::BitwiseNot => Ok(integer.wrap(!value)),
        // Для целых логического «не» нет; проверка IR этого не пропустит.
        UnaryOperator::LogicalNot => Ok(value),
    }
}

/// Сравнение по порядку; для дробных NaN не равен ничему, даже себе.
pub fn compare_ordered<T: PartialOrd>(comparison: Comparison, left: T, right: T) -> bool {
    let ordering = left.partial_cmp(&right);
    match comparison {
        Comparison::Equal => ordering.is_some_and(|ordering| ordering.is_eq()),
        Comparison::NotEqual => !ordering.is_some_and(|ordering| ordering.is_eq()),
        Comparison::Less => ordering.is_some_and(|ordering| ordering.is_lt()),
        Comparison::LessOrEqual => ordering.is_some_and(|ordering| ordering.is_le()),
        Comparison::Greater => ordering.is_some_and(|ordering| ordering.is_gt()),
        Comparison::GreaterOrEqual => ordering.is_some_and(|ordering| ordering.is_ge()),
    }
}

/// Число одного вида: целое или дробное.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Number {
    Integer(i128),
    Float(f64),
}

/// Преобразование числа в тип `target`; `None` — значение не помещается
/// (для `From` этого не бывает: компилятор разрешает только точные преобразования).
///
/// Дробное в целое отбрасывает дробную часть; NaN и бесконечность не помещаются никуда.
pub fn convert_number(value: Number, source_type: &IrType, target: &IrType) -> Option<Number> {
    match (value, target) {
        (Number::Integer(value), IrType::Integer(target)) => {
            target.contains(value).then_some(Number::Integer(value))
        }
        (Number::Integer(value), IrType::Float32 | IrType::Float64) => {
            let converted = round_float(target, value as f64);
            (converted as i128 == value).then_some(Number::Float(converted))
        }
        (Number::Float(value), IrType::Integer(target)) => {
            let truncated = value.trunc();
            (value.is_finite()
                && truncated >= target.minimum() as f64
                && truncated <= target.maximum() as f64)
                .then_some(Number::Integer(truncated as i128))
        }
        (Number::Float(value), IrType::Float32) if *source_type == IrType::Float64 => {
            let narrowed = f64::from(value as f32);
            (!value.is_finite() || narrowed.is_finite()).then_some(Number::Float(narrowed))
        }
        (Number::Float(value), IrType::Float32 | IrType::Float64) => Some(Number::Float(value)),
        _ => None,
    }
}
