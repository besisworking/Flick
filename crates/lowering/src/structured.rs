//! Строительные блоки структурного кода: у каждой развилки своя точка слияния (так
//! требует SPIR-V для видеокарты, и так IR проще читать).

use intermediate_representation::{BlockId, Constant, IrType, ValueId};

use crate::lowerer::{FunctionState, Lowerer, LoweringResult};

/// Цепочка «если … иначе если … иначе»: каждое звено — развилка со своей точкой слияния,
/// внутренняя точка слияния переходит во внешнюю (и передаёт значение, если оно есть).
pub(crate) struct Chain {
    result_type: Option<IrType>,
    /// Звенья: точка слияния, её параметр (значение звена) и блок «иначе».
    links: Vec<(BlockId, Option<ValueId>, BlockId)>,
}

impl Lowerer<'_> {
    pub(crate) fn chain_start(&mut self, result_type: Option<IrType>) -> Chain {
        Chain {
            result_type,
            links: Vec::new(),
        }
    }

    /// Новое звено: если `condition` — текущим становится блок звена.
    pub(crate) fn chain_case(
        &mut self,
        state: &mut FunctionState,
        chain: &mut Chain,
        condition: ValueId,
    ) {
        let then_block = state.builder.create_block();
        let otherwise = state.builder.create_block();
        let merge = state.builder.create_block();
        let parameter = chain
            .result_type
            .clone()
            .map(|result_type| state.builder.add_block_parameter(merge, result_type));
        state
            .builder
            .branch(condition, then_block, otherwise, merge);
        chain.links.push((merge, parameter, otherwise));
        state.builder.switch_to(then_block);
    }

    /// Конец звена: его значение уходит в точку слияния, текущим становится «иначе».
    pub(crate) fn chain_case_end(
        &mut self,
        state: &mut FunctionState,
        chain: &Chain,
        value: Option<ValueId>,
    ) {
        let Some(&(merge, _, otherwise)) = chain.links.last() else {
            return;
        };
        state.builder.jump(merge, value.into_iter().collect());
        state.builder.switch_to(otherwise);
    }

    /// Последнее «иначе» даёт `default` (`None` у цепочки со значением — сюда не дойти);
    /// точки слияния собираются изнутри наружу. Итог — значение цепочки.
    pub(crate) fn chain_finish(
        &mut self,
        state: &mut FunctionState,
        chain: Chain,
        default: Option<ValueId>,
    ) -> Option<ValueId> {
        if chain.links.is_empty() {
            return default;
        }
        match (&chain.result_type, default) {
            (Some(_), None) => {
                state
                    .builder
                    .terminate(intermediate_representation::Terminator::Unreachable);
            }
            (_, default) => {
                let (merge, _, _) = chain.links[chain.links.len() - 1];
                state.builder.jump(merge, default.into_iter().collect());
            }
        }
        for index in (1..chain.links.len()).rev() {
            let (merge, parameter, _) = chain.links[index];
            let (outer, _, _) = chain.links[index - 1];
            state.builder.switch_to(merge);
            state.builder.jump(outer, parameter.into_iter().collect());
        }
        let (merge, parameter, _) = chain.links[0];
        state.builder.switch_to(merge);
        parameter
    }

    /// `first && second()`: `second` вычисляется, только если `first` — правда.
    /// `first || second`: `second` вычисляется, только если `first` ложно.
    pub(crate) fn or_else(
        &mut self,
        state: &mut FunctionState,
        first: ValueId,
        second: &mut dyn FnMut(&mut Self, &mut FunctionState) -> LoweringResult<ValueId>,
    ) -> LoweringResult<ValueId> {
        let skip = state.builder.create_block();
        let evaluate = state.builder.create_block();
        let merge = state.builder.create_block();
        let result = state.builder.add_block_parameter(merge, IrType::Boolean);
        state.builder.branch(first, skip, evaluate, merge);
        state.builder.switch_to(evaluate);
        let value = second(self, state)?;
        state.builder.jump(merge, vec![value]);
        state.builder.switch_to(skip);
        let true_value = self.constant(state, Constant::Boolean(true), IrType::Boolean);
        state.builder.jump(merge, vec![true_value]);
        state.builder.switch_to(merge);
        Ok(result)
    }

    pub(crate) fn and_then(
        &mut self,
        state: &mut FunctionState,
        first: ValueId,
        second: &mut dyn FnMut(&mut Self, &mut FunctionState) -> LoweringResult<ValueId>,
    ) -> LoweringResult<ValueId> {
        let evaluate = state.builder.create_block();
        let skip = state.builder.create_block();
        let merge = state.builder.create_block();
        let result = state.builder.add_block_parameter(merge, IrType::Boolean);
        state.builder.branch(first, evaluate, skip, merge);
        state.builder.switch_to(evaluate);
        let value = second(self, state)?;
        state.builder.jump(merge, vec![value]);
        state.builder.switch_to(skip);
        let false_value = self.constant(state, Constant::Boolean(false), IrType::Boolean);
        state.builder.jump(merge, vec![false_value]);
        state.builder.switch_to(merge);
        Ok(result)
    }
}
