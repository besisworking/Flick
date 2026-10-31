//! Упрощение графа блоков после перевода.
//!
//! Перевод создаёт много лишних блоков: пустые «перекладные» (`block2(): jump block3()`),
//! блоки после `return`, до которых нельзя дойти, и цепочки блоков, соединённых одним
//! переходом. Здесь они убираются. Смысл программы не меняется.

use std::collections::{HashMap, HashSet};

use crate::{Block, BlockId, Construct, Function, Module, Terminator, ValueId};

/// Блоки, на которых держится структура (`Function::constructs`): заголовки, точки
/// слияния, блоки `continue`. Упрощение их не убирает и не склеивает.
fn structural_blocks(function: &Function) -> HashSet<usize> {
    let mut blocks = HashSet::new();
    for (header, construct) in &function.constructs {
        blocks.insert(header.0);
        match construct {
            Construct::Selection { merge } => {
                blocks.insert(merge.0);
            }
            Construct::Loop {
                merge,
                continue_target,
            } => {
                blocks.insert(merge.0);
                blocks.insert(continue_target.0);
            }
        }
    }
    blocks
}

/// Упрощает все функции модуля.
pub fn simplify_module(module: &mut Module) {
    for function in &mut module.functions {
        simplify_control_flow(function);
    }
}

/// Убирает пустые перекладные блоки, недостижимые блоки и склеивает блок с единственным
/// продолжением, если у продолжения нет других входов.
pub fn simplify_control_flow(function: &mut Function) {
    if function.blocks.is_empty() {
        return;
    }
    skip_forwarding_blocks(function);
    merge_straight_chains(function);
    remove_unreachable_blocks(function);
}

/// Блок без команд и параметров, который только переходит дальше без значений, заменяется
/// своей целью во всех переходах.
fn skip_forwarding_blocks(function: &mut Function) {
    let structural = structural_blocks(function);
    let forwarding: HashMap<usize, usize> = function
        .blocks
        .iter()
        .enumerate()
        .skip(1)
        .filter_map(|(index, block)| match &block.terminator {
            Terminator::Jump { target, arguments }
                if block.instructions.is_empty()
                    && block.parameters.is_empty()
                    && arguments.is_empty()
                    && target.0 != index
                    && !structural.contains(&index) =>
            {
                Some((index, target.0))
            }
            _ => None,
        })
        .collect();
    let final_target = |start: usize| {
        let mut current = start;
        // Число шагов ограничено: цепочка пустых блоков может замкнуться в бесконечный цикл.
        for _ in 0..forwarding.len() {
            match forwarding.get(&current) {
                Some(&next) => current = next,
                None => break,
            }
        }
        current
    };
    for block in &mut function.blocks {
        for target in block.terminator.targets_mut() {
            target.0 = final_target(target.0);
        }
    }
}

/// `A: ... jump B(x)`, и в `B` больше никто не входит → команды `B` дописываются в `A`,
/// параметр `B` заменяется на `x`.
///
/// Один проход: число входов считается один раз (склейка переносит выходы `B` в `A`, и
/// числа входов остальных блоков не меняются), цепочка `A → B → C …` склеивается целиком,
/// а замены параметров копятся и применяются ко всей функции один раз — иначе каждая склейка
/// обходила бы всю функцию, и время росло бы как квадрат её размера.
fn merge_straight_chains(function: &mut Function) {
    let structural = structural_blocks(function);
    let mut predecessor_count = vec![0usize; function.blocks.len()];
    for block in &function.blocks {
        for target in block.terminator.targets() {
            predecessor_count[target.0] += 1;
        }
    }
    let mut replacements: HashMap<ValueId, ValueId> = HashMap::new();
    for first in 0..function.blocks.len() {
        if structural.contains(&first) {
            continue;
        }
        loop {
            let second = match &function.blocks[first].terminator {
                Terminator::Jump { target, .. }
                    if target.0 != first
                        && target.0 != 0
                        && predecessor_count[target.0] == 1
                        && !structural.contains(&target.0) =>
                {
                    target.0
                }
                _ => break,
            };
            let Terminator::Jump { arguments, .. } = std::mem::replace(
                &mut function.blocks[first].terminator,
                Terminator::Unreachable,
            ) else {
                unreachable!("кандидат найден по переходу `jump`");
            };
            let absorbed = std::mem::replace(
                &mut function.blocks[second],
                Block {
                    parameters: Vec::new(),
                    instructions: Vec::new(),
                    terminator: Terminator::Unreachable,
                    position: None,
                },
            );
            replacements.extend(absorbed.parameters.iter().copied().zip(arguments));
            // Склеенный блок больше не вход ни для кого.
            predecessor_count[second] = 0;
            let target = &mut function.blocks[first];
            target.instructions.extend(absorbed.instructions);
            target.terminator = absorbed.terminator;
            target.position = absorbed.position;
        }
    }
    if replacements.is_empty() {
        return;
    }
    // Аргумент сам может быть параметром склеенного блока: `replace_uses` идёт по
    // заменам до конца цепочки.
    function.replace_uses(&replacements);
}

/// Убирает блоки, до которых нельзя дойти от входа, и расставляет оставшиеся в обратном
/// порядке обхода в глубину (reverse postorder): блок стоит раньше всех, в которые из него
/// входят (кроме обратных переходов циклов). Так IR читается сверху вниз, а определения
/// значений стоят раньше их использований — это удобно и для генератора кода.
fn remove_unreachable_blocks(function: &mut Function) {
    let block_count = function.blocks.len();
    let mut is_visited = vec![false; block_count];
    let mut postorder = Vec::with_capacity(block_count);
    // Обход без рекурсии: (блок, обработаны ли его продолжения).
    let mut stack = vec![(0usize, false)];
    while let Some((block, is_expanded)) = stack.pop() {
        if is_expanded {
            postorder.push(block);
            continue;
        }
        if is_visited[block] {
            continue;
        }
        is_visited[block] = true;
        stack.push((block, true));
        // В обратном порядке обхода раньше окажется блок, обойдённый последним, поэтому
        // ветку `true` кладём в стек первой: её обойдут позже, и она встанет выше `false`.
        for target in function.blocks[block].terminator.targets() {
            if !is_visited[target.0] {
                stack.push((target.0, false));
            }
        }
    }
    let mut order: Vec<usize> = postorder.into_iter().rev().collect();
    // Недостижимая точка слияния остаётся (её требует структура), в конце списка.
    let mut structural: Vec<usize> = structural_blocks(function).into_iter().collect();
    structural.sort_unstable();
    for block in structural {
        if !is_visited[block] {
            // Её содержимое никогда не выполнится: только «сюда не дойти».
            function.blocks[block].instructions.clear();
            function.blocks[block].parameters.clear();
            function.blocks[block].terminator = Terminator::Unreachable;
            order.push(block);
            is_visited[block] = true;
        }
    }
    let mut new_numbers = vec![usize::MAX; block_count];
    for (new_number, old_number) in order.iter().enumerate() {
        new_numbers[*old_number] = new_number;
    }
    let mut old_blocks: Vec<Option<Block>> = std::mem::take(&mut function.blocks)
        .into_iter()
        .map(Some)
        .collect();
    function.blocks = order
        .iter()
        .map(|old_number| {
            old_blocks[*old_number]
                .take()
                .expect("каждый блок берётся один раз")
        })
        .collect();
    for block in &mut function.blocks {
        for target in block.terminator.targets_mut() {
            target.0 = new_numbers[target.0];
        }
    }
    let renumber = |block: BlockId| BlockId(new_numbers[block.0]);
    function.constructs = std::mem::take(&mut function.constructs)
        .into_iter()
        .filter(|(header, _)| new_numbers[header.0] != usize::MAX)
        .map(|(header, construct)| {
            let construct = match construct {
                Construct::Selection { merge } => Construct::Selection {
                    merge: renumber(merge),
                },
                Construct::Loop {
                    merge,
                    continue_target,
                } => Construct::Loop {
                    merge: renumber(merge),
                    continue_target: renumber(continue_target),
                },
            };
            (renumber(header), construct)
        })
        .collect();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Constant, FunctionBuilder, IrType, Operation, render_module, verify_module};

    #[test]
    fn empty_and_unreachable_blocks_disappear() {
        let int32 = IrType::integer(32, true);
        let mut builder =
            FunctionBuilder::new("Pick".to_string(), vec![IrType::Boolean], int32.clone());
        let condition = builder.parameters()[0];
        let then_block = builder.create_block();
        let else_block = builder.create_block();
        let join = builder.create_block();
        let result = builder.add_block_parameter(join, int32.clone());
        builder.terminate(Terminator::Branch {
            condition,
            if_true: then_block,
            if_false: else_block,
        });
        builder.switch_to(then_block);
        let one = builder.append(Operation::Constant(Constant::Integer(1)), int32.clone());
        builder.jump(join, vec![one]);
        builder.switch_to(else_block);
        let empty = builder.create_block();
        builder.jump(empty, Vec::new());
        builder.switch_to(empty);
        let two = builder.append(Operation::Constant(Constant::Integer(2)), int32);
        builder.jump(join, vec![two]);
        builder.switch_to(join);
        builder.terminate(Terminator::Return(Some(result)));
        // Блок после `return`: до него не дойти.
        let dead = builder.create_block();
        builder.switch_to(dead);
        builder.terminate(Terminator::Unreachable);

        let mut module = Module {
            functions: vec![builder.finish()],
            structs: Vec::new(),
            enums: Vec::new(),
            source_files: Vec::new(),
        };
        simplify_module(&mut module);
        assert!(verify_module(&module).is_empty());
        assert_eq!(
            render_module(&module),
            "\
function Pick(v0: bool) -> i32
  block0(v0: bool):
    branch v0, block1, block2
  block1():
    v2 = constant 1 : i32
    jump block3(v2)
  block2():
    v3 = constant 2 : i32
    jump block3(v3)
  block3(v1: i32):
    return v1
"
        );
    }
}
