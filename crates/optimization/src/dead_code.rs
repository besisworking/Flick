//! Удаление неиспользуемых значений.
//!
//! Команда удаляется, если её результат никто не читает и она ничего не делает кроме
//! вычисления: не пишет в память, не вызывает функцию и не может остановить программу.
//! `a / b` с неиспользуемым ответом остаётся: при `b == 0` программа обязана остановиться.
//! Деление на константу, которая не ноль (и не `-1` у чисел со знаком: `MIN / -1`
//! переполняется), и сдвиг на константу меньше ширины остановиться не могут — удаляются.
//!
//! Параметр блока удаляется, если он нужен только самому себе: счётчик цикла
//! `i = i.AddWrapping(1)`, который никто не читает, передаётся по кругу и «используется»
//! своим же следующим значением. Живое отмечается от действий, условий переходов и
//! ответов; параметр жив, только если жив кто-то, кто его читает.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Constant, Function, IrType, Operation, Terminator,
    UnaryOperator, ValueId,
};

/// Возвращает `true`, если что-то изменилось.
pub fn remove_dead_code(function: &mut Function) -> bool {
    let mut is_changed = false;
    loop {
        let mut used: HashSet<ValueId> = HashSet::new();
        for block in &function.blocks {
            for instruction in &block.instructions {
                used.extend(instruction.operation.operands());
            }
            used.extend(block.terminator.operands());
        }
        let value_types = function.value_types.clone();
        let constants: HashMap<ValueId, i128> = function
            .blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .filter_map(|instruction| match instruction.operation {
                Operation::Constant(Constant::Integer(number)) => {
                    Some((instruction.result, number))
                }
                _ => None,
            })
            .collect();
        let mut removed_any = false;
        for block in &mut function.blocks {
            let before = block.instructions.len();
            block.instructions.retain(|instruction| {
                used.contains(&instruction.result)
                    || !(is_removable(&instruction.operation, &value_types)
                        || cannot_stop(&instruction.operation, &value_types, &constants))
            });
            removed_any |= block.instructions.len() != before;
        }
        if !removed_any && !remove_dead_block_parameters(function) {
            return is_changed;
        }
        is_changed = true;
    }
}

/// Деление и сдвиг на константу, при которой остановки не бывает: делитель не ноль (у
/// чисел со знаком — и не `-1`), сдвиг меньше ширины.
fn cannot_stop(
    operation: &Operation,
    value_types: &[IrType],
    constants: &HashMap<ValueId, i128>,
) -> bool {
    let Operation::Binary {
        operator,
        left,
        right,
        ..
    } = operation
    else {
        return false;
    };
    let (IrType::Integer(integer), Some(constant)) = (&value_types[left.0], constants.get(right))
    else {
        return false;
    };
    match operator {
        BinaryOperator::Divide | BinaryOperator::Remainder => {
            *constant != 0 && !(integer.is_signed && *constant == -1)
        }
        BinaryOperator::ShiftLeft | BinaryOperator::ShiftRight => {
            (0..i128::from(integer.bits)).contains(constant)
        }
        _ => false,
    }
}

/// Где определено значение: команда (её операнды) или параметр блока (блок, место).
enum Definition {
    Instruction(usize, usize),
    Parameter(usize, usize),
}

/// Удаляет параметры блоков (и их аргументы в переходах), которые нужны только самим
/// себе. Возвращает `true`, если что-то удалено.
fn remove_dead_block_parameters(function: &mut Function) -> bool {
    let has_parameters = function
        .blocks
        .iter()
        .skip(1)
        .any(|block| !block.parameters.is_empty());
    if !has_parameters {
        return false;
    }
    let mut definitions: HashMap<ValueId, Definition> = HashMap::new();
    // Блок → переходы в него (блоки, которые кончаются `jump` туда).
    let mut jumps_into: Vec<Vec<usize>> = vec![Vec::new(); function.blocks.len()];
    let mut work: Vec<ValueId> = Vec::new();
    for (block_index, block) in function.blocks.iter().enumerate() {
        for (position, parameter) in block.parameters.iter().enumerate() {
            definitions.insert(*parameter, Definition::Parameter(block_index, position));
        }
        for (instruction_index, instruction) in block.instructions.iter().enumerate() {
            definitions.insert(
                instruction.result,
                Definition::Instruction(block_index, instruction_index),
            );
            if !is_removable(&instruction.operation, &function.value_types) {
                work.push(instruction.result);
            }
        }
        match &block.terminator {
            Terminator::Jump { target, .. } => jumps_into[target.0].push(block_index),
            terminator => work.extend(terminator.operands()),
        }
    }
    // Параметры входа — параметры функции: живы всегда.
    work.extend(function.blocks[0].parameters.iter().copied());
    let mut live: HashSet<ValueId> = HashSet::new();
    while let Some(value) = work.pop() {
        if !live.insert(value) {
            continue;
        }
        match definitions.get(&value) {
            Some(Definition::Instruction(block, instruction)) => work.extend(
                function.blocks[*block].instructions[*instruction]
                    .operation
                    .operands(),
            ),
            Some(Definition::Parameter(block, position)) => {
                for predecessor in &jumps_into[*block] {
                    if let Terminator::Jump { arguments, .. } =
                        &function.blocks[*predecessor].terminator
                        && let Some(argument) = arguments.get(*position)
                    {
                        work.push(*argument);
                    }
                }
            }
            None => {}
        }
    }
    let mut is_changed = false;
    for (block_index, jumps) in jumps_into.iter().enumerate().skip(1) {
        let dead: Vec<usize> = function.blocks[block_index]
            .parameters
            .iter()
            .enumerate()
            .filter(|(_, parameter)| !live.contains(parameter))
            .map(|(position, _)| position)
            .collect();
        // С конца: номера оставшихся не сдвигаются.
        for position in dead.into_iter().rev() {
            function.blocks[block_index].parameters.remove(position);
            for predecessor in jumps {
                if let Terminator::Jump { arguments, .. } =
                    &mut function.blocks[*predecessor].terminator
                {
                    arguments.remove(position);
                }
            }
            is_changed = true;
        }
    }
    is_changed
}

/// Можно ли выбросить команду, если её результат не нужен.
pub(crate) fn is_removable(operation: &Operation, value_types: &[IrType]) -> bool {
    let is_integer = |value: &ValueId| matches!(value_types[value.0], IrType::Integer(_));
    match operation {
        Operation::Constant(_)
        | Operation::Select { .. }
        | Operation::Compare { .. }
        | Operation::Convert { .. }
        | Operation::MakeStruct { .. }
        | Operation::ExtractField { .. }
        | Operation::MakeVariant { .. }
        | Operation::VariantTag { .. }
        | Operation::ExtractVariantField { .. }
        | Operation::StackSlot { .. }
        | Operation::Load { .. }
        | Operation::FieldAddress { .. }
        | Operation::ArrayCount { .. }
        | Operation::ArrayElementAddressInside { .. }
        | Operation::ConstantArray { .. }
        | Operation::TimestampCounterFrequency
        | Operation::ProcessorFeatures
        | Operation::TextByteCount { .. }
        | Operation::TextHash { .. }
        | Operation::TextBytes { .. }
        | Operation::FunctionAddress { .. }
        | Operation::InterruptEntry { .. }
        | Operation::InterruptEntryAddress { .. }
        | Operation::PointerCast { .. }
        | Operation::TextParse { .. }
        | Operation::Math { .. }
        | Operation::MakeVector { .. }
        | Operation::VectorLane { .. }
        | Operation::ReplaceVectorLane { .. } => true,
        // Смена знака целого может переполниться (`-(-128)` в `int8`).
        Operation::Unary { operator, operand } => {
            !(*operator == UnaryOperator::Negate && is_integer(operand))
        }
        Operation::Binary {
            operator,
            mode,
            left,
            ..
        } => {
            if !is_integer(left) {
                return true;
            }
            match operator {
                BinaryOperator::BitwiseAnd
                | BinaryOperator::BitwiseOr
                | BinaryOperator::BitwiseXor => true,
                BinaryOperator::Add | BinaryOperator::Subtract | BinaryOperator::Multiply => {
                    *mode != ArithmeticMode::Checked
                }
                // Деление на ноль и слишком большой сдвиг останавливают программу в любом режиме.
                BinaryOperator::Divide
                | BinaryOperator::Remainder
                | BinaryOperator::ShiftLeft
                | BinaryOperator::ShiftRight => false,
            }
        }
        // Выход за границы, запись и вызов — действия. Отладочная отметка — тоже действие:
        // её видит смотрящий (`flick trace`), выбрасывать нельзя.
        Operation::Trace { .. }
        | Operation::ArrayElementAddress { .. }
        | Operation::ArraySlice { .. }
        | Operation::RegionCopyArray { .. }
        | Operation::RegionGrowArray { .. }
        | Operation::AtomicLoad { .. }
        | Operation::AtomicStore { .. }
        | Operation::AtomicUpdate { .. }
        | Operation::AtomicCompareExchange { .. }
        | Operation::GroupTile { .. }
        | Operation::GroupShare { .. }
        | Operation::Store { .. }
        | Operation::Call { .. }
        | Operation::CallIndirect { .. }
        | Operation::TextPart { .. }
        | Operation::RegionCreate { .. }
        | Operation::RegionRelease { .. }
        | Operation::RegionAllocateArray { .. }
        | Operation::RegionPartition { .. }
        | Operation::DmaAllocate { .. }
        | Operation::DmaRelease { .. }
        | Operation::PortRead { .. }
        | Operation::FileRead { .. }
        | Operation::FileWrite { .. }
        | Operation::FileExists { .. }
        | Operation::FileChange { .. }
        | Operation::ClockRead { .. }
        | Operation::ClockSleep { .. }
        | Operation::GpuHostAccess { .. }
        | Operation::Screen { .. }
        | Operation::Audio { .. }
        | Operation::Network { .. }
        | Operation::GpuRun { .. }
        | Operation::GpuDraw { .. }
        | Operation::PortWrite { .. }
        | Operation::Assembly { .. }
        | Operation::ReadTimestampCounter
        | Operation::PauseProcessor
        | Operation::MemoryBarrier
        | Operation::KeepValue { .. }
        | Operation::Parallel { .. }
        | Operation::Print { .. }
        | Operation::TextConcatenate { .. }
        | Operation::TextFromBytes { .. }
        | Operation::TextFormat { .. }
        | Operation::TextTemporaryMark
        | Operation::TextTemporary { .. }
        | Operation::TextTemporaryRelease { .. }
        | Operation::DeviceRead { .. }
        | Operation::DeviceWrite { .. }
        // Чтение байтов может остановить программу (номер за концом) и читает память.
        | Operation::ReadBytes { .. }
        | Operation::WriteBytes { .. }
        // Счётчик региона меняют выделения: отметку не переносить и не убирать.
        | Operation::RegionMark { .. }
        | Operation::RegionRewind { .. } => false,
    }
}
