//! Удаление неиспользуемых значений.
//!
//! Команда удаляется, если её результат никто не читает и она ничего не делает кроме
//! вычисления: не пишет в память, не вызывает функцию и не может остановить программу.
//! `a / b` с неиспользуемым ответом остаётся: при `b == 0` программа обязана остановиться.

use std::collections::HashSet;

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Function, IrType, Operation, UnaryOperator, ValueId,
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
        let mut removed_any = false;
        for block in &mut function.blocks {
            let before = block.instructions.len();
            block.instructions.retain(|instruction| {
                used.contains(&instruction.result)
                    || !is_removable(&instruction.operation, &value_types)
            });
            removed_any |= block.instructions.len() != before;
        }
        if !removed_any {
            return is_changed;
        }
        is_changed = true;
    }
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
        // Выход за границы, запись и вызов — действия.
        Operation::ArrayElementAddress { .. }
        | Operation::ArraySlice { .. }
        | Operation::RegionCopyArray { .. }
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
