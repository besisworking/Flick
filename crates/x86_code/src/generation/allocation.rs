//! Раскладка значений по регистрам: живость по блокам и линейное сканирование.
//!
//! Значения целых, `boolean` и адресов получают регистры `rbx`, `r12`–`r15`. Это регистры,
//! которые сохраняют обе системы (System V и Windows) — значит, их сохраняют и функции
//! среды выполнения; свои функции сохраняют те из них, которые используют. Поэтому значение
//! в регистре переживает любой вызов. Остальные регистры — рабочие у команд (`rax`, `rcx`,
//! `rdx`, `rsi`, `rdi`, `r8`–`r11`) и никогда не держат значения между командами.
//!
//! Время жизни значения — один отрезок номеров команд (от определения до последнего
//! использования, а внутри цикла — до конца цикла): просто и надёжно. Если регистров не
//! хватает, в памяти остаётся значение, которое живёт дольше всех (оно реже всего мешает).

use intermediate_representation::{Function, Operation, Terminator, ValueId};

use super::ValueClass;
use crate::encoding::Register;

/// Регистры для значений — те, что сохраняют все.
pub(super) const ALLOCATABLE: [Register; 5] = [
    Register::Rbx,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];

/// Регистр каждого значения (`None` — значение в своей ячейке кадра). Значения из
/// `excluded` (константы, слитые сравнения) регистра не получают.
pub(super) fn allocate_registers(
    function: &Function,
    classes: &[ValueClass],
    excluded: &[bool],
) -> Vec<Option<Register>> {
    let value_count = classes.len();
    let mut registers = vec![None; value_count];
    let intervals = live_intervals(function, value_count);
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
            let suitable = matches!(
                classes[value],
                ValueClass::Integer(_) | ValueClass::Boolean | ValueClass::Address
            ) && !needs_memory[value]
                && !excluded[value];
            suitable.then_some((start, end, value))
        })
        .collect();
    candidates.sort_unstable();
    // Занятые сейчас: (конец, значение, регистр).
    let mut active: Vec<(usize, usize, Register)> = Vec::new();
    let mut free: Vec<Register> = ALLOCATABLE.iter().rev().copied().collect();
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
/// нет в коде).
fn live_intervals(function: &Function, value_count: usize) -> Vec<Option<(usize, usize)>> {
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
    intervals
}

/// Значения, которые читает переход (условие, аргументы, результат).
fn terminator_operands(terminator: &Terminator) -> Vec<ValueId> {
    terminator.operands()
}
