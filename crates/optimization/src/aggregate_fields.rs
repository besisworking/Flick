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
//! Места в памяти функции (`stack_slot`) не трогаются, пока их можно перенести в значения:
//! целые чтения и записи переменной нужны переносу (mem2reg), который делает лучше. Место,
//! адрес которого уходит в вызов или в другие адреса, остаётся в памяти — его целые чтения
//! разбираются (записи — нет: после встраивания вызова место может стать переводимым).

use std::collections::HashMap;

use std::collections::HashSet;

use intermediate_representation::{Function, Instruction, IrType, Operation, ValueId};

/// Места в памяти функции, которые ещё может перевести в значения mem2reg (сразу или после
/// замены полей целыми чтениями и записями, `field_accesses`): их не разбираем (см.
/// описание модуля). Место, адрес которого (или адрес его поля) уходит куда-то ещё — в
/// вызов, в запись как значение, в адрес элемента, — пока остаётся в памяти: его целые
/// чтения разбираются, как любые другие (если после встраивания вызова место станет
/// переводимым, `field_accesses` снова сделает чтения полей целыми).
fn stack_slots(function: &Function) -> HashSet<ValueId> {
    let mut slots: HashSet<ValueId> = HashSet::new();
    let mut field_addresses: HashMap<ValueId, ValueId> = HashMap::new();
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        match &instruction.operation {
            Operation::StackSlot { .. } => {
                slots.insert(instruction.result);
            }
            Operation::FieldAddress { pointer, .. } => {
                field_addresses.insert(instruction.result, *pointer);
            }
            _ => {}
        }
    }
    field_addresses.retain(|_, pointer| slots.contains(pointer));
    let slot_of = |value: &ValueId| -> Option<ValueId> {
        if slots.contains(value) {
            Some(*value)
        } else {
            field_addresses.get(value).copied()
        }
    };
    let mut pinned: HashSet<ValueId> = HashSet::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            match &instruction.operation {
                Operation::Load { .. } | Operation::StackSlot { .. } => {}
                Operation::Store { value, .. } => pinned.extend(slot_of(value)),
                Operation::FieldAddress { pointer, .. } if slots.contains(pointer) => {}
                operation => pinned.extend(operation.operands().iter().filter_map(slot_of)),
            }
        }
        pinned.extend(block.terminator.operands().iter().filter_map(slot_of));
    }
    slots.retain(|slot| !pinned.contains(slot));
    slots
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
            | Operation::RegionGrowArray { .. }
            | Operation::AtomicStore { .. }
            | Operation::AtomicUpdate { .. }
            | Operation::AtomicCompareExchange { .. }
    )
}

/// `field (load p).N` без записей в память между ними → `load (field_address p.N)`.
/// Загрузка может быть и в блоке выше по цепочке единственных входов: туда, кроме как
/// через неё, не попасть, и память по дороге не меняется.
fn read_fields_directly(function: &mut Function) -> bool {
    let slots = stack_slots(function);
    let predecessors = function.predecessors();
    // Свежие загрузки в конце каждого уже пройденного блока.
    let mut exits: Vec<Option<HashMap<ValueId, ValueId>>> = vec![None; function.blocks.len()];
    let mut is_changed = false;
    for block in function.reverse_postorder() {
        let block_index = block.0;
        // Загрузки целых структур, ещё не «испорченные» записью: значение → адрес.
        let mut fresh_loads: HashMap<ValueId, ValueId> = match predecessors[block_index].as_slice()
        {
            [single] if single.0 != block_index => exits[single.0].clone().unwrap_or_default(),
            _ => HashMap::new(),
        };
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
        exits[block_index] = Some(fresh_loads);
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
    // Здесь — все места функции, и те, адрес которых уходит в вызов: после встраивания
    // вызова место может стать переводимым, а запись по полям в ещё не записанное место
    // (её `field_accesses` делает чтением целого) перевод бы сорвала.
    let slots: HashSet<ValueId> = function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter(|instruction| matches!(instruction.operation, Operation::StackSlot { .. }))
        .map(|instruction| instruction.result)
        .collect();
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
