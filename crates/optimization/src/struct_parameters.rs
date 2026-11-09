//! Параметры блоков-структуры — по полям.
//!
//! Переменная-структура в цикле (`mutable Point point`) после перевода в значения
//! становится параметром начала цикла типа структуры: на каждом шаге собирается новая
//! структура, а читаются её поля. Составное значение живёт в памяти, и каждый шаг пишет и
//! читает его там. Если параметр только разбирается на поля (`field`), а приходят в него
//! собранные на месте структуры (`make`) или он сам (по циклу, который его не меняет), он
//! заменяется параметрами-полями: числа идут через регистры, сборка структуры становится
//! ненужной и уходит.

use std::collections::HashMap;

use intermediate_representation::{Function, IrType, Operation, StructLayout, Terminator, ValueId};

/// Возвращает, изменилось ли что-то.
pub(crate) fn split_struct_parameters(function: &mut Function, structs: &[StructLayout]) -> bool {
    let mut is_changed = false;
    // По одному параметру за раз: после замены номера параметров и аргументов сдвигаются.
    while let Some((block, position)) = find_candidate(function, structs) {
        split(function, structs, block, position);
        is_changed = true;
    }
    is_changed
}

fn find_candidate(function: &Function, structs: &[StructLayout]) -> Option<(usize, usize)> {
    // Как используется каждое значение: только `field` — или как-то ещё.
    let mut other_use: Vec<bool> = vec![false; function.value_types.len()];
    // Аргументы переходов: значение → (блок, место) куда оно передаётся.
    let mut passed: HashMap<ValueId, Vec<(usize, usize)>> = HashMap::new();
    let mut made: HashMap<ValueId, usize> = HashMap::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            match &instruction.operation {
                Operation::ExtractField { .. } => {}
                Operation::MakeStruct { layout, fields } => {
                    made.insert(instruction.result, layout.0);
                    for field in fields {
                        other_use[field.0] = true;
                    }
                }
                operation => {
                    for operand in operation.operands() {
                        other_use[operand.0] = true;
                    }
                }
            }
        }
        match &block.terminator {
            Terminator::Jump { target, arguments } => {
                for (position, argument) in arguments.iter().enumerate() {
                    passed
                        .entry(*argument)
                        .or_default()
                        .push((target.0, position));
                }
            }
            terminator => {
                for operand in terminator.operands() {
                    other_use[operand.0] = true;
                }
            }
        }
    }
    let predecessors = function.predecessors();
    for (block_index, block) in function.blocks.iter().enumerate().skip(1) {
        for (position, parameter) in block.parameters.iter().enumerate() {
            let IrType::Struct(layout) = function.value_types[parameter.0] else {
                continue;
            };
            if layout.0 >= structs.len() || other_use[parameter.0] {
                continue;
            }
            // Сам параметр может уходить только в это же место этого же блока.
            if passed
                .get(parameter)
                .is_some_and(|places| places.iter().any(|place| *place != (block_index, position)))
            {
                continue;
            }
            let incoming_ok = !predecessors[block_index].is_empty()
                && predecessors[block_index].iter().all(|predecessor| {
                    let Terminator::Jump { arguments, .. } =
                        &function.blocks[predecessor.0].terminator
                    else {
                        return false;
                    };
                    match arguments.get(position) {
                        Some(argument) if argument == parameter => true,
                        Some(argument) => made.get(argument) == Some(&layout.0),
                        None => false,
                    }
                });
            if incoming_ok {
                return Some((block_index, position));
            }
        }
    }
    None
}

fn split(function: &mut Function, structs: &[StructLayout], block: usize, position: usize) {
    let parameter = function.blocks[block].parameters[position];
    let IrType::Struct(layout) = function.value_types[parameter.0] else {
        return;
    };
    let field_types: Vec<IrType> = structs[layout.0]
        .fields
        .iter()
        .map(|(_, field_type)| field_type.clone())
        .collect();
    let parts: Vec<ValueId> = field_types
        .iter()
        .map(|field_type| function.new_value(field_type.clone()))
        .collect();
    let mut made: HashMap<ValueId, Vec<ValueId>> = HashMap::new();
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        if let Operation::MakeStruct { fields, .. } = &instruction.operation {
            made.insert(instruction.result, fields.clone());
        }
    }
    function.blocks[block]
        .parameters
        .splice(position..=position, parts.iter().copied());
    for predecessor in function.predecessors()[block].clone() {
        if let Terminator::Jump { arguments, .. } = &mut function.blocks[predecessor.0].terminator {
            let argument = arguments[position];
            let fields = if argument == parameter {
                parts.clone()
            } else {
                made.get(&argument).cloned().unwrap_or_default()
            };
            arguments.splice(position..=position, fields);
        }
    }
    // `field параметр.i` — это `i`-й новый параметр.
    let mut replacements = HashMap::new();
    for current in &mut function.blocks {
        current
            .instructions
            .retain(|instruction| match &instruction.operation {
                Operation::ExtractField { value, field } if *value == parameter => {
                    replacements.insert(instruction.result, parts[*field]);
                    false
                }
                _ => true,
            });
    }
    function.replace_uses(&replacements);
}
