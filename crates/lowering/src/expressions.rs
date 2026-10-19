//! Перевод выражений, мест в памяти и вызовов.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, ConversionMode, IntegerType, IrType,
    Operation, Terminator, UnaryOperator, ValueId,
};
use name_resolution::{Location, Resolution, SymbolId, SymbolKind};
use source_files::Span;
use syntax_tree::{
    Argument, BinaryOperator as SourceBinaryOperator, Expression, ExpressionKind, Name,
    PassingMode, UnaryOperator as SourceUnaryOperator,
};
use type_checking::Type;

use crate::lowerer::{
    FunctionState, Local, Lowerer, LoweringResult, Substitution, substitute, unsupported,
};

impl Lowerer<'_> {
    fn append(
        &mut self,
        state: &mut FunctionState,
        operation: Operation,
        result_type: IrType,
    ) -> ValueId {
        state.builder.append(operation, result_type)
    }

    fn constant(
        &mut self,
        state: &mut FunctionState,
        constant: Constant,
        value_type: IrType,
    ) -> ValueId {
        self.append(state, Operation::Constant(constant), value_type)
    }

    /// IR-тип выражения.
    fn expression_ir_type(
        &mut self,
        state: &FunctionState,
        expression: &Expression,
    ) -> LoweringResult<IrType> {
        let value_type = self.expression_type(state, expression);
        self.lower_type(&value_type, expression.span)
    }

    pub(crate) fn lower_expression(
        &mut self,
        state: &mut FunctionState,
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        let span = expression.span;
        match &expression.kind {
            ExpressionKind::IntegerLiteral(text) => {
                let value_type = self.expression_ir_type(state, expression)?;
                self.integer_constant(state, text, false, value_type, span)
            }
            ExpressionKind::FloatLiteral(text) => {
                let value_type = self.expression_ir_type(state, expression)?;
                self.float_constant(state, text, false, value_type, span)
            }
            ExpressionKind::StringLiteral(text) => {
                Ok(self.constant(state, Constant::Text(unescape(text)), IrType::Text))
            }
            ExpressionKind::BooleanLiteral(value) => {
                Ok(self.constant(state, Constant::Boolean(*value), IrType::Boolean))
            }
            ExpressionKind::Name(name) => self.lower_named(state, name, expression),
            ExpressionKind::This => self.read_local_at(state, span),
            ExpressionKind::Member { object, member } => {
                if let Some(Resolution::Reference(_)) = self.resolution(state.file, member.span) {
                    return self.lower_named(state, member, expression);
                }
                self.lower_field_read(state, object, member, expression)
            }
            ExpressionKind::Call {
                callee, arguments, ..
            } => self.lower_call(state, callee, arguments, expression),
            ExpressionKind::Index { .. } => {
                let pointer = self.lower_place(state, expression)?;
                let value_type = self.expression_ir_type(state, expression)?;
                Ok(self.append(state, Operation::Load { pointer }, value_type))
            }
            ExpressionKind::Unary { operator, operand } => {
                let value_type = self.expression_ir_type(state, expression)?;
                match (operator, &operand.kind) {
                    (SourceUnaryOperator::Negate, ExpressionKind::IntegerLiteral(text)) => {
                        return self.integer_constant(state, text, true, value_type, span);
                    }
                    (SourceUnaryOperator::Negate, ExpressionKind::FloatLiteral(text)) => {
                        return self.float_constant(state, text, true, value_type, span);
                    }
                    _ => {}
                }
                let operand = self.lower_expression(state, operand)?;
                let operator = match operator {
                    SourceUnaryOperator::Negate => UnaryOperator::Negate,
                    SourceUnaryOperator::LogicalNot => UnaryOperator::LogicalNot,
                    SourceUnaryOperator::BitwiseNot => UnaryOperator::BitwiseNot,
                };
                Ok(self.append(state, Operation::Unary { operator, operand }, value_type))
            }
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => self.lower_binary(state, *operator, left, right, expression),
            ExpressionKind::Try(inner) => self.lower_try(state, inner, expression),
            ExpressionKind::Parenthesized(inner) => self.lower_expression(state, inner),
            ExpressionKind::ValueLiteral { fields, .. } => {
                self.lower_value_literal(state, fields, expression)
            }
            ExpressionKind::Success(value) => {
                self.lower_result_constructor(state, value.as_deref(), "Ok", expression)
            }
            ExpressionKind::Failure(value) => {
                self.lower_result_constructor(state, Some(value), "Error", expression)
            }
            ExpressionKind::Match(match_expression) => {
                self.lower_match(state, match_expression, expression.span, false)
            }
        }
    }

    fn integer_constant(
        &mut self,
        state: &mut FunctionState,
        text: &str,
        is_negative: bool,
        value_type: IrType,
        span: Span,
    ) -> LoweringResult<ValueId> {
        let digits: String = text.chars().filter(|character| *character != '_').collect();
        let magnitude = if let Some(hexadecimal) = digits.strip_prefix("0x") {
            i128::from_str_radix(hexadecimal, 16)
        } else if let Some(binary) = digits.strip_prefix("0b") {
            i128::from_str_radix(binary, 2)
        } else {
            digits.parse()
        };
        let Ok(magnitude) = magnitude else {
            return unsupported(span, format!("the number `{text}`"));
        };
        let value = if is_negative { -magnitude } else { magnitude };
        // Целый литерал там, где ждут дробное число (`float32 x = 5`).
        if matches!(value_type, IrType::Float32 | IrType::Float64) {
            return Ok(self.constant(state, Constant::Float(value as f64), value_type));
        }
        Ok(self.constant(state, Constant::Integer(value), value_type))
    }

    fn float_constant(
        &mut self,
        state: &mut FunctionState,
        text: &str,
        is_negative: bool,
        value_type: IrType,
        span: Span,
    ) -> LoweringResult<ValueId> {
        let digits: String = text.chars().filter(|character| *character != '_').collect();
        let Ok(value) = digits.parse::<f64>() else {
            return unsupported(span, format!("the number `{text}`"));
        };
        let value = if is_negative { -value } else { value };
        Ok(self.constant(state, Constant::Float(value), value_type))
    }

    // ----- Имена -----

    fn read_local_at(&mut self, state: &mut FunctionState, span: Span) -> LoweringResult<ValueId> {
        let Some(symbol) = self.symbol_at(state.file, span) else {
            return unsupported(span, "an unresolved name");
        };
        self.read_local(state, symbol, span)
    }

    fn read_local(
        &mut self,
        state: &mut FunctionState,
        symbol: SymbolId,
        span: Span,
    ) -> LoweringResult<ValueId> {
        match state.locals.get(&symbol).copied() {
            Some(Local::Value(value)) => Ok(value),
            Some(Local::Pointer(pointer)) => {
                let Some(value_type) = state.builder.value_type(pointer).pointee().cloned() else {
                    return unsupported(span, "a broken local variable");
                };
                Ok(self.append(state, Operation::Load { pointer }, value_type))
            }
            None => unsupported(span, "a variable defined outside of this function"),
        }
    }

    /// Имя или путь: переменная, константа, вариант без данных.
    fn lower_named(
        &mut self,
        state: &mut FunctionState,
        name: &Name,
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        let Some(symbol) = self.symbol_at(state.file, name.span) else {
            return unsupported(name.span, "an unresolved name");
        };
        match self.program.symbol(symbol).kind {
            kind if kind.is_local() => self.read_local(state, symbol, name.span),
            SymbolKind::Constant => self.lower_constant(state, symbol, name.span),
            SymbolKind::EnumVariant { enumeration } => {
                let enum_type = self.expression_type(state, expression);
                let layout = self.enum_layout(&enum_type, expression.span)?;
                let variant = self.variant_index(enumeration, symbol);
                Ok(self.append(
                    state,
                    Operation::MakeVariant {
                        layout,
                        variant,
                        payload: Vec::new(),
                    },
                    IrType::Enum(layout),
                ))
            }
            _ => unsupported(name.span, format!("using `{}` as a value", name.text)),
        }
    }

    /// Значение константы: её выражение вычисляется на месте (в нём только `compile_time`-вызовы,
    /// а свёртка констант превращает его в готовое число).
    pub(crate) fn lower_constant(
        &mut self,
        state: &mut FunctionState,
        symbol: SymbolId,
        span: Span,
    ) -> LoweringResult<ValueId> {
        let Some(&(file, declaration)) = self.constants.get(&symbol) else {
            return unsupported(span, "an unknown constant");
        };
        let saved_file = state.file;
        let saved_substitution = std::mem::take(&mut state.substitution);
        state.file = file;
        let result = self.lower_expression(state, &declaration.value);
        state.file = saved_file;
        state.substitution = saved_substitution;
        result
    }

    pub(crate) fn enum_layout(
        &mut self,
        value_type: &Type,
        span: Span,
    ) -> LoweringResult<intermediate_representation::EnumId> {
        match self.lower_type(value_type, span)? {
            IrType::Enum(layout) => Ok(layout),
            _ => unsupported(span, "a value that should be an enum"),
        }
    }

    pub(crate) fn variant_index(&self, enumeration: SymbolId, variant: SymbolId) -> usize {
        self.typed
            .enum_variants
            .get(&enumeration)
            .and_then(|variants| variants.iter().position(|info| info.symbol == variant))
            .unwrap_or(0)
    }

    // ----- Поля и места в памяти -----

    fn field_index(&self, struct_type: &Type, field_name: &str) -> Option<(SymbolId, usize)> {
        let Type::Named { symbol, .. } = struct_type else {
            return None;
        };
        let fields = self.typed.struct_fields.get(symbol)?;
        let index = fields
            .iter()
            .position(|field| field.name.as_deref() == Some(field_name))?;
        Some((*symbol, index))
    }

    fn lower_field_read(
        &mut self,
        state: &mut FunctionState,
        object: &Expression,
        member: &Name,
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        let object_type = self.expression_type(state, object);
        let value_type = self.expression_ir_type(state, expression)?;
        if let Type::Named { symbol, .. } = &object_type
            && Some(*symbol) == self.array_symbol_id()
            && member.text == "count"
        {
            let array = self.lower_expression(state, object)?;
            return Ok(self.append(state, Operation::ArrayCount { array }, value_type));
        }
        let Some((_, field)) = self.field_index(&object_type, &member.text) else {
            return unsupported(member.span, format!("the field `{}`", member.text));
        };
        // Поле изменяемого значения читается прямо из памяти, без копии всей структуры.
        if let Some(pointer) = self.place_if_in_memory(state, object)? {
            let field_type = value_type.clone();
            let address = self.append(
                state,
                Operation::FieldAddress { pointer, field },
                IrType::pointer_to(field_type),
            );
            return Ok(self.append(state, Operation::Load { pointer: address }, value_type));
        }
        let value = self.lower_expression(state, object)?;
        Ok(self.append(state, Operation::ExtractField { value, field }, value_type))
    }

    fn array_symbol_id(&self) -> Option<SymbolId> {
        self.program
            .symbols
            .iter()
            .position(|symbol| symbol.location.is_none() && symbol.name == "Array")
            .map(SymbolId)
    }

    /// Указатель на место, если выражение уже лежит в памяти (изменяемая переменная,
    /// `exclusive`-параметр, их поля, элемент массива). Иначе `None`.
    fn place_if_in_memory(
        &mut self,
        state: &mut FunctionState,
        expression: &Expression,
    ) -> LoweringResult<Option<ValueId>> {
        match &expression.kind {
            ExpressionKind::Name(name) => Ok(self.local_pointer(state, name.span)),
            ExpressionKind::This => Ok(self.local_pointer(state, expression.span)),
            ExpressionKind::Parenthesized(inner) => self.place_if_in_memory(state, inner),
            ExpressionKind::Member { object, member } => {
                if self.resolution(state.file, member.span).is_some() {
                    return Ok(None);
                }
                let object_type = self.expression_type(state, object);
                let Some((_, field)) = self.field_index(&object_type, &member.text) else {
                    return Ok(None);
                };
                let Some(pointer) = self.place_if_in_memory(state, object)? else {
                    return Ok(None);
                };
                let field_type = self.expression_ir_type(state, expression)?;
                Ok(Some(self.append(
                    state,
                    Operation::FieldAddress { pointer, field },
                    IrType::pointer_to(field_type),
                )))
            }
            ExpressionKind::Index { object, index } => {
                let array = self.lower_expression(state, object)?;
                let index = self.lower_expression(state, index)?;
                let element_type = self.expression_ir_type(state, expression)?;
                Ok(Some(self.append(
                    state,
                    Operation::ArrayElementAddress { array, index },
                    IrType::pointer_to(element_type),
                )))
            }
            _ => Ok(None),
        }
    }

    fn local_pointer(&self, state: &FunctionState, span: Span) -> Option<ValueId> {
        let symbol = self.symbol_at(state.file, span)?;
        match state.locals.get(&symbol)? {
            Local::Pointer(pointer) => Some(*pointer),
            Local::Value(_) => None,
        }
    }

    /// Указатель на место для записи. Временное значение кладётся в новое место памяти
    /// (так его можно отдать `exclusive`-параметру).
    pub(crate) fn lower_place(
        &mut self,
        state: &mut FunctionState,
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        if let Some(pointer) = self.place_if_in_memory(state, expression)? {
            return Ok(pointer);
        }
        let value = self.lower_expression(state, expression)?;
        let Local::Pointer(slot) = self.store_in_new_slot(state, value) else {
            unreachable!("store_in_new_slot всегда даёт указатель");
        };
        Ok(slot)
    }

    // ----- Операции -----

    fn lower_binary(
        &mut self,
        state: &mut FunctionState,
        operator: SourceBinaryOperator,
        left: &Expression,
        right: &Expression,
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        use SourceBinaryOperator as Source;
        if matches!(operator, Source::LogicalAnd | Source::LogicalOr) {
            return self.lower_logical(state, operator == Source::LogicalAnd, left, right);
        }
        if operator == Source::Range {
            return unsupported(expression.span, "a range outside of `for`");
        }
        let left_value = self.lower_expression(state, left)?;
        let right_value = self.lower_expression(state, right)?;
        let comparison = match operator {
            Source::Equal => Some(Comparison::Equal),
            Source::NotEqual => Some(Comparison::NotEqual),
            Source::Less => Some(Comparison::Less),
            Source::LessOrEqual => Some(Comparison::LessOrEqual),
            Source::Greater => Some(Comparison::Greater),
            Source::GreaterOrEqual => Some(Comparison::GreaterOrEqual),
            _ => None,
        };
        if let Some(comparison) = comparison {
            return Ok(self.append(
                state,
                Operation::Compare {
                    comparison,
                    left: left_value,
                    right: right_value,
                },
                IrType::Boolean,
            ));
        }
        let operator = match operator {
            Source::Add => BinaryOperator::Add,
            Source::Subtract => BinaryOperator::Subtract,
            Source::Multiply => BinaryOperator::Multiply,
            Source::Divide => BinaryOperator::Divide,
            Source::Remainder => BinaryOperator::Remainder,
            Source::BitwiseAnd => BinaryOperator::BitwiseAnd,
            Source::BitwiseOr => BinaryOperator::BitwiseOr,
            Source::BitwiseXor => BinaryOperator::BitwiseXor,
            Source::ShiftLeft => BinaryOperator::ShiftLeft,
            Source::ShiftRight => BinaryOperator::ShiftRight,
            _ => return unsupported(expression.span, "this operator"),
        };
        let value_type = self.expression_ir_type(state, expression)?;
        // У сдвига величина может быть любого целого типа: IR это допускает, а слишком
        // большая величина останавливает программу.
        Ok(self.append(
            state,
            Operation::Binary {
                operator,
                mode: ArithmeticMode::Checked,
                left: left_value,
                right: right_value,
            },
            value_type,
        ))
    }

    /// `&&` и `||` вычисляют правую часть, только если она нужна.
    fn lower_logical(
        &mut self,
        state: &mut FunctionState,
        is_and: bool,
        left: &Expression,
        right: &Expression,
    ) -> LoweringResult<ValueId> {
        let left_value = self.lower_expression(state, left)?;
        let evaluate_right = state.builder.create_block();
        let skip = state.builder.create_block();
        let join = state.builder.create_block();
        let result = state.builder.add_block_parameter(join, IrType::Boolean);
        let (if_true, if_false) = if is_and {
            (evaluate_right, skip)
        } else {
            (skip, evaluate_right)
        };
        state.builder.terminate(Terminator::Branch {
            condition: left_value,
            if_true,
            if_false,
        });
        state.builder.switch_to(skip);
        state.builder.jump(join, vec![left_value]);
        state.builder.switch_to(evaluate_right);
        let right_value = self.lower_expression(state, right)?;
        state.builder.jump(join, vec![right_value]);
        state.builder.switch_to(join);
        Ok(result)
    }

    // ----- Result -----

    /// `try значение`: при ошибке функция сразу возвращает её, иначе берётся значение `Ok`.
    fn lower_try(
        &mut self,
        state: &mut FunctionState,
        inner: &Expression,
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        let result = self.lower_expression(state, inner)?;
        let result_type = self.expression_type(state, inner);
        let layout = self.enum_layout(&result_type, inner.span)?;
        let ok_index = self.result_variant(layout, "Ok");
        let error_index = self.result_variant(layout, "Error");

        let tag = self.append(
            state,
            Operation::VariantTag { value: result },
            IrType::Integer(IntegerType::TAG),
        );
        let error_tag = self.constant(
            state,
            Constant::Integer(error_index as i128),
            IrType::Integer(IntegerType::TAG),
        );
        let is_error = self.append(
            state,
            Operation::Compare {
                comparison: Comparison::Equal,
                left: tag,
                right: error_tag,
            },
            IrType::Boolean,
        );
        let error_block = state.builder.create_block();
        let ok_block = state.builder.create_block();
        state.builder.terminate(Terminator::Branch {
            condition: is_error,
            if_true: error_block,
            if_false: ok_block,
        });

        state.builder.switch_to(error_block);
        let error_type = self.module.enums[layout.0].variants[error_index].payload[0].clone();
        let error = self.append(
            state,
            Operation::ExtractVariantField {
                value: result,
                variant: error_index,
                field: 0,
            },
            error_type,
        );
        let return_type = state.return_type.clone();
        let return_layout = self.enum_layout(&return_type, expression.span)?;
        let return_error_index = self.result_variant(return_layout, "Error");
        let returned = self.append(
            state,
            Operation::MakeVariant {
                layout: return_layout,
                variant: return_error_index,
                payload: vec![error],
            },
            IrType::Enum(return_layout),
        );
        state.builder.terminate(Terminator::Return(Some(returned)));

        state.builder.switch_to(ok_block);
        let value_type = self.expression_ir_type(state, expression)?;
        if value_type == IrType::Unit {
            return Ok(self.constant(state, Constant::Unit, IrType::Unit));
        }
        Ok(self.append(
            state,
            Operation::ExtractVariantField {
                value: result,
                variant: ok_index,
                field: 0,
            },
            value_type,
        ))
    }

    fn lower_result_constructor(
        &mut self,
        state: &mut FunctionState,
        value: Option<&Expression>,
        variant_name: &str,
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        let result_type = self.expression_type(state, expression);
        let layout = self.enum_layout(&result_type, expression.span)?;
        let variant = self.result_variant(layout, variant_name);
        let mut payload = Vec::new();
        if let Some(value) = value {
            let lowered = self.lower_expression(state, value)?;
            if *state.builder.value_type(lowered) != IrType::Unit {
                payload.push(lowered);
            }
        }
        Ok(self.append(
            state,
            Operation::MakeVariant {
                layout,
                variant,
                payload,
            },
            IrType::Enum(layout),
        ))
    }

    // ----- Литералы значений -----

    fn lower_value_literal(
        &mut self,
        state: &mut FunctionState,
        fields: &[Argument],
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        let value_type = self.expression_type(state, expression);
        let Type::Named { symbol, .. } = &value_type else {
            return unsupported(expression.span, "this value literal");
        };
        if self.typed.distinct_bases.contains_key(symbol) {
            // `Microseconds{500}`: у `distinct`-типа одно значение, и в IR это просто оно.
            let Some(field) = fields.first() else {
                return unsupported(expression.span, "an empty distinct value");
            };
            return self.lower_expression(state, &field.value);
        }
        let Some(declared) = self.typed.struct_fields.get(symbol).cloned() else {
            return unsupported(expression.span, "this value literal");
        };
        let mut values: Vec<Option<ValueId>> = vec![None; declared.len()];
        // Значения вычисляются в порядке записи: так видно в тексте.
        for (position, field) in fields.iter().enumerate() {
            let index = match &field.name {
                Some(name) => declared
                    .iter()
                    .position(|info| info.name.as_deref() == Some(name.text.as_str()))
                    .unwrap_or(position),
                None => position,
            };
            let lowered = self.lower_expression(state, &field.value)?;
            if index < values.len() {
                values[index] = Some(lowered);
            }
        }
        let Some(fields) = values.into_iter().collect::<Option<Vec<ValueId>>>() else {
            return unsupported(expression.span, "a value literal with missing fields");
        };
        let ir_type = self.lower_type(&value_type, expression.span)?;
        let IrType::Struct(layout) = ir_type else {
            return unsupported(expression.span, "this value literal");
        };
        Ok(self.append(state, Operation::MakeStruct { layout, fields }, ir_type))
    }

    // ----- Вызовы -----

    fn lower_call(
        &mut self,
        state: &mut FunctionState,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        let location = Location {
            file: state.file,
            span: expression.span,
        };
        let result_type = self.expression_ir_type(state, expression)?;
        let Some(&target) = self.typed.call_targets.get(&location) else {
            // Конструктор варианта: `InputEvent.MouseMoved(1, 2)`.
            return self.lower_variant_constructor(
                state,
                callee,
                arguments,
                expression,
                result_type,
            );
        };
        let target_symbol = self.program.symbol(target);
        if target_symbol.location.is_none() {
            return self.lower_builtin_method(
                state,
                target,
                callee,
                arguments,
                expression,
                result_type,
            );
        }
        let Some(signature) = self.typed.functions.get(&target).cloned() else {
            return unsupported(expression.span, "a call of an unknown function");
        };

        // Значения параметров типа вызова — в терминах текущей копии.
        let mut substitution = Substitution::new();
        if let Some(recorded) = self.typed.call_type_arguments.get(&location) {
            for (parameter, argument) in recorded {
                substitution.insert(*parameter, substitute(argument, &state.substitution));
            }
        }
        let function = self.request_function(target, &substitution);

        let mut lowered_arguments = Vec::new();
        if let Some((passing, _)) = &signature.receiver {
            let ExpressionKind::Member { object, .. } = &callee.kind else {
                return unsupported(callee.span, "a method call without a value");
            };
            lowered_arguments.push(self.lower_argument(state, object, *passing)?);
        }
        let ordered = order_arguments(arguments, &signature.parameters);
        for (argument, parameter) in ordered.into_iter().zip(&signature.parameters) {
            let Some(argument) = argument else {
                return unsupported(expression.span, "a call with a missing argument");
            };
            lowered_arguments.push(self.lower_argument(
                state,
                &argument.value,
                parameter.passing,
            )?);
        }
        Ok(self.append(
            state,
            Operation::Call {
                function,
                arguments: lowered_arguments,
            },
            result_type,
        ))
    }

    /// `exclusive` — указатель на место, остальное — значение.
    fn lower_argument(
        &mut self,
        state: &mut FunctionState,
        value: &Expression,
        passing: Option<PassingMode>,
    ) -> LoweringResult<ValueId> {
        if passing == Some(PassingMode::Exclusive) {
            self.lower_place(state, value)
        } else {
            self.lower_expression(state, value)
        }
    }

    fn lower_variant_constructor(
        &mut self,
        state: &mut FunctionState,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let name_span = match &callee.kind {
            ExpressionKind::Name(name) => name.span,
            ExpressionKind::Member { member, .. } => member.span,
            _ => return unsupported(callee.span, "this call"),
        };
        let Some(variant_symbol) = self.symbol_at(state.file, name_span) else {
            return unsupported(callee.span, "this call");
        };
        let SymbolKind::EnumVariant { enumeration } = self.program.symbol(variant_symbol).kind
        else {
            return unsupported(callee.span, "this call");
        };
        let IrType::Enum(layout) = result_type else {
            return unsupported(expression.span, "a variant of an unknown enum");
        };
        let variant = self.variant_index(enumeration, variant_symbol);
        let payload_fields = self
            .typed
            .enum_variants
            .get(&enumeration)
            .and_then(|variants| variants.get(variant))
            .map(|info| info.payload.clone())
            .unwrap_or_default();
        let ordered = order_arguments(arguments, &payload_fields);
        let mut payload = Vec::new();
        for argument in ordered {
            let Some(argument) = argument else {
                return unsupported(expression.span, "a variant with a missing value");
            };
            payload.push(self.lower_expression(state, &argument.value)?);
        }
        Ok(self.append(
            state,
            Operation::MakeVariant {
                layout,
                variant,
                payload,
            },
            IrType::Enum(layout),
        ))
    }

    /// `int64.From(x)`, `int8.TryFrom(x)`, `count.WrappingAdd(1)` и другие встроенные методы.
    fn lower_builtin_method(
        &mut self,
        state: &mut FunctionState,
        method: SymbolId,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let name = self.program.symbol(method).name.clone();
        let Some(argument) = arguments.first() else {
            return unsupported(expression.span, format!("`{name}` without a value"));
        };
        let argument = self.lower_expression(state, &argument.value)?;
        if name == "From" || name == "TryFrom" {
            let mode = if name == "From" {
                ConversionMode::Exact
            } else {
                let IrType::Enum(layout) = result_type else {
                    return unsupported(expression.span, "`TryFrom` without an `Option`");
                };
                ConversionMode::Checked(layout)
            };
            return Ok(self.append(
                state,
                Operation::Convert {
                    value: argument,
                    mode,
                },
                result_type,
            ));
        }

        let ExpressionKind::Member { object, .. } = &callee.kind else {
            return unsupported(callee.span, format!("`{name}` without a value"));
        };
        let left = self.lower_expression(state, object)?;
        let left_type = state.builder.value_type(left).clone();
        let (operator, mode) = match name.as_str() {
            "WrappingAdd" => (BinaryOperator::Add, ArithmeticMode::Wrapping),
            "WrappingSubtract" => (BinaryOperator::Subtract, ArithmeticMode::Wrapping),
            "WrappingMultiply" => (BinaryOperator::Multiply, ArithmeticMode::Wrapping),
            "SaturatingAdd" => (BinaryOperator::Add, ArithmeticMode::Saturating),
            "SaturatingSubtract" => (BinaryOperator::Subtract, ArithmeticMode::Saturating),
            "CheckedAdd" | "CheckedSubtract" | "CheckedMultiply" => {
                let IrType::Enum(layout) = result_type else {
                    return unsupported(expression.span, "a checked operation without an `Option`");
                };
                let operator = match name.as_str() {
                    "CheckedAdd" => BinaryOperator::Add,
                    "CheckedSubtract" => BinaryOperator::Subtract,
                    _ => BinaryOperator::Multiply,
                };
                (operator, ArithmeticMode::Optional(layout))
            }
            _ => return unsupported(expression.span, format!("the built-in method `{name}`")),
        };
        let result_type = if matches!(mode, ArithmeticMode::Optional(_)) {
            result_type
        } else {
            left_type
        };
        Ok(self.append(
            state,
            Operation::Binary {
                operator,
                mode,
                left,
                right: argument,
            },
            result_type,
        ))
    }
}

/// Аргументы в порядке параметров: сначала позиционные, затем именованные.
fn order_arguments<'e>(
    arguments: &'e [Argument],
    parameters: &[type_checking::FieldInfo],
) -> Vec<Option<&'e Argument>> {
    let mut ordered: Vec<Option<&Argument>> = vec![None; parameters.len()];
    for (position, argument) in arguments.iter().enumerate() {
        let index = match &argument.name {
            Some(name) => parameters
                .iter()
                .position(|parameter| parameter.name.as_deref() == Some(name.text.as_str())),
            None => Some(position),
        };
        if let Some(index) = index
            && index < ordered.len()
        {
            ordered[index] = Some(argument);
        }
    }
    ordered
}

/// Текст строки без кавычек и с разобранными `\n`, `\t` и другими.
fn unescape(written: &str) -> String {
    let inner = written
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
        .unwrap_or(written);
    let mut result = String::new();
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            result.push(character);
            continue;
        }
        match characters.next() {
            Some('n') => result.push('\n'),
            Some('r') => result.push('\r'),
            Some('t') => result.push('\t'),
            Some('0') => result.push('\0'),
            Some(other) => result.push(other),
            None => {}
        }
    }
    result
}
