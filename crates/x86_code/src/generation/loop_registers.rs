//! Регистры для значений из памяти внутри циклов.
//!
//! Линейное сканирование даёт значению один регистр на всю жизнь или не даёт никакого. Долго
//! живущее значение (например, вынесенное из цикла) часто остаётся в памяти, хотя в горячем
//! цикле читается на каждом шаге. Значения SSA не меняются, а у значения в памяти ячейка
//! всегда верна, поэтому ему можно дать регистр только на время цикла: при входе в цикл
//! значение читается из ячейки в регистр, внутри цикла команды берут его из регистра, после
//! вызова (если регистр вызов меняет) — читается снова, а при выходе ничего делать не нужно.
//!
//! Цикл здесь — отрезок блоков подряд `[начало, конец]`, куда снаружи входят только
//! в начало и только из блоков раньше него; регистр занят от перехода в цикл до конца
//! отрезка, и на этом отрезке его не должен занимать никто другой. Рабочий регистр
//! (`rsi`, `rdi`, `r11`) годится, если его не пишет ни одно место отрезка.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{Function, Operation, Terminator, ValueId};

use super::ValueClass;
use super::allocation::{ALLOCATABLE, CALL_CLOBBERED, VECTOR_ALLOCATABLE};
use super::clobbers::SCRATCH_ALLOCATABLE;
use crate::encoding::{Register, VectorRegister};

/// Где значение живёт внутри цикла.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LoopPlace {
    General(Register),
    Vector(VectorRegister),
    /// Не само значение, а адрес данных массива-значения (первое слово его ручки): в
    /// цикле элемент — `[данные + номер × размер]` без чтения ручки на каждом обращении.
    ArrayData(Register),
}

/// Значение из памяти с регистром на время цикла.
#[derive(Debug, Clone)]
pub(super) struct LoopRegister {
    pub(super) value: ValueId,
    pub(super) place: LoopPlace,
    /// Блоки цикла (подряд, включительно).
    pub(super) first_block: usize,
    pub(super) last_block: usize,
    /// Блоки снаружи, которые переходят в начало цикла: перед их переходом — чтение.
    pub(super) entries: Vec<usize>,
    /// Команды с вызовом в цикле (блок, номер), после которых регистр читается снова.
    pub(super) reloads: Vec<(usize, usize)>,
}

pub(super) struct Inputs<'a> {
    pub(super) function: &'a Function,
    pub(super) classes: &'a [ValueClass],
    /// Значения, которым регистр не нужен или нельзя (константы, слитые, аргументы ядер).
    pub(super) unsuitable: &'a [bool],
    pub(super) registers: &'a [Option<Register>],
    pub(super) vector_registers: &'a [Option<VectorRegister>],
    pub(super) intervals: &'a [Option<(usize, usize)>],
    /// Отрезки жизни по блокам (с дырами).
    pub(super) ranges: &'a [Vec<(usize, usize)>],
    pub(super) calls: &'a [usize],
    /// Рабочие регистры, которые пишет код каждого места (`clobbers`).
    pub(super) clobbers: &'a [u8],
}

/// Рабочие регистры, которые не пишет ни одно место отрезка `[start, end]`.
fn untouched_scratch(clobbers: &[u8], start: usize, end: usize) -> Vec<Register> {
    let written = clobbers
        .get(start..=end.min(clobbers.len().saturating_sub(1)))
        .unwrap_or(&[])
        .iter()
        .fold(0u8, |mask, clobber| mask | clobber);
    SCRATCH_ALLOCATABLE
        .iter()
        .enumerate()
        .filter(|(place, _)| written & (1 << place) == 0)
        .map(|(_, register)| *register)
        .collect()
}

/// Отрезок блоков подряд, похожий на цикл: обратный переход в `first`, все входы снаружи —
/// в `first` и из блоков раньше.
struct Region {
    first: usize,
    last: usize,
    entries: Vec<usize>,
    depth: u32,
}

pub(super) fn assign_loop_registers(inputs: &Inputs) -> Vec<LoopRegister> {
    let function = inputs.function;
    let block_count = function.blocks.len();
    if block_count < 2 {
        return Vec::new();
    }
    // Номера команд — как у `live_intervals`: начало блока, команды, переход.
    let mut starts = Vec::with_capacity(block_count);
    let mut ends = Vec::with_capacity(block_count);
    let mut position = 0;
    for block in &function.blocks {
        starts.push(position);
        position += 1 + block.instructions.len();
        ends.push(position);
        position += 1;
    }
    let depth = super::allocation::loop_depths(function);
    let mut predecessors: Vec<Vec<usize>> = vec![Vec::new(); block_count];
    for (source, block) in function.blocks.iter().enumerate() {
        for target in block.terminator.targets() {
            predecessors[target.0].push(source);
        }
    }
    let regions = find_regions(function, &predecessors, &depth);
    if regions.is_empty() {
        return Vec::new();
    }
    let places: HashMap<usize, (usize, usize)> = {
        let mut places = HashMap::new();
        for (index, block) in function.blocks.iter().enumerate() {
            for number in 0..block.instructions.len() {
                places.insert(starts[index] + 1 + number, (index, number));
            }
        }
        places
    };
    // Занятость регистров: отрезки жизни значений с регистром на всю жизнь (с дырами: где
    // значение не живо, его регистр свободен — в том числе в дыре цикла, `loop_holes`).
    let mut general_busy: HashMap<Register, Vec<(usize, usize)>> = HashMap::new();
    let mut vector_busy: HashMap<VectorRegister, Vec<(usize, usize)>> = HashMap::new();
    for (value, value_ranges) in inputs.ranges.iter().enumerate() {
        if let Some(register) = inputs.registers[value] {
            general_busy
                .entry(register)
                .or_default()
                .extend(value_ranges.iter().copied());
        }
        if let Some(register) = inputs.vector_registers[value] {
            vector_busy
                .entry(register)
                .or_default()
                .extend(value_ranges.iter().copied());
        }
    }
    // Кандидаты: (выгода, значение, область, начало, конец, вызовы внутри).
    let mut candidates = Vec::new();
    for region in &regions {
        let start = region
            .entries
            .iter()
            .map(|entry| ends[*entry])
            .min()
            .unwrap_or(starts[region.first]);
        let end = ends[region.last];
        let inside = |position: usize| position >= starts[region.first] && position <= end;
        // Вес использований каждого значения внутри области; кто читается вызовами.
        let mut weights: HashMap<usize, u64> = HashMap::new();
        let mut read_by_call: Vec<usize> = Vec::new();
        for index in region.first..=region.last {
            let block = &function.blocks[index];
            let weight = 8u64.saturating_pow(depth[index].min(6));
            for (number, instruction) in block.instructions.iter().enumerate() {
                let at = starts[index] + 1 + number;
                let is_call = inputs.calls.binary_search(&at).is_ok();
                for operand in instruction.operation.operands() {
                    *weights.entry(operand.0).or_default() += weight;
                    if is_call {
                        read_by_call.push(operand.0);
                    }
                }
            }
            for operand in block.terminator.operands() {
                *weights.entry(operand.0).or_default() += weight;
            }
        }
        let calls_inside: Vec<usize> = inputs
            .calls
            .iter()
            .copied()
            .filter(|call| *call > start && *call <= end)
            .collect();
        let call_cost: u64 = calls_inside
            .iter()
            .filter_map(|call| places.get(call))
            .map(|(block, _)| 8u64.saturating_pow(depth[*block].min(6)))
            .fold(0, u64::saturating_add);
        let entry_weight = 8u64.saturating_pow(region.depth.saturating_sub(1).min(6));
        let written = written_inside(function, region);
        for (value, weight) in weights {
            if inputs.unsuitable[value]
                || inputs.registers[value].is_some()
                || inputs.vector_registers[value].is_some()
                || written.contains(&value)
            {
                continue;
            }
            let suitable_class = matches!(
                inputs.classes[value],
                ValueClass::Integer(_)
                    | ValueClass::Boolean
                    | ValueClass::Address
                    | ValueClass::Float32
                    | ValueClass::Float64
                    | ValueClass::Vector(_)
            );
            // Значение определено до цикла (иначе его ячейку пишут внутри).
            let Some((defined, _)) = inputs.intervals[value] else {
                continue;
            };
            if !suitable_class || inside(defined) || defined > start {
                continue;
            }
            // Чтение при входе — один раз на вход в цикл.
            if weight <= entry_weight.saturating_mul(2) {
                continue;
            }
            let is_read_by_call = read_by_call.contains(&value);
            candidates.push((
                weight,
                value,
                region.first,
                region.last,
                start,
                end,
                region.entries.clone(),
                calls_inside.clone(),
                call_cost,
                is_read_by_call,
            ));
        }
    }
    // Сначала — самые полезные.
    candidates.sort_by(|first, second| second.0.cmp(&first.0).then(first.1.cmp(&second.1)));
    let mut taken_values: Vec<bool> = vec![false; inputs.classes.len()];
    let mut assigned = Vec::new();
    let overlaps = |busy: &[(usize, usize)], start: usize, end: usize| {
        busy.iter()
            .any(|(other_start, other_end)| *other_start <= end && start <= *other_end)
    };
    for (
        weight,
        value,
        first,
        last,
        start,
        end,
        entries,
        calls_inside,
        call_cost,
        is_read_by_call,
    ) in candidates
    {
        if taken_values[value] {
            continue;
        }
        // Меняемый вызовом регистр: после каждого вызова — чтение; вызов не должен
        // читать значение сам.
        let clobbered_allowed =
            calls_inside.is_empty() || (!is_read_by_call && weight > call_cost.saturating_mul(2));
        let is_vector = matches!(
            inputs.classes[value],
            ValueClass::Float32 | ValueClass::Float64 | ValueClass::Vector(_)
        );
        let place = if is_vector {
            if !clobbered_allowed {
                continue;
            }
            VECTOR_ALLOCATABLE
                .iter()
                .copied()
                .find(|register| {
                    !overlaps(
                        vector_busy.get(register).map_or(&[][..], Vec::as_slice),
                        start,
                        end,
                    )
                })
                .map(LoopPlace::Vector)
        } else {
            let mut order: Vec<Register> = ALLOCATABLE.to_vec();
            if clobbered_allowed {
                order.extend(CALL_CLOBBERED);
            }
            order.extend(untouched_scratch(inputs.clobbers, start, end));
            order
                .into_iter()
                .find(|register| {
                    !overlaps(
                        general_busy.get(register).map_or(&[][..], Vec::as_slice),
                        start,
                        end,
                    )
                })
                .map(LoopPlace::General)
        };
        let Some(place) = place else { continue };
        match place {
            LoopPlace::General(register) | LoopPlace::ArrayData(register) => {
                general_busy.entry(register).or_default().push((start, end));
            }
            LoopPlace::Vector(register) => {
                vector_busy.entry(register).or_default().push((start, end));
            }
        }
        taken_values[value] = true;
        let needs_reload = match place {
            LoopPlace::General(register) | LoopPlace::ArrayData(register) => {
                CALL_CLOBBERED.contains(&register)
            }
            LoopPlace::Vector(_) => true,
        };
        let reloads = if needs_reload {
            calls_inside
                .iter()
                .filter_map(|call| places.get(call).copied())
                .collect()
        } else {
            Vec::new()
        };
        assigned.push(LoopRegister {
            value: ValueId(value),
            place,
            first_block: first,
            last_block: last,
            entries,
            reloads,
        });
    }
    // Адреса данных массивов — тем регистрам, что остались. Массив определён до цикла, а
    // его ручка не меняется никогда, поэтому адрес данных в цикле постоянен.
    let mut array_candidates = Vec::new();
    for region in &regions {
        let start = region
            .entries
            .iter()
            .map(|entry| ends[*entry])
            .min()
            .unwrap_or(starts[region.first]);
        let end = ends[region.last];
        let mut weights: HashMap<usize, u64> = HashMap::new();
        let blocks = function.blocks[region.first..=region.last].iter();
        for (block, block_depth) in blocks.zip(&depth[region.first..=region.last]) {
            let weight = 8u64.saturating_pow((*block_depth).min(6));
            for instruction in &block.instructions {
                if let Operation::ArrayElementAddress { array, .. }
                | Operation::ArrayElementAddressInside { array, .. } = instruction.operation
                {
                    *weights.entry(array.0).or_default() += weight;
                }
            }
        }
        let calls_inside: Vec<usize> = inputs
            .calls
            .iter()
            .copied()
            .filter(|call| *call > start && *call <= end)
            .collect();
        let call_cost: u64 = calls_inside
            .iter()
            .filter_map(|call| places.get(call))
            .map(|(block, _)| 8u64.saturating_pow(depth[*block].min(6)))
            .fold(0, u64::saturating_add);
        let entry_weight = 8u64.saturating_pow(region.depth.saturating_sub(1).min(6));
        let written = written_inside(function, region);
        for (array, weight) in weights {
            if written.contains(&array) {
                continue;
            }
            let Some((defined, _)) = inputs.intervals[array] else {
                continue;
            };
            let is_defined_before = defined < starts[region.first] && defined <= start;
            if !is_defined_before || weight <= entry_weight.saturating_mul(2) {
                continue;
            }
            array_candidates.push((
                weight,
                array,
                region.first,
                region.last,
                start,
                end,
                region.entries.clone(),
                calls_inside.clone(),
                call_cost,
            ));
        }
    }
    array_candidates.sort_by(|first, second| {
        second
            .0
            .cmp(&first.0)
            .then(first.1.cmp(&second.1))
            .then(first.2.cmp(&second.2))
    });
    // Массив с регистром во внешнем цикле уже покрыт во внутренних.
    let mut covered: Vec<(usize, usize, usize)> = Vec::new();
    for (weight, array, first, last, start, end, entries, calls_inside, call_cost) in
        array_candidates
    {
        if covered.iter().any(|(known, outer_first, outer_last)| {
            *known == array && *outer_first <= first && last <= *outer_last
        }) {
            continue;
        }
        let mut order: Vec<Register> = ALLOCATABLE.to_vec();
        if calls_inside.is_empty() || weight > call_cost.saturating_mul(2) {
            order.extend(CALL_CLOBBERED);
        }
        order.extend(untouched_scratch(inputs.clobbers, start, end));
        let Some(register) = order.into_iter().find(|register| {
            !overlaps(
                general_busy.get(register).map_or(&[][..], Vec::as_slice),
                start,
                end,
            )
        }) else {
            continue;
        };
        general_busy.entry(register).or_default().push((start, end));
        covered.push((array, first, last));
        let reloads = if CALL_CLOBBERED.contains(&register) {
            calls_inside
                .iter()
                .filter_map(|call| places.get(call).copied())
                .collect()
        } else {
            Vec::new()
        };
        assigned.push(LoopRegister {
            value: ValueId(array),
            place: LoopPlace::ArrayData(register),
            first_block: first,
            last_block: last,
            entries,
            reloads,
        });
    }
    assigned
}

/// Параметры блоков, в которые переходят из блоков области: их ячейки пишутся внутри неё.
/// Отрезок блоков — не всегда ровно тело цикла: если обратный переход цикла стоит в блоке
/// с большим номером (добавлен в конец функции), в отрезок попадает и код после выхода, с
/// обратным переходом внешнего цикла. Регистр на время цикла у параметра его начала
/// перехватил бы запись нового значения — ячейка осталась бы прежней.
fn written_inside(function: &Function, region: &Region) -> HashSet<usize> {
    let mut written = HashSet::new();
    for block in &function.blocks[region.first..=region.last] {
        if let Terminator::Jump { target, .. } = &block.terminator {
            written.extend(
                function.blocks[target.0]
                    .parameters
                    .iter()
                    .map(|parameter| parameter.0),
            );
        }
    }
    written
}

/// Отрезки-циклы: начало — цель обратного перехода, конец — самый дальний блок, который
/// туда возвращается; снаружи входят только в начало и только из блоков раньше.
fn find_regions(function: &Function, predecessors: &[Vec<usize>], depth: &[u32]) -> Vec<Region> {
    let mut last_of: HashMap<usize, usize> = HashMap::new();
    for (source, block) in function.blocks.iter().enumerate() {
        for target in block.terminator.targets() {
            if target.0 <= source {
                let last = last_of.entry(target.0).or_insert(source);
                *last = (*last).max(source);
            }
        }
    }
    // По порядку блоков: от порядка обхода таблицы не должно зависеть, какой цикл первым
    // получит регистр (иначе код менялся бы от запуска к запуску).
    let mut loops: Vec<(usize, usize)> = last_of.into_iter().collect();
    loops.sort_unstable();
    let mut regions = Vec::new();
    for (first, last) in loops {
        if first == 0 {
            continue;
        }
        let mut entries = Vec::new();
        let mut is_single_entry = true;
        for (block, block_predecessors) in
            predecessors.iter().enumerate().take(last + 1).skip(first)
        {
            for predecessor in block_predecessors {
                let is_outside = *predecessor < first || *predecessor > last;
                if !is_outside {
                    continue;
                }
                if block != first || *predecessor > first {
                    is_single_entry = false;
                } else if !entries.contains(predecessor) {
                    entries.push(*predecessor);
                }
            }
        }
        if is_single_entry && !entries.is_empty() {
            regions.push(Region {
                first,
                last,
                entries,
                depth: depth[first],
            });
        }
    }
    regions
}
