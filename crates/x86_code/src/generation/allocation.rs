//! Раскладка значений по регистрам: живость по блокам и линейное сканирование.
//!
//! Значения целых, `boolean`, адресов и составных (в регистре — адрес содержимого)
//! получают регистры `rbx`, `r12`–`r15` (живут и через вызовы) и `r8`–`r10` (только между
//! вызовами); дробные и векторы — `xmm6`–`xmm15` (только между вызовами). Это регистры,
//! которые сохраняют обе системы (System V и Windows) — значит, их сохраняют и функции
//! среды выполнения; свои функции сохраняют те из них, которые используют. Поэтому значение
//! в регистре переживает любой вызов. Остальные регистры — рабочие у команд (`rax`, `rcx`,
//! `rdx`, `rsi`, `rdi`, `r8`–`r11`) и никогда не держат значения между командами.
//!
//! Время жизни значения — один отрезок номеров команд (от определения до последнего
//! использования, а внутри цикла — до конца цикла): просто и надёжно. Если регистров не
//! хватает, в памяти остаётся значение с самой редкой работой на длину жизни. Результат
//! берёт, если можно, регистр операнда, который на нём кончается (`add r, x` без `mov`), или
//! регистр, где его ждёт параметр блока (переход тогда ничего не пересылает).

use intermediate_representation::{
    BinaryOperator, Comparison, ConversionMode, Function, IrType, Operation, Terminator, ValueId,
};

use super::ValueClass;
use crate::encoding::{Register, VectorRegister};

/// Регистры для значений — те, что сохраняют все.
pub(super) const ALLOCATABLE: [Register; 5] = [
    Register::Rbx,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];

/// Регистры для значений, которые не живут через вызов: вызов (среды или свой) может их
/// поменять. Команды их как рабочие не используют.
pub(super) const CALL_CLOBBERED: [Register; 3] = [Register::R8, Register::R9, Register::R10];

/// Регистры SIMD для дробных значений. `xmm0`–`xmm5` — рабочие у команд.
pub(super) const VECTOR_ALLOCATABLE: [VectorRegister; 10] = [
    VectorRegister(6),
    VectorRegister(7),
    VectorRegister(8),
    VectorRegister(9),
    VectorRegister(10),
    VectorRegister(11),
    VectorRegister(12),
    VectorRegister(13),
    VectorRegister(14),
    VectorRegister(15),
];

/// Раскладка: регистр общего назначения или SIMD каждого значения (`None` — в ячейке).
pub(super) struct Allocation {
    pub(super) registers: Vec<Option<Register>>,
    pub(super) vector_registers: Vec<Option<VectorRegister>>,
}

/// Раскладывает значения по регистрам. Значения из `excluded` (константы, слитые
/// сравнения) регистра не получают. Дробные получают регистр SIMD, только если не живут
/// через вызов: функции среды (System V) и свои функции меняют все регистры SIMD.
pub(super) fn allocate_registers(
    function: &Function,
    classes: &[ValueClass],
    excluded: &[bool],
) -> Allocation {
    let value_count = classes.len();
    let (intervals, calls) = live_intervals(function, classes, value_count);
    let registers = allocate_class(
        &intervals,
        classes,
        excluded,
        function,
        &ALLOCATABLE,
        &CALL_CLOBBERED,
        |class| {
            matches!(
                class,
                ValueClass::Integer(_)
                    | ValueClass::Boolean
                    | ValueClass::Address
                    | ValueClass::Composite
            )
        },
        &calls,
    );
    let vector_registers = allocate_class(
        &intervals,
        classes,
        excluded,
        function,
        &[],
        &VECTOR_ALLOCATABLE,
        |class| {
            matches!(
                class,
                ValueClass::Float32 | ValueClass::Float64 | ValueClass::Vector(_)
            )
        },
        &calls,
    );
    Allocation {
        registers,
        vector_registers,
    }
}

/// Линейное сканирование одного вида регистров. Регистры `safe` переживают вызовы,
/// `clobbered` — нет: их получает только значение, отрезок которого не содержит вызова
/// (включая вызов, который читает значение последним: аргументы среды раскладываются по
/// регистрам по очереди и могли бы затереть друг друга). Таким значениям сначала даются
/// `clobbered`, чтобы `safe` оставались тем, что живёт через вызовы.
#[allow(clippy::too_many_arguments)]
fn allocate_class<R: Copy + PartialEq>(
    intervals: &[Option<(usize, usize)>],
    classes: &[ValueClass],
    excluded: &[bool],
    function: &Function,
    safe: &[R],
    clobbered: &[R],
    suits: impl Fn(ValueClass) -> bool,
    calls: &[usize],
) -> Vec<Option<R>> {
    let value_count = classes.len();
    let mut registers = vec![None; value_count];
    let weights = use_weights(function, value_count);
    let sharable = sharable_operands(function, classes);
    let partners = jump_partners(function, classes);
    // Значения, которым нужна именно память: аргументы ядер и рисования передаются адресом
    // своей ячейки.
    let mut needs_memory = vec![false; value_count];
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        if let Operation::GpuRun { arguments, .. } | Operation::GpuDraw { arguments, .. } =
            &instruction.operation
        {
            for argument in arguments {
                needs_memory[argument.0] = true;
            }
        }
    }
    // (начало, конец, значение, живёт ли через вызов)
    let mut candidates: Vec<(usize, usize, usize, bool)> = intervals
        .iter()
        .enumerate()
        .filter_map(|(value, interval)| {
            let (start, end) = (*interval)?;
            let crosses_call = calls.iter().any(|call| start < *call && *call <= end);
            let suitable = suits(classes[value]) && !needs_memory[value] && !excluded[value];
            let possible = !crosses_call || !safe.is_empty();
            (suitable && possible).then_some((start, end, value, crosses_call))
        })
        .collect();
    candidates.sort_unstable_by_key(|(start, end, value, _)| (*start, *end, *value));
    // Занятые сейчас: (конец, значение, регистр).
    let mut active: Vec<(usize, usize, R)> = Vec::new();
    let mut free: Vec<R> = clobbered.iter().chain(safe).copied().collect();
    for (start, end, value, crosses_call) in candidates {
        // Освободить регистры значений, которые кончились раньше начала этого. Операнд,
        // который кончается на этой команде и который команда читает до записи результата,
        // тоже отдаёт свой регистр: результат может его занять.
        let dying = &sharable[value];
        active.retain(|(active_end, active_value, register)| {
            let is_dying_source =
                dying.contains(active_value) && *active_end == start && !crosses_call;
            if *active_end < start || is_dying_source {
                free.push(*register);
                false
            } else {
                true
            }
        });
        // Сначала — регистр, где значение ждёт (или откуда приходит) параметр перехода,
        // потом — регистр кончившегося операнда.
        let preferred = partners[value]
            .iter()
            .chain(dying)
            .filter_map(|other| registers[*other])
            .find(|register| free.contains(register) && (!crosses_call || safe.contains(register)));
        if let Some(register) = preferred {
            free.retain(|known| *known != register);
            registers[value] = Some(register);
            active.push((end, value, register));
            continue;
        }
        let allowed = |register: &R| !crosses_call || safe.contains(register);
        // Свободный разрешённый: сначала из тех, что не переживают вызовы.
        let choice = clobbered
            .iter()
            .chain(safe)
            .copied()
            .find(|register| allowed(register) && free.contains(register));
        if let Some(register) = choice {
            free.retain(|known| *known != register);
            registers[value] = Some(register);
            active.push((end, value, register));
            continue;
        }
        // Свободных нет: в памяти остаётся самое «лёгкое» значение — с наименьшей
        // плотностью использований (вес использований на длину жизни; в цикле
        // использование весит больше): долгоживущее значение с редкими использованиями
        // дешевле держать в памяти, чем короткое промежуточное. Выбор — из занимающих
        // разрешённый регистр.
        let density = |value: usize, interval_start: usize, interval_end: usize| {
            let length = (interval_end - interval_start + 1) as u128;
            u128::from(weights[value]) * 1024 / length
        };
        let lightest = active
            .iter()
            .enumerate()
            .filter(|(_, (_, _, register))| allowed(register))
            .min_by_key(|(_, (active_end, active_value, _))| {
                let active_start = intervals[*active_value].map_or(0, |(start, _)| start);
                density(*active_value, active_start, *active_end)
            })
            .map(|(position, _)| position);
        if let Some(lightest) = lightest
            && {
                let (active_end, active_value, _) = active[lightest];
                let active_start = intervals[active_value].map_or(0, |(start, _)| start);
                density(active_value, active_start, active_end) < density(value, start, end)
            }
        {
            let (_, spilled, register) = active.swap_remove(lightest);
            registers[spilled] = None;
            registers[value] = Some(register);
            active.push((end, value, register));
        }
    }
    registers
}

/// Операнды, чей регистр может занять результат, если операнд на этой команде кончается:
/// источник копии (целое в целое без проверки, смена типа указателя), указатель адреса
/// поля (`lea` читает его до записи) и операнды целого
/// действия — левое (команда кладёт его в регистр результата первым) и правое у
/// перестановочного (генератор тогда меняет их местами). Остальное команда читает до записи
/// результата.
fn sharable_operands(function: &Function, classes: &[ValueClass]) -> Vec<Vec<usize>> {
    let mut sharable = vec![Vec::new(); classes.len()];
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        let operands = match &instruction.operation {
            Operation::Convert {
                value,
                mode: ConversionMode::Exact | ConversionMode::Wrapping,
            } if matches!(
                classes[value.0],
                ValueClass::Integer(_) | ValueClass::Boolean
            ) && matches!(classes[instruction.result.0], ValueClass::Integer(_)) =>
            {
                vec![value.0]
            }
            Operation::PointerCast { pointer } | Operation::FieldAddress { pointer, .. } => {
                vec![pointer.0]
            }
            Operation::Binary {
                operator,
                left,
                right,
                ..
            } if matches!(
                classes[left.0],
                ValueClass::Integer(_) | ValueClass::Boolean
            ) =>
            {
                if is_commutative(*operator) {
                    vec![left.0, right.0]
                } else {
                    vec![left.0]
                }
            }
            _ => Vec::new(),
        };
        sharable[instruction.result.0] = operands;
    }
    sharable
}

/// Перестановочное целое действие: генератор может поменять операнды местами.
pub(super) fn is_commutative(operator: BinaryOperator) -> bool {
    matches!(
        operator,
        BinaryOperator::Add
            | BinaryOperator::Multiply
            | BinaryOperator::BitwiseAnd
            | BinaryOperator::BitwiseOr
            | BinaryOperator::BitwiseXor
    )
}

/// Пары «аргумент перехода — параметр блока» (в обе стороны): в одном регистре переход их
/// не пересылает. Кроме составных (их содержимое копируется всегда).
fn jump_partners(function: &Function, classes: &[ValueClass]) -> Vec<Vec<usize>> {
    let mut partners = vec![Vec::new(); classes.len()];
    for block in &function.blocks {
        let Terminator::Jump { target, arguments } = &block.terminator else {
            continue;
        };
        for (argument, parameter) in arguments.iter().zip(&function.blocks[target.0].parameters) {
            if argument != parameter && classes[parameter.0] != ValueClass::Composite {
                partners[argument.0].push(parameter.0);
                partners[parameter.0].push(argument.0);
            }
        }
    }
    partners
}

/// Вес использований каждого значения: использование в блоке глубины цикла `d` весит
/// `8^d` (глубина — сколько обратных переходов накрывают блок в порядке блоков).
fn use_weights(function: &Function, value_count: usize) -> Vec<u64> {
    let block_count = function.blocks.len();
    let mut depth = vec![0u32; block_count];
    for (source, block) in function.blocks.iter().enumerate() {
        for target in block.terminator.targets() {
            if target.0 <= source {
                for level in &mut depth[target.0..=source] {
                    *level += 1;
                }
            }
        }
    }
    let mut weights = vec![0u64; value_count];
    for (index, block) in function.blocks.iter().enumerate() {
        let weight = 8u64.saturating_pow(depth[index].min(6));
        for instruction in &block.instructions {
            for operand in instruction.operation.operands() {
                weights[operand.0] = weights[operand.0].saturating_add(weight);
            }
            weights[instruction.result.0] = weights[instruction.result.0].saturating_add(weight);
        }
        for operand in block.terminator.operands() {
            weights[operand.0] = weights[operand.0].saturating_add(weight);
        }
    }
    weights
}

/// Отрезок жизни каждого значения в номерах команд по порядку блоков (`None` — значения
/// нет в коде) и номера команд, которые вызывают функции.
#[allow(clippy::type_complexity)]
fn live_intervals(
    function: &Function,
    classes: &[ValueClass],
    value_count: usize,
) -> (Vec<Option<(usize, usize)>>, Vec<usize>) {
    let mut calls = Vec::new();
    let block_count = function.blocks.len();
    // Номера: начало блока (параметры), команды, переход в конце.
    let mut starts = Vec::with_capacity(block_count);
    let mut ends = Vec::with_capacity(block_count);
    let mut position = 0;
    for block in &function.blocks {
        starts.push(position);
        position += 1 + block.instructions.len();
        ends.push(position);
        position += 1;
    }
    let words = value_count.div_ceil(64);
    let mut generated = vec![vec![0u64; words]; block_count];
    let mut killed = vec![vec![0u64; words]; block_count];
    let set = |bits: &mut [u64], value: ValueId| bits[value.0 / 64] |= 1 << (value.0 % 64);
    let has = |bits: &[u64], value: usize| bits[value / 64] & (1 << (value % 64)) != 0;
    let mut intervals: Vec<Option<(usize, usize)>> = vec![None; value_count];
    let mut extend = |value: usize, at: usize| {
        let interval = &mut intervals[value];
        *interval = Some(match *interval {
            Some((start, end)) => (start.min(at), end.max(at)),
            None => (at, at),
        });
    };
    for (index, block) in function.blocks.iter().enumerate() {
        for parameter in &block.parameters {
            set(&mut killed[index], *parameter);
            extend(parameter.0, starts[index]);
        }
        for (number, instruction) in block.instructions.iter().enumerate() {
            let at = starts[index] + 1 + number;
            if calls_function(function, classes, &instruction.operation) {
                calls.push(at);
            }
            for operand in instruction.operation.operands() {
                if !has(&killed[index], operand.0) {
                    set(&mut generated[index], operand);
                }
                extend(operand.0, at);
            }
            set(&mut killed[index], instruction.result);
            extend(instruction.result.0, at);
        }
        for operand in terminator_operands(&block.terminator) {
            if !has(&killed[index], operand.0) {
                set(&mut generated[index], operand);
            }
            extend(operand.0, ends[index]);
        }
    }
    // Живость: на входе блока — то, что он читает до записи, и то, что живо на выходе и
    // не записано в нём; на выходе — то, что живо на входе следующих.
    let mut live_in = generated.clone();
    let mut live_out = vec![vec![0u64; words]; block_count];
    let successors: Vec<Vec<usize>> = function
        .blocks
        .iter()
        .map(|block| {
            block
                .terminator
                .targets()
                .iter()
                .map(|target| target.0)
                .collect()
        })
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for index in (0..block_count).rev() {
            let mut out = vec![0u64; words];
            for successor in &successors[index] {
                for (word, bits) in out.iter_mut().zip(&live_in[*successor]) {
                    *word |= bits;
                }
            }
            let mut incoming = generated[index].clone();
            for ((word, out_bits), killed_bits) in incoming.iter_mut().zip(&out).zip(&killed[index])
            {
                *word |= out_bits & !killed_bits;
            }
            if out != live_out[index] || incoming != live_in[index] {
                live_out[index] = out;
                live_in[index] = incoming;
                changed = true;
            }
        }
    }
    for index in 0..block_count {
        for value in 0..value_count {
            if has(&live_in[index], value) {
                extend(value, starts[index]);
            }
            if has(&live_out[index], value) {
                extend(value, ends[index]);
            }
        }
    }
    (intervals, calls)
}

/// Вызывает ли команда функцию (свою или среды выполнения). Без вызова — только команды,
/// которые генератор делает прямо в коде.
fn calls_function(function: &Function, classes: &[ValueClass], operation: &Operation) -> bool {
    match operation {
        Operation::Constant(_)
        | Operation::Unary { .. }
        | Operation::Convert { .. }
        | Operation::Math { .. }
        | Operation::Select { .. }
        | Operation::MakeStruct { .. }
        | Operation::ExtractField { .. }
        | Operation::MakeVariant { .. }
        | Operation::VariantTag { .. }
        | Operation::ExtractVariantField { .. }
        | Operation::StackSlot { .. }
        | Operation::Load { .. }
        | Operation::Store { .. }
        | Operation::FieldAddress { .. }
        | Operation::PointerCast { .. }
        | Operation::ArrayCount { .. }
        | Operation::ArrayElementAddress { .. }
        | Operation::ArrayElementAddressInside { .. }
        | Operation::ArraySlice { .. }
        | Operation::ConstantArray { .. }
        | Operation::FunctionAddress { .. }
        | Operation::TextByteCount { .. }
        | Operation::TextPart { .. }
        | Operation::TextBytes { .. }
        | Operation::MakeVector { .. }
        | Operation::VectorLane { .. }
        | Operation::ReplaceVectorLane { .. }
        | Operation::ReadBytes { .. }
        | Operation::WriteBytes { .. }
        | Operation::AtomicLoad { .. }
        | Operation::AtomicStore { .. }
        | Operation::AtomicUpdate { .. }
        | Operation::AtomicCompareExchange { .. }
        | Operation::DeviceRead { .. }
        | Operation::DeviceWrite { .. }
        | Operation::RegionMark { .. }
        | Operation::RegionRewind { .. }
        | Operation::RegionAllocateArray { .. }
        | Operation::RegionCopyArray { .. }
        | Operation::MemoryBarrier
        | Operation::PauseProcessor
        | Operation::ReadTimestampCounter => false,
        // Остаток от деления дробных — функция среды.
        Operation::Binary { operator, left, .. } => {
            *operator == BinaryOperator::Remainder
                && matches!(
                    classes[left.0],
                    ValueClass::Float32 | ValueClass::Float64 | ValueClass::Vector(_)
                )
        }
        // Порядок текстов — функция среды.
        Operation::Compare {
            comparison, left, ..
        } => {
            *function.value_type(*left) == IrType::Text
                && !matches!(comparison, Comparison::Equal | Comparison::NotEqual)
        }
        _ => true,
    }
}

/// Значения, которые читает переход (условие, аргументы, результат).
fn terminator_operands(terminator: &Terminator) -> Vec<ValueId> {
    terminator.operands()
}
