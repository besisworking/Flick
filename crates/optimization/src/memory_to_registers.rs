//! Переменные из памяти в значения SSA («mem2reg»).
//!
//! Перевод кладёт каждую изменяемую переменную в место памяти функции (`stack_slot`) и
//! читает её командой `load`. Если адрес места никуда не уходит (только `load` и `store`),
//! память не нужна: каждое чтение заменяется значением последней записи, а там, где
//! сходятся разные пути, блок получает параметр.
//!
//! Алгоритм — «по требованию» (Braun и др., 2013): значение переменной на входе в блок
//! ищется у его входов; параметр блока создаётся, только если входов несколько.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{
    Block, BlockId, Function, IrType, Operation, Terminator, ValueId,
};

/// Переводит в значения все места памяти, адрес которых используется только `load` и `store`.
/// Возвращает, переведено ли хоть одно.
/// Возвращает, переведено ли хоть одно.
pub fn promote_memory_to_registers(function: &mut Function) -> bool {
    let candidates = promotable_slots(function);
    if candidates.is_empty() {
        return false;
    }
    let mut is_changed = false;
    split_branch_edges(function);
    for (slot, slot_type) in candidates {
        // Каждое место переводится на копии: если перевод не удался (чтение до записи),
        // функция остаётся как была.
        let mut attempt = function.clone();
        if Promotion::new(&mut attempt, slot, slot_type).run() {
            *function = attempt;
            is_changed = true;
        }
    }
    is_changed
}

/// Места памяти, адрес которых только читают и пишут целиком.
fn promotable_slots(function: &Function) -> Vec<(ValueId, IrType)> {
    let mut slots: Vec<(ValueId, IrType)> = Vec::new();
    let mut escaped: HashSet<ValueId> = HashSet::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            match &instruction.operation {
                Operation::StackSlot { slot_type } => {
                    slots.push((instruction.result, slot_type.clone()))
                }
                Operation::Load { .. } => {}
                Operation::Store { value, .. } => {
                    escaped.insert(*value);
                }
                operation => escaped.extend(operation.operands()),
            }
        }
        escaped.extend(block.terminator.operands());
    }
    slots.retain(|(slot, _)| !escaped.contains(slot));
    slots
}

/// В блок с параметрами можно войти только через `jump` (у `branch` нет аргументов).
/// Поэтому каждая ветка `branch`, ведущая в блок с несколькими входами, получает свой
/// промежуточный блок; ненужные потом убирает упрощение графа.
fn split_branch_edges(function: &mut Function) {
    let predecessors = function.predecessors();
    let block_count = function.blocks.len();
    for index in 0..block_count {
        let Terminator::Branch {
            if_true, if_false, ..
        } = &function.blocks[index].terminator
        else {
            continue;
        };
        let targets = [*if_true, *if_false];
        let mut new_targets = targets;
        for (position, target) in targets.iter().enumerate() {
            if predecessors[target.0].len() > 1 {
                function.blocks.push(Block {
                    parameters: Vec::new(),
                    instructions: Vec::new(),
                    terminator: Terminator::Jump {
                        target: *target,
                        arguments: Vec::new(),
                    },
                    position: None,
                });
                new_targets[position] = BlockId(function.blocks.len() - 1);
            }
        }
        if let Terminator::Branch {
            if_true, if_false, ..
        } = &mut function.blocks[index].terminator
        {
            *if_true = new_targets[0];
            *if_false = new_targets[1];
        }
    }
}

struct Promotion<'a> {
    function: &'a mut Function,
    slot: ValueId,
    slot_type: IrType,
    predecessors: Vec<Vec<BlockId>>,
    /// Последнее записанное в блоке значение.
    last_store: Vec<Option<ValueId>>,
    /// Значение переменной на входе в блок (найденное или созданный параметр).
    entry_value: HashMap<usize, ValueId>,
    /// Блоки с одним входом, для которых поиск уже идёт, — и сколько параметров было
    /// создано, когда он начался. Повторный приход в такой блок — нормален, если с тех пор
    /// создан параметр (путь шёл по циклу через блок с несколькими входами: следующий
    /// круг остановится на нём). Без нового параметра — круг из блоков с одним входом
    /// (недостижимый код): переменной на нём нет.
    searching: HashMap<usize, usize>,
    created_parameters: usize,
}

impl<'a> Promotion<'a> {
    fn new(function: &'a mut Function, slot: ValueId, slot_type: IrType) -> Self {
        let predecessors = function.predecessors();
        let block_count = function.blocks.len();
        Promotion {
            function,
            slot,
            slot_type,
            predecessors,
            last_store: vec![None; block_count],
            entry_value: HashMap::new(),
            searching: HashMap::new(),
            created_parameters: 0,
        }
    }

    /// `true`, если переменная полностью переведена в значения.
    fn run(mut self) -> bool {
        // Чтения, значение которых известно внутри блока, и чтения, которым нужен вход.
        let mut replacements: HashMap<ValueId, ValueId> = HashMap::new();
        let mut loads_needing_entry: Vec<(usize, ValueId)> = Vec::new();
        for (index, block) in self.function.blocks.iter().enumerate() {
            let mut current: Option<ValueId> = None;
            for instruction in &block.instructions {
                match &instruction.operation {
                    Operation::Store { pointer, value } if *pointer == self.slot => {
                        current = Some(*value)
                    }
                    Operation::Load { pointer } if *pointer == self.slot => match current {
                        Some(value) => {
                            replacements.insert(instruction.result, value);
                        }
                        None => loads_needing_entry.push((index, instruction.result)),
                    },
                    _ => {}
                }
            }
            self.last_store[index] = current;
        }
        for (block, load) in loads_needing_entry {
            let Some(value) = self.value_at_entry(block) else {
                return false;
            };
            replacements.insert(load, value);
        }

        let slot = self.slot;
        for block in &mut self.function.blocks {
            block
                .instructions
                .retain(|instruction| match &instruction.operation {
                    Operation::StackSlot { .. } => instruction.result != slot,
                    Operation::Load { pointer } | Operation::Store { pointer, .. } => {
                        *pointer != slot
                    }
                    _ => true,
                });
        }
        self.function.replace_uses(&replacements);
        true
    }

    fn value_at_exit(&mut self, block: usize) -> Option<ValueId> {
        match self.last_store[block] {
            Some(value) => Some(value),
            None => self.value_at_entry(block),
        }
    }

    /// `None` — до этого места переменной ничего не записали (по какому-то пути).
    fn value_at_entry(&mut self, block: usize) -> Option<ValueId> {
        if let Some(value) = self.entry_value.get(&block) {
            return Some(*value);
        }
        if block == 0 {
            return None;
        }
        let predecessors = self.predecessors[block].clone();
        match predecessors.as_slice() {
            [] => None,
            [single] => {
                let is_revisit = match self.searching.get(&block) {
                    Some(created) if *created == self.created_parameters => return None,
                    Some(_) => true,
                    None => false,
                };
                if !is_revisit {
                    self.searching.insert(block, self.created_parameters);
                }
                let value = self.value_at_exit(single.0);
                if !is_revisit {
                    self.searching.remove(&block);
                }
                let value = value?;
                self.entry_value.insert(block, value);
                Some(value)
            }
            several => {
                // Параметр создаётся до поиска у входов: путь по циклу вернётся к нему же.
                let parameter = self.function.new_value(self.slot_type.clone());
                self.created_parameters += 1;
                self.function.blocks[block].parameters.push(parameter);
                self.entry_value.insert(block, parameter);
                for predecessor in several {
                    let value = self.value_at_exit(predecessor.0)?;
                    match &mut self.function.blocks[predecessor.0].terminator {
                        Terminator::Jump { target, arguments } if target.0 == block => {
                            arguments.push(value)
                        }
                        // После разделения веток сюда ведут только `jump`.
                        _ => return None,
                    }
                }
                Some(parameter)
            }
        }
    }
}
