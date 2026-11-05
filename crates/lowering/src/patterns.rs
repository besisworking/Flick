//! Перевод `match`: проверка шаблонов по очереди, привязка переменных, сбор результата.

use intermediate_representation::{
    Comparison, Constant, IntegerType, IrType, Operation, Terminator, ValueId,
};
use name_resolution::Resolution;
use source_files::Span;
use syntax_tree::{ExpressionKind, MatchArmBody, MatchExpression, Name, Pattern, PatternKind};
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
        // Значения вычисляются по порядку записи, один раз.
        let mut scrutinees = Vec::new();
        let mut scrutinee_types = Vec::new();
        for scrutinee in &match_expression.scrutinees {
            scrutinees.push(self.lower_expression(state, scrutinee)?);
            scrutinee_types.push(self.expression_type(state, scrutinee));
        }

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
        let result_ir = (result_type != IrType::Unit).then_some(result_type);
        let mut chain = self.chain_start(result_ir.clone());
        let consuming = self.is_consuming_match(state, span);
        for arm in &match_expression.arms {
            // Сначала только проверка (без привязок): подходит ли ветка. Затем — развилка,
            // и уже в ветке достаются данные и привязываются переменные.
            let matches = self.arm_condition(state, &arm.pattern, &scrutinees, &scrutinee_types)?;
            // `Some(speed) if speed > limit`: условие — после проверки шаблона, с уже
            // привязанными переменными (в ветке они привязываются заново).
            let matches = match &arm.guard {
                Some(guard) => self.and_then(state, matches, &mut |lowerer, state| {
                    let outer = state.wildcard_parts.take();
                    let bound =
                        lowerer.bind_arm(state, &arm.pattern, &scrutinees, &scrutinee_types);
                    state.wildcard_parts = outer;
                    bound?;
                    lowerer.lower_expression(state, guard)
                })?,
                None => matches,
            };
            self.chain_case(state, &mut chain, matches);
            let outer_parts = state.wildcard_parts.replace(Vec::new());
            let bound = self.bind_arm(state, &arm.pattern, &scrutinees, &scrutinee_types);
            let parts = std::mem::replace(&mut state.wildcard_parts, outer_parts);
            bound?;
            if consuming {
                // Забранное значение: части, которые шаблон не назвал, освобождаются сразу.
                for (part, part_type) in parts.unwrap_or_default() {
                    self.clean_value(state, part, &part_type, arm.span)?;
                }
            }
            match &arm.body {
                MatchArmBody::Expression(expression) => {
                    // `match` в ветке `match` без значения — тоже без значения (его ветки —
                    // вызовы `void`), как `match` отдельной строкой.
                    let value = match &expression.kind {
                        ExpressionKind::Match(inner) if result_ir.is_none() => {
                            self.lower_match(state, inner, expression.span, true)?
                        }
                        _ => self.lower_expression(state, expression)?,
                    };
                    self.clean_arm_end(state, expression.span)?;
                    let value = result_ir.is_some().then_some(value);
                    self.chain_case_end(state, &chain, value);
                }
                MatchArmBody::Block(block) => {
                    self.lower_block(state, block)?;
                    self.clean_arm_end(state, block.span)?;
                    // В `match`-значении ветка-блок всегда уходит (`return`, `break`...).
                    if result_ir.is_some() {
                        state.builder.terminate(Terminator::Unreachable);
                    }
                    self.chain_case_end(state, &chain, None);
                }
            }
        }
        // Полнота проверена: после последней ветки сюда не дойти.
        if result_ir.is_none() {
            state.builder.terminate(Terminator::Unreachable);
        }
        let result = self.chain_finish(state, chain, None);
        Ok(match result {
            Some(result) => result,
            None => state
                .builder
                .append(Operation::Constant(Constant::Unit), IrType::Unit),
        })
    }

    /// Подходит ли ветка: шаблон одного значения или набор шаблонов нескольких — все части
    /// по очереди (следующая проверяется, только если подошли предыдущие).
    fn arm_condition(
        &mut self,
        state: &mut FunctionState,
        pattern: &Pattern,
        values: &[ValueId],
        types: &[Type],
    ) -> LoweringResult<ValueId> {
        // `A | B`: подходит любой.
        if let PatternKind::Alternatives(choices) = &pattern.kind {
            let Some((first, rest)) = choices.split_first() else {
                return Ok(self.constant(state, Constant::Boolean(false), IrType::Boolean));
            };
            let mut result = self.arm_condition(state, first, values, types)?;
            for choice in rest {
                result = self.or_else(state, result, &mut |lowerer, state| {
                    lowerer.arm_condition(state, choice, values, types)
                })?;
            }
            return Ok(result);
        }
        if let ([value], [value_type]) = (values, types) {
            return self.pattern_condition(state, pattern, *value, value_type);
        }
        let PatternKind::Tuple(parts) = &pattern.kind else {
            // `_` — все значения сразу.
            return Ok(self.constant(state, Constant::Boolean(true), IrType::Boolean));
        };
        let mut result: Option<ValueId> = None;
        for ((part, value), value_type) in parts.iter().zip(values).zip(types) {
            if is_irrefutable(part) {
                continue;
            }
            result = Some(match result {
                None => self.pattern_condition(state, part, *value, value_type)?,
                Some(previous) => self.and_then(state, previous, &mut |lowerer, state| {
                    lowerer.pattern_condition(state, part, *value, value_type)
                })?,
            });
        }
        Ok(match result {
            Some(result) => result,
            None => self.constant(state, Constant::Boolean(true), IrType::Boolean),
        })
    }

    /// Привязывает переменные подошедшей ветки.
    fn bind_arm(
        &mut self,
        state: &mut FunctionState,
        pattern: &Pattern,
        values: &[ValueId],
        types: &[Type],
    ) -> LoweringResult<()> {
        // `A | B` переменных не вводит: забранное значение целиком — «без имени»
        // (освобождается по своему варианту).
        if matches!(pattern.kind, PatternKind::Alternatives(_)) {
            if let Some(parts) = &mut state.wildcard_parts {
                for (value, value_type) in values.iter().zip(types) {
                    parts.push((*value, value_type.clone()));
                }
            }
            return Ok(());
        }
        if let ([value], [value_type]) = (values, types) {
            return self.bind_pattern(state, pattern, *value, value_type);
        }
        if let PatternKind::Tuple(parts) = &pattern.kind {
            for ((part, value), value_type) in parts.iter().zip(values).zip(types) {
                self.bind_pattern(state, part, *value, value_type)?;
            }
        }
        Ok(())
    }

    /// Подходит ли значение к шаблону (`boolean`). Данные варианта достаются только
    /// после проверки его номера.
    fn pattern_condition(
        &mut self,
        state: &mut FunctionState,
        pattern: &Pattern,
        value: ValueId,
        value_type: &Type,
    ) -> LoweringResult<ValueId> {
        match &pattern.kind {
            PatternKind::Wildcard => {
                Ok(self.constant(state, Constant::Boolean(true), IrType::Boolean))
            }
            PatternKind::Alternatives(_) => {
                self.arm_condition(state, pattern, &[value], std::slice::from_ref(value_type))
            }
            PatternKind::Literal(expression) => {
                let literal = self.lower_expression(state, expression)?;
                Ok(self.compare_equal(state, value, literal))
            }
            PatternKind::Name(path) => {
                let Some(last) = path.segments.last() else {
                    return Ok(self.constant(state, Constant::Boolean(true), IrType::Boolean));
                };
                match self.resolution(state.file, last.span) {
                    Some(Resolution::Declaration(_)) => {
                        Ok(self.constant(state, Constant::Boolean(true), IrType::Boolean))
                    }
                    Some(
                        Resolution::Reference(constant)
                        | Resolution::VariantOfMatchedValue {
                            constant: Some(constant),
                        },
                    ) if !self.is_enum(value_type) => {
                        // `MaximumSpeed => ...`: сравнение с константой.
                        let constant = self.lower_constant(state, *constant, last.span)?;
                        Ok(self.compare_equal(state, value, constant))
                    }
                    _ => {
                        let variant = self.pattern_variant(state, last, value_type)?;
                        Ok(self.is_variant(state, value, variant))
                    }
                }
            }
            PatternKind::Constructor { path, arguments } => {
                let Some(last) = path.segments.last() else {
                    return Ok(self.constant(state, Constant::Boolean(true), IrType::Boolean));
                };
                let variant = self.pattern_variant(state, last, value_type)?;
                let is_variant = self.is_variant(state, value, variant);
                if arguments.iter().all(is_irrefutable) {
                    return Ok(is_variant);
                }
                let payload = self.payload_types(pattern, value_type, variant)?;
                self.and_then(state, is_variant, &mut |lowerer, state| {
                    let mut result: Option<ValueId> = None;
                    for (field, (argument, field_type)) in
                        arguments.iter().zip(&payload).enumerate()
                    {
                        if is_irrefutable(argument) {
                            continue;
                        }
                        let ir_type = lowerer.lower_type(field_type, argument.span)?;
                        let field_value = state.builder.append(
                            Operation::ExtractVariantField {
                                value,
                                variant,
                                field,
                            },
                            ir_type,
                        );
                        result = Some(match result {
                            None => lowerer.pattern_condition(
                                state,
                                argument,
                                field_value,
                                field_type,
                            )?,
                            Some(previous) => {
                                lowerer.and_then(state, previous, &mut |lowerer, state| {
                                    lowerer.pattern_condition(
                                        state,
                                        argument,
                                        field_value,
                                        field_type,
                                    )
                                })?
                            }
                        });
                    }
                    Ok(result.unwrap_or(is_variant))
                })
            }
            // Набор шаблонов бывает только целой веткой (проверено при проверке типов).
            PatternKind::Tuple(_) => {
                unsupported(pattern.span, "a set of patterns inside a pattern")
            }
        }
    }

    /// Привязывает переменные подошедшего шаблона (проверки уже позади). Части под `_`
    /// запоминаются в `wildcard_parts`, если их собирают.
    fn bind_pattern(
        &mut self,
        state: &mut FunctionState,
        pattern: &Pattern,
        value: ValueId,
        value_type: &Type,
    ) -> LoweringResult<()> {
        match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Alternatives(_) => {
                if let Some(parts) = &mut state.wildcard_parts {
                    parts.push((value, value_type.clone()));
                }
                Ok(())
            }
            PatternKind::Literal(_) => Ok(()),
            PatternKind::Name(path) => {
                if let Some(last) = path.segments.last()
                    && let Some(Resolution::Declaration(binding)) =
                        self.resolution(state.file, last.span)
                {
                    state.locals.insert(*binding, Local::Value(value));
                }
                Ok(())
            }
            PatternKind::Constructor { path, arguments } => {
                let Some(last) = path.segments.last() else {
                    return Ok(());
                };
                let variant = self.pattern_variant(state, last, value_type)?;
                let payload = self.payload_types(pattern, value_type, variant)?;
                for (field, (argument, field_type)) in arguments.iter().zip(&payload).enumerate() {
                    if matches!(argument.kind, PatternKind::Literal(_)) {
                        continue;
                    }
                    let ir_type = self.lower_type(field_type, argument.span)?;
                    // `Ok(_)` у `Result<void, E>`: у `void` нет значения в раскладке
                    // варианта — части соответствует пустое значение.
                    let field_value = if ir_type == IrType::Unit {
                        self.constant(state, Constant::Unit, IrType::Unit)
                    } else {
                        state.builder.append(
                            Operation::ExtractVariantField {
                                value,
                                variant,
                                field,
                            },
                            ir_type,
                        )
                    };
                    self.bind_pattern(state, argument, field_value, field_type)?;
                }
                Ok(())
            }
            PatternKind::Tuple(_) => {
                unsupported(pattern.span, "a set of patterns inside a pattern")
            }
        }
    }

    /// Типы данных варианта `variant` (с подставленными параметрами типа).
    fn payload_types(
        &self,
        pattern: &Pattern,
        value_type: &Type,
        variant: usize,
    ) -> LoweringResult<Vec<Type>> {
        let Type::Named {
            symbol: enumeration,
            arguments: type_arguments,
        } = value_type
        else {
            return unsupported(pattern.span, "a pattern on a value that is not an enum");
        };
        Ok(self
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
            .unwrap_or_default())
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

    fn is_variant(&mut self, state: &mut FunctionState, value: ValueId, variant: usize) -> ValueId {
        let tag_type = IrType::Integer(IntegerType::TAG);
        let tag = state
            .builder
            .append(Operation::VariantTag { value }, tag_type.clone());
        let expected = state.builder.append(
            Operation::Constant(Constant::Integer(variant as i128)),
            tag_type,
        );
        self.compare_equal(state, tag, expected)
    }

    fn compare_equal(
        &mut self,
        state: &mut FunctionState,
        left: ValueId,
        right: ValueId,
    ) -> ValueId {
        state.builder.append(
            Operation::Compare {
                comparison: Comparison::Equal,
                left,
                right,
            },
            IrType::Boolean,
        )
    }
}

/// Шаблон, который подходит всегда: `_` или новая переменная.
fn is_irrefutable(pattern: &Pattern) -> bool {
    match &pattern.kind {
        PatternKind::Wildcard => true,
        PatternKind::Name(path) => {
            path.segments.len() == 1
                && path.segments[0]
                    .text
                    .starts_with(|first: char| first.is_lowercase())
        }
        _ => false,
    }
}
