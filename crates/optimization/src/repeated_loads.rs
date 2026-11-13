//! Повторные чтения из памяти: второе чтение того же адреса берёт уже известное значение,
//! если между ними память по этому адресу не могла измениться. Запись по адресу тоже
//! делает значение известным (`store p, x`, затем `load p` — это `x`).
//!
//! Главное — поля `exclusive this`: в цикле `this.items[place] = ...` ручка `this.items`
//! иначе читалась бы на каждом шаге, и проверка границ не доказывалась бы.
//!
//! Может ли запись изменить прочитанное — по типам (память Flick строго типизирована):
//! - адрес поля `k` структуры `S` и адрес другого поля той же структуры не пересекаются;
//! - элементы `Array<T>` лежат в отдельном хранилище, где есть только значения `T`: поле
//!   структуры `S` может оказаться там, только если `T` содержит `S` (или это `S`);
//! - про остальные адреса известен только тип: пересекаются, если один тип содержит другой.
//!
//! Вызов, атомарные операции, работа с устройствами — всё, что может писать неизвестно
//! куда, — делают неизвестным всё. Функции с приведением указателя (`pointer_cast`) или
//! доступом к железу не трогаются: там память может быть видна под другим типом.
//!
//! Известные значения на входе в блок — те, что известны на всех входящих переходах
//! (наибольшая неподвижная точка: блоки, до которых разбор ещё не дошёл, ничего не
//! ограничивают). Значение, известное на всех путях, вычислено на каждом пути к блоку,
//! значит, его определение доминирует над блоком.

use std::collections::HashMap;

use intermediate_representation::{EnumLayout, Function, IrType, Operation, StructLayout, ValueId};

/// Описания составных типов модуля: для вопроса «содержит ли тип другой».
#[derive(Clone, Copy)]
pub struct TypeTable<'a> {
    pub structs: &'a [StructLayout],
    pub enums: &'a [EnumLayout],
    /// Функции, которые (со всеми, кого вызывают) не трогают видеокарту и регионы
    /// (`loop_invariants::may_reach_video_card`); по номеру функции, пусто — неизвестно.
    pub quiet_functions: &'a [bool],
}

impl TypeTable<'_> {
    /// Лежит ли значение типа `inner` внутри значения типа `outer` (или это тот же тип).
    fn contains(&self, outer: &IrType, inner: &IrType) -> bool {
        self.contains_at_depth(outer, inner, 0)
    }

    fn contains_at_depth(&self, outer: &IrType, inner: &IrType, depth: usize) -> bool {
        if outer == inner {
            return true;
        }
        // Типы не содержат сами себя (проверено при проверке типов); это лишь страховка.
        if depth > 64 {
            return true;
        }
        match outer {
            IrType::Struct(id) => self.structs.get(id.0).is_none_or(|layout| {
                layout
                    .fields
                    .iter()
                    .any(|(_, field)| self.contains_at_depth(field, inner, depth + 1))
            }),
            IrType::Enum(id) => self.enums.get(id.0).is_none_or(|layout| {
                layout.variants.iter().any(|variant| {
                    variant
                        .payload
                        .iter()
                        .any(|part| self.contains_at_depth(part, inner, depth + 1))
                })
            }),
            IrType::Vector(_) => *inner == IrType::Float32,
            _ => false,
        }
    }
}

/// Что известно об адресе: откуда он взят.
#[derive(Clone)]
pub(crate) enum Place {
    /// Поле `field` структуры `structure`; тип поля — `field_type`.
    Field {
        structure: IrType,
        field: usize,
        field_type: IrType,
    },
    /// Элемент массива с элементами этого типа.
    Element(IrType),
    /// Что-то этого типа.
    Unknown(IrType),
}

/// Могут ли два адреса указывать на пересекающуюся память.
pub(crate) fn may_overlap(types: TypeTable, first: &Place, second: &Place) -> bool {
    match (first, second) {
        (
            Place::Field {
                structure: first_structure,
                field: first_field,
                field_type: first_type,
            },
            Place::Field {
                structure: second_structure,
                field: second_field,
                field_type: second_type,
            },
        ) => {
            if first_structure == second_structure {
                first_field == second_field
            } else {
                types.contains(first_type, second_structure)
                    || types.contains(second_type, first_structure)
            }
        }
        (Place::Field { structure, .. }, Place::Element(element))
        | (Place::Element(element), Place::Field { structure, .. }) => {
            types.contains(element, structure)
        }
        (Place::Element(first), Place::Element(second))
        | (Place::Unknown(first), Place::Element(second))
        | (Place::Element(first), Place::Unknown(second))
        | (Place::Unknown(first), Place::Unknown(second)) => {
            types.contains(first, second) || types.contains(second, first)
        }
        (
            Place::Unknown(whole),
            Place::Field {
                structure,
                field_type,
                ..
            },
        )
        | (
            Place::Field {
                structure,
                field_type,
                ..
            },
            Place::Unknown(whole),
        ) => types.contains(whole, structure) || types.contains(field_type, whole),
    }
}

/// Как команда меняет память.
pub(crate) enum Write {
    Nothing,
    To(ValueId),
    /// Элементы массива-значения (их может переписать чтение точек с видеокарты), и
    /// ничего больше.
    Elements(ValueId),
    Anything,
}

pub(crate) fn write_of(operation: &Operation) -> Write {
    match operation {
        Operation::Store { pointer, .. } => Write::To(*pointer),
        // Доступ процессора к точкам: среда может вернуть их в память массива.
        Operation::GpuHostAccess { texels, .. } => Write::Elements(*texels),
        Operation::Constant(_)
        | Operation::Select { .. }
        | Operation::ReadBytes { .. }
        | Operation::Unary { .. }
        | Operation::Binary { .. }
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
        | Operation::ArrayElementAddress { .. }
        | Operation::ArrayElementAddressInside { .. }
        | Operation::ArraySlice { .. }
        | Operation::ConstantArray { .. }
        | Operation::FunctionAddress { .. }
        | Operation::InterruptEntry { .. }
        | Operation::InterruptEntryAddress { .. }
        | Operation::TimestampCounterFrequency
        | Operation::ProcessorFeatures
        | Operation::ReadTimestampCounter
        | Operation::KeepValue { .. }
        | Operation::TextByteCount { .. }
        | Operation::TextHash { .. }
        | Operation::TextPart { .. }
        | Operation::TextBytes { .. }
        | Operation::TextParse { .. }
        | Operation::Math { .. }
        | Operation::MakeVector { .. }
        | Operation::VectorLane { .. }
        | Operation::ReplaceVectorLane { .. }
        | Operation::Print { .. }
        | Operation::ClockRead { .. }
        // Новая память: прежние адреса не меняются.
        | Operation::RegionCreate { .. }
        | Operation::RegionPartition { .. }
        | Operation::RegionAllocateArray { .. }
        | Operation::TextFromBytes { .. }
        | Operation::TextConcatenate { .. }
        | Operation::TextFormat { .. } => Write::Nothing,
        _ => Write::Anything,
    }
}

/// Функция с памятью «под другим типом» или железом: здесь типы ничего не обещают.
pub(crate) fn has_untyped_memory(function: &Function) -> bool {
    function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .any(|instruction| {
            matches!(
                instruction.operation,
                Operation::PointerCast { .. }
                    | Operation::DeviceRead { .. }
                    | Operation::DeviceWrite { .. }
                    | Operation::PortRead { .. }
                    | Operation::PortWrite { .. }
                    | Operation::Assembly { .. }
                    | Operation::DmaAllocate { .. }
                    | Operation::DmaRelease { .. }
            )
        })
}

/// Известные значения адресов: адрес → значение.
type Known = HashMap<ValueId, ValueId>;

/// Убирает повторные чтения. Ответ — изменилось ли что-то.
pub fn remove_repeated_loads(function: &mut Function, types: TypeTable) -> bool {
    if function.blocks.is_empty() || has_untyped_memory(function) {
        return false;
    }
    let has_loads = function.blocks.iter().any(|block| {
        block
            .instructions
            .iter()
            .any(|instruction| matches!(instruction.operation, Operation::Load { .. }))
    });
    if !has_loads {
        return false;
    }
    let places = places_of(function);
    let block_count = function.blocks.len();
    let mut predecessors: Vec<Vec<usize>> = vec![Vec::new(); block_count];
    for (index, block) in function.blocks.iter().enumerate() {
        for target in block.terminator.targets() {
            if !predecessors[target.0].contains(&index) {
                predecessors[target.0].push(index);
            }
        }
    }

    // `None` — «ещё не известно ничего, кроме того, что ограничений нет».
    let mut exits: Vec<Option<Known>> = vec![None; block_count];
    // Блоки — в порядке «сначала те, откуда приходят» (обратный обход в глубину): тогда
    // известное сходится за число кругов порядка вложенности циклов, а не числа блоков.
    let order: Vec<usize> = function
        .reverse_postorder()
        .into_iter()
        .map(|block| block.0)
        .collect();
    let mut rounds = 0;
    loop {
        // Не сошлось за разумное число кругов — ничего не убираем (ответ был бы не доказан).
        rounds += 1;
        if rounds > 64 {
            return false;
        }
        let mut is_changed = false;
        for &block in &order {
            let Some(entry) = entry_of(block, &predecessors, &exits) else {
                continue;
            };
            let mut known = entry;
            for instruction in &function.blocks[block].instructions {
                step(&mut known, instruction, &places, types, &mut |_, _| {});
            }
            if exits[block].as_ref() != Some(&known) {
                exits[block] = Some(known);
                is_changed = true;
            }
        }
        if !is_changed {
            break;
        }
    }

    let mut replacements: HashMap<ValueId, ValueId> = HashMap::new();
    for block in 0..block_count {
        let Some(mut known) = entry_of(block, &predecessors, &exits) else {
            continue;
        };
        for instruction in &function.blocks[block].instructions {
            step(
                &mut known,
                instruction,
                &places,
                types,
                &mut |load, value| {
                    replacements.insert(load, value);
                },
            );
        }
    }
    if replacements.is_empty() {
        return false;
    }
    // Значение может само оказаться заменённым чтением: идём до конца цепочки.
    let resolved: HashMap<ValueId, ValueId> = replacements
        .keys()
        .map(|&load| {
            let mut value = replacements[&load];
            let mut steps = 0;
            while let Some(&next) = replacements.get(&value) {
                value = next;
                steps += 1;
                if steps > replacements.len() {
                    break;
                }
            }
            (load, value)
        })
        .collect();
    function.replace_uses(&resolved);
    true
}

/// Известное на входе в блок: общее для всех входящих переходов, о которых уже что-то
/// известно. `None` — до блока разбор ещё не дошёл.
fn entry_of(block: usize, predecessors: &[Vec<usize>], exits: &[Option<Known>]) -> Option<Known> {
    if block == 0 || predecessors[block].is_empty() {
        return Some(Known::new());
    }
    let mut result: Option<Known> = None;
    for &from in &predecessors[block] {
        let Some(exit) = &exits[from] else {
            continue;
        };
        result = Some(match result {
            None => exit.clone(),
            Some(previous) => previous
                .into_iter()
                .filter(|(pointer, value)| exit.get(pointer) == Some(value))
                .collect(),
        });
    }
    result
}

/// Одна команда: что становится известным и что забывается. `replace(load, value)` —
/// чтение, значение которого уже известно.
fn step(
    known: &mut Known,
    instruction: &intermediate_representation::Instruction,
    places: &HashMap<ValueId, Place>,
    types: TypeTable,
    replace: &mut dyn FnMut(ValueId, ValueId),
) {
    if let Operation::Load { pointer } = instruction.operation {
        match known.get(&pointer) {
            Some(&value) => replace(instruction.result, value),
            None => {
                known.insert(pointer, instruction.result);
            }
        }
        return;
    }
    match write_of(&instruction.operation) {
        Write::Nothing => {}
        Write::Anything | Write::Elements(_) => known.clear(),
        Write::To(target) => {
            let target_place = places.get(&target);
            known.retain(|pointer, _| match (places.get(pointer), target_place) {
                (Some(place), Some(target_place)) => {
                    *pointer != target && !may_overlap(types, place, target_place)
                }
                _ => false,
            });
            if let Operation::Store { value, .. } = instruction.operation {
                known.insert(target, value);
            }
        }
    }
}

/// Откуда взят каждый адрес функции.
pub(crate) fn places_of(function: &Function) -> HashMap<ValueId, Place> {
    let mut places = HashMap::new();
    let pointee = |value: ValueId| match &function.value_types[value.0] {
        IrType::Pointer(inner) => Some((**inner).clone()),
        _ => None,
    };
    for block in &function.blocks {
        for parameter in &block.parameters {
            if let Some(inner) = pointee(*parameter) {
                places.insert(*parameter, Place::Unknown(inner));
            }
        }
        for instruction in &block.instructions {
            let Some(inner) = pointee(instruction.result) else {
                continue;
            };
            let place = match &instruction.operation {
                Operation::FieldAddress { pointer, field } => match pointee(*pointer) {
                    Some(structure @ IrType::Struct(_)) => Place::Field {
                        structure,
                        field: *field,
                        field_type: inner,
                    },
                    _ => Place::Unknown(inner),
                },
                Operation::ArrayElementAddress { .. }
                | Operation::ArrayElementAddressInside { .. } => Place::Element(inner),
                _ => Place::Unknown(inner),
            };
            places.insert(instruction.result, place);
        }
    }
    places
}
