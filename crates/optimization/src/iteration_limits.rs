//! Снятие доказанных проверок `maximum_iterations`.
//!
//! `while (…) maximum_iterations N` считает шаги: параметр начала цикла `c` (до цикла — 0),
//! на каждом шаге `c + 1` сравнивается с `N`, больше — остановка. Если по другой
//! переменной цикла видно, что шагов не может быть больше `N`, проверка лишняя: сравнение
//! становится `false`, счётчик и остановку убирают другие шаги оптимизатора.
//!
//! Доказательство — по проверке выхода `T` (переход, одна ветвь которого выходит из цикла):
//! она стоит на каждом пути шага от начала до обратного перехода, и шаг продолжается,
//! только если проверяемое число `t` удовлетворяет условию. Переменная `x` — параметр
//! начала; на следующий шаг переходит `f(x)`:
//! - **рост на постоянное** `x + d` (`d ≥ 1`) от известного начала `s`, условие `t < U`
//!   или `t ≤ U` с известной сверху границей `U` (константа, `Minimum` с константой):
//!   `t = x + e` проходит на шаге `k`, только если `s + d·k + e ≤ U`;
//! - **удвоение** `x' ≥ 2x + 1` (`x * 2 + 1`, выбор из таких), условие `t < U`: на шаге `k`
//!   `x ≥ 2^k − 1`, и число ширины `w` проходит не дольше `w` шагов;
//! - **деление пополам** `x' ≤ x / 2` (`x / m`, `(x − 1) / m`, `x >> s`), условие `x > L`:
//!   `x ≥ 1` держится не дольше `w` шагов.
//!
//! Проверок счётчика не больше числа шагов, прошедших `T` (если `T` стоит до проверки
//! счётчика), или на одну больше (если после). Только беззнаковые целые: у них нет
//! отрицательных значений, и границы складываются просто.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, Function, IrType, MathFunction,
    Operation, Terminator, TrapCode, ValueId,
};

use crate::loop_invariants::find_loops;

/// Ответ — изменилось ли что-то.
pub fn remove_proven_iteration_limits(function: &mut Function) -> bool {
    if function.blocks.len() < 2 {
        return false;
    }
    let loops = find_loops(function);
    if loops.is_empty() {
        return false;
    }
    let facts = Facts::of(function);
    let mut proven = Vec::new();
    for (header, blocks) in &loops {
        if let Some(found) = proven_counter(function, &facts, *header, blocks) {
            proven.push(found);
        }
    }
    let is_changed = !proven.is_empty();
    for (compare, step) in proven {
        if let Some(instruction) = facts.instruction_mut(function, compare) {
            instruction.operation = Operation::Constant(Constant::Boolean(false));
        }
        if let Some(instruction) = facts.instruction_mut(function, step)
            && let Operation::Binary { mode, .. } = &mut instruction.operation
        {
            *mode = ArithmeticMode::Wrapping;
        }
    }
    is_changed
}

/// Где определено каждое значение и чем.
struct Facts {
    definitions: HashMap<ValueId, (usize, usize)>,
    operations: HashMap<ValueId, Operation>,
    predecessors: Vec<Vec<usize>>,
}

impl Facts {
    fn of(function: &Function) -> Self {
        let mut definitions = HashMap::new();
        let mut operations = HashMap::new();
        // Заворачивающие действия, которые по диапазонам не заворачиваются (их такими
        // сделал `value_ranges`), для доказательств — как проверяемые.
        let without_wrapping = crate::value_ranges::values_without_wrapping(function);
        for (block_index, block) in function.blocks.iter().enumerate() {
            for (position, instruction) in block.instructions.iter().enumerate() {
                definitions.insert(instruction.result, (block_index, position));
                let mut operation = instruction.operation.clone();
                if without_wrapping.contains(&instruction.result)
                    && let Operation::Binary { mode, .. } = &mut operation
                {
                    *mode = ArithmeticMode::Checked;
                }
                operations.insert(instruction.result, operation);
            }
        }
        let predecessors = function
            .predecessors()
            .into_iter()
            .map(|blocks| blocks.into_iter().map(|block| block.0).collect())
            .collect();
        Facts {
            definitions,
            operations,
            predecessors,
        }
    }

    fn instruction_mut<'function>(
        &self,
        function: &'function mut Function,
        value: ValueId,
    ) -> Option<&'function mut intermediate_representation::Instruction> {
        let (block, position) = *self.definitions.get(&value)?;
        function.blocks[block].instructions.get_mut(position)
    }

    fn constant(&self, value: ValueId) -> Option<i128> {
        match self.operations.get(&value) {
            Some(Operation::Constant(Constant::Integer(number))) => Some(*number),
            _ => None,
        }
    }
}

/// Беззнаковое целое: ширина в битах.
fn unsigned_bits(function: &Function, value: ValueId) -> Option<u32> {
    match function.value_types[value.0] {
        IrType::Integer(integer) if !integer.is_signed => Some(integer.bits),
        _ => None,
    }
}

/// Сравнение и счётчик проверки `maximum_iterations`, если она доказана лишней.
fn proven_counter(
    function: &Function,
    facts: &Facts,
    header: usize,
    blocks: &HashSet<usize>,
) -> Option<(ValueId, ValueId)> {
    // Вход и единственный обратный переход.
    let outside: Vec<usize> = facts.predecessors[header]
        .iter()
        .copied()
        .filter(|block| !blocks.contains(block))
        .collect();
    let latches: Vec<usize> = facts.predecessors[header]
        .iter()
        .copied()
        .filter(|block| blocks.contains(block))
        .collect();
    let ([preheader], [latch]) = (outside.as_slice(), latches.as_slice()) else {
        return None;
    };
    let entry_arguments = jump_arguments(function, *preheader, header)?;
    let back_arguments = jump_arguments(function, *latch, header)?;
    let parameters = &function.blocks[header].parameters;

    // Счётчик: 0 на входе, `c + 1` на обратном переходе, сравнение `c + 1 > N` ведёт в
    // остановку «шагов больше обещанного».
    let mut counter = None;
    for (position, parameter) in parameters.iter().enumerate() {
        if facts.constant(entry_arguments[position]) != Some(0) {
            continue;
        }
        let step = back_arguments[position];
        let Some(Operation::Binary {
            operator: BinaryOperator::Add,
            left,
            right,
            ..
        }) = facts.operations.get(&step)
        else {
            continue;
        };
        if !(*left == *parameter && facts.constant(*right) == Some(1)) {
            continue;
        }
        let Some((block, compare, limit)) = limit_check(function, facts, step, blocks) else {
            continue;
        };
        counter = Some((position, step, block, compare, limit));
        break;
    }
    let (counter_position, step, check_block, compare, limit) = counter?;

    // Проверки выхода: блоки цикла, одна ветвь которых выходит из него.
    for &test_block in blocks {
        let Terminator::Branch {
            condition,
            if_true,
            if_false,
        } = function.blocks[test_block].terminator
        else {
            continue;
        };
        let (stay_when, _) = match (blocks.contains(&if_true.0), blocks.contains(&if_false.0)) {
            (true, false) => (true, if_true),
            (false, true) => (false, if_false),
            _ => continue,
        };
        // Каждый путь шага до обратного перехода проходит проверку.
        if reaches_avoiding(function, blocks, header, *latch, test_block) {
            continue;
        }
        let Some(passing) = passing_steps(
            function,
            facts,
            condition,
            stay_when,
            parameters,
            &entry_arguments,
            &back_arguments,
            counter_position,
        ) else {
            continue;
        };
        // Проверка выхода перед проверкой счётчика — та выполняется только на прошедших
        // шагах; после неё — ещё на одном (последнем, где выход и случится).
        let before_check = !reaches_avoiding(function, blocks, header, check_block, test_block);
        let checks = if before_check { passing } else { passing + 1 };
        if checks <= limit {
            return Some((compare, step));
        }
    }
    None
}

/// Аргументы перехода `from` → `to` (безусловного).
fn jump_arguments(function: &Function, from: usize, to: usize) -> Option<Vec<ValueId>> {
    match &function.blocks[from].terminator {
        Terminator::Jump { target, arguments } if target.0 == to => Some(arguments.clone()),
        _ => None,
    }
}

/// `step > N` переходом в остановку `IterationLimitExceeded`: блок, сравнение, `N`.
fn limit_check(
    function: &Function,
    facts: &Facts,
    step: ValueId,
    blocks: &HashSet<usize>,
) -> Option<(usize, ValueId, i128)> {
    for &block in blocks {
        let Terminator::Branch {
            condition, if_true, ..
        } = function.blocks[block].terminator
        else {
            continue;
        };
        let Some(Operation::Compare {
            comparison: Comparison::Greater,
            left,
            right,
        }) = facts.operations.get(&condition)
        else {
            continue;
        };
        if *left != step {
            continue;
        }
        let Some(limit) = facts.constant(*right) else {
            continue;
        };
        let stop = &function.blocks[if_true.0];
        if stop.instructions.is_empty()
            && matches!(
                stop.terminator,
                Terminator::Trap(TrapCode::IterationLimitExceeded)
            )
        {
            return Some((block, condition, limit));
        }
    }
    None
}

/// Есть ли в цикле путь от `from` до `to`, минующий `avoid` (без обратных переходов).
fn reaches_avoiding(
    function: &Function,
    blocks: &HashSet<usize>,
    from: usize,
    to: usize,
    avoid: usize,
) -> bool {
    if from == avoid {
        return false;
    }
    let mut seen = HashSet::from([from]);
    let mut stack = vec![from];
    while let Some(block) = stack.pop() {
        if block == to {
            return true;
        }
        for target in function.blocks[block].terminator.targets() {
            let target = target.0;
            if target == from || target == avoid || !blocks.contains(&target) {
                continue;
            }
            if seen.insert(target) {
                stack.push(target);
            }
        }
    }
    false
}

/// Сколько самое большее шагов (с номерами 0, 1, …) проходит проверка `condition`
/// (шаг продолжается, когда условие равно `stay_when`).
#[allow(clippy::too_many_arguments)]
fn passing_steps(
    function: &Function,
    facts: &Facts,
    condition: ValueId,
    stay_when: bool,
    parameters: &[ValueId],
    entry_arguments: &[ValueId],
    back_arguments: &[ValueId],
    counter_position: usize,
) -> Option<i128> {
    let Some(Operation::Compare {
        comparison,
        left,
        right,
    }) = facts.operations.get(&condition)
    else {
        return None;
    };
    // Условие продолжения как `t < U`, `t ≤ U` или `t > L`, `t ≥ L` (t — слева).
    let comparison = if stay_when {
        *comparison
    } else {
        negate(*comparison)?
    };
    let forms = [
        (*left, *right, comparison),
        (*right, *left, mirror(comparison)?),
    ];
    for (tested, other, comparison) in forms {
        let bits = unsigned_bits(function, tested)?;
        for (position, parameter) in parameters.iter().enumerate() {
            if position == counter_position {
                continue;
            }
            let next = back_arguments[position];
            // t — x, x + e или следующее значение x.
            let (offset, is_next) = if tested == *parameter {
                (0, false)
            } else if tested == next {
                (0, true)
            } else if let Some(offset) = added_constant(facts, tested, *parameter) {
                (offset, false)
            } else {
                continue;
            };
            let found = match comparison {
                Comparison::Less | Comparison::LessOrEqual => {
                    let strict = comparison == Comparison::Less;
                    growing_steps(
                        facts,
                        bits,
                        *parameter,
                        entry_arguments[position],
                        next,
                        other,
                        offset,
                        is_next,
                        strict,
                    )
                }
                Comparison::Greater if offset == 0 => {
                    halving_steps(facts, bits, *parameter, next, is_next)
                }
                _ => None,
            };
            if found.is_some() {
                return found;
            }
        }
    }
    None
}

fn negate(comparison: Comparison) -> Option<Comparison> {
    Some(match comparison {
        Comparison::Less => Comparison::GreaterOrEqual,
        Comparison::LessOrEqual => Comparison::Greater,
        Comparison::Greater => Comparison::LessOrEqual,
        Comparison::GreaterOrEqual => Comparison::Less,
        _ => return None,
    })
}

/// То же условие с переставленными сторонами.
fn mirror(comparison: Comparison) -> Option<Comparison> {
    Some(match comparison {
        Comparison::Less => Comparison::Greater,
        Comparison::LessOrEqual => Comparison::GreaterOrEqual,
        Comparison::Greater => Comparison::Less,
        Comparison::GreaterOrEqual => Comparison::LessOrEqual,
        _ => return None,
    })
}

/// `value = base + e` с постоянным `e ≥ 0`.
fn added_constant(facts: &Facts, value: ValueId, base: ValueId) -> Option<i128> {
    match facts.operations.get(&value) {
        Some(Operation::Binary {
            operator: BinaryOperator::Add,
            left,
            right,
            ..
        }) => {
            let constant = if *left == base {
                facts.constant(*right)
            } else if *right == base {
                facts.constant(*left)
            } else {
                return None;
            };
            constant.filter(|added| *added >= 0)
        }
        _ => None,
    }
}

/// Наибольшее значение, если оно известно: константа или `Minimum` с известным.
fn upper_bound(facts: &Facts, value: ValueId, bits: u32) -> i128 {
    let maximum = (1i128 << bits) - 1;
    if let Some(constant) = facts.constant(value) {
        return constant.min(maximum);
    }
    match facts.operations.get(&value) {
        Some(Operation::Math {
            function: MathFunction::Minimum,
            arguments,
        }) => arguments
            .iter()
            .map(|argument| upper_bound(facts, *argument, bits))
            .min()
            .unwrap_or(maximum),
        _ => maximum,
    }
}

/// Нижняя граница следующего значения как `a·x + b` (`a ≥ 1`, `b ≥ 0`): сложение и
/// умножение на постоянные, выбор — меньшее из двух. Заворачивающее действие могло бы
/// дать меньше — с ним границы нет, кроме роста на постоянное (`a = 1`): там
/// заворачивание исключает сама проверка выхода (`growing_steps`).
fn lower_affine(facts: &Facts, value: ValueId, x: ValueId, depth: usize) -> Option<(i128, i128)> {
    if value == x {
        return Some((1, 0));
    }
    if depth > 8 {
        return None;
    }
    let operation = facts.operations.get(&value)?;
    if let Operation::Binary {
        operator: BinaryOperator::Multiply,
        mode: ArithmeticMode::Wrapping,
        ..
    } = operation
    {
        return None;
    }
    if let Operation::Binary {
        operator: BinaryOperator::Add,
        mode: ArithmeticMode::Wrapping,
        left,
        right,
    } = operation
        && *left != x
        && *right != x
    {
        return None;
    }
    match operation {
        Operation::Binary {
            operator: BinaryOperator::Add,
            left,
            right,
            ..
        } => {
            if let Some(added) = facts.constant(*right) {
                let (a, b) = lower_affine(facts, *left, x, depth + 1)?;
                (added >= 0).then_some((a, b + added))
            } else if let Some(added) = facts.constant(*left) {
                let (a, b) = lower_affine(facts, *right, x, depth + 1)?;
                (added >= 0).then_some((a, b + added))
            } else {
                None
            }
        }
        Operation::Binary {
            operator: BinaryOperator::Multiply,
            left,
            right,
            ..
        } => {
            let (inner, factor) = if let Some(factor) = facts.constant(*right) {
                (*left, factor)
            } else {
                (*right, facts.constant(*left)?)
            };
            let (a, b) = lower_affine(facts, inner, x, depth + 1)?;
            (factor >= 1).then_some((a * factor, b * factor))
        }
        Operation::Select {
            if_true, if_false, ..
        } => {
            let first = lower_affine(facts, *if_true, x, depth + 1)?;
            let second = lower_affine(facts, *if_false, x, depth + 1)?;
            Some((first.0.min(second.0), first.1.min(second.1)))
        }
        _ => None,
    }
}

/// Растущая переменная и условие `t < U` (`strict`) или `t ≤ U`.
#[allow(clippy::too_many_arguments)]
fn growing_steps(
    facts: &Facts,
    bits: u32,
    x: ValueId,
    start: ValueId,
    next: ValueId,
    bound: ValueId,
    offset: i128,
    is_next: bool,
    strict: bool,
) -> Option<i128> {
    let maximum = (1i128 << bits) - 1;
    let bound = upper_bound(facts, bound, bits) - i128::from(strict);
    let (a, b) = lower_affine(facts, next, x, 0)?;
    if a == 1 {
        // `x + d`: шаг `k` — `s + d·k`; проверяемое — `+ e` (у следующего — ещё `+ d`).
        let d = b;
        let start = facts.constant(start)?;
        if d < 1 {
            return None;
        }
        // Сложение не должно завернуться, пока условие держится.
        if bound + d > maximum {
            return None;
        }
        let first = start + offset + if is_next { d } else { 0 };
        if first > bound {
            return Some(0);
        }
        return Some((bound - first) / d + 1);
    }
    if a >= 2 && b >= 1 && !has_wrapping(facts, next, x, 0) {
        // `x ≥ 2^k − 1` на шаге `k` (у следующего — `2^(k+1) − 1`), а `t ≤ U ≤ 2^w − 1`.
        let _ = offset;
        let mut steps = 0i128;
        let mut least = if is_next { 1i128 } else { 0 };
        while least <= bound && steps <= 256 {
            steps += 1;
            least = least * 2 + 1;
        }
        return (steps <= 256).then_some(steps);
    }
    None
}

/// Убывающая вдвое переменная и условие `x > L`: `x ≥ 1`, а `x ≤ (2^w − 1) / 2^k`.
/// Проверяется следующее значение (`is_next`, цикл после поворота) — на шаг меньше; тогда
/// только `x / m` и `x >> s`: `(x − 1)` при `x = 0` на первом шаге не под условием.
fn halving_steps(
    facts: &Facts,
    bits: u32,
    x: ValueId,
    next: ValueId,
    is_next: bool,
) -> Option<i128> {
    let divisor = halved_by(facts, next, x, is_next)?;
    if divisor < 2 {
        return None;
    }
    let mut most = (1i128 << bits) - 1;
    let mut steps = 0;
    while most >= 1 {
        steps += 1;
        most /= divisor;
    }
    Some(if is_next { steps - 1 } else { steps })
}

/// `next ≤ x / m`: `x / m`, `(x − 1) / m` (под `x > L` нет заворачивания), `x >> s`.
fn halved_by(facts: &Facts, next: ValueId, x: ValueId, is_direct_only: bool) -> Option<i128> {
    let (dividend, divisor) = match facts.operations.get(&next)? {
        Operation::Binary {
            operator: BinaryOperator::Divide,
            left,
            right,
            ..
        } => (*left, facts.constant(*right)?),
        Operation::Binary {
            operator: BinaryOperator::ShiftRight,
            left,
            right,
            ..
        } => {
            let shift = facts.constant(*right)?;
            if !(1..63).contains(&shift) {
                return None;
            }
            (*left, 1i128 << shift)
        }
        _ => return None,
    };
    if dividend == x {
        return Some(divisor);
    }
    if is_direct_only {
        return None;
    }
    match facts.operations.get(&dividend)? {
        Operation::Binary {
            operator: BinaryOperator::Subtract,
            left,
            right,
            ..
        } if *left == x && facts.constant(*right) == Some(1) => Some(divisor),
        _ => None,
    }
}

/// Есть ли заворачивающее действие в цепочке от `x` до `value` (тогда рост не доказан).
fn has_wrapping(facts: &Facts, value: ValueId, x: ValueId, depth: usize) -> bool {
    if value == x || depth > 8 {
        return false;
    }
    match facts.operations.get(&value) {
        Some(Operation::Binary {
            mode, left, right, ..
        }) => {
            *mode == ArithmeticMode::Wrapping
                || has_wrapping(facts, *left, x, depth + 1)
                || has_wrapping(facts, *right, x, depth + 1)
        }
        Some(Operation::Select {
            if_true, if_false, ..
        }) => {
            has_wrapping(facts, *if_true, x, depth + 1)
                || has_wrapping(facts, *if_false, x, depth + 1)
        }
        _ => false,
    }
}
