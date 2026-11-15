//! Значение, которое живёт через цикл, но внутри не нужно, отдаёт циклу свой регистр.
//!
//! Линейное сканирование даёт значению один регистр на всю жизнь. Состояние внешнего
//! цикла, которое живёт через внутренний цикл, но в нём не читается, держит регистр и там,
//! где регистры нужнее всего, а значения тесного внутреннего цикла остаются в памяти (или
//! наоборот: из-за плотных значений внутреннего цикла в памяти остаётся состояние внешнего,
//! которое нужно на каждом его шаге). Если значений в цикле больше, чем регистров, у такого
//! значения на блоках цикла — «дыра»: там его регистр могут занять другие. Перед входом в
//! цикл значение пишется в свою ячейку, на каждом выходе из цикла, где оно живо, —
//! читается обратно. Значения SSA не меняются, поэтому ячейка верна всё время цикла.
//!
//! Цикл — естественный: начало доминирует над блоками, из которых есть переход обратно в
//! него; тело — блоки, из которых дойти до обратного перехода можно, не проходя начало.
//! Снаружи в тело входят только через начало.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{Function, ValueId};

/// Значение с дырой на блоках цикла.
#[derive(Debug, Clone)]
pub(super) struct Hole {
    pub(super) value: ValueId,
    /// Блоки цикла.
    pub(super) blocks: Vec<usize>,
    /// Блоки снаружи, которые переходят в начало цикла: перед их переходом — запись.
    pub(super) entries: Vec<usize>,
    /// Выходы (блок цикла, блок снаружи), где значение живо дальше: на них — чтение.
    pub(super) exits: Vec<(usize, usize)>,
}

/// Естественные циклы: начало и блоки тела (по возрастанию), сначала внешние.
fn natural_loops(function: &Function) -> Vec<(usize, Vec<usize>)> {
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
    let is_reachable = |block: usize| block == 0 || dominators[block].is_some();
    let mut loops: HashMap<usize, HashSet<usize>> = HashMap::new();
    for (latch, block) in function.blocks.iter().enumerate() {
        if !is_reachable(latch) {
            continue;
        }
        for target in block.terminator.targets() {
            let header = target.0;
            if header == 0 || !dominates(header, latch) {
                continue;
            }
            let body = loops
                .entry(header)
                .or_insert_with(|| HashSet::from([header]));
            let mut pending = vec![latch];
            while let Some(current) = pending.pop() {
                if is_reachable(current) && body.insert(current) {
                    pending.extend(predecessors[current].iter().map(|block| block.0));
                }
            }
        }
    }
    let mut loops: Vec<(usize, Vec<usize>)> = loops
        .into_iter()
        .map(|(header, body)| {
            let mut blocks: Vec<usize> = body.into_iter().collect();
            blocks.sort_unstable();
            (header, blocks)
        })
        .collect();
    loops.sort_by(|first, second| {
        second
            .1
            .len()
            .cmp(&first.1.len())
            .then(first.0.cmp(&second.0))
    });
    loops
}

/// Убирает места `[start, end]` из отсортированных отрезков.
fn subtract(ranges: &mut Vec<(usize, usize)>, start: usize, end: usize) {
    let mut result = Vec::with_capacity(ranges.len() + 1);
    for &(range_start, range_end) in ranges.iter() {
        if range_end < start || range_start > end {
            result.push((range_start, range_end));
            continue;
        }
        if range_start < start {
            result.push((range_start, start - 1));
        }
        if range_end > end {
            result.push((end + 1, range_end));
        }
    }
    *ranges = result;
}

/// Живо ли значение на месте по отрезкам.
fn is_live_at(ranges: &[(usize, usize)], position: usize) -> bool {
    ranges
        .iter()
        .any(|(start, end)| *start <= position && position <= *end)
}

/// Делает дыры: в каждом цикле, где живых значений `candidates` больше `register_count`,
/// — у всех значений, которые живут через цикл и внутри него не читаются и не пишутся.
/// Отрезки `ranges` меняются. `live_in` — живые на входе блоков (биты по номерам).
pub(super) fn punch_holes(
    function: &Function,
    candidates: &[bool],
    ranges: &mut [Vec<(usize, usize)>],
    live_in: &[Vec<u64>],
    register_count: usize,
) -> Vec<Hole> {
    let block_count = function.blocks.len();
    if block_count < 3 {
        return Vec::new();
    }
    let loops = natural_loops(function);
    if loops.is_empty() {
        return Vec::new();
    }
    let mut starts = Vec::with_capacity(block_count);
    let mut ends = Vec::with_capacity(block_count);
    let mut position = 0;
    for block in &function.blocks {
        starts.push(position);
        position += 1 + block.instructions.len();
        ends.push(position);
        position += 1;
    }
    // Сколько значений-кандидатов живо на каждом месте.
    let mut live_count = vec![0i64; position + 1];
    for (value, value_ranges) in ranges.iter().enumerate() {
        if !candidates[value] {
            continue;
        }
        for (start, end) in value_ranges {
            live_count[*start] += 1;
            live_count[*end + 1] -= 1;
        }
    }
    let mut running = 0;
    for count in &mut live_count {
        running += *count;
        *count = running;
    }
    let has = |bits: &[u64], value: usize| bits[value / 64] & (1 << (value % 64)) != 0;
    let predecessors = function.predecessors();
    let mut holes = Vec::new();
    // Блоки, где у значения уже есть запись или чтение дыры: дыра другого цикла не может
    // их накрыть (там регистр должен держать само значение).
    let mut anchors: HashMap<usize, Vec<usize>> = HashMap::new();
    for (header, blocks) in &loops {
        let pressure = blocks
            .iter()
            .flat_map(|block| starts[*block]..=ends[*block])
            .map(|place| live_count[place])
            .max()
            .unwrap_or(0);
        if pressure <= register_count as i64 {
            continue;
        }
        let inside: HashSet<usize> = blocks.iter().copied().collect();
        let entries: Vec<usize> = predecessors[*header]
            .iter()
            .map(|block| block.0)
            .filter(|block| !inside.contains(block))
            .collect();
        if entries.is_empty() {
            continue;
        }
        // Что цикл читает и пишет сам.
        let mut touched: HashSet<ValueId> = HashSet::new();
        for block in blocks {
            let block = &function.blocks[*block];
            touched.extend(block.parameters.iter().copied());
            for instruction in &block.instructions {
                touched.insert(instruction.result);
                touched.extend(instruction.operation.operands());
            }
            touched.extend(block.terminator.operands());
        }
        let exits: Vec<(usize, usize)> = blocks
            .iter()
            .flat_map(|block| {
                function.blocks[*block]
                    .terminator
                    .targets()
                    .into_iter()
                    .map(move |target| (*block, target.0))
            })
            .filter(|(_, target)| !inside.contains(target))
            .collect();
        for value in 0..candidates.len() {
            if !candidates[value]
                || !has(&live_in[*header], value)
                || touched.contains(&ValueId(value))
                || !is_live_at(&ranges[value], starts[*header])
            {
                continue;
            }
            let value_exits: Vec<(usize, usize)> = exits
                .iter()
                .copied()
                .filter(|(_, target)| has(&live_in[*target], value))
                .collect();
            // Регистр держит само значение там, где оно пишется (конец входа) и читается
            // (начало блока за выходом), — не дыра другого цикла; и дыра этого цикла не
            // накрывает записи и чтения прежних дыр значения.
            let is_held = entries
                .iter()
                .all(|entry| is_live_at(&ranges[value], ends[*entry]))
                && value_exits
                    .iter()
                    .all(|(_, target)| is_live_at(&ranges[value], starts[*target]));
            let covers_anchor = anchors
                .get(&value)
                .is_some_and(|known| known.iter().any(|block| inside.contains(block)));
            if !is_held || covers_anchor {
                continue;
            }
            for block in blocks {
                let (start, end) = (starts[*block], ends[*block]);
                for (place, count) in live_count.iter_mut().enumerate().take(end + 1).skip(start) {
                    if is_live_at(&ranges[value], place) {
                        *count -= 1;
                    }
                }
                subtract(&mut ranges[value], start, end);
            }
            let known = anchors.entry(value).or_default();
            known.extend(entries.iter().copied());
            known.extend(value_exits.iter().map(|(_, target)| *target));
            holes.push(Hole {
                value: ValueId(value),
                blocks: blocks.clone(),
                entries: entries.clone(),
                exits: value_exits,
            });
        }
    }
    holes
}
