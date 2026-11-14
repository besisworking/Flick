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
//! Параметр блока — объединение того, что приходит в него по переходам, с условиями
//! ветвлений над переходом: счётчик `i` цикла `while (i < n)` с `n ≤ 2⁶³` — меньше 2⁶³,
//! поэтому `2·i + 1` в пирамиде не переполняется. Сначала параметры — весь тип; затем
//! несколько кругов уточнения (каждый круг верен, если верен предыдущий). Ответ
//! проверяемого действия, которое может переполниться, — в пределах типа (иначе программа
//! остановилась бы).

use std::collections::{HashMap, HashSet};

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, BlockId, Comparison, Constant, ConversionMode, Function,
    IntegerType, IrType, MathFunction, Operation, Terminator, ValueId,
};

/// Сколько кругов уточнения параметров блоков (обычно хватает двух).
const PARAMETER_ROUNDS: usize = 4;

/// На сколько блоков с одним входом вверх собираются условия ветвлений над переходом.
const FACT_DEPTH: usize = 4;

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
    let order = function.reverse_postorder();
    let facts = BranchFacts::new(function);
    let mut parameters: HashMap<ValueId, Range> = HashMap::new();
    for _ in 0..PARAMETER_ROUNDS {
        let ranges = instruction_ranges(function, &facts, &order, &parameters);
        let next = parameter_ranges(function, &facts, &ranges);
        if next == parameters {
            break;
        }
        parameters = next;
    }
    let mut ranges = parameters;
    let mut is_changed = false;
    // Перевод `uint64` → дробное, где число меньше 2⁶³: через `int64` (одна команда
    // вместо проверки старшего бита и двух путей). (блок, место, значение)
    let mut signed_conversions: Vec<(usize, usize, ValueId)> = Vec::new();
    for block in order {
        for index in 0..function.blocks[block.0].instructions.len() {
            let instruction = &function.blocks[block.0].instructions[index];
            let result = instruction.result;
            if let Operation::Convert {
                value,
                mode: ConversionMode::Nearest,
            } = instruction.operation
                && let IrType::Integer(source) = function.value_types[value.0]
                && !source.is_signed
                && source.bits == 64
                && range_of(function, &ranges, value).is_some_and(|range| range.high < 1i128 << 63)
            {
                signed_conversions.push((block.0, index, value));
                continue;
            }
            match &instruction.operation {
                Operation::Compare {
                    comparison,
                    left,
                    right,
                } => {
                    let refine = |value: ValueId| {
                        let range = range_of(function, &ranges, value)?;
                        Some(
                            facts
                                .refine(function, &ranges, block.0, value, range)
                                .unwrap_or(range),
                        )
                    };
                    let (Some(left), Some(right)) = (refine(*left), refine(*right)) else {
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
                    let Some((range, is_overflow_impossible)) = instruction_range(
                        function,
                        &facts,
                        &mut ranges,
                        block.0,
                        operation,
                        integer,
                    ) else {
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
    // С конца: места команд в блоке не сдвигаются.
    signed_conversions.sort_unstable();
    for (block, index, value) in signed_conversions.into_iter().rev() {
        let signed = IrType::Integer(IntegerType {
            bits: 64,
            is_signed: true,
        });
        function.value_types.push(signed);
        let widened = ValueId(function.value_types.len() - 1);
        let position = function.blocks[block].instructions[index].position;
        function.blocks[block].instructions.insert(
            index,
            intermediate_representation::Instruction {
                result: widened,
                operation: Operation::Convert {
                    value,
                    mode: ConversionMode::Wrapping,
                },
                position,
            },
        );
        if let Operation::Convert { value: source, .. } =
            &mut function.blocks[block].instructions[index + 1].operation
        {
            *source = widened;
        }
        is_changed = true;
    }
    is_changed
}

/// Сложения, вычитания и умножения, которые не выходят за тип ни при каких значениях из
/// диапазонов (в любом режиме: заворачивающее здесь не заворачивается). Для доказательств,
/// которым заворачивание мешает (`iteration_limits`: рост удвоением).
pub(crate) fn values_without_wrapping(function: &Function) -> HashSet<ValueId> {
    let order = function.reverse_postorder();
    let facts = BranchFacts::new(function);
    let mut parameters: HashMap<ValueId, Range> = HashMap::new();
    for _ in 0..PARAMETER_ROUNDS {
        let ranges = instruction_ranges(function, &facts, &order, &parameters);
        let next = parameter_ranges(function, &facts, &ranges);
        if next == parameters {
            break;
        }
        parameters = next;
    }
    let mut ranges = parameters;
    let mut found = HashSet::new();
    for block in order {
        for instruction in &function.blocks[block.0].instructions {
            let IrType::Integer(integer) = function.value_types[instruction.result.0] else {
                continue;
            };
            let Some((range, is_overflow_impossible)) =
                range_of_operation(function, &ranges, &instruction.operation, integer)
            else {
                continue;
            };
            ranges.insert(instruction.result, range);
            // `is_overflow_impossible` — только у проверяемых; точный диапазон в пределах
            // типа — и у заворачивающих.
            let fits = match &instruction.operation {
                Operation::Binary {
                    operator:
                        BinaryOperator::Add | BinaryOperator::Subtract | BinaryOperator::Multiply,
                    mode,
                    ..
                } => {
                    let mut as_checked = instruction.operation.clone();
                    if let Operation::Binary { mode: checked, .. } = &mut as_checked {
                        *checked = ArithmeticMode::Checked;
                    }
                    *mode == ArithmeticMode::Checked && is_overflow_impossible
                        || range_of_operation(function, &ranges, &as_checked, integer)
                            .is_some_and(|(_, impossible)| impossible)
                }
                _ => false,
            };
            if fits {
                found.insert(instruction.result);
            }
        }
    }
    found
}

/// Диапазоны ответов команд при данных диапазонах параметров (без изменений функции).
fn instruction_ranges(
    function: &Function,
    facts: &BranchFacts,
    order: &[BlockId],
    parameters: &HashMap<ValueId, Range>,
) -> HashMap<ValueId, Range> {
    let mut ranges = parameters.clone();
    for block in order {
        for instruction in &function.blocks[block.0].instructions {
            let IrType::Integer(integer) = function.value_types[instruction.result.0] else {
                continue;
            };
            if let Some((range, _)) = instruction_range(
                function,
                facts,
                &mut ranges,
                block.0,
                &instruction.operation,
                integer,
            ) {
                ranges.insert(instruction.result, range);
            }
        }
    }
    ranges
}

/// Входы блоков и сравнения — условия ветвлений.
struct BranchFacts {
    predecessors: Vec<Vec<BlockId>>,
    comparisons: HashMap<ValueId, (Comparison, ValueId, ValueId)>,
    /// `x + k` с константой `k ≥ 0`: ответ → (`x`, `k`, проверяемое ли сложение).
    additions: HashMap<ValueId, (ValueId, i128, bool)>,
}

impl BranchFacts {
    fn new(function: &Function) -> BranchFacts {
        let mut comparisons = HashMap::new();
        let mut constants: HashMap<ValueId, i128> = HashMap::new();
        for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
            if let Operation::Constant(Constant::Integer(number)) = instruction.operation {
                constants.insert(instruction.result, number);
            }
        }
        let mut additions = HashMap::new();
        for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
            match instruction.operation {
                Operation::Compare {
                    comparison,
                    left,
                    right,
                } => {
                    comparisons.insert(instruction.result, (comparison, left, right));
                }
                Operation::Binary {
                    operator: BinaryOperator::Add,
                    mode: mode @ (ArithmeticMode::Checked | ArithmeticMode::Wrapping),
                    left,
                    right,
                } => {
                    let found = match (constants.get(&left), constants.get(&right)) {
                        (_, Some(constant)) => Some((left, *constant)),
                        (Some(constant), None) => Some((right, *constant)),
                        (None, None) => None,
                    };
                    if let Some((value, constant)) = found
                        && constant >= 0
                    {
                        additions.insert(
                            instruction.result,
                            (value, constant, mode == ArithmeticMode::Checked),
                        );
                    }
                }
                _ => {}
            }
        }
        BranchFacts {
            predecessors: function.predecessors(),
            comparisons,
            additions,
        }
    }

    /// Условия, верные во всём блоке `block`: ветвления, через которые в него пришли (вверх
    /// по блокам с одним входом), как `левое <условие> правое`.
    fn conditions(&self, function: &Function, block: usize) -> Vec<(Comparison, ValueId, ValueId)> {
        let mut found = Vec::new();
        let mut current = block;
        for _ in 0..FACT_DEPTH {
            let [single] = self.predecessors[current].as_slice() else {
                break;
            };
            if single.0 == current {
                break;
            }
            if let Terminator::Branch {
                condition,
                if_true,
                if_false,
            } = function.blocks[single.0].terminator
                && if_true != if_false
                && let Some((comparison, left, right)) = self.comparisons.get(&condition)
            {
                let comparison = if if_true.0 == current {
                    *comparison
                } else {
                    negated(*comparison)
                };
                found.push((comparison, *left, *right));
            }
            current = single.0;
        }
        found
    }

    /// Насколько `left` заведомо не меньше `right` в блоке `block` (у беззнаковых): `k`,
    /// если `left ≥ right + k` следует из условия ветвления над блоком (`right` там может
    /// быть и `right + k`, сложение без переполнения). `None` — не известно.
    fn least_difference(
        &self,
        function: &Function,
        ranges: &HashMap<ValueId, Range>,
        block: usize,
        left: ValueId,
        right: ValueId,
    ) -> Option<i128> {
        // `x` как `right + k`: сам `right` (k = 0) или сложение без переполнения.
        let offset_of = |value: ValueId| -> Option<i128> {
            if value == right {
                return Some(0);
            }
            let (base, constant, is_checked) = *self.additions.get(&value)?;
            if base != right {
                return None;
            }
            let fits = is_checked
                || match (
                    range_of(function, ranges, base),
                    &function.value_types[value.0],
                ) {
                    (Some(range), IrType::Integer(integer)) => range
                        .high
                        .checked_add(constant)
                        .is_some_and(|high| high <= integer.maximum()),
                    _ => false,
                };
            fits.then_some(constant)
        };
        let mut best: Option<i128> = None;
        for (comparison, first, second) in self.conditions(function, block) {
            // В виде `left <условие> x`.
            let (comparison, other) = if first == left {
                (comparison, second)
            } else if second == left {
                (mirrored(comparison), first)
            } else {
                continue;
            };
            let Some(offset) = offset_of(other) else {
                continue;
            };
            let difference = match comparison {
                Comparison::GreaterOrEqual | Comparison::Equal => offset,
                Comparison::Greater => offset + 1,
                _ => continue,
            };
            best = Some(best.map_or(difference, |known| known.max(difference)));
        }
        best
    }

    /// Диапазон `value` в конце блока `block` с условиями ветвлений, через которые туда
    /// пришли (вверх по блокам с одним входом); `None` — сюда прийти нельзя.
    fn refine(
        &self,
        function: &Function,
        ranges: &HashMap<ValueId, Range>,
        block: usize,
        value: ValueId,
        mut range: Range,
    ) -> Option<Range> {
        let mut current = block;
        for _ in 0..FACT_DEPTH {
            let [single] = self.predecessors[current].as_slice() else {
                break;
            };
            if single.0 == current {
                break;
            }
            if let Terminator::Branch {
                condition,
                if_true,
                if_false,
            } = function.blocks[single.0].terminator
                && if_true != if_false
                && let Some((comparison, left, right)) = self.comparisons.get(&condition)
            {
                let comparison = if if_true.0 == current {
                    *comparison
                } else {
                    negated(*comparison)
                };
                if *left == value
                    && let Some(other) = range_of(function, ranges, *right)
                {
                    range = narrowed(range, comparison, other)?;
                } else if *right == value
                    && let Some(other) = range_of(function, ranges, *left)
                {
                    range = narrowed(range, mirrored(comparison), other)?;
                }
            }
            current = single.0;
        }
        Some(range)
    }
}

/// Условие наоборот (у целых: `!(a < b)` — `a >= b`).
fn negated(comparison: Comparison) -> Comparison {
    match comparison {
        Comparison::Less => Comparison::GreaterOrEqual,
        Comparison::LessOrEqual => Comparison::Greater,
        Comparison::Greater => Comparison::LessOrEqual,
        Comparison::GreaterOrEqual => Comparison::Less,
        Comparison::Equal => Comparison::NotEqual,
        Comparison::NotEqual => Comparison::Equal,
    }
}

/// То же условие с переставленными сторонами.
fn mirrored(comparison: Comparison) -> Comparison {
    match comparison {
        Comparison::Less => Comparison::Greater,
        Comparison::LessOrEqual => Comparison::GreaterOrEqual,
        Comparison::Greater => Comparison::Less,
        Comparison::GreaterOrEqual => Comparison::LessOrEqual,
        other => other,
    }
}

/// Диапазон `x`, если `x <условие> y` верно, а `y` — из `other`; `None` — так не бывает.
fn narrowed(range: Range, comparison: Comparison, other: Range) -> Option<Range> {
    let Range { mut low, mut high } = range;
    match comparison {
        Comparison::Less => high = high.min(other.high.checked_sub(1)?),
        Comparison::LessOrEqual => high = high.min(other.high),
        Comparison::Greater => low = low.max(other.low.checked_add(1)?),
        Comparison::GreaterOrEqual => low = low.max(other.low),
        Comparison::Equal => {
            low = low.max(other.low);
            high = high.min(other.high);
        }
        Comparison::NotEqual => {
            if other.low == other.high {
                if low == other.low {
                    low += 1;
                }
                if high == other.low {
                    high -= 1;
                }
            }
        }
    }
    (low <= high).then_some(Range { low, high })
}

/// Диапазоны параметров блоков: объединение аргументов переходов (каждый — с условиями
/// ветвлений над переходом). Без записи — весь тип.
fn parameter_ranges(
    function: &Function,
    facts: &BranchFacts,
    ranges: &HashMap<ValueId, Range>,
) -> HashMap<ValueId, Range> {
    let mut found = HashMap::new();
    for (block_index, block) in function.blocks.iter().enumerate().skip(1) {
        let incoming = &facts.predecessors[block_index];
        if block.parameters.is_empty() || incoming.is_empty() {
            continue;
        }
        for (position, parameter) in block.parameters.iter().enumerate() {
            let IrType::Integer(integer) = function.value_types[parameter.0] else {
                continue;
            };
            let mut union: Option<Range> = None;
            let mut is_known = true;
            for predecessor in incoming {
                let Terminator::Jump { arguments, .. } = &function.blocks[predecessor.0].terminator
                else {
                    is_known = false;
                    break;
                };
                let Some(argument) = arguments.get(position).copied() else {
                    is_known = false;
                    break;
                };
                let Some(range) = range_of(function, ranges, argument) else {
                    is_known = false;
                    break;
                };
                // Переход, по которому прийти нельзя, ничего не приносит.
                let Some(range) = facts.refine(function, ranges, predecessor.0, argument, range)
                else {
                    continue;
                };
                union = Some(union.map_or(range, |known| Range {
                    low: known.low.min(range.low),
                    high: known.high.max(range.high),
                }));
            }
            if is_known
                && let Some(range) = union
                && range != Range::of_type(integer)
            {
                found.insert(*parameter, range);
            }
        }
    }
    found
}

/// Диапазон ответа команды в блоке `block` и можно ли снять с неё проверку переполнения:
/// операнды — с условиями ветвлений над блоком, `a - b` при известном `a ≥ b + k` (у
/// беззнаковых) — не меньше `k` и без переполнения.
fn instruction_range(
    function: &Function,
    facts: &BranchFacts,
    ranges: &mut HashMap<ValueId, Range>,
    block: usize,
    operation: &Operation,
    integer: IntegerType,
) -> Option<(Range, bool)> {
    let refined = refined_operands(function, facts, ranges, block, operation);
    let found = range_of_operation(function, ranges, operation, integer);
    restore(ranges, refined);
    let (mut range, mut is_overflow_impossible) = found?;
    if let Operation::Binary {
        operator: BinaryOperator::Subtract,
        mode: ArithmeticMode::Checked | ArithmeticMode::Wrapping,
        left,
        right,
    } = operation
        && !integer.is_signed
        && let Some(difference) = facts.least_difference(function, ranges, block, *left, *right)
    {
        let high = range_of(function, ranges, *left)
            .zip(range_of(function, ranges, *right))
            .map_or(integer.maximum(), |(first, second)| {
                (first.high - second.low).min(integer.maximum())
            });
        let low = difference.max(range.low.max(0)).min(high);
        range = Range { low, high };
        is_overflow_impossible = true;
    }
    Some((range, is_overflow_impossible))
}

/// Диапазоны операндов команды в блоке `block` с условиями ветвлений над ним (`x - 1`
/// под `x != 0` не переполняется): кладёт их в `ranges` на время подсчёта ответа и
/// возвращает прежние, чтобы вернуть (`restore`). Ответ команды верен всюду: команда
/// выполняется только в этом блоке.
fn refined_operands(
    function: &Function,
    facts: &BranchFacts,
    ranges: &mut HashMap<ValueId, Range>,
    block: usize,
    operation: &Operation,
) -> Vec<(ValueId, Option<Range>)> {
    let mut saved = Vec::new();
    for operand in operation.operands() {
        if saved.iter().any(|(known, _)| *known == operand) {
            continue;
        }
        let Some(range) = range_of(function, ranges, operand) else {
            continue;
        };
        // Сюда прийти нельзя: ничего не уточняем (команда всё равно не выполнится).
        let Some(refined) = facts.refine(function, ranges, block, operand, range) else {
            continue;
        };
        if refined != range {
            saved.push((operand, ranges.insert(operand, refined)));
        }
    }
    saved
}

/// Возвращает диапазоны, которые подменил `refined_operands`.
fn restore(ranges: &mut HashMap<ValueId, Range>, saved: Vec<(ValueId, Option<Range>)>) {
    for (value, previous) in saved.into_iter().rev() {
        match previous {
            Some(range) => {
                ranges.insert(value, range);
            }
            None => {
                ranges.remove(&value);
            }
        }
    }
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
