//! Поля составных значений без лишних копий.
//!
//! Структура в машинном коде лежит в памяти, поэтому `make` и `load` целой структуры —
//! это копирование байтов. Часто оно не нужно:
//!
//! - `field (make S {a, b, c}).1` — это просто `b`;
//! - `variant_field (variant V(a, b)).V.0` — это просто `a`;
//! - `field (load p).1`, если между ними память не менялась, — это `load (field_address p.1)`:
//!   читается одно поле, а не вся структура;
//! - `store p, make S {a, b, c}` — это три записи полей: структура не собирается отдельно.
//!
//! После встраивания функций так исчезают почти все временные структуры вроде `Vector3`
//! в `position.Add(velocity.Scaled(step))`: остаются только действия с числами.
//! Ставшие ненужными `make` и `load` убирает удаление неиспользуемых значений.
//!
//! Места в памяти функции (`stack_slot`) не трогаются: целые чтения и записи переменной
//! нужны переносу переменных из памяти в значения (mem2reg), который делает лучше.

use std::collections::HashMap;

use std::collections::HashSet;

use intermediate_representation::{Function, Instruction, IrType, Operation, ValueId};

/// Места в памяти функции: их не разбираем (см. описание модуля).
fn stack_slots(function: &Function) -> HashSet<ValueId> {
    function
        .blocks
        .iter()
        .flat_map(|block| block.instructions.iter())
        .filter(|instruction| matches!(instruction.operation, Operation::StackSlot { .. }))
        .map(|instruction| instruction.result)
        .collect()
}

/// Возвращает `true`, если что-то изменилось.
pub fn simplify_aggregate_fields(function: &mut Function) -> bool {
    let mut is_changed = forward_known_fields(function);
    is_changed |= read_fields_directly(function);
    is_changed |= store_fields_separately(function);
    is_changed
}

/// `field (make ...)` и `variant_field (variant ...)` → само значение поля.
fn forward_known_fields(function: &mut Function) -> bool {
    let definitions: HashMap<ValueId, Operation> = function
        .blocks
        .iter()
        .flat_map(|block| block.instructions.iter())
        .map(|instruction| (instruction.result, instruction.operation.clone()))
        .collect();
    let mut replacements: HashMap<ValueId, ValueId> = HashMap::new();
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        let known = match &instruction.operation {
            Operation::ExtractField { value, field } => match definitions.get(value) {
                Some(Operation::MakeStruct { fields, .. }) => fields.get(*field).copied(),
                _ => None,
            },
            Operation::ExtractVariantField {
                value,
                variant,
                field,
            } => match definitions.get(value) {
                Some(Operation::MakeVariant {
                    variant: made,
                    payload,
                    ..
                }) if made == variant => payload.get(*field).copied(),
                _ => None,
            },
            _ => None,
        };
        if let Some(known) = known {
            replacements.insert(instruction.result, known);
        }
    }
    let is_changed = !replacements.is_empty();
    function.replace_uses(&replacements);
    is_changed
}

/// Может ли команда изменить память, которую потом прочитает `load`.
fn may_write_memory(operation: &Operation) -> bool {
    matches!(
        operation,
        Operation::Store { .. }
            | Operation::Call { .. }
            | Operation::CallIndirect { .. }
            | Operation::DeviceWrite { .. }
            | Operation::Parallel { .. }
            | Operation::TextConcatenate { .. }
            | Operation::TextFormat { .. }
            | Operation::TextTemporaryMark
            | Operation::TextTemporary { .. }
            | Operation::TextTemporaryRelease { .. }
            | Operation::TextFromBytes { .. }
            | Operation::PauseProcessor
            | Operation::MemoryBarrier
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
            | Operation::RegionCopyArray { .. }
            | Operation::AtomicStore { .. }
            | Operation::AtomicUpdate { .. }
            | Operation::AtomicCompareExchange { .. }
    )
}

/// `field (load p).N` в том же блоке, без записей в память между ними →
/// `load (field_address p.N)`.
fn read_fields_directly(function: &mut Function) -> bool {
    let slots = stack_slots(function);
    let mut is_changed = false;
    for block_index in 0..function.blocks.len() {
        // Загрузки целых структур этого блока, ещё не «испорченные» записью: значение → адрес.
        let mut fresh_loads: HashMap<ValueId, ValueId> = HashMap::new();
        let instructions = std::mem::take(&mut function.blocks[block_index].instructions);
        let mut rewritten: Vec<Instruction> = Vec::with_capacity(instructions.len());
        for instruction in instructions {
            if may_write_memory(&instruction.operation) {
                fresh_loads.clear();
            }
            match &instruction.operation {
                Operation::Load { pointer }
                    if !slots.contains(pointer)
                        && matches!(
                            function.value_types[pointer.0].pointee(),
                            Some(IrType::Struct(_))
                        ) =>
                {
                    fresh_loads.insert(instruction.result, *pointer);
                    rewritten.push(instruction);
                }
                Operation::ExtractField { value, field } if fresh_loads.contains_key(value) => {
                    let field_type = function.value_types[instruction.result.0].clone();
                    function.value_types.push(IrType::pointer_to(field_type));
                    let address = ValueId(function.value_types.len() - 1);
                    rewritten.push(Instruction {
                        result: address,
                        operation: Operation::FieldAddress {
                            pointer: fresh_loads[value],
                            field: *field,
                        },
                        position: instruction.position,
                    });
                    rewritten.push(Instruction {
                        result: instruction.result,
                        operation: Operation::Load { pointer: address },
                        position: instruction.position,
                    });
                    is_changed = true;
                }
                _ => rewritten.push(instruction),
            }
        }
        function.blocks[block_index].instructions = rewritten;
    }
    is_changed
}

/// `store p, make S {a, b}` → `store (field_address p.0), a; store (field_address p.1), b`.
fn store_fields_separately(function: &mut Function) -> bool {
    let made: HashMap<ValueId, Vec<ValueId>> = function
        .blocks
        .iter()
        .flat_map(|block| block.instructions.iter())
        .filter_map(|instruction| match &instruction.operation {
            Operation::MakeStruct { fields, .. } => Some((instruction.result, fields.clone())),
            _ => None,
        })
        .collect();
    if made.is_empty() {
        return false;
    }
    let slots = stack_slots(function);
    let mut is_changed = false;
    for block_index in 0..function.blocks.len() {
        let instructions = std::mem::take(&mut function.blocks[block_index].instructions);
        let mut rewritten: Vec<Instruction> = Vec::with_capacity(instructions.len());
        for instruction in instructions {
            let Operation::Store { pointer, value } = &instruction.operation else {
                rewritten.push(instruction);
                continue;
            };
            let Some(fields) = made.get(value).filter(|_| !slots.contains(pointer)) else {
                rewritten.push(instruction);
                continue;
            };
            for (field, field_value) in fields.iter().enumerate() {
                let field_type = function.value_types[field_value.0].clone();
                function.value_types.push(IrType::pointer_to(field_type));
                let address = ValueId(function.value_types.len() - 1);
                rewritten.push(Instruction {
                    result: address,
                    operation: Operation::FieldAddress {
                        pointer: *pointer,
                        field,
                    },
                    position: instruction.position,
                });
                function.value_types.push(IrType::Unit);
                rewritten.push(Instruction {
                    result: ValueId(function.value_types.len() - 1),
                    operation: Operation::Store {
                        pointer: address,
                        value: *field_value,
                    },
                    position: instruction.position,
                });
            }
            // Результат исходного `store` (`unit`) мог где-то упоминаться: он остаётся
            // определённым.
            rewritten.push(Instruction {
                result: instruction.result,
                operation: Operation::Constant(intermediate_representation::Constant::Unit),
                position: instruction.position,
            });
            is_changed = true;
        }
        function.blocks[block_index].instructions = rewritten;
    }
    is_changed
}
