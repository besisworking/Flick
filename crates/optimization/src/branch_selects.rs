//! Ветвление, которое только выбирает значение, — в выбор без перехода (`select`).
//!
//! ```text
//! block3:  branch v20, block5, block6        block3:  v40 = select v20, v15, v10
//! block5:  jump block7(v15)            →              jump block7(v40)
//! block6:  jump block7(v10)
//! ```
//!
//! Так выглядит `if (a < b) { x = c }`, `Maximum`, выбор потомка в пирамиде. Если условие
//! непредсказуемо (сравнение случайных данных), процессор ошибается в половине случаев и
//! теряет ~15 тактов на каждой ошибке; `select` (`cmov`) стоит такт и не ошибается.
//! Переводится только «ромб» из пустых ветвей, передающих числа: вычислять обе ветви
//! заранее нельзя (чтение массива в ветви могло бы остановить программу), а здесь
//! вычислять нечего.

use intermediate_representation::{Function, Instruction, IrType, Operation, Terminator, ValueId};

/// Возвращает, изменилось ли что-нибудь.
pub fn convert_branches_to_selects(function: &mut Function) -> bool {
    let mut is_changed = false;
    for block_index in 0..function.blocks.len() {
        let Terminator::Branch {
            condition,
            if_true,
            if_false,
        } = function.blocks[block_index].terminator
        else {
            continue;
        };
        if if_true == if_false {
            continue;
        }
        let passes = |target: usize| {
            let block = &function.blocks[target];
            match &block.terminator {
                Terminator::Jump { target, arguments }
                    if block.instructions.is_empty() && block.parameters.is_empty() =>
                {
                    Some((*target, arguments.clone()))
                }
                _ => None,
            }
        };
        let (Some((merge_true, true_arguments)), Some((merge_false, false_arguments))) =
            (passes(if_true.0), passes(if_false.0))
        else {
            continue;
        };
        if merge_true != merge_false
            || true_arguments.len() != false_arguments.len()
            || merge_true.0 == block_index
        {
            continue;
        }
        let is_number = |value: &ValueId| {
            matches!(
                function.value_types[value.0],
                IrType::Integer(_) | IrType::Boolean | IrType::Float32 | IrType::Float64
            )
        };
        if true_arguments
            .iter()
            .zip(&false_arguments)
            .any(|(first, second)| first != second && !is_number(first))
        {
            continue;
        }
        let mut arguments = Vec::new();
        for (first, second) in true_arguments.iter().zip(&false_arguments) {
            if first == second {
                arguments.push(*first);
                continue;
            }
            function
                .value_types
                .push(function.value_types[first.0].clone());
            let chosen = ValueId(function.value_types.len() - 1);
            function.blocks[block_index].instructions.push(Instruction {
                result: chosen,
                operation: Operation::Select {
                    condition,
                    if_true: *first,
                    if_false: *second,
                },
                position: None,
            });
            arguments.push(chosen);
        }
        function.blocks[block_index].terminator = Terminator::Jump {
            target: merge_true,
            arguments,
        };
        is_changed = true;
    }
    is_changed
}
