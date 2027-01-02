//! Повторные вычисления («нумерация значений»).
//!
//! Если то же самое вычисление с теми же значениями уже сделано раньше — в этом блоке или в
//! блоке, через который проходит любой путь сюда, — второе не нужно: берётся первый ответ.
//! Так исчезают повторные `tag v1`, одинаковые адреса полей и одинаковые константы.
//!
//! Повторять можно только вычисления, ответ которых зависит лишь от значений: чтение памяти
//! (`load`) между двумя одинаковыми командами могло измениться, поэтому не повторяется.
//! Вычисление, которое может остановить программу (`a + b` с проверкой), повторяется
//! безопасно: если первое не остановило программу, второе с теми же значениями тоже не
//! остановит.

use std::collections::HashMap;
use std::fmt::Write as _;

use intermediate_representation::{Function, Operation, ValueId, visit_operands_mut};

/// Возвращает `true`, если что-то изменилось.
pub fn remove_repeated_computations(function: &mut Function) -> bool {
    if function.blocks.is_empty() {
        return false;
    }
    let dominators = function.immediate_dominators();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); function.blocks.len()];
    for (block, dominator) in dominators.iter().enumerate() {
        if let Some(dominator) = dominator {
            children[dominator.0].push(block);
        }
    }

    let mut replacements: HashMap<ValueId, ValueId> = HashMap::new();
    // Известные вычисления: запись вычисления → значение. Видимость — по дереву доминаторов:
    // при выходе из поддерева добавленные в нём записи убираются.
    let mut known: HashMap<String, ValueId> = HashMap::new();
    // Обход дерева доминаторов без рекурсии: (блок, вошли ли уже в него, добавленные записи).
    let mut stack: Vec<(usize, bool, Vec<String>)> = vec![(0, false, Vec::new())];
    let mut key = String::new();
    while let Some((block, is_entered, added)) = stack.pop() {
        if is_entered {
            for key in added {
                known.remove(&key);
            }
            continue;
        }
        let mut added_here = Vec::new();
        let mut removed = Vec::new();
        for (index, instruction) in function.blocks[block].instructions.iter_mut().enumerate() {
            visit_operands_mut(&mut instruction.operation, |value| {
                if let Some(replacement) = replacements.get(value) {
                    *value = *replacement;
                }
            });
            if !is_pure(&instruction.operation) {
                continue;
            }
            // Запись — в один и тот же буфер: новая строка выделяется, только когда
            // вычисление встретилось впервые.
            key.clear();
            let _ = write!(
                key,
                "{:?}: {:?}",
                instruction.operation, function.value_types[instruction.result.0]
            );
            match known.get(key.as_str()) {
                Some(existing) => {
                    replacements.insert(instruction.result, *existing);
                    removed.push(index);
                }
                None => {
                    known.insert(key.clone(), instruction.result);
                    added_here.push(key.clone());
                }
            }
        }
        for index in removed.into_iter().rev() {
            function.blocks[block].instructions.remove(index);
        }
        stack.push((block, true, added_here));
        for child in children[block].iter().rev() {
            stack.push((*child, false, Vec::new()));
        }
    }
    let is_changed = !replacements.is_empty();
    function.replace_uses(&replacements);
    is_changed
}

/// Ответ зависит только от значений-операндов.
pub(crate) fn is_pure(operation: &Operation) -> bool {
    match operation {
        Operation::Constant(_)
        | Operation::Select { .. }
        | Operation::Unary { .. }
        | Operation::Binary { .. }
        | Operation::Compare { .. }
        | Operation::Convert { .. }
        | Operation::MakeStruct { .. }
        | Operation::ExtractField { .. }
        | Operation::MakeVariant { .. }
        | Operation::VariantTag { .. }
        | Operation::ExtractVariantField { .. }
        | Operation::FieldAddress { .. }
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
        | Operation::ReplaceVectorLane { .. }
        // Адрес доказанного элемента ничего не проверяет: зависит только от операндов.
        | Operation::ArrayElementAddressInside { .. }
        // Ручка массива — значение SSA: её число элементов не меняется. Повторная проверка
        // границ с тем же номером не может остановить программу, если первая не остановила.
        | Operation::ArrayCount { .. }
        | Operation::ArrayElementAddress { .. } => true,
        // Память, вызовы и новые места памяти — не только значения. Отметка `Trace`
        // каждый раз новая: смотрящий считает проходы, объединять нельзя.
        Operation::Trace { .. }
        | Operation::StackSlot { .. }
        | Operation::Load { .. }
        | Operation::Store { .. }
        | Operation::Call { .. }
        | Operation::CallIndirect { .. }
        | Operation::TextPart { .. }
        | Operation::ArraySlice { .. }
        | Operation::ConstantArray { .. }
        | Operation::RegionCopyArray { .. }
        | Operation::RegionGrowArray { .. }
        | Operation::AtomicLoad { .. }
        | Operation::AtomicStore { .. }
        | Operation::AtomicUpdate { .. }
        | Operation::AtomicCompareExchange { .. }
        | Operation::GroupTile { .. }
        | Operation::GroupShare { .. }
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
