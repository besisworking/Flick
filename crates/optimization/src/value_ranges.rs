//! Диапазоны целых значений: невозможные переполнения и заранее известные сравнения.
//!
//! Для каждого целого значения известно наименьшее и наибольшее, какими оно может быть:
//! у константы — она сама, у `x % 16` — от 0 до 15, у `x & 0xFF` — до 255, у `x >> 60`
//! — до 15, у `uint32.From(byte)` — до 255, у `a.Minimum(100)` — до 100. Сложение,
//! вычитание и умножение складывают диапазоны. Тогда:
//!
//! - проверяемое действие, которое не выходит за тип ни при каких значениях из
//!   диапазонов, проверки не требует (оно становится заворачивающим, ответ тот же):
//!   `97 + x % 16` не переполняется. Генератору не нужна проверка, а ветвь с таким
//!   действием можно выполнить заранее (`select` без перехода);
//! - сравнение, ответ которого следует из диапазонов (`x % 16 < 16`), — константа.
//!
//! Параметры блоков — весь тип: что приходит по циклу, здесь не считается. Ответ
//! проверяемого действия, которое может переполниться, — в пределах типа (иначе программа
//! остановилась бы).

use std::collections::HashMap;

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, ConversionMode, Function, IntegerType,
    IrType, MathFunction, Operation, ValueId,
};

/// Наименьшее и наибольшее значение (включительно).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Range {
    low: i128,
    high: i128,
}

impl Range {
    fn of_type(integer: IntegerType) -> Range {
        Range {
            low: integer.minimum(),
            high: integer.maximum(),
        }
    }

    fn fits(self, integer: IntegerType) -> bool {
        self.low >= integer.minimum() && self.high <= integer.maximum()
    }

    fn is_not_negative(self) -> bool {
        self.low >= 0
    }
}

/// Возвращает `true`, если что-то изменилось.
pub fn use_value_ranges(function: &mut Function) -> bool {
    let mut ranges: HashMap<ValueId, Range> = HashMap::new();
    let mut is_changed = false;
    for block in function.reverse_postorder() {
        for index in 0..function.blocks[block.0].instructions.len() {
            let instruction = &function.blocks[block.0].instructions[index];
            let result = instruction.result;
            match &instruction.operation {
                Operation::Compare {
                    comparison,
                    left,
                    right,
                } => {
                    let (Some(left), Some(right)) = (
                        range_of(function, &ranges, *left),
                        range_of(function, &ranges, *right),
                    ) else {
                        continue;
                    };
                    if let Some(answer) = known_comparison(*comparison, left, right) {
                        function.blocks[block.0].instructions[index].operation =
                            Operation::Constant(Constant::Boolean(answer));
                        is_changed = true;
                    }
                }
                operation => {
                    let IrType::Integer(integer) = function.value_types[result.0] else {
                        continue;
                    };
                    let Some((range, is_overflow_impossible)) =
                        range_of_operation(function, &ranges, operation, integer)
                    else {
                        continue;
                    };
                    ranges.insert(result, range);
                    if is_overflow_impossible
                        && let Operation::Binary { mode, .. } =
                            &mut function.blocks[block.0].instructions[index].operation
                        && *mode == ArithmeticMode::Checked
                    {
                        *mode = ArithmeticMode::Wrapping;
                        is_changed = true;
                    }
                }
            }
        }
    }
    is_changed
}

/// Диапазон значения: посчитанный или весь тип.
fn range_of(
    function: &Function,
    ranges: &HashMap<ValueId, Range>,
    value: ValueId,
) -> Option<Range> {
    if let Some(range) = ranges.get(&value) {
        return Some(*range);
    }
    match function.value_types[value.0] {
        IrType::Integer(integer) => Some(Range::of_type(integer)),
        _ => None,
    }
}

/// Ответ сравнения, если он следует из диапазонов.
fn known_comparison(comparison: Comparison, left: Range, right: Range) -> Option<bool> {
    let less = |first: Range, second: Range| {
        if first.high < second.low {
            Some(true)
        } else if first.low >= second.high {
            Some(false)
        } else {
            None
        }
    };
    let less_or_equal = |first: Range, second: Range| {
        if first.high <= second.low {
            Some(true)
        } else if first.low > second.high {
            Some(false)
        } else {
            None
        }
    };
    let equal = || {
        if left.high < right.low || right.high < left.low {
            Some(false)
        } else if left.low == left.high && right.low == right.high && left.low == right.low {
            Some(true)
        } else {
            None
        }
    };
    match comparison {
        Comparison::Less => less(left, right),
        Comparison::LessOrEqual => less_or_equal(left, right),
        Comparison::Greater => less(right, left),
        Comparison::GreaterOrEqual => less_or_equal(right, left),
        Comparison::Equal => equal(),
        Comparison::NotEqual => equal().map(|answer| !answer),
    }
}

/// Диапазон ответа команды и можно ли снять с неё проверку переполнения.
fn range_of_operation(
    function: &Function,
    ranges: &HashMap<ValueId, Range>,
    operation: &Operation,
    integer: IntegerType,
) -> Option<(Range, bool)> {
    let whole = Range::of_type(integer);
    let range = |value: ValueId| range_of(function, ranges, value);
    let constant_of = |value: ValueId| {
        range(value).and_then(|range| (range.low == range.high).then_some(range.low))
    };
    match operation {
        // Число — в представлении типа (на случай константы, записанной за его краем).
        Operation::Constant(Constant::Integer(number)) => {
            let number = integer.wrap(*number);
            Some((
                Range {
                    low: number,
                    high: number,
                },
                false,
            ))
        }
        Operation::Binary {
            operator,
            mode,
            left,
            right,
        } => {
            if matches!(mode, ArithmeticMode::Optional(_)) {
                return None;
            }
            let (first, second) = (range(*left)?, range(*right)?);
            // Точный диапазон для сложения, вычитания и умножения (без учёта типа).
            let exact = match operator {
                BinaryOperator::Add => first
                    .low
                    .checked_add(second.low)
                    .zip(first.high.checked_add(second.high))
                    .map(|(low, high)| Range { low, high }),
                BinaryOperator::Subtract => first
                    .low
                    .checked_sub(second.high)
                    .zip(first.high.checked_sub(second.low))
                    .map(|(low, high)| Range { low, high }),
                BinaryOperator::Multiply => {
                    let corners = [
                        first.low.checked_mul(second.low),
                        first.low.checked_mul(second.high),
                        first.high.checked_mul(second.low),
                        first.high.checked_mul(second.high),
                    ];
                    corners
                        .iter()
                        .copied()
                        .collect::<Option<Vec<i128>>>()
                        .map(|products| Range {
                            low: products.iter().copied().min().unwrap_or(0),
                            high: products.iter().copied().max().unwrap_or(0),
                        })
                }
                _ => None,
            };
            if let Some(exact) = exact {
                if exact.fits(integer) {
                    return Some((exact, *mode == ArithmeticMode::Checked));
                }
                return Some((
                    match mode {
                        // Иначе программа остановилась бы (или ответ упёрся бы в край).
                        ArithmeticMode::Checked | ArithmeticMode::Saturating => Range {
                            low: exact.low.clamp(whole.low, whole.high),
                            high: exact.high.clamp(whole.low, whole.high),
                        },
                        _ => whole,
                    },
                    false,
                ));
            }
            let found =
                match operator {
                    BinaryOperator::Divide => constant_of(*right)
                        .filter(|divisor| *divisor > 0)
                        .map(|divisor| Range {
                            low: first.low / divisor,
                            high: first.high / divisor,
                        }),
                    BinaryOperator::Remainder => {
                        // Остаток — со знаком делимого, по модулю меньше делителя.
                        let largest = second.low.unsigned_abs().max(second.high.unsigned_abs());
                        let largest = i128::try_from(largest).ok()?.checked_sub(1)?;
                        if second.low <= 0 && second.high >= 0 {
                            // Делитель может быть нулём: остановка, но ответ всё равно в пределах.
                            None
                        } else if first.is_not_negative() {
                            Some(Range {
                                low: 0,
                                high: largest.min(first.high),
                            })
                        } else if first.high <= 0 {
                            Some(Range {
                                low: (-largest).max(first.low),
                                high: 0,
                            })
                        } else {
                            Some(Range {
                                low: -largest,
                                high: largest,
                            })
                        }
                    }
                    BinaryOperator::BitwiseAnd => {
                        match (first.is_not_negative(), second.is_not_negative()) {
                            (true, true) => Some(Range {
                                low: 0,
                                high: first.high.min(second.high),
                            }),
                            (true, false) => Some(Range {
                                low: 0,
                                high: first.high,
                            }),
                            (false, true) => Some(Range {
                                low: 0,
                                high: second.high,
                            }),
                            (false, false) => None,
                        }
                    }
                    BinaryOperator::BitwiseOr | BinaryOperator::BitwiseXor
                        if first.is_not_negative() && second.is_not_negative() =>
                    {
                        // Не больше всех единиц до старшего бита большего из двух.
                        let larger = first.high.max(second.high);
                        let bits = 128 - larger.leading_zeros();
                        Some(Range {
                            low: 0,
                            high: if bits >= 127 {
                                whole.high
                            } else {
                                (1i128 << bits) - 1
                            },
                        })
                    }
                    BinaryOperator::ShiftRight => constant_of(*right)
                        .filter(|shift| (0..i128::from(integer.bits)).contains(shift))
                        .map(|shift| Range {
                            low: first.low >> shift,
                            high: first.high >> shift,
                        }),
                    BinaryOperator::ShiftLeft => constant_of(*right)
                        .filter(|shift| (0..i128::from(integer.bits)).contains(shift))
                        .and_then(|shift| {
                            let high = first.high.checked_mul(1i128 << shift)?;
                            let low = first.low.checked_mul(1i128 << shift)?;
                            let shifted = Range { low, high };
                            (first.is_not_negative() && shifted.fits(integer)).then_some(shifted)
                        }),
                    _ => None,
                };
            Some((found.unwrap_or(whole), false))
        }
        Operation::Convert { value, mode } => {
            let source = range(*value)?;
            match mode {
                ConversionMode::Exact => Some((source, false)),
                ConversionMode::Wrapping if source.fits(integer) => Some((source, false)),
                _ => None,
            }
        }
        Operation::Select {
            if_true, if_false, ..
        } => {
            let (first, second) = (range(*if_true)?, range(*if_false)?);
            Some((
                Range {
                    low: first.low.min(second.low),
                    high: first.high.max(second.high),
                },
                false,
            ))
        }
        Operation::Math {
            function: math,
            arguments,
        } => match (math, arguments.as_slice()) {
            (MathFunction::Minimum, [first, second]) => {
                let (first, second) = (range(*first)?, range(*second)?);
                Some((
                    Range {
                        low: first.low.min(second.low),
                        high: first.high.min(second.high),
                    },
                    false,
                ))
            }
            (MathFunction::Maximum, [first, second]) => {
                let (first, second) = (range(*first)?, range(*second)?);
                Some((
                    Range {
                        low: first.low.max(second.low),
                        high: first.high.max(second.high),
                    },
                    false,
                ))
            }
            (
                MathFunction::CountOnes | MathFunction::LeadingZeros | MathFunction::TrailingZeros,
                [argument],
            ) => {
                let IrType::Integer(argument_type) = function.value_types[argument.0] else {
                    return None;
                };
                Some((
                    Range {
                        low: 0,
                        high: i128::from(argument_type.bits).min(whole.high),
                    },
                    false,
                ))
            }
            _ => None,
        },
        _ => None,
    }
}
