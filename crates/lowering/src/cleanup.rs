//! Освобождение ресурсов, которое добавляет компилятор (`TypedProgram::cleanups`).
//!
//! Владелец кончается — вызывается метод `cleanup` его типа (у `DmaRegion` — команда
//! `dma_release`). Ресурс без своего метода, который держит ресурсы, освобождается по
//! частям: поля по порядку, у перечисления — данные того варианта, что лежит в значении.

use intermediate_representation::{
    Comparison, Constant, IntegerType, IrType, Operation, Terminator, ValueId,
};
use name_resolution::{Location, SymbolId};
use source_files::Span;
use type_checking::Type;

use crate::lowerer::{FunctionState, Local, Lowerer, LoweringResult, Substitution, substitute};

impl Lowerer<'_> {
    fn location(&self, state: &FunctionState, span: Span) -> Location {
        Location {
            file: state.file,
            span,
        }
    }

    /// Освобождает владельцев, которых проверка ресурсов назначила этому месту.
    pub(crate) fn clean_owners_at(
        &mut self,
        state: &mut FunctionState,
        owners: Option<&Vec<SymbolId>>,
        span: Span,
    ) -> LoweringResult<()> {
        let Some(owners) = owners else {
            return Ok(());
        };
        if state.builder.is_current_terminated() {
            return Ok(());
        }
        for &owner in owners {
            let Some(local) = state.locals.get(&owner).copied() else {
                continue;
            };
            let Some(value_type) = self.typed.local_types.get(&owner) else {
                continue;
            };
            let value_type = substitute(value_type, &state.substitution);
            let value = match local {
                Local::Value(value) => value,
                Local::Pointer(pointer) => {
                    let ir_type = self.lower_type(&value_type, span)?;
                    state.builder.append(Operation::Load { pointer }, ir_type)
                }
            };
            if state.cleanup_this == Some(owner) {
                // `this` самого метода `cleanup`: остались только его части.
                self.clean_parts(state, value, &value_type, span)?;
            } else {
                self.clean_value(state, value, &value_type, span)?;
            }
        }
        Ok(())
    }

    pub(crate) fn clean_block_end(
        &mut self,
        state: &mut FunctionState,
        span: Span,
    ) -> LoweringResult<()> {
        let location = self.location(state, span);
        let typed = self.typed;
        self.clean_owners_at(state, typed.cleanups.at_block_end.get(&location), span)
    }

    pub(crate) fn clean_on_exit(
        &mut self,
        state: &mut FunctionState,
        span: Span,
    ) -> LoweringResult<()> {
        let location = self.location(state, span);
        let typed = self.typed;
        self.clean_owners_at(state, typed.cleanups.at_exit.get(&location), span)
    }

    pub(crate) fn clean_arm_end(
        &mut self,
        state: &mut FunctionState,
        span: Span,
    ) -> LoweringResult<()> {
        let location = self.location(state, span);
        let typed = self.typed;
        self.clean_owners_at(state, typed.cleanups.at_arm_end.get(&location), span)
    }

    /// Значение выражения выброшено (`Load()` строкой, `let _ = ...`): освобождается сразу.
    pub(crate) fn clean_if_discarded(
        &mut self,
        state: &mut FunctionState,
        span: Span,
        value: ValueId,
        value_type: &Type,
    ) -> LoweringResult<()> {
        let location = self.location(state, span);
        if self.typed.cleanups.discarded.contains(&location) {
            self.clean_value(state, value, value_type, span)?;
        }
        Ok(())
    }

    pub(crate) fn is_overwrite_cleaned(&self, state: &FunctionState, span: Span) -> bool {
        self.typed
            .cleanups
            .overwritten
            .contains(&self.location(state, span))
    }

    pub(crate) fn is_consuming_match(&self, state: &FunctionState, span: Span) -> bool {
        self.typed
            .cleanups
            .consuming_matches
            .contains(&self.location(state, span))
    }

    /// Освобождает значение: метод `cleanup` его типа или, если метода нет, его части.
    pub(crate) fn clean_value(
        &mut self,
        state: &mut FunctionState,
        value: ValueId,
        value_type: &Type,
        span: Span,
    ) -> LoweringResult<()> {
        if !self.typed.needs_cleanup(value_type) {
            return Ok(());
        }
        let value_type = self.without_distinct(value_type);
        if let Type::Named { symbol, arguments } = &value_type
            && let Some(&method) = self.typed.cleanups.methods.get(symbol)
        {
            if Some(*symbol) == self.gpu_array_symbol {
                self.release_gpu_array(state, value);
                return Ok(());
            }
            if self.program.symbol(*symbol).location.is_none() {
                // Встроенный `DmaRegion`: значение — `{адрес, число байтов}`.
                let address = state.builder.append(
                    Operation::ExtractField { value, field: 0 },
                    IrType::Integer(IntegerType::INDEX),
                );
                state
                    .builder
                    .append(Operation::DmaRelease { address }, IrType::Unit);
                return Ok(());
            }
            let mut substitution = Substitution::new();
            for (index, argument) in arguments.iter().enumerate() {
                substitution.insert(
                    type_checking::TypeParameter {
                        owner: *symbol,
                        index,
                    },
                    argument.clone(),
                );
            }
            let function = self.request_function(method, &substitution);
            state.builder.append(
                Operation::Call {
                    function,
                    arguments: vec![value],
                },
                IrType::Unit,
            );
            return Ok(());
        }
        self.clean_parts(state, value, &value_type, span)
    }

    /// Освобождает части значения: поля структуры или данные варианта перечисления.
    pub(crate) fn clean_parts(
        &mut self,
        state: &mut FunctionState,
        value: ValueId,
        value_type: &Type,
        span: Span,
    ) -> LoweringResult<()> {
        let Type::Named { symbol, arguments } = self.without_distinct(value_type) else {
            return Ok(());
        };
        let typed = self.typed;
        if let Some(fields) = typed.struct_fields.get(&symbol) {
            for (field, info) in fields.iter().enumerate() {
                let field_type = info.field_type.substitute_parameters(symbol, &arguments);
                if !typed.needs_cleanup(&field_type) {
                    continue;
                }
                let ir_type = self.lower_type(&field_type, span)?;
                let part = state
                    .builder
                    .append(Operation::ExtractField { value, field }, ir_type);
                self.clean_value(state, part, &field_type, span)?;
            }
            return Ok(());
        }
        let Some(variants) = typed.enum_variants.get(&symbol) else {
            return Ok(());
        };
        let tag_type = IrType::Integer(IntegerType::TAG);
        let join = state.builder.create_block();
        for (variant, info) in variants.iter().enumerate() {
            let payload: Vec<Type> = info
                .payload
                .iter()
                .map(|field| field.field_type.substitute_parameters(symbol, &arguments))
                .collect();
            if !payload.iter().any(|part| typed.needs_cleanup(part)) {
                continue;
            }
            let tag = state
                .builder
                .append(Operation::VariantTag { value }, tag_type.clone());
            let expected = state.builder.append(
                Operation::Constant(Constant::Integer(variant as i128)),
                tag_type.clone(),
            );
            let is_this_variant = state.builder.append(
                Operation::Compare {
                    comparison: Comparison::Equal,
                    left: tag,
                    right: expected,
                },
                IrType::Boolean,
            );
            let clean = state.builder.create_block();
            let next = state.builder.create_block();
            state.builder.terminate(Terminator::Branch {
                condition: is_this_variant,
                if_true: clean,
                if_false: next,
            });
            state.builder.switch_to(clean);
            for (field, part_type) in payload.iter().enumerate() {
                if !typed.needs_cleanup(part_type) {
                    continue;
                }
                let ir_type = self.lower_type(part_type, span)?;
                let part = state.builder.append(
                    Operation::ExtractVariantField {
                        value,
                        variant,
                        field,
                    },
                    ir_type,
                );
                self.clean_value(state, part, part_type, span)?;
            }
            state.builder.jump(join, Vec::new());
            state.builder.switch_to(next);
        }
        state.builder.jump(join, Vec::new());
        state.builder.switch_to(join);
        Ok(())
    }

    /// `distinct`-тип устроен как его основа.
    fn without_distinct(&self, value_type: &Type) -> Type {
        let mut current = value_type.clone();
        for _ in 0..64 {
            let Type::Named { symbol, .. } = &current else {
                break;
            };
            let Some(base) = self.typed.distinct_bases.get(symbol) else {
                break;
            };
            current = base.clone();
        }
        current
    }
}
