//! Поля переменной-структуры — через всю структуру.
//!
//! `point.x` у `mutable Point point` переводится в адрес поля и чтение по нему; адрес
//! поля «уводит» место памяти, и перевод переменных в значения (`memory_to_registers`)
//! такое место не трогает. Здесь чтение поля становится чтением всей структуры и взятием
//! поля, а запись поля — чтением всей структуры, сборкой новой с этим полем и записью
//! целиком. Тогда место читают и пишут только целиком, оно переводится в значения, а
//! лишние сборки и разборки убирает упрощение полей (`aggregate_fields`).
//!
//! Трогаются только места структур, у которых всё, кроме чтения и записи целиком, — адреса
//! полей самого места, и каждый такой адрес только читается или пишется.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{
    Function, Instruction, IrType, Operation, StructId, StructLayout, ValueId,
};

/// Возвращает, изменилось ли что-то.
pub(crate) fn split_field_accesses(function: &mut Function, structs: &[StructLayout]) -> bool {
    let mut slots: HashMap<ValueId, StructId> = HashMap::new();
    let mut field_addresses: HashMap<ValueId, (ValueId, usize)> = HashMap::new();
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        match &instruction.operation {
            Operation::StackSlot {
                slot_type: IrType::Struct(layout),
            } if layout.0 < structs.len() => {
                slots.insert(instruction.result, *layout);
            }
            Operation::FieldAddress { pointer, field } => {
                field_addresses.insert(instruction.result, (*pointer, *field));
            }
            _ => {}
        }
    }
    field_addresses.retain(|_, (pointer, _)| slots.contains_key(pointer));
    if field_addresses.is_empty() {
        return false;
    }
    // Места и адреса полей, которые используются как-то ещё, не трогаются.
    let mut rejected: HashSet<ValueId> = HashSet::new();
    let slot_of = |value: &ValueId| -> Option<ValueId> {
        if slots.contains_key(value) {
            Some(*value)
        } else {
            field_addresses.get(value).map(|(slot, _)| *slot)
        }
    };
    for block in &function.blocks {
        for instruction in &block.instructions {
            match &instruction.operation {
                Operation::Load { .. } | Operation::StackSlot { .. } => {}
                Operation::Store { value, .. } => {
                    if let Some(slot) = slot_of(value) {
                        rejected.insert(slot);
                    }
                }
                // Адрес поля места проверяется по своим использованиям.
                Operation::FieldAddress { .. }
                    if field_addresses.contains_key(&instruction.result) => {}
                operation => {
                    for operand in operation.operands() {
                        if let Some(slot) = slot_of(&operand) {
                            rejected.insert(slot);
                        }
                    }
                }
            }
        }
        for operand in block.terminator.operands() {
            if let Some(slot) = slot_of(&operand) {
                rejected.insert(slot);
            }
        }
    }
    field_addresses.retain(|_, (slot, _)| !rejected.contains(slot));
    if field_addresses.is_empty() {
        return false;
    }
    for block_index in 0..function.blocks.len() {
        let instructions = std::mem::take(&mut function.blocks[block_index].instructions);
        let mut rewritten = Vec::with_capacity(instructions.len());
        for instruction in instructions {
            match &instruction.operation {
                Operation::FieldAddress { .. }
                    if field_addresses.contains_key(&instruction.result) => {}
                Operation::Load { pointer } if field_addresses.contains_key(pointer) => {
                    let (slot, field) = field_addresses[pointer];
                    let layout = slots[&slot];
                    let whole = function.new_value(IrType::Struct(layout));
                    rewritten.push(Instruction {
                        result: whole,
                        operation: Operation::Load { pointer: slot },
                        position: instruction.position,
                    });
                    rewritten.push(Instruction {
                        result: instruction.result,
                        operation: Operation::ExtractField {
                            value: whole,
                            field,
                        },
                        position: instruction.position,
                    });
                }
                Operation::Store { pointer, value } if field_addresses.contains_key(pointer) => {
                    let (slot, field) = field_addresses[pointer];
                    let layout = slots[&slot];
                    let whole = function.new_value(IrType::Struct(layout));
                    rewritten.push(Instruction {
                        result: whole,
                        operation: Operation::Load { pointer: slot },
                        position: instruction.position,
                    });
                    let mut fields = Vec::new();
                    for (index, (_, field_type)) in structs[layout.0].fields.iter().enumerate() {
                        if index == field {
                            fields.push(*value);
                            continue;
                        }
                        let part = function.new_value(field_type.clone());
                        rewritten.push(Instruction {
                            result: part,
                            operation: Operation::ExtractField {
                                value: whole,
                                field: index,
                            },
                            position: instruction.position,
                        });
                        fields.push(part);
                    }
                    let updated = function.new_value(IrType::Struct(layout));
                    rewritten.push(Instruction {
                        result: updated,
                        operation: Operation::MakeStruct { layout, fields },
                        position: instruction.position,
                    });
                    rewritten.push(Instruction {
                        result: instruction.result,
                        operation: Operation::Store {
                            pointer: slot,
                            value: updated,
                        },
                        position: instruction.position,
                    });
                }
                _ => rewritten.push(instruction),
            }
        }
        function.blocks[block_index].instructions = rewritten;
    }
    true
}
