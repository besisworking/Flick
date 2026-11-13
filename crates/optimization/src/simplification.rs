//! Упрощения, которые открывают работу остальным оптимизациям.
//!
//! 1. **Тождества** (`simplify_instructions`): `x + 0`, `x * 1`, `x ^ x`, `select` с
//!    известным условием или одинаковыми ветвями, номер варианта только что собранного
//!    значения перечисления (`tag (variant Blob(x))`).
//! 2. **Известные условия** (`propagate_branch_conditions`): в блоке, куда ведёт только
//!    ветка «да» перехода `branch c`, условие `c` истинно — и во всех блоках, путь в которые
//!    идёт через него. Там `c` заменяется константой. Из сравнения следует и больше:
//!    под условием `i < n` сложение `i + 1` не переполняется, и проверка переполнения с него
//!    снимается (так выглядит счётчик цикла `while`).
//! 3. **Переход по параметру блока** (`thread_jumps`): пустой блок, который только
//!    ветвится по своему параметру, не нужен — каждый, кто в него прыгал, ветвится сам по
//!    значению, которое передавал. Так `a && b` в условии цикла становится двумя прямыми
//!    переходами, без сборки `boolean` и повторной проверки.
//!
//! Смысл программы, включая остановки, сохраняется: проверка снимается только там, где
//! она не может сработать.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, Function, Instruction, IrType, Operation,
    Terminator, UnaryOperator, ValueId, visit_operands_mut,
};

// ----- 1. Тождества -----

/// Возвращает `true`, если что-то изменилось.
pub fn simplify_instructions(function: &mut Function) -> bool {
    let mut constants: HashMap<ValueId, Constant> = HashMap::new();
    let mut variants: HashMap<ValueId, usize> = HashMap::new();
    let mut negations: HashMap<ValueId, ValueId> = HashMap::new();
    // Дробные двойки: число `2.0` и вектор из одних `2.0`.
    let mut twos: HashSet<ValueId> = HashSet::new();
    // Дробные степени двойки `2ᵏ` (деление на них — умножение на `2⁻ᵏ`).
    let mut powers_of_two: HashMap<ValueId, f64> = HashMap::new();
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        match &instruction.operation {
            Operation::Constant(constant) => {
                if *constant == Constant::Float(2.0) {
                    twos.insert(instruction.result);
                }
                if let Constant::Float(number) = constant
                    && let Some(reciprocal) = exact_reciprocal(*number)
                {
                    powers_of_two.insert(instruction.result, reciprocal);
                }
                constants.insert(instruction.result, constant.clone());
            }
            Operation::MakeVector { lanes } if lanes.iter().all(|lane| twos.contains(lane)) => {
                twos.insert(instruction.result);
            }
            Operation::MakeVariant { variant, .. } => {
                variants.insert(instruction.result, *variant);
            }
            Operation::Unary {
                operator: UnaryOperator::LogicalNot,
                operand,
            } => {
                negations.insert(instruction.result, *operand);
            }
            _ => {}
        }
    }

    enum Simpler {
        Value(ValueId),
        Constant(Constant),
        Operation(Operation),
    }

    let mut replacements: HashMap<ValueId, ValueId> = HashMap::new();
    let mut is_changed = false;
    // Новые константы: (блок, место команды, значение, число).
    let mut created_constants: Vec<(usize, usize, ValueId, f64)> = Vec::new();
    for block_index in 0..function.blocks.len() {
        for instruction_index in 0..function.blocks[block_index].instructions.len() {
            let instruction = &function.blocks[block_index].instructions[instruction_index];
            let result = instruction.result;
            let integer_of = |value: &ValueId| match constants.get(value) {
                Some(Constant::Integer(number)) => Some(*number),
                _ => None,
            };
            let simpler = match &instruction.operation {
                Operation::Select {
                    condition,
                    if_true,
                    if_false,
                } => match constants.get(condition) {
                    Some(Constant::Boolean(true)) => Some(Simpler::Value(*if_true)),
                    Some(Constant::Boolean(false)) => Some(Simpler::Value(*if_false)),
                    _ if if_true == if_false => Some(Simpler::Value(*if_true)),
                    _ => None,
                },
                Operation::Unary {
                    operator: UnaryOperator::LogicalNot,
                    operand,
                } => negations.get(operand).copied().map(Simpler::Value),
                Operation::VariantTag { value } => variants
                    .get(value)
                    .map(|variant| Simpler::Constant(Constant::Integer(*variant as i128))),
                // `2·x` → `x + x`: тот же ответ до бита (и у NaN, ±0, бесконечности), а
                // сложение короче умножения (2 такта против 4 на новых процессорах) —
                // цепочка `y = 2·x·y + c` в цикле короче на треть.
                Operation::Binary {
                    operator: BinaryOperator::Multiply,
                    mode,
                    left,
                    right,
                } if !matches!(function.value_types[left.0], IrType::Integer(_))
                    && (twos.contains(left) || twos.contains(right)) =>
                {
                    let other = if twos.contains(left) { *right } else { *left };
                    Some(Simpler::Operation(Operation::Binary {
                        operator: BinaryOperator::Add,
                        mode: *mode,
                        left: other,
                        right: other,
                    }))
                }
                // `x / 2ᵏ` → `x · 2⁻ᵏ`: множитель точный, поэтому ответ тот же до бита (одно
                // округление точного `x · 2⁻ᵏ`), а умножение в 3 раза быстрее деления.
                Operation::Binary {
                    operator: BinaryOperator::Divide,
                    mode,
                    left,
                    right,
                } if matches!(
                    function.value_types[left.0],
                    IrType::Float32 | IrType::Float64
                ) && powers_of_two.contains_key(right) =>
                {
                    let reciprocal = powers_of_two[right];
                    function
                        .value_types
                        .push(function.value_types[right.0].clone());
                    let factor = ValueId(function.value_types.len() - 1);
                    created_constants.push((block_index, instruction_index, factor, reciprocal));
                    Some(Simpler::Operation(Operation::Binary {
                        operator: BinaryOperator::Multiply,
                        mode: *mode,
                        left: *left,
                        right: factor,
                    }))
                }
                Operation::Binary {
                    operator,
                    mode,
                    left,
                    right,
                } => {
                    let IrType::Integer(integer) = function.value_types[left.0] else {
                        continue;
                    };
                    // У `Optional` ответ — `Option`, а не число.
                    if matches!(mode, ArithmeticMode::Optional(_)) {
                        continue;
                    }
                    let all_ones = if integer.is_signed {
                        -1
                    } else {
                        integer.maximum()
                    };
                    let zero = || Some(Simpler::Constant(Constant::Integer(0)));
                    match (operator, integer_of(left), integer_of(right)) {
                        (BinaryOperator::Add, _, Some(0))
                        | (BinaryOperator::Subtract, _, Some(0))
                        | (BinaryOperator::Multiply, _, Some(1))
                        | (BinaryOperator::Divide, _, Some(1))
                        | (BinaryOperator::BitwiseOr, _, Some(0))
                        | (BinaryOperator::BitwiseXor, _, Some(0))
                        | (BinaryOperator::ShiftLeft, _, Some(0))
                        | (BinaryOperator::ShiftRight, _, Some(0)) => Some(Simpler::Value(*left)),
                        (BinaryOperator::Add, Some(0), _)
                        | (BinaryOperator::Multiply, Some(1), _)
                        | (BinaryOperator::BitwiseOr, Some(0), _)
                        | (BinaryOperator::BitwiseXor, Some(0), _) => Some(Simpler::Value(*right)),
                        (BinaryOperator::Multiply, _, Some(0))
                        | (BinaryOperator::Multiply, Some(0), _)
                        | (BinaryOperator::BitwiseAnd, _, Some(0))
                        | (BinaryOperator::BitwiseAnd, Some(0), _) => zero(),
                        (BinaryOperator::BitwiseAnd, _, Some(ones)) if ones == all_ones => {
                            Some(Simpler::Value(*left))
                        }
                        (BinaryOperator::BitwiseAnd, Some(ones), _) if ones == all_ones => {
                            Some(Simpler::Value(*right))
                        }
                        (BinaryOperator::BitwiseAnd | BinaryOperator::BitwiseOr, _, _)
                            if left == right =>
                        {
                            Some(Simpler::Value(*left))
                        }
                        (BinaryOperator::BitwiseXor | BinaryOperator::Subtract, _, _)
                            if left == right =>
                        {
                            zero()
                        }
                        _ => None,
                    }
                }
                Operation::Compare {
                    comparison,
                    left,
                    right,
                } if left == right
                    && matches!(
                        function.value_types[left.0],
                        IrType::Integer(_) | IrType::Boolean
                    ) =>
                {
                    // У дробных `x == x` ложно для NaN — их не трогаем.
                    Some(Simpler::Constant(Constant::Boolean(matches!(
                        comparison,
                        Comparison::Equal | Comparison::LessOrEqual | Comparison::GreaterOrEqual
                    ))))
                }
                // Сравнение с краем типа: `x < 0` у числа без знака всегда ложно, `x <= max`
                // всегда истинно (так `NextBelow(16)` теряет цикл повторов: порог — ноль).
                Operation::Compare {
                    comparison,
                    left,
                    right,
                } => {
                    let IrType::Integer(integer) = function.value_types[left.0] else {
                        continue;
                    };
                    let (minimum, maximum) = (integer.minimum(), integer.maximum());
                    // Условие как `x ? c` (константа справа).
                    let (comparison, constant) = match (integer_of(left), integer_of(right)) {
                        (_, Some(constant)) => (*comparison, constant),
                        (Some(constant), _) => (mirror_comparison(*comparison), constant),
                        _ => continue,
                    };
                    match comparison {
                        Comparison::Less if constant == minimum => {
                            Some(Simpler::Constant(Constant::Boolean(false)))
                        }
                        Comparison::GreaterOrEqual if constant == minimum => {
                            Some(Simpler::Constant(Constant::Boolean(true)))
                        }
                        Comparison::Greater if constant == maximum => {
                            Some(Simpler::Constant(Constant::Boolean(false)))
                        }
                        Comparison::LessOrEqual if constant == maximum => {
                            Some(Simpler::Constant(Constant::Boolean(true)))
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            match simpler {
                Some(Simpler::Value(value)) => {
                    replacements.insert(result, value);
                }
                Some(Simpler::Constant(constant)) => {
                    constants.insert(result, constant.clone());
                    function.blocks[block_index].instructions[instruction_index].operation =
                        Operation::Constant(constant);
                    is_changed = true;
                }
                Some(Simpler::Operation(operation)) => {
                    function.blocks[block_index].instructions[instruction_index].operation =
                        operation;
                    is_changed = true;
                }
                None => {}
            }
        }
    }
    // Множители `2⁻ᵏ` — константами прямо перед своими умножениями (с конца: номера
    // команд в блоке не сдвигаются).
    for (block_index, instruction_index, factor, reciprocal) in created_constants.into_iter().rev()
    {
        function.blocks[block_index].instructions.insert(
            instruction_index,
            Instruction {
                result: factor,
                operation: Operation::Constant(Constant::Float(reciprocal)),
                position: None,
            },
        );
        is_changed = true;
    }
    is_changed |= !replacements.is_empty();
    function.replace_uses(&replacements);
    is_changed
}

/// `2⁻ᵏ` для `±2ᵏ`, если оба точны и обычны в `float32` (значит, и в `float64`): тогда
/// `x / 2ᵏ` и `x · 2⁻ᵏ` — одно и то же число.
fn exact_reciprocal(number: f64) -> Option<f64> {
    if !number.is_normal() {
        return None;
    }
    let bits = number.to_bits();
    let mantissa = bits & ((1u64 << 52) - 1);
    let exponent = i64::try_from((bits >> 52) & 0x7FF).ok()? - 1023;
    if mantissa != 0 || !(-126..=126).contains(&exponent) {
        return None;
    }
    Some(1.0 / number)
}

/// То же условие с переставленными сторонами (`c < x` — это `x > c`).
fn mirror_comparison(comparison: Comparison) -> Comparison {
    match comparison {
        Comparison::Less => Comparison::Greater,
        Comparison::LessOrEqual => Comparison::GreaterOrEqual,
        Comparison::Greater => Comparison::Less,
        Comparison::GreaterOrEqual => Comparison::LessOrEqual,
        Comparison::Equal => Comparison::Equal,
        Comparison::NotEqual => Comparison::NotEqual,
    }
}

// ----- 2. Известные условия -----

/// Возвращает `true`, если что-то изменилось.
pub fn propagate_branch_conditions(function: &mut Function) -> bool {
    if function.blocks.len() < 2 {
        return false;
    }
    let predecessors = function.predecessors();
    let dominators = function.immediate_dominators();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); function.blocks.len()];
    for (block, dominator) in dominators.iter().enumerate() {
        if let Some(dominator) = dominator {
            children[dominator.0].push(block);
        }
    }
    // Что известно при входе в блок: условие и его значение.
    let mut entry_facts: Vec<Option<(ValueId, bool)>> = vec![None; function.blocks.len()];
    for (block, block_predecessors) in predecessors.iter().enumerate() {
        let [only] = block_predecessors.as_slice() else {
            continue;
        };
        if let Terminator::Branch {
            condition,
            if_true,
            if_false,
        } = function.blocks[only.0].terminator
            && if_true != if_false
        {
            entry_facts[block] = Some((condition, if_true.0 == block));
        }
    }
    if entry_facts.iter().all(Option::is_none) {
        return false;
    }

    let mut definitions: HashMap<ValueId, Operation> = HashMap::new();
    let mut integer_constants: HashMap<ValueId, i128> = HashMap::new();
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        match &instruction.operation {
            Operation::Compare { .. } => {
                definitions.insert(instruction.result, instruction.operation.clone());
            }
            Operation::Constant(Constant::Integer(number)) => {
                integer_constants.insert(instruction.result, *number);
            }
            _ => {}
        }
    }

    let mut is_changed = false;
    // Действующие замены условий константами и известные «меньше»: (меньшее, большее).
    let mut known: HashMap<ValueId, ValueId> = HashMap::new();
    let mut smaller: Vec<(ValueId, ValueId)> = Vec::new();
    let mut created: Vec<(usize, ValueId, bool)> = Vec::new();
    let mut used: HashSet<ValueId> = HashSet::new();
    // Обход дерева доминаторов: (блок, вошли ли, что вернуть при выходе).
    enum Step {
        Enter(usize),
        Leave {
            condition: Option<(ValueId, Option<ValueId>)>,
            smaller_count: usize,
        },
    }
    let mut stack = vec![Step::Enter(0)];
    while let Some(step) = stack.pop() {
        let block = match step {
            Step::Enter(block) => block,
            Step::Leave {
                condition,
                smaller_count,
            } => {
                if let Some((condition, previous)) = condition {
                    match previous {
                        Some(previous) => known.insert(condition, previous),
                        None => known.remove(&condition),
                    };
                }
                smaller.truncate(smaller_count);
                continue;
            }
        };
        let smaller_count = smaller.len();
        let mut restored = None;
        if let Some((condition, value)) = entry_facts[block] {
            // Константа условия; командой блока она станет, только если пригодится.
            function.value_types.push(IrType::Boolean);
            let constant = ValueId(function.value_types.len() - 1);
            created.push((block, constant, value));
            restored = Some((condition, known.insert(condition, constant)));
            if let Some(Operation::Compare {
                comparison,
                left,
                right,
            }) = definitions.get(&condition)
                && matches!(function.value_types[left.0], IrType::Integer(_))
            {
                match (comparison, value) {
                    (Comparison::Less, true) | (Comparison::GreaterOrEqual, false) => {
                        smaller.push((*left, *right));
                    }
                    (Comparison::Greater, true) | (Comparison::LessOrEqual, false) => {
                        smaller.push((*right, *left));
                    }
                    _ => {}
                }
            }
        }
        if !known.is_empty() || !smaller.is_empty() {
            let value_types = &function.value_types;
            let block_data = &mut function.blocks[block];
            for instruction in &mut block_data.instructions {
                visit_operands_mut(&mut instruction.operation, |value| {
                    if let Some(constant) = known.get(value) {
                        *value = *constant;
                        used.insert(*constant);
                    }
                });
                if let Operation::Binary {
                    operator,
                    mode: mode @ ArithmeticMode::Checked,
                    left,
                    right,
                } = &mut instruction.operation
                    && let IrType::Integer(integer) = value_types[left.0]
                    && cannot_overflow(
                        *operator,
                        *left,
                        *right,
                        integer.maximum(),
                        &smaller,
                        &integer_constants,
                    )
                {
                    *mode = ArithmeticMode::Wrapping;
                    is_changed = true;
                }
            }
            block_data.terminator.visit_operands_mut(|value| {
                if let Some(constant) = known.get(value) {
                    *value = *constant;
                    used.insert(*constant);
                }
            });
        }
        stack.push(Step::Leave {
            condition: restored,
            smaller_count,
        });
        for child in children[block].iter().rev() {
            stack.push(Step::Enter(*child));
        }
    }
    // Константа — первой командой блока, с которого условие известно.
    for (block, constant, value) in created {
        if used.contains(&constant) {
            function.blocks[block].instructions.insert(
                0,
                Instruction {
                    result: constant,
                    operation: Operation::Constant(Constant::Boolean(value)),
                    position: None,
                },
            );
            is_changed = true;
        }
    }
    is_changed
}

/// Не может ли проверяемая операция переполниться при известных «меньше».
fn cannot_overflow(
    operator: BinaryOperator,
    left: ValueId,
    right: ValueId,
    maximum: i128,
    smaller: &[(ValueId, ValueId)],
    constants: &HashMap<ValueId, i128>,
) -> bool {
    let constant = |value: ValueId| constants.get(&value).copied();
    match operator {
        // `x + c` при `x < y`: `x + 1` не больше `y`; при известном `y` — счёт точный.
        BinaryOperator::Add => {
            let (value, added) = match (constant(left), constant(right)) {
                (None, Some(added)) => (left, added),
                (Some(added), None) => (right, added),
                _ => return false,
            };
            if added < 0 {
                return false;
            }
            smaller.iter().any(|(less, greater)| {
                *less == value
                    && (added <= 1
                        || constant(*greater).is_some_and(|bound| bound - 1 + added <= maximum))
            })
        }
        // `y - 1` при `x < y`: `y` больше наименьшего числа типа.
        BinaryOperator::Subtract => {
            constant(right) == Some(1) && smaller.iter().any(|(_, greater)| *greater == left)
        }
        _ => false,
    }
}

// ----- 3. Переход по параметру блока -----

/// Возвращает `true`, если что-то изменилось.
pub fn thread_jumps(function: &mut Function) -> bool {
    // Сколько раз используется каждое значение (параметр-условие должен читаться только
    // переходом своего блока).
    let mut uses: HashMap<ValueId, usize> = HashMap::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            for operand in instruction.operation.operands() {
                *uses.entry(operand).or_default() += 1;
            }
        }
        for operand in block.terminator.operands() {
            *uses.entry(operand).or_default() += 1;
        }
    }
    let mut is_changed = false;
    for middle in 1..function.blocks.len() {
        let block = &function.blocks[middle];
        let Terminator::Branch {
            condition,
            if_true,
            if_false,
        } = block.terminator
        else {
            continue;
        };
        if !block.instructions.is_empty() || if_true.0 == middle || if_false.0 == middle {
            continue;
        }
        let Some(position) = block
            .parameters
            .iter()
            .position(|parameter| *parameter == condition)
        else {
            continue;
        };
        let is_only_branched_on = block.parameters.iter().all(|parameter| {
            let count = uses.get(parameter).copied().unwrap_or(0);
            if *parameter == condition {
                count == 1
            } else {
                count == 0
            }
        });
        if !is_only_branched_on {
            continue;
        }
        for source in 0..function.blocks.len() {
            if source == middle {
                continue;
            }
            let Terminator::Jump { target, arguments } = &function.blocks[source].terminator else {
                continue;
            };
            if target.0 != middle {
                continue;
            }
            let passed = arguments[position];
            function.blocks[source].terminator = Terminator::Branch {
                condition: passed,
                if_true,
                if_false,
            };
            is_changed = true;
        }
    }
    is_changed
}

// ----- 4. Условие перехода — рядом с переходом -----

/// Последний шаг перед генератором кода: `branch (not x), A, B` становится
/// `branch x, B, A`, а сравнение, которое нужно только переходу своего блока, встаёт
/// последней командой блока — генератор сливает такую пару в `cmp` и условный переход,
/// без сборки `boolean`. Возвращает `true`, если что-то изменилось.
pub fn place_branch_conditions(function: &mut Function) -> bool {
    let mut uses: HashMap<ValueId, usize> = HashMap::new();
    let mut negations: HashMap<ValueId, ValueId> = HashMap::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            for operand in instruction.operation.operands() {
                *uses.entry(operand).or_default() += 1;
            }
            if let Operation::Unary {
                operator: UnaryOperator::LogicalNot,
                operand,
            } = instruction.operation
            {
                negations.insert(instruction.result, operand);
            }
        }
        for operand in block.terminator.operands() {
            *uses.entry(operand).or_default() += 1;
        }
    }
    let mut is_changed = false;
    for block in &mut function.blocks {
        let Terminator::Branch {
            condition,
            if_true,
            if_false,
        } = &mut block.terminator
        else {
            continue;
        };
        if let Some(inner) = negations.get(condition) {
            // Отрицание останется без читателей, если переход был единственным.
            *uses.entry(*condition).or_default() -= 1;
            *uses.entry(*inner).or_default() += 1;
            *condition = *inner;
            std::mem::swap(if_true, if_false);
            is_changed = true;
        }
        let condition = *condition;
        if uses.get(&condition).copied() != Some(1) {
            continue;
        }
        let Some(place) = block
            .instructions
            .iter()
            .position(|instruction| instruction.result == condition)
        else {
            continue;
        };
        if place + 1 == block.instructions.len()
            || !matches!(
                block.instructions[place].operation,
                Operation::Compare { .. }
            )
        {
            continue;
        }
        let compare = block.instructions.remove(place);
        block.instructions.push(compare);
        is_changed = true;
    }
    is_changed
}
