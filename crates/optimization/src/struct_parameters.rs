//! Параметры блоков-структуры — по полям.
//!
//! Переменная-структура в цикле (`mutable Point point`) после перевода в значения
//! становится параметром начала цикла типа структуры: на каждом шаге собирается новая
//! структура, а читаются её поля. Составное значение живёт в памяти, и каждый шаг пишет и
//! читает его там. Такой параметр заменяется параметрами-полями: числа идут через регистры,
//! сборка структуры становится ненужной и уходит.
//!
//! Делится сразу вся «сеть» параметров: параметры, которые передают друг другу одну
//! структуру (начало цикла, место слияния веток, выход цикла с лучшим найденным). Каждый
//! вход в сеть извне даёт поля: у собранной на месте структуры (`make`) — её же части, у
//! другой — взятие полей (`field`) перед переходом. Взятие поля параметра — это часть.
//! Где параметр нужен целиком (`return`, вызов, запись), он собирается заново прямо перед
//! этим местом: только там, где он нужен, а не на каждом шаге.
//!
//! Сеть делится, если выгода не меньше: взятий полей и собранных на входе структур больше,
//! чем новых сборок и взятий. Структура, которая целиком проходит через цикл и целиком же
//! нужна, остаётся как есть.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{
    Function, Instruction, IrType, Operation, StructId, StructLayout, Terminator, ValueId,
    visit_operands_mut,
};

/// Сколько простых полей (с полями вложенных структур) может быть у делимой структуры,
/// если её где-то придётся собирать заново: больше в регистры не поместится.
const MAXIMUM_FIELDS: usize = 8;

/// Возвращает, изменилось ли что-то.
pub(crate) fn split_struct_parameters(function: &mut Function, structs: &[StructLayout]) -> bool {
    let mut is_changed = false;
    // По одной сети за раз: после замены номера параметров и аргументов сдвигаются.
    while let Some((members, layout)) = find_web(function, structs) {
        split(function, structs, &members, layout);
        is_changed = true;
    }
    is_changed
}

/// Как используется параметр-структура.
#[derive(Default)]
struct Uses {
    fields: usize,
    whole: usize,
}

fn find_web(function: &Function, structs: &[StructLayout]) -> Option<(Vec<ValueId>, StructId)> {
    // Параметры-структуры всех блоков, кроме входа (параметры функции не делятся).
    let mut places: HashMap<ValueId, StructId> = HashMap::new();
    for block in function.blocks.iter().skip(1) {
        for parameter in &block.parameters {
            if let IrType::Struct(layout) = function.value_types[parameter.0]
                && layout.0 < structs.len()
            {
                places.insert(*parameter, layout);
            }
        }
    }
    if places.is_empty() {
        return None;
    }
    let mut uses: HashMap<ValueId, Uses> = HashMap::new();
    let mut made: HashSet<ValueId> = HashSet::new();
    let count_whole = |uses: &mut HashMap<ValueId, Uses>, value: ValueId| {
        if places.contains_key(&value) {
            uses.entry(value).or_default().whole += 1;
        }
    };
    // Связи сети: параметр передан в параметр. Входы извне: (параметр, аргумент).
    let mut parent: HashMap<ValueId, ValueId> =
        places.keys().map(|place| (*place, *place)).collect();
    let mut incoming: Vec<(ValueId, ValueId)> = Vec::new();
    // Блоки с параметрами-структурами, в которые входят не прямым переходом.
    let mut entered_otherwise: HashSet<usize> = HashSet::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            match &instruction.operation {
                Operation::ExtractField { value, .. } => {
                    if places.contains_key(value) {
                        uses.entry(*value).or_default().fields += 1;
                    }
                }
                operation => {
                    if matches!(operation, Operation::MakeStruct { .. }) {
                        made.insert(instruction.result);
                    }
                    for operand in operation.operands() {
                        count_whole(&mut uses, operand);
                    }
                }
            }
        }
        match &block.terminator {
            Terminator::Jump { target, arguments } => {
                let parameters = &function.blocks[target.0].parameters;
                for (position, argument) in arguments.iter().enumerate() {
                    let Some(parameter) = parameters.get(position) else {
                        continue;
                    };
                    if !places.contains_key(parameter) {
                        continue;
                    }
                    if places.contains_key(argument) {
                        let (first, second) =
                            (find(&mut parent, *parameter), find(&mut parent, *argument));
                        parent.insert(first, second);
                    } else {
                        incoming.push((*parameter, *argument));
                    }
                }
            }
            terminator => {
                for target in terminator.targets() {
                    entered_otherwise.insert(target.0);
                }
                for operand in terminator.operands() {
                    count_whole(&mut uses, operand);
                }
            }
        }
    }
    let mut webs: HashMap<ValueId, Vec<ValueId>> = HashMap::new();
    let mut place_list: Vec<ValueId> = places.keys().copied().collect();
    place_list.sort_by_key(|place| place.0);
    for place in place_list {
        let root = find(&mut parent, place);
        webs.entry(root).or_default().push(place);
    }
    let mut roots: Vec<ValueId> = webs.keys().copied().collect();
    roots.sort_by_key(|root| root.0);
    let block_of: HashMap<ValueId, usize> = function
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(index, block)| {
            block
                .parameters
                .iter()
                .map(move |parameter| (*parameter, index))
        })
        .collect();
    for root in roots {
        let members = &webs[&root];
        let layout = places[&members[0]];
        if members
            .iter()
            .any(|member| entered_otherwise.contains(&block_of[member]))
        {
            continue;
        }
        let member_set: HashSet<ValueId> = members.iter().copied().collect();
        let mut benefit = 0;
        let mut cost = 0;
        for member in members {
            if let Some(member_uses) = uses.get(member) {
                benefit += member_uses.fields;
                cost += member_uses.whole;
            }
        }
        for (parameter, argument) in &incoming {
            if member_set.contains(parameter) {
                if made.contains(argument) {
                    benefit += 1;
                } else {
                    cost += 1;
                }
            }
        }
        let is_small = simple_fields(structs, layout, 0) <= MAXIMUM_FIELDS;
        if cost == 0 || (is_small && benefit > cost) {
            return Some((members.clone(), layout));
        }
    }
    None
}

/// Корень сети параметра (с сокращением пути).
fn find(parent: &mut HashMap<ValueId, ValueId>, value: ValueId) -> ValueId {
    let mut root = value;
    while parent[&root] != root {
        root = parent[&root];
    }
    let mut current = value;
    while current != root {
        let next = parent[&current];
        parent.insert(current, root);
        current = next;
    }
    root
}

/// Сколько простых значений в структуре (поля вложенных структур считаются по одному).
fn simple_fields(structs: &[StructLayout], layout: StructId, depth: usize) -> usize {
    if depth > 8 {
        return usize::MAX / 2;
    }
    structs[layout.0]
        .fields
        .iter()
        .map(|(_, field_type)| match field_type {
            IrType::Struct(inner) if inner.0 < structs.len() => {
                simple_fields(structs, *inner, depth + 1)
            }
            _ => 1,
        })
        .fold(0usize, usize::saturating_add)
}

fn split(function: &mut Function, structs: &[StructLayout], members: &[ValueId], layout: StructId) {
    let field_types: Vec<IrType> = structs[layout.0]
        .fields
        .iter()
        .map(|(_, field_type)| field_type.clone())
        .collect();
    let member_set: HashSet<ValueId> = members.iter().copied().collect();
    let mut parts: HashMap<ValueId, Vec<ValueId>> = HashMap::new();
    for member in members {
        let fields = field_types
            .iter()
            .map(|field_type| function.new_value(field_type.clone()))
            .collect();
        parts.insert(*member, fields);
    }
    let mut made: HashMap<ValueId, Vec<ValueId>> = HashMap::new();
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        if let Operation::MakeStruct { fields, .. } = &instruction.operation {
            made.insert(instruction.result, fields.clone());
        }
    }
    // Аргументы переходов в сеть: части, поля собранной структуры или взятые поля.
    for block_index in 0..function.blocks.len() {
        let Terminator::Jump { target, arguments } = &function.blocks[block_index].terminator
        else {
            continue;
        };
        let parameters = function.blocks[target.0].parameters.clone();
        if !parameters
            .iter()
            .any(|parameter| member_set.contains(parameter))
        {
            continue;
        }
        let old_arguments = arguments.clone();
        let mut new_arguments = Vec::with_capacity(old_arguments.len() + field_types.len());
        let mut extracted: HashMap<ValueId, Vec<ValueId>> = HashMap::new();
        let mut extractions = Vec::new();
        for (argument, parameter) in old_arguments.iter().zip(&parameters) {
            if !member_set.contains(parameter) {
                new_arguments.push(*argument);
            } else if let Some(fields) = parts.get(argument).or_else(|| made.get(argument)) {
                new_arguments.extend(fields.iter().copied());
            } else {
                if !extracted.contains_key(argument) {
                    let mut fields = Vec::with_capacity(field_types.len());
                    for (field, field_type) in field_types.iter().enumerate() {
                        let result = function.new_value(field_type.clone());
                        extractions.push(Instruction {
                            result,
                            operation: Operation::ExtractField {
                                value: *argument,
                                field,
                            },
                            position: None,
                        });
                        fields.push(result);
                    }
                    extracted.insert(*argument, fields);
                }
                new_arguments.extend(extracted[argument].iter().copied());
            }
        }
        let block = &mut function.blocks[block_index];
        block.instructions.extend(extractions);
        if let Terminator::Jump { arguments, .. } = &mut block.terminator {
            *arguments = new_arguments;
        }
    }
    for block in &mut function.blocks {
        if !block
            .parameters
            .iter()
            .any(|parameter| member_set.contains(parameter))
        {
            continue;
        }
        let old_parameters = std::mem::take(&mut block.parameters);
        for parameter in old_parameters {
            match parts.get(&parameter) {
                Some(fields) => block.parameters.extend(fields.iter().copied()),
                None => block.parameters.push(parameter),
            }
        }
    }
    // `field параметр.i` — это `i`-я часть.
    let mut replacements = HashMap::new();
    for block in &mut function.blocks {
        block
            .instructions
            .retain(|instruction| match &instruction.operation {
                Operation::ExtractField { value, field } if member_set.contains(value) => {
                    replacements.insert(instruction.result, parts[value][*field]);
                    false
                }
                _ => true,
            });
    }
    function.replace_uses(&replacements);
    // Целиком параметр собирается заново перед первым таким использованием в блоке.
    for block_index in 0..function.blocks.len() {
        let mut rebuilt: HashMap<ValueId, ValueId> = HashMap::new();
        let instructions = std::mem::take(&mut function.blocks[block_index].instructions);
        let mut rewritten = Vec::with_capacity(instructions.len());
        for mut instruction in instructions {
            for operand in instruction.operation.operands() {
                if member_set.contains(&operand) && !rebuilt.contains_key(&operand) {
                    let whole = function.new_value(IrType::Struct(layout));
                    rewritten.push(Instruction {
                        result: whole,
                        operation: Operation::MakeStruct {
                            layout,
                            fields: parts[&operand].clone(),
                        },
                        position: instruction.position,
                    });
                    rebuilt.insert(operand, whole);
                }
            }
            visit_operands_mut(&mut instruction.operation, |value| {
                if let Some(whole) = rebuilt.get(value) {
                    *value = *whole;
                }
            });
            rewritten.push(instruction);
        }
        for operand in function.blocks[block_index].terminator.operands() {
            if member_set.contains(&operand) && !rebuilt.contains_key(&operand) {
                let whole = function.new_value(IrType::Struct(layout));
                rewritten.push(Instruction {
                    result: whole,
                    operation: Operation::MakeStruct {
                        layout,
                        fields: parts[&operand].clone(),
                    },
                    position: None,
                });
                rebuilt.insert(operand, whole);
            }
        }
        let block = &mut function.blocks[block_index];
        block.instructions = rewritten;
        block.terminator.visit_operands_mut(|value| {
            if let Some(whole) = rebuilt.get(value) {
                *value = *whole;
            }
        });
    }
}
