//! Освобождение ресурсов, которое добавляет компилятор (`TypedProgram::cleanups`).
//!
//! Владелец кончается — вызывается метод `cleanup` его типа (у `RegionDma` — команда
//! `dma_release`). Ресурс без своего метода, который держит ресурсы, освобождается по
//! частям: поля по порядку, у перечисления — данные того варианта, что лежит в значении.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, IntegerType, IrType, Operation, ValueId,
};
use name_resolution::{Location, SymbolId};
use source_files::Span;
use syntax_tree::{Argument, Expression, ExpressionKind};
use type_checking::Type;

use crate::lowerer::{
    FunctionState, Local, Lowerer, LoweringResult, Substitution, substitute, unsupported,
};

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
        if let Type::Dynamic(contract) = &value_type {
            return self.clean_dynamic(state, value, *contract, span);
        }
        // Массив ресурсов: каждый элемент по порядку.
        if let Type::Named { symbol, arguments } = &value_type
            && Some(*symbol) == self.typed.array_symbol
            && let Some(element_type) = arguments.first()
        {
            return self.clean_array_elements(state, value, element_type, span);
        }
        if let Type::Named { symbol, arguments } = &value_type
            && let Some(&method) = self.typed.cleanups.methods.get(symbol)
        {
            if Some(*symbol) == self.gpu_array_symbol
                || Some(*symbol) == self.gpu_atomic_array_symbol
                || Some(*symbol) == self.gpu_texture_symbol
                || Some(*symbol) == self.gpu_float_texture_symbol
                || Some(*symbol) == self.gpu_depth_symbol
            {
                self.release_gpu_array(state, value);
                return Ok(());
            }
            if self.program.symbol(*symbol).location.is_none() {
                // Встроенный `RegionDma`: значение — `{адрес, число байтов}`.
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

    /// Освобождает элементы массива ресурсов, от первого к последнему.
    fn clean_array_elements(
        &mut self,
        state: &mut FunctionState,
        array: ValueId,
        element_type: &Type,
        span: Span,
    ) -> LoweringResult<()> {
        let element_ir = self.lower_type(element_type, span)?;
        let count = state.builder.append(
            Operation::ArrayCount { array },
            IrType::Integer(IntegerType::INDEX),
        );
        let element_type = element_type.clone();
        self.index_loop_over(state, count, &mut |lowerer, state, index| {
            let pointer = state.builder.append(
                Operation::ArrayElementAddressInside { array, index },
                IrType::pointer_to(element_ir.clone()),
            );
            let element = state
                .builder
                .append(Operation::Load { pointer }, element_ir.clone());
            lowerer.clean_value(state, element, &element_type, span)
        })
    }

    /// `slots.Take(i)`: элемент (номер проверяется), на его месте — `Option.None`.
    pub(crate) fn lower_array_take(
        &mut self,
        state: &mut FunctionState,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let (ExpressionKind::Member { object, .. }, [index]) = (&callee.kind, arguments) else {
            return unsupported(expression.span, "`Take` without an array and a number");
        };
        let IrType::Enum(layout) = result_type.clone() else {
            return unsupported(
                expression.span,
                "`Take` of an array that is not of `Option`",
            );
        };
        let Some(none) = self.module.enums[layout.0]
            .variants
            .iter()
            .position(|variant| variant.name == "None")
        else {
            return unsupported(
                expression.span,
                "`Take` of an array that is not of `Option`",
            );
        };
        let array = self.lower_expression(state, object)?;
        let index = self.lower_expression(state, &index.value)?;
        let pointer = state.builder.append(
            Operation::ArrayElementAddress { array, index },
            IrType::pointer_to(result_type.clone()),
        );
        let taken = state
            .builder
            .append(Operation::Load { pointer }, result_type.clone());
        let empty = state.builder.append(
            Operation::MakeVariant {
                layout,
                variant: none,
                payload: Vec::new(),
            },
            result_type,
        );
        state.builder.append(
            Operation::Store {
                pointer,
                value: empty,
            },
            IrType::Unit,
        );
        Ok(taken)
    }

    /// Цикл `for (index in 0..count)` по `index`; тело строит `body`.
    fn index_loop_over(
        &mut self,
        state: &mut FunctionState,
        count: ValueId,
        body: &mut dyn FnMut(&mut Self, &mut FunctionState, ValueId) -> LoweringResult<()>,
    ) -> LoweringResult<()> {
        let index_type = IrType::Integer(IntegerType::INDEX);
        let header = state.builder.create_block();
        let counter = state
            .builder
            .add_block_parameter(header, index_type.clone());
        let check = state.builder.create_block();
        let inside = state.builder.create_block();
        let step = state.builder.create_block();
        let next = state.builder.add_block_parameter(step, index_type.clone());
        let exit = state.builder.create_block();
        let zero = state.builder.append(
            Operation::Constant(Constant::Integer(0)),
            index_type.clone(),
        );
        state.builder.jump(header, vec![zero]);
        state.builder.switch_to(header);
        state.builder.enter_loop(check, exit, step);
        state.builder.switch_to(check);
        let more = state.builder.append(
            Operation::Compare {
                comparison: Comparison::Less,
                left: counter,
                right: count,
            },
            IrType::Boolean,
        );
        state.builder.branch(more, inside, exit, inside);
        state.builder.switch_to(inside);
        body(self, state, counter)?;
        let one = state.builder.append(
            Operation::Constant(Constant::Integer(1)),
            index_type.clone(),
        );
        let following = state.builder.append(
            Operation::Binary {
                operator: BinaryOperator::Add,
                left: counter,
                right: one,
                mode: ArithmeticMode::Wrapping,
            },
            index_type,
        );
        state.builder.jump(step, vec![following]);
        state.builder.switch_to(step);
        state.builder.jump(header, vec![next]);
        state.builder.switch_to(exit);
        Ok(())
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
        let mut chain = self.chain_start(None);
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
            self.chain_case(state, &mut chain, is_this_variant);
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
            self.chain_case_end(state, &chain, None);
        }
        self.chain_finish(state, chain, None);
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
