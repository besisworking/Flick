//! Перевод `match`: проверка шаблонов по очереди, привязка переменных, сбор результата.

use intermediate_representation::{
    BlockId, Comparison, Constant, IntegerType, IrType, Operation, Terminator, ValueId,
};
use name_resolution::Resolution;
use source_files::Span;
use syntax_tree::{MatchArmBody, MatchExpression, Name, Pattern, PatternKind};
use type_checking::Type;

use crate::lowerer::{FunctionState, Local, Lowerer, LoweringResult, unsupported};

impl Lowerer<'_> {
    /// Ветки проверяются сверху вниз; первая подходящая выполняется. Компилятор уже
    /// проверил полноту, поэтому после последней ветки выполнение не продолжается.
    pub(crate) fn lower_match(
        &mut self,
        state: &mut FunctionState,
        match_expression: &MatchExpression,
        span: Span,
        as_statement: bool,
    ) -> LoweringResult<ValueId> {
        let scrutinee = self.lower_expression(state, &match_expression.scrutinee)?;
        let scrutinee_type = self.expression_type(state, &match_expression.scrutinee);

        let result_type = if as_statement {
            IrType::Unit
        } else {
            let location = name_resolution::Location {
                file: state.file,
                span,
            };
            let value_type = self
                .typed
                .expression_types
                .get(&location)
                .cloned()
                .unwrap_or(Type::Error);
            let value_type = crate::lowerer::substitute(&value_type, &state.substitution);
            self.lower_type(&value_type, span)?
        };
        let join = state.builder.create_block();
        let result = (result_type != IrType::Unit)
            .then(|| state.builder.add_block_parameter(join, result_type.clone()));

        let consuming = self.is_consuming_match(state, span);
        for arm in &match_expression.arms {
            let next_arm = state.builder.create_block();
            let outer_parts = state.wildcard_parts.replace(Vec::new());
            let tested =
                self.lower_pattern_test(state, &arm.pattern, scrutinee, &scrutinee_type, next_arm);
            let parts = std::mem::replace(&mut state.wildcard_parts, outer_parts);
            tested?;
            if consuming {
                // Забранное значение: части, которые шаблон не назвал, освобождаются сразу.
                for (part, part_type) in parts.unwrap_or_default() {
                    self.clean_value(state, part, &part_type, arm.span)?;
                }
            }
            match &arm.body {
                MatchArmBody::Expression(expression) => {
                    let value = self.lower_expression(state, expression)?;
                    self.clean_arm_end(state, expression.span)?;
                    let arguments = if result.is_some() {
                        vec![value]
                    } else {
                        Vec::new()
                    };
                    state.builder.jump(join, arguments);
                }
                MatchArmBody::Block(block) => {
                    self.lower_block(state, block)?;
                    self.clean_arm_end(state, block.span)?;
                    // В `match`-значении ветка-блок всегда уходит (`return`, `break`...).
                    if result.is_none() {
                        state.builder.jump(join, Vec::new());
                    } else {
                        state.builder.terminate(Terminator::Unreachable);
                    }
                }
            }
            state.builder.switch_to(next_arm);
        }
        state.builder.terminate(Terminator::Unreachable);
        state.builder.switch_to(join);
        Ok(match result {
            Some(result) => result,
            None => state
                .builder
                .append(Operation::Constant(Constant::Unit), IrType::Unit),
        })
    }

    /// Проверяет шаблон. Если не подходит — переход в `on_failure`; если подходит —
    /// выполнение продолжается в текущем блоке, переменные шаблона уже привязаны.
    fn lower_pattern_test(
        &mut self,
        state: &mut FunctionState,
        pattern: &Pattern,
        value: ValueId,
        value_type: &Type,
        on_failure: BlockId,
    ) -> LoweringResult<()> {
        match &pattern.kind {
            PatternKind::Wildcard => {
                if let Some(parts) = &mut state.wildcard_parts {
                    parts.push((value, value_type.clone()));
                }
                Ok(())
            }
            PatternKind::Literal(expression) => {
                let literal = self.lower_expression(state, expression)?;
                self.branch_on_equal(state, value, literal, on_failure);
                Ok(())
            }
            PatternKind::Name(path) => {
                let Some(last) = path.segments.last() else {
                    return Ok(());
                };
                match self.resolution(state.file, last.span) {
                    Some(Resolution::Declaration(binding)) => {
                        state.locals.insert(*binding, Local::Value(value));
                        Ok(())
                    }
                    Some(
                        Resolution::Reference(constant)
                        | Resolution::VariantOfMatchedValue {
                            constant: Some(constant),
                        },
                    ) if !self.is_enum(value_type) => {
                        // `MaximumSpeed => ...`: сравнение с константой.
                        let constant = self.lower_constant(state, *constant, last.span)?;
                        self.branch_on_equal(state, value, constant, on_failure);
                        Ok(())
                    }
                    _ => {
                        let variant = self.pattern_variant(state, last, value_type)?;
                        self.branch_on_tag(state, value, variant, on_failure);
                        Ok(())
                    }
                }
            }
            PatternKind::Constructor { path, arguments } => {
                let Some(last) = path.segments.last() else {
                    return Ok(());
                };
                let variant = self.pattern_variant(state, last, value_type)?;
                self.branch_on_tag(state, value, variant, on_failure);
                let Type::Named {
                    symbol: enumeration,
                    arguments: type_arguments,
                } = value_type
                else {
                    return unsupported(pattern.span, "a pattern on a value that is not an enum");
                };
                let payload_types: Vec<Type> = self
                    .typed
                    .enum_variants
                    .get(enumeration)
                    .and_then(|variants| variants.get(variant))
                    .map(|info| {
                        info.payload
                            .iter()
                            .map(|field| {
                                field
                                    .field_type
                                    .substitute_parameters(*enumeration, type_arguments)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                for (field, (argument, field_type)) in
                    arguments.iter().zip(&payload_types).enumerate()
                {
                    let ir_type = self.lower_type(field_type, argument.span)?;
                    let field_value = state.builder.append(
                        Operation::ExtractVariantField {
                            value,
                            variant,
                            field,
                        },
                        ir_type,
                    );
                    self.lower_pattern_test(state, argument, field_value, field_type, on_failure)?;
                }
                Ok(())
            }
        }
    }

    fn is_enum(&self, value_type: &Type) -> bool {
        matches!(value_type, Type::Named { symbol, .. } if self.typed.enum_variants.contains_key(symbol))
    }

    /// Номер варианта по имени в шаблоне (краткому `Jump` или полному `Key.Jump`).
    fn pattern_variant(
        &self,
        state: &FunctionState,
        name: &Name,
        value_type: &Type,
    ) -> LoweringResult<usize> {
        let Type::Named {
            symbol: enumeration,
            ..
        } = value_type
        else {
            return unsupported(
                name.span,
                "a variant pattern on a value that is not an enum",
            );
        };
        let Some(variants) = self.typed.enum_variants.get(enumeration) else {
            return unsupported(name.span, "a variant pattern on this type");
        };
        let found = match self.resolution(state.file, name.span) {
            Some(Resolution::Reference(symbol)) => variants
                .iter()
                .position(|variant| variant.symbol == *symbol),
            _ => variants
                .iter()
                .position(|variant| variant.name == name.text),
        };
        match found {
            Some(index) => Ok(index),
            None => unsupported(name.span, format!("the variant `{}`", name.text)),
        }
    }

    fn branch_on_tag(
        &mut self,
        state: &mut FunctionState,
        value: ValueId,
        variant: usize,
        on_failure: BlockId,
    ) {
        let tag_type = IrType::Integer(IntegerType::TAG);
        let tag = state
            .builder
            .append(Operation::VariantTag { value }, tag_type.clone());
        let expected = state.builder.append(
            Operation::Constant(Constant::Integer(variant as i128)),
            tag_type,
        );
        self.branch_on_equal(state, tag, expected, on_failure);
    }

    fn branch_on_equal(
        &mut self,
        state: &mut FunctionState,
        left: ValueId,
        right: ValueId,
        on_failure: BlockId,
    ) {
        let is_equal = state.builder.append(
            Operation::Compare {
                comparison: Comparison::Equal,
                left,
                right,
            },
            IrType::Boolean,
        );
        let matched = state.builder.create_block();
        state.builder.terminate(Terminator::Branch {
            condition: is_equal,
            if_true: matched,
            if_false: on_failure,
        });
        state.builder.switch_to(matched);
    }
}
