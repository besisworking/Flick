//! Вынос неизменного из циклов: команда, ответ которой одинаков на каждом шаге, считается
//! один раз перед циклом.
//!
//! Цикл — блоки, из которых по обратному переходу возвращаются в его начало (начало
//! доминирует над ними). Выносится в блок перед циклом — единственный вход в начало
//! снаружи, безусловный переход (после поворота циклов он есть почти всегда); если его нет,
//! цикл не трогается.
//!
//! Что выносится:
//! - вычисления без действий и без остановки программы (`dead_code::is_removable`, кроме
//!   выделения места, чтения, данных варианта и доказанного адреса элемента — они верны
//!   только после своей проверки),
//!   все операнды которых вычислены вне цикла. Такую команду
//!   можно выполнить и тогда, когда в цикле она не выполнилась бы (ветка не пошла):
//!   ответ просто не понадобится. Проверяемое сложение или деление могут остановить
//!   программу — их не трогаем;
//! - чтения памяти по годному адресу (параметр, место в стеке, их поля — такой адрес
//!   всегда можно читать), если в цикле нет вызовов и записей «куда угодно», а ни одна
//!   запись цикла не может изменить прочитанное (по типам адресов, как в `repeated_loads`).
//!
//! - доступ процессора к точкам картинки или массиву видеокарты (`gpu_host_access`
//!   чтение и запись), если цикл не вызывает функций, которые могут её тронуть, и сам не
//!   обращается к ней:
//!   тогда видеокарта во время цикла с этими точками ничего не делает, и одного доступа
//!   до цикла достаточно (так эталонный растеризатор не спрашивает среду на каждой точке).
//!
//! Блок перед циклом выполняется, только когда цикл начинается, поэтому лишней работы
//! в обход цикла нет.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{Function, HostAccess, Operation, Terminator, ValueId};

use crate::dead_code::is_removable;
use crate::repeated_loads::{
    Place, TypeTable, Write, has_untyped_memory, may_overlap, places_of, write_of,
};

/// Выносит неизменное из всех циклов. Ответ — изменилось ли что-то.
pub fn hoist_loop_invariants(function: &mut Function, types: TypeTable) -> bool {
    if function.blocks.len() < 2 {
        return false;
    }
    let mut loops = find_loops(function);
    if loops.is_empty() {
        return false;
    }
    // Вынос только переставляет команды: переходы, места памяти и годные адреса (они — по
    // значениям) одни на все циклы функции.
    let facts = FunctionFacts {
        untyped_memory: has_untyped_memory(function),
        predecessors: function
            .predecessors()
            .into_iter()
            .map(|blocks| blocks.into_iter().map(|block| block.0).collect())
            .collect(),
        places: places_of(function),
        valid_pointers: valid_pointers(function),
    };
    let mut is_changed = false;
    // Сначала маленькие (внутренние) циклы: вынесенное из них может уйти и из внешних.
    loops.sort_by_key(|(_, blocks)| blocks.len());
    for (header, blocks) in loops {
        is_changed |= hoist_from_loop(function, types, header, &blocks, &facts);
    }
    if is_changed {
        remove_repeated_host_accesses(function, types);
    }
    is_changed
}

/// Вынесенные доступы к одним точкам ложатся подряд: второй такой же доступ без работы
/// видеокарты между ними ничего не делает — его ответ тот же, что у первого.
fn remove_repeated_host_accesses(function: &mut Function, types: TypeTable) {
    let mut replacements = HashMap::new();
    for block in &mut function.blocks {
        let mut seen: Vec<(ValueId, HostAccess, ValueId)> = Vec::new();
        block
            .instructions
            .retain(|instruction| match &instruction.operation {
                Operation::GpuHostAccess {
                    texels,
                    mode: mode @ (HostAccess::Read | HostAccess::Write),
                } => {
                    if let Some((_, _, earlier)) = seen
                        .iter()
                        .find(|(known, known_mode, _)| known == texels && known_mode == mode)
                    {
                        replacements.insert(instruction.result, *earlier);
                        false
                    } else {
                        seen.push((*texels, *mode, instruction.result));
                        true
                    }
                }
                operation => {
                    if may_reach_video_card(operation, types) {
                        seen.clear();
                    }
                    true
                }
            });
    }
    if !replacements.is_empty() {
        function.replace_uses(&replacements);
    }
}

/// Что о функции нужно каждому циклу (вынос этого не меняет).
struct FunctionFacts {
    untyped_memory: bool,
    predecessors: Vec<Vec<usize>>,
    places: HashMap<ValueId, Place>,
    valid_pointers: HashSet<ValueId>,
}

/// Циклы: начало и все блоки цикла.
pub(crate) fn find_loops(function: &Function) -> Vec<(usize, HashSet<usize>)> {
    let predecessors = function.predecessors();
    let dominators = function.immediate_dominators();
    let dominates = |dominator: usize, block: usize| {
        let mut current = Some(block);
        for _ in 0..=dominators.len() {
            match current {
                Some(candidate) if candidate == dominator => return true,
                Some(candidate) => current = dominators[candidate].map(|parent| parent.0),
                None => return false,
            }
        }
        false
    };
    let mut loops: HashMap<usize, HashSet<usize>> = HashMap::new();
    for (latch, block) in function.blocks.iter().enumerate() {
        // Недостижимый блок доминаторов не имеет — пропускаем.
        if latch != 0 && dominators[latch].is_none() {
            continue;
        }
        for target in block.terminator.targets() {
            let header = target.0;
            if !dominates(header, latch) {
                continue;
            }
            let body = loops
                .entry(header)
                .or_insert_with(|| HashSet::from([header]));
            let mut pending = vec![latch];
            while let Some(current) = pending.pop() {
                // Недостижимый вход (код после `break`, который ещё не убран) — не часть
                // цикла: его команды могут читать значения откуда угодно, и вынос такой
                // команды в начало поставил бы чтение раньше определения.
                if current != 0 && dominators[current].is_none() {
                    continue;
                }
                if body.insert(current) {
                    pending.extend(predecessors[current].iter().map(|block| block.0));
                }
            }
        }
    }
    loops.into_iter().collect()
}

fn hoist_from_loop(
    function: &mut Function,
    types: TypeTable,
    header: usize,
    blocks: &HashSet<usize>,
    facts: &FunctionFacts,
) -> bool {
    let outside: Vec<usize> = facts.predecessors[header]
        .iter()
        .copied()
        .filter(|block| !blocks.contains(block))
        .collect();
    let [preheader] = outside.as_slice() else {
        return false;
    };
    let preheader = *preheader;
    if !matches!(
        function.blocks[preheader].terminator,
        Terminator::Jump { target, .. } if target.0 == header
    ) {
        return false;
    }

    let mut ordered: Vec<usize> = blocks.iter().copied().collect();
    ordered.sort_unstable();
    let mut defined_inside: HashSet<ValueId> = HashSet::new();
    for &block in &ordered {
        defined_inside.extend(function.blocks[block].parameters.iter().copied());
        defined_inside.extend(
            function.blocks[block]
                .instructions
                .iter()
                .map(|instruction| instruction.result),
        );
    }

    // Записи цикла: можно ли выносить чтения.
    let places = &facts.places;
    let mut writes_anything = facts.untyped_memory;
    let mut written: Vec<Place> = Vec::new();
    for &block in &ordered {
        for instruction in &function.blocks[block].instructions {
            match write_of(&instruction.operation) {
                Write::Nothing => {}
                Write::Anything => writes_anything = true,
                Write::Elements(array) => match &function.value_types[array.0] {
                    intermediate_representation::IrType::Array(element) => {
                        written.push(Place::Element((**element).clone()));
                    }
                    _ => writes_anything = true,
                },
                Write::To(pointer) => match places.get(&pointer) {
                    Some(place) => written.push(place.clone()),
                    None => writes_anything = true,
                },
            }
        }
    }
    let valid_pointers = &facts.valid_pointers;
    // Может ли что-то в цикле отдать точки видеокарте или запустить её работу.
    let touches_video_card = ordered.iter().any(|block| {
        function.blocks[*block]
            .instructions
            .iter()
            .any(|instruction| may_reach_video_card(&instruction.operation, types))
    });

    let mut hoisted = Vec::new();
    let mut is_changed = true;
    while is_changed {
        is_changed = false;
        for &block in &ordered {
            // Проход по блоку: вынесенное — в `hoisted`, остальное остаётся по порядку.
            let instructions = std::mem::take(&mut function.blocks[block].instructions);
            let mut kept = Vec::with_capacity(instructions.len());
            for instruction in instructions {
                let operands_outside = instruction
                    .operation
                    .operands()
                    .iter()
                    .all(|operand| !defined_inside.contains(operand));
                let movable = operands_outside
                    && match &instruction.operation {
                        // Данные варианта берутся только после проверки варианта.
                        // Доказанный адрес элемента верен только под своим условием.
                        Operation::StackSlot { .. }
                        | Operation::ExtractVariantField { .. }
                        | Operation::ArrayElementAddressInside { .. } => false,
                        Operation::GpuHostAccess {
                            mode: HostAccess::Read | HostAccess::Write,
                            ..
                        } => !touches_video_card,
                        Operation::Load { pointer } => {
                            !writes_anything
                                && valid_pointers.contains(pointer)
                                && places.get(pointer).is_some_and(|place| {
                                    !written.iter().any(|other| may_overlap(types, place, other))
                                })
                        }
                        operation => is_removable(operation, &function.value_types),
                    };
                if movable {
                    defined_inside.remove(&instruction.result);
                    hoisted.push(instruction);
                    is_changed = true;
                } else {
                    kept.push(instruction);
                }
            }
            function.blocks[block].instructions = kept;
        }
    }
    let moved = !hoisted.is_empty();
    function.blocks[preheader].instructions.extend(hoisted);
    moved
}

/// Вызов функции (она может что угодно), работа видеокарты (запуск, рисование), показ
/// кадра или регион (его память может жить у видеокарты).
fn may_reach_video_card(operation: &Operation, types: TypeTable) -> bool {
    match operation {
        Operation::GpuHostAccess { .. } => false,
        Operation::Call { function, .. } => !types
            .quiet_functions
            .get(function.0)
            .copied()
            .unwrap_or(false),
        Operation::CallIndirect { .. }
        | Operation::Parallel { .. }
        | Operation::GpuRun { .. }
        | Operation::GpuDraw { .. }
        | Operation::Screen { .. } => true,
        // Регионы: память видеокарты создаётся и освобождается вместе с ними.
        Operation::RegionCreate { .. }
        | Operation::RegionRelease { .. }
        | Operation::RegionRewind { .. }
        | Operation::RegionMark { .. }
        | Operation::RegionPartition { .. }
        | Operation::RegionAllocateArray { .. }
        | Operation::RegionCopyArray { .. }
        | Operation::RegionGrowArray { .. } => true,
        _ => false,
    }
}

/// Какие функции (со всеми, кого вызывают) не трогают видеокарту: по графу вызовов, пока
/// что-то меняется (сначала все «тихие», громкость расходится от вызовов).
pub(crate) fn quiet_functions(functions: &[Function]) -> Vec<bool> {
    let nobody_known = TypeTable {
        structs: &[],
        enums: &[],
        quiet_functions: &[],
    };
    // Сначала — по своим командам (вызовы пока считаются тихими).
    let mut quiet: Vec<bool> = functions
        .iter()
        .map(|function| {
            function
                .blocks
                .iter()
                .flat_map(|block| &block.instructions)
                .all(|instruction| {
                    matches!(instruction.operation, Operation::Call { .. })
                        || !may_reach_video_card(&instruction.operation, nobody_known)
                })
        })
        .collect();
    let callees: Vec<Vec<usize>> = functions
        .iter()
        .map(|function| {
            function
                .blocks
                .iter()
                .flat_map(|block| &block.instructions)
                .filter_map(|instruction| match &instruction.operation {
                    Operation::Call { function, .. } => Some(function.0),
                    _ => None,
                })
                .collect()
        })
        .collect();
    let mut is_changed = true;
    while is_changed {
        is_changed = false;
        for index in 0..functions.len() {
            if quiet[index]
                && callees[index]
                    .iter()
                    .any(|callee| !quiet.get(*callee).copied().unwrap_or(false))
            {
                quiet[index] = false;
                is_changed = true;
            }
        }
    }
    quiet
}

/// Адреса, которые всегда можно читать: параметры функции, места в стеке и их поля.
fn valid_pointers(function: &Function) -> HashSet<ValueId> {
    let mut valid: HashSet<ValueId> = function.blocks[0].parameters.iter().copied().collect();
    let mut is_changed = true;
    while is_changed {
        is_changed = false;
        for block in &function.blocks {
            for instruction in &block.instructions {
                let is_valid = match &instruction.operation {
                    Operation::StackSlot { .. } => true,
                    Operation::FieldAddress { pointer, .. } => valid.contains(pointer),
                    _ => false,
                };
                if is_valid && valid.insert(instruction.result) {
                    is_changed = true;
                }
            }
        }
    }
    valid
}
