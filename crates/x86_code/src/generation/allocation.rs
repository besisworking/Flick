//! Раскладка значений по регистрам: живость по блокам и линейное сканирование.
//!
//! Значения целых, `boolean`, адресов и составных (в регистре — адрес содержимого)
//! получают регистры `rbx`, `r12`–`r15`; дробные и векторы — `xmm6`–`xmm15`. Это регистры,
//! которые сохраняют обе системы (System V и Windows) — значит, их сохраняют и функции
//! среды выполнения; свои функции сохраняют те из них, которые используют. Поэтому значение
//! в регистре переживает любой вызов. Остальные регистры — рабочие у команд (`rax`, `rcx`,
//! `rdx`, `rsi`, `rdi`, `r8`–`r11`) и никогда не держат значения между командами.
//!
//! Время жизни значения — один отрезок номеров команд (от определения до последнего
//! использования, а внутри цикла — до конца цикла): просто и надёжно. Если регистров не
//! хватает, в памяти остаётся значение, которое живёт дольше всех (оно реже всего мешает).

use intermediate_representation::{
    BinaryOperator, Comparison, Function, IrType, Operation, Terminator, ValueId,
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
        |class| {
            matches!(
                class,
                ValueClass::Integer(_)
                    | ValueClass::Boolean
                    | ValueClass::Address
                    | ValueClass::Composite
            )
        },
        &[],
    );
    let vector_registers = allocate_class(
        &intervals,
        classes,
        excluded,
        function,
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

/// Линейное сканирование одного вида регистров. Значение, отрезок которого строго
/// содержит место вызова из `calls`, регистра не получает.
fn allocate_class<R: Copy + PartialEq>(
    intervals: &[Option<(usize, usize)>],
    classes: &[ValueClass],
    excluded: &[bool],
    function: &Function,
    pool: &[R],
    suits: impl Fn(ValueClass) -> bool,
    calls: &[usize],
) -> Vec<Option<R>> {
    let value_count = classes.len();
    let mut registers = vec![None; value_count];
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
    let mut candidates: Vec<(usize, usize, usize)> = intervals
        .iter()
        .enumerate()
        .filter_map(|(value, interval)| {
            let (start, end) = (*interval)?;
            let crosses_call = calls.iter().any(|call| start < *call && *call < end);
            let suitable =
                suits(classes[value]) && !needs_memory[value] && !excluded[value] && !crosses_call;
            suitable.then_some((start, end, value))
        })
        .collect();
    candidates.sort_unstable();
    // Занятые сейчас: (конец, значение, регистр).
    let mut active: Vec<(usize, usize, R)> = Vec::new();
    let mut free: Vec<R> = pool.iter().rev().copied().collect();
    for (start, end, value) in candidates {
        // Освободить регистры значений, которые кончились раньше начала этого.
        active.retain(|(active_end, _, register)| {
            if *active_end < start {
                free.push(*register);
                false
            } else {
                true
            }
        });
        if let Some(register) = free.pop() {
            registers[value] = Some(register);
            active.push((end, value, register));
            continue;
        }
        // Регистров нет: в памяти остаётся то, что живёт дольше.
        let (longest, _) = active
            .iter()
            .enumerate()
            .max_by_key(|(_, (active_end, _, _))| *active_end)
            .expect("all registers are taken");
        if active[longest].0 > end {
            let (_, spilled, register) = active.swap_remove(longest);
            registers[spilled] = None;
            registers[value] = Some(register);
            active.push((end, value, register));
        }
    }
    registers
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
            if calls_function(function, classes, &instruction.operation) {
                calls.push(at);
            }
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
