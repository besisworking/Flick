//! Проверка структуры ветвлений (`Function::constructs`) по правилам SPIR-V для видеокарты:
//! у каждой развилки есть точка слияния, у цикла — заголовок, выход и единственный блок
//! перехода к следующему шагу; из конструкции выходят только в её точку слияния, а из
//! цикла — `break` (в выход ближайшего цикла) и `continue`. `return` и остановки можно
//! где угодно.
//!
//! Перевод строит такую структуру для всех функций; генератор SPIR-V на неё опирается,
//! поэтому тесты перевода проверяют её у каждой функции до оптимизаций.

use std::collections::HashMap;

use crate::{BlockId, Construct, Function, Terminator};

/// Доминаторы достижимых блоков: `immediate[b]` — ближайший доминатор (у входа — сам вход).
pub struct Dominators {
    immediate: Vec<Option<usize>>,
    /// Номер блока в обратном порядке обхода (для алгоритма).
    order: Vec<usize>,
}

impl Dominators {
    pub fn new(function: &Function) -> Dominators {
        let count = function.blocks.len();
        // Обратный порядок после обхода в глубину.
        let mut postorder = Vec::new();
        let mut visited = vec![false; count];
        let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
        if count > 0 {
            visited[0] = true;
        }
        while let Some((block, next)) = stack.pop() {
            let successors = successors(&function.blocks[block].terminator);
            if next < successors.len() {
                stack.push((block, next + 1));
                let successor = successors[next].0;
                if !visited[successor] {
                    visited[successor] = true;
                    stack.push((successor, 0));
                }
            } else {
                postorder.push(block);
            }
        }
        let mut order = vec![usize::MAX; count];
        for (position, block) in postorder.iter().enumerate() {
            order[*block] = position;
        }
        let mut predecessors: Vec<Vec<usize>> = vec![Vec::new(); count];
        for (block, data) in function.blocks.iter().enumerate() {
            if !visited[block] {
                continue;
            }
            for successor in successors(&data.terminator) {
                predecessors[successor.0].push(block);
            }
        }
        let mut immediate: Vec<Option<usize>> = vec![None; count];
        if count > 0 {
            immediate[0] = Some(0);
        }
        let mut changed = true;
        while changed {
            changed = false;
            for &block in postorder.iter().rev() {
                if block == 0 {
                    continue;
                }
                let mut new_dominator: Option<usize> = None;
                for &predecessor in &predecessors[block] {
                    if immediate[predecessor].is_none() {
                        continue;
                    }
                    new_dominator = Some(match new_dominator {
                        None => predecessor,
                        Some(current) => intersect(&immediate, &order, current, predecessor),
                    });
                }
                if new_dominator.is_some() && immediate[block] != new_dominator {
                    immediate[block] = new_dominator;
                    changed = true;
                }
            }
        }
        Dominators { immediate, order }
    }

    pub fn is_reachable(&self, block: BlockId) -> bool {
        self.immediate[block.0].is_some()
    }

    /// Доминирует ли `dominator` над `block` (каждый блок доминирует над собой).
    pub fn dominates(&self, dominator: BlockId, block: BlockId) -> bool {
        if !self.is_reachable(block) || !self.is_reachable(dominator) {
            return false;
        }
        let mut current = block.0;
        loop {
            if current == dominator.0 {
                return true;
            }
            let Some(parent) = self.immediate[current] else {
                return false;
            };
            if parent == current {
                return false;
            }
            current = parent;
        }
    }

    #[allow(dead_code)]
    fn order_of(&self, block: usize) -> usize {
        self.order[block]
    }
}

fn intersect(immediate: &[Option<usize>], order: &[usize], first: usize, second: usize) -> usize {
    let (mut first, mut second) = (first, second);
    while first != second {
        while order[first] < order[second] {
            first = immediate[first].unwrap_or(first);
        }
        while order[second] < order[first] {
            second = immediate[second].unwrap_or(second);
        }
    }
    first
}

pub fn successors(terminator: &Terminator) -> Vec<BlockId> {
    match terminator {
        Terminator::Jump { target, .. } => vec![*target],
        Terminator::Branch {
            if_true, if_false, ..
        } => vec![*if_true, *if_false],
        Terminator::Return(_) | Terminator::Unreachable | Terminator::Trap(_) => Vec::new(),
    }
}

/// Проверяет структуру функции. Ошибка — первое нарушение словами.
pub fn check_structure(function: &Function) -> Result<(), String> {
    let dominators = Dominators::new(function);
    let constructs: HashMap<BlockId, Construct> = function.constructs.iter().copied().collect();
    if constructs.len() != function.constructs.len() {
        return Err("a block is the header of two constructs".to_string());
    }
    let mut merges: HashMap<BlockId, BlockId> = HashMap::new();
    for (&header, construct) in &constructs {
        if !dominators.is_reachable(header) {
            continue;
        }
        let merge = match construct {
            Construct::Selection { merge } | Construct::Loop { merge, .. } => *merge,
        };
        if merge == header {
            return Err(format!("b{} merges into itself", header.0));
        }
        if let Some(other) = merges.insert(merge, header) {
            return Err(format!(
                "b{} is the merge block of both b{} and b{}",
                merge.0, other.0, header.0
            ));
        }
        if dominators.is_reachable(merge) && !dominators.dominates(header, merge) {
            return Err(format!(
                "b{} is not dominated by its header b{}",
                merge.0, header.0
            ));
        }
        match (construct, &function.blocks[header.0].terminator) {
            (Construct::Selection { .. }, Terminator::Branch { .. }) => {}
            (
                Construct::Loop {
                    continue_target, ..
                },
                Terminator::Jump { .. },
            ) => {
                if dominators.is_reachable(*continue_target) {
                    match &function.blocks[continue_target.0].terminator {
                        Terminator::Jump { target, .. } if *target == header => {}
                        _ => {
                            return Err(format!(
                                "the continue block b{} of loop b{} does not jump back to it",
                                continue_target.0, header.0
                            ));
                        }
                    }
                    if !dominators.dominates(header, *continue_target) {
                        return Err(format!(
                            "the continue block b{} is outside loop b{}",
                            continue_target.0, header.0
                        ));
                    }
                }
            }
            _ => {
                return Err(format!(
                    "b{} ends with a jump that does not fit its construct",
                    header.0
                ));
            }
        }
    }
    // Каждая условная развилка — заголовок.
    for (index, block) in function.blocks.iter().enumerate() {
        let id = BlockId(index);
        if dominators.is_reachable(id)
            && matches!(block.terminator, Terminator::Branch { .. })
            && !constructs.contains_key(&id)
        {
            return Err(format!("b{index} branches without a merge block"));
        }
    }
    let loops: Vec<(BlockId, BlockId, BlockId)> = constructs
        .iter()
        .filter_map(|(&header, construct)| match construct {
            Construct::Loop {
                merge,
                continue_target,
            } if dominators.is_reachable(header) => Some((header, *merge, *continue_target)),
            _ => None,
        })
        .collect();
    // Конструкция: блоки, над которыми доминирует заголовок, но не точка слияния; выход
    // объемлющего цикла (и то, что после него) в конструкцию не входит — туда попадают
    // только по `break`.
    let dominated_without = |header: BlockId, merge: BlockId, block: BlockId| {
        dominators.dominates(header, block)
            && !(dominators.is_reachable(merge) && dominators.dominates(merge, block))
    };
    let inside = |header: BlockId, merge: BlockId, block: BlockId| {
        dominated_without(header, merge, block)
            && !loops.iter().any(|(loop_header, loop_merge, _)| {
                *loop_header != header
                    && dominated_without(*loop_header, *loop_merge, header)
                    && dominators.is_reachable(*loop_merge)
                    && dominators.dominates(*loop_merge, block)
            })
    };
    // Ближайший цикл, внутри которого блок (тот, чей заголовок глубже всех).
    let innermost_loop = |block: BlockId| -> Option<(BlockId, BlockId, BlockId)> {
        loops
            .iter()
            .filter(|(header, merge, _)| inside(*header, *merge, block))
            .copied()
            .reduce(|first, second| {
                if dominators.dominates(first.0, second.0) {
                    second
                } else {
                    first
                }
            })
    };
    for (index, block) in function.blocks.iter().enumerate() {
        let from = BlockId(index);
        if !dominators.is_reachable(from) {
            continue;
        }
        for to in successors(&block.terminator) {
            // Обратный переход — только из блока `continue` цикла.
            if dominators.dominates(to, from) {
                let allowed = loops
                    .iter()
                    .any(|(header, _, continue_target)| *header == to && *continue_target == from);
                if !allowed {
                    return Err(format!(
                        "b{index} jumps back to b{} without being its loop's continue block",
                        to.0
                    ));
                }
                continue;
            }
            let loop_exits =
                innermost_loop(from).map(|(_, merge, continue_target)| [merge, continue_target]);
            for (&header, construct) in &constructs {
                if !dominators.is_reachable(header) {
                    continue;
                }
                let merge = match construct {
                    Construct::Selection { merge } | Construct::Loop { merge, .. } => *merge,
                };
                if !inside(header, merge, from) || inside(header, merge, to) || to == merge {
                    continue;
                }
                // Выход из конструкции не в её точку слияния: только `break`/`continue`
                // ближайшего цикла, и только из развилки (не из самого цикла наружу).
                let is_break_or_continue = loop_exits.is_some_and(|exits| exits.contains(&to))
                    && matches!(construct, Construct::Selection { .. });
                if !is_break_or_continue {
                    return Err(format!(
                        "b{index} leaves the construct of b{} for b{} instead of its merge b{}",
                        header.0, to.0, merge.0
                    ));
                }
            }
        }
    }
    Ok(())
}
