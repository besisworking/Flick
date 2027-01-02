//! Перевод выражений, мест в памяти и вызовов.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, ClockReading, Comparison, Constant, ConversionMode, FileChange,
    FileContents, FunctionId, IntegerType, IrType, MathFunction, Operation, Terminator,
    UnaryOperator, ValueId,
};
use name_resolution::{Location, Resolution, SymbolId, SymbolKind};
use source_files::Span;
use syntax_tree::{
    Argument, BinaryOperator as SourceBinaryOperator, Expression, ExpressionKind, Name,
    PassingMode, TemplatePart, UnaryOperator as SourceUnaryOperator,
};
use type_checking::{Primitive, Type};

use crate::lowerer::{
    FunctionState, LambdaCapture, Local, Lowerer, LoweringResult, Substitution, substitute,
    unsupported,
};

impl Lowerer<'_> {
    pub(crate) fn append(
        &mut self,
        state: &mut FunctionState,
        operation: Operation,
        result_type: IrType,
    ) -> ValueId {
        state.builder.append(operation, result_type)
    }

    pub(crate) fn constant(
        &mut self,
        state: &mut FunctionState,
        constant: Constant,
        value_type: IrType,
    ) -> ValueId {
        self.append(state, Operation::Constant(constant), value_type)
    }

    /// IR-тип выражения.
    pub(crate) fn expression_ir_type(
        &mut self,
        state: &FunctionState,
        expression: &Expression,
    ) -> LoweringResult<IrType> {
        let value_type = self.expression_type(state, expression);
        self.lower_type(&value_type, expression.span)
    }

    /// Переводит выражение; его команды помнят место в тексте (для сообщения об остановке:
    /// переполнение, номер за концом массива...).
    pub(crate) fn lower_expression(
        &mut self,
        state: &mut FunctionState,
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        let outer = state.builder.position;
        state.builder.position = Some(source_position(state.file, expression.span.start));
        let result = self.lower_expression_here(state, expression);
        state.builder.position = outer;
        let value = result?;
        // Неявное расширение без потерь: узкое значение идёт в широкий тип.
        let location = name_resolution::Location {
            file: state.file,
            span: expression.span,
        };
        if let Some(&target) = self.typed.widening_conversions.get(&location) {
            let target_type = self.lower_type(&Type::Primitive(target), expression.span)?;
            return Ok(self.append(
                state,
                Operation::Convert {
                    value,
                    mode: ConversionMode::Exact,
                },
                target_type,
            ));
        }
        Ok(value)
    }

    fn lower_expression_here(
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
            // Проверка типов пускает текст со значениями только в `Console.Print` и
            // `frame.TextOf`: их перевод разбирает его сам (`template_pieces`).
            // Текст со значениями в параметре `Text`: во временной памяти, до конца вызова
            // (`lower_call` возвращает её). В `Console.Print` и `frame.TextOf` его разбирает их
            // перевод (`template_pieces`).
            ExpressionKind::TextTemplate(parts) => {
                let location = Location {
                    file: state.file,
                    span,
                };
                if !self.typed.temporary_texts.contains(&location) {
                    return unsupported(span, "a text with values outside a call");
                }
                let (values, fraction_digits) =
                    self.template_pieces(state, parts)?.into_iter().unzip();
                Ok(self.append(
                    state,
                    Operation::TextTemporary {
                        values,
                        fraction_digits,
                    },
                    IrType::Text,
                ))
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
            ExpressionKind::Index { object, index } if is_range(index) => {
                let (start, end) = range_bounds(index);
                let array = self.lower_expression(state, object)?;
                let start = self.lower_expression(state, start)?;
                let end = self.lower_expression(state, end)?;
                let value_type = self.expression_ir_type(state, expression)?;
                Ok(self.append(
                    state,
                    Operation::ArraySlice { array, start, end },
                    value_type,
                ))
            }
            ExpressionKind::ArrayLiteral(elements) => {
                let mut values = Vec::with_capacity(elements.len());
                for element in elements {
                    values.push(self.lower_expression(state, element)?);
                }
                let value_type = self.expression_ir_type(state, expression)?;
                Ok(self.append(
                    state,
                    Operation::ConstantArray { elements: values },
                    value_type,
                ))
            }
            ExpressionKind::Index { .. } => {
                if let Some((columns, index)) = self.columns_element_access(state, expression)? {
                    let IrType::Struct(element) = self.expression_ir_type(state, expression)?
                    else {
                        return unsupported(span, "an element of `Columns` that is not a struct");
                    };
                    return Ok(self.gather_columns_element(state, columns, index, element));
                }
                let pointer = self.lower_place(state, expression)?;
                let value_type = self.expression_ir_type(state, expression)?;
                Ok(self.append(state, Operation::Load { pointer }, value_type))
            }
            // `a * b`, `-a` у математического типа — вызов его метода-знака.
            ExpressionKind::Unary { operand, .. }
            | ExpressionKind::Binary { left: operand, .. }
                if self
                    .typed
                    .call_targets
                    .contains_key(&name_resolution::Location {
                        file: state.file,
                        span: expression.span,
                    }) =>
            {
                let location = name_resolution::Location {
                    file: state.file,
                    span: expression.span,
                };
                let method = self.typed.call_targets[&location];
                let function = self.request_function(method, &crate::lowerer::Substitution::new());
                let mut arguments = vec![self.lower_expression(state, operand)?];
                if let ExpressionKind::Binary { right, .. } = &expression.kind {
                    arguments.push(self.lower_expression(state, right)?);
                }
                let value_type = self.expression_ir_type(state, expression)?;
                Ok(self.append(
                    state,
                    Operation::Call {
                        function,
                        arguments,
                    },
                    value_type,
                ))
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
            ExpressionKind::Conditional {
                condition,
                when_true,
                when_false,
            } => self.lower_conditional(state, condition, when_true, when_false, expression),
            ExpressionKind::Lambda { parameters, body } => {
                let location = name_resolution::Location {
                    file: state.file,
                    span: expression.span,
                };
                let captures = self
                    .typed
                    .lambda_captures
                    .get(&location)
                    .cloned()
                    .unwrap_or_default();
                if !captures.is_empty() {
                    // Захватывающая лямбда исполняется только аргументом обычного вызова:
                    // там вызываемый разворачивается под неё (`lower_call_parts`). Сюда она
                    // попадает через значение-функцию, `dynamic` или встроенный метод.
                    return unsupported(
                        expression.span,
                        "a capturing lambda outside a plain function call is not supported yet",
                    );
                }
                let Type::Function(function) = self.expression_type(state, expression) else {
                    return unsupported(expression.span, "a lambda without a function type");
                };
                let function_id = self.lower_lambda_function(
                    state.file,
                    parameters,
                    body,
                    &function,
                    &[],
                    &state.substitution,
                    expression.span,
                )?;
                let value_type = self.expression_ir_type(state, expression)?;
                Ok(self.append(
                    state,
                    Operation::FunctionAddress {
                        function: function_id,
                    },
                    value_type,
                ))
            }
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
        // `float32` — сразу из десятичной записи: через `float64` округление двойное и в
        // редких случаях даёт соседнее число.
        let parsed = if value_type == IrType::Float32 {
            digits.parse::<f32>().map(f64::from)
        } else {
            digits.parse::<f64>()
        };
        let Ok(value) = parsed else {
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
            kind if kind.is_local() => {
                // Параметр-функция, заменённый захватывающей лямбдой: её вызовы прямые,
                // передача дальше разворачивает получателя (`lower_call_parts`); сохранить
                // или вернуть её нельзя — захваты живут только в вызове.
                if let Some(specialization) = &state.lambda_call
                    && specialization.parameter == symbol
                {
                    return unsupported(
                        name.span,
                        "using a capturing lambda as a value is not supported yet (it lives only in the call)",
                    );
                }
                self.read_local(state, symbol, name.span)
            }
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
            // Функция как значение: адрес её копии (у обобщённой — для типов, которые
            // вывела проверка типов).
            SymbolKind::Function | SymbolKind::Method { .. } => {
                let location = Location {
                    file: state.file,
                    span: name.span,
                };
                let mut substitution = Substitution::new();
                if let Some(recorded) = self.typed.call_type_arguments.get(&location) {
                    for (parameter, argument) in recorded {
                        substitution.insert(*parameter, substitute(argument, &state.substitution));
                    }
                }
                let function = self.request_function(symbol, &substitution);
                let value_type = self.expression_ir_type(state, expression)?;
                // Обработчик прерывания как значение — вход для процессора, а не тело.
                let is_interrupt_handler = matches!(
                    self.expression_type(state, expression),
                    type_checking::Type::Function(signature) if signature.effects.interrupt_handler
                );
                let operation = if is_interrupt_handler {
                    Operation::InterruptEntry { function }
                } else {
                    Operation::FunctionAddress { function }
                };
                Ok(self.append(state, operation, value_type))
            }
            _ => unsupported(name.span, format!("using `{}` as a value", name.text)),
        }
    }

    /// Значение константы. Его считает компилятор (`constants.rs`): здесь — вызов функции
    /// константы, который после вычисления заменяется готовым значением.
    pub(crate) fn lower_constant(
        &mut self,
        state: &mut FunctionState,
        symbol: SymbolId,
        span: Span,
    ) -> LoweringResult<ValueId> {
        if !self.constants.contains_key(&symbol) {
            return unsupported(span, "an unknown constant");
        }
        let constant_type = self
            .typed
            .constant_types
            .get(&symbol)
            .cloned()
            .unwrap_or(Type::Error);
        let value_type = self.lower_type(&constant_type, span)?;
        let function = self.request_constant(symbol);
        Ok(self.append(
            state,
            Operation::Call {
                function,
                arguments: Vec::new(),
            },
            value_type,
        ))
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

    /// Номер места компонента вектора (`y` — 1), если `object_type` — вектор SIMD
    /// (в том числе `distinct`-тип над ним).
    pub(crate) fn vector_lane(&self, object_type: &Type, component: &str) -> Option<usize> {
        let mut current = object_type.clone();
        // `distinct`-типы раскрываются до основы (их цепочка конечна — проверено типами).
        for _ in 0..64 {
            match current {
                Type::Primitive(primitive) => {
                    return primitive
                        .vector_components()
                        .iter()
                        .position(|name| *name == component);
                }
                Type::Named { symbol, .. } => {
                    current = self.typed.distinct_bases.get(&symbol)?.clone();
                }
                _ => return None,
            }
        }
        None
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
        // `particles.count`, `particles.position` (столбец) у `Columns<T>`.
        if let Some(element_type) = self.columns_element_type(&object_type) {
            let columns = self.lower_expression(state, object)?;
            let field = if member.text == "count" {
                0
            } else {
                match self.field_index(&element_type, &member.text) {
                    Some((_, field)) => field + 1,
                    None => {
                        return unsupported(member.span, format!("the column `{}`", member.text));
                    }
                }
            };
            return Ok(self.append(
                state,
                Operation::ExtractField {
                    value: columns,
                    field,
                },
                value_type,
            ));
        }
        // `particles[i].position`: только свой столбец.
        if let ExpressionKind::Index {
            object: columns_object,
            ..
        } = &object.kind
            && self
                .columns_element_type(&self.expression_type(state, columns_object))
                .is_some()
        {
            let Some((_, field)) = self.field_index(&object_type, &member.text) else {
                return unsupported(member.span, format!("the field `{}`", member.text));
            };
            let Some((columns, index)) = self.columns_element_access(state, object)? else {
                return unsupported(member.span, "an element of `Columns`");
            };
            let pointer = self.column_address(state, columns, field, index);
            return Ok(self.append(state, Operation::Load { pointer }, value_type));
        }
        if let Type::Named { symbol, .. } = &object_type
            && Some(*symbol) == self.array_symbol_id()
            && member.text == "count"
        {
            let array = self.lower_expression(state, object)?;
            return Ok(self.append(state, Operation::ArrayCount { array }, value_type));
        }
        if let Type::Named { symbol, .. } = &object_type
            && Some(*symbol) == self.text_symbol
            && member.text == "byteCount"
        {
            let text = self.lower_expression(state, object)?;
            return Ok(self.append(state, Operation::TextByteCount { text }, value_type));
        }
        if let Type::RegisterValue { block, register } = &object_type {
            let value = self.lower_expression(state, object)?;
            return self.lower_register_value_field(state, *block, *register, value, member);
        }
        if let Some(lane) = self.vector_lane(&object_type, &member.text) {
            let vector = self.lower_expression(state, object)?;
            return Ok(self.append(state, Operation::VectorLane { vector, lane }, value_type));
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
    pub(crate) fn place_if_in_memory(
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
                // `particles[i].position`: место — в столбце поля.
                if let Some((columns, index)) = self.columns_element_access(state, object)? {
                    return Ok(Some(self.column_address(state, columns, field, index)));
                }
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
            // Срез — новая ручка, а не место в памяти.
            ExpressionKind::Index { index, .. } if is_range(index) => Ok(None),
            ExpressionKind::Index { object, index } => {
                let object_type = self.expression_type(state, object);
                if self.columns_element_type(&object_type).is_some() {
                    return unsupported(
                        expression.span,
                        "an element of `Columns` as one place (it is spread over the columns): change its fields `particles[i].position = ...` or assign it whole",
                    );
                }
                if self.is_gpu_array_type(&object_type) {
                    // `numbers[thread.index]` в ядре: элемент массива видеокарты.
                    let gpu_array = self.lower_expression(state, object)?;
                    let index = self.lower_expression(state, index)?;
                    let element_type = self.expression_ir_type(state, expression)?;
                    return Ok(Some(self.gpu_element_address(
                        state,
                        gpu_array,
                        index,
                        element_type,
                    )));
                }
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
        if matches!(operator, Source::Equal | Source::NotEqual) {
            let operand_type = state.builder.value_type(left_value).clone();
            if matches!(operand_type, IrType::Struct(_) | IrType::Enum(_)) {
                let equal =
                    self.lower_structural_equality(state, left_value, right_value, &operand_type)?;
                if operator == Source::Equal {
                    return Ok(equal);
                }
                return Ok(self.append(
                    state,
                    Operation::Unary {
                        operator: UnaryOperator::LogicalNot,
                        operand: equal,
                    },
                    IrType::Boolean,
                ));
            }
        }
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

    /// `==` для структур и перечислений — по полям: равны номера вариантов и все данные.
    /// Следующее поле сравнивается, только если предыдущие равны.
    fn lower_structural_equality(
        &mut self,
        state: &mut FunctionState,
        left: ValueId,
        right: ValueId,
        value_type: &IrType,
    ) -> LoweringResult<ValueId> {
        self.equal_values(state, left, right, value_type)
    }

    /// Равны ли два значения (`boolean`), структурно.
    fn equal_values(
        &mut self,
        state: &mut FunctionState,
        left: ValueId,
        right: ValueId,
        value_type: &IrType,
    ) -> LoweringResult<ValueId> {
        match value_type {
            IrType::Struct(layout) => {
                let field_types: Vec<IrType> = self.module.structs[layout.0]
                    .fields
                    .iter()
                    .map(|(_, field_type)| field_type.clone())
                    .collect();
                let mut result: Option<ValueId> = None;
                for (field, field_type) in field_types.iter().enumerate() {
                    let left_field = self.append(
                        state,
                        Operation::ExtractField { value: left, field },
                        field_type.clone(),
                    );
                    let right_field = self.append(
                        state,
                        Operation::ExtractField {
                            value: right,
                            field,
                        },
                        field_type.clone(),
                    );
                    result = Some(match result {
                        None => self.equal_values(state, left_field, right_field, field_type)?,
                        Some(previous) => {
                            self.and_then(state, previous, &mut |lowerer, state| {
                                lowerer.equal_values(state, left_field, right_field, field_type)
                            })?
                        }
                    });
                }
                Ok(match result {
                    Some(result) => result,
                    None => self.constant(state, Constant::Boolean(true), IrType::Boolean),
                })
            }
            IrType::Enum(layout) => {
                let tag_type = IrType::Integer(IntegerType::TAG);
                let left_tag = self.append(
                    state,
                    Operation::VariantTag { value: left },
                    tag_type.clone(),
                );
                let right_tag = self.append(
                    state,
                    Operation::VariantTag { value: right },
                    tag_type.clone(),
                );
                let same_tag = self.append(
                    state,
                    Operation::Compare {
                        comparison: Comparison::Equal,
                        left: left_tag,
                        right: right_tag,
                    },
                    IrType::Boolean,
                );
                let variants: Vec<Vec<IrType>> = self.module.enums[layout.0]
                    .variants
                    .iter()
                    .map(|variant| variant.payload.clone())
                    .collect();
                if variants.iter().all(Vec::is_empty) {
                    return Ok(same_tag);
                }
                // Номера равны — сравнить данные того варианта, что лежит в значениях.
                self.and_then(state, same_tag, &mut |lowerer, state| {
                    let mut chain = lowerer.chain_start(Some(IrType::Boolean));
                    for (variant, payload) in variants.iter().enumerate() {
                        if payload.is_empty() {
                            continue;
                        }
                        let number = lowerer.constant(
                            state,
                            Constant::Integer(variant as i128),
                            tag_type.clone(),
                        );
                        let is_this = lowerer.append(
                            state,
                            Operation::Compare {
                                comparison: Comparison::Equal,
                                left: left_tag,
                                right: number,
                            },
                            IrType::Boolean,
                        );
                        lowerer.chain_case(state, &mut chain, is_this);
                        let mut result: Option<ValueId> = None;
                        for (field, field_type) in payload.iter().enumerate() {
                            let left_field = lowerer.append(
                                state,
                                Operation::ExtractVariantField {
                                    value: left,
                                    variant,
                                    field,
                                },
                                field_type.clone(),
                            );
                            let right_field = lowerer.append(
                                state,
                                Operation::ExtractVariantField {
                                    value: right,
                                    variant,
                                    field,
                                },
                                field_type.clone(),
                            );
                            result = Some(match result {
                                None => lowerer.equal_values(
                                    state,
                                    left_field,
                                    right_field,
                                    field_type,
                                )?,
                                Some(previous) => {
                                    lowerer.and_then(state, previous, &mut |lowerer, state| {
                                        lowerer.equal_values(
                                            state,
                                            left_field,
                                            right_field,
                                            field_type,
                                        )
                                    })?
                                }
                            });
                        }
                        lowerer.chain_case_end(state, &chain, result);
                    }
                    // Вариант без данных: равных номеров достаточно.
                    let true_value =
                        lowerer.constant(state, Constant::Boolean(true), IrType::Boolean);
                    Ok(lowerer
                        .chain_finish(state, chain, Some(true_value))
                        .unwrap_or(true_value))
                })
            }
            _ => Ok(self.append(
                state,
                Operation::Compare {
                    comparison: Comparison::Equal,
                    left,
                    right,
                },
                IrType::Boolean,
            )),
        }
    }

    /// `&&` и `||` вычисляют правую часть, только если она нужна.
    /// `условие ? a : b`: как `&&`/`||`, вычисляется только нужная ветвь,
    /// значение приходит в общий блок параметром.
    fn lower_conditional(
        &mut self,
        state: &mut FunctionState,
        condition: &Expression,
        when_true: &Expression,
        when_false: &Expression,
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        let condition_value = self.lower_expression(state, condition)?;
        let value_type = self.expression_ir_type(state, expression)?;
        let true_block = state.builder.create_block();
        let false_block = state.builder.create_block();
        let join = state.builder.create_block();
        let result = state.builder.add_block_parameter(join, value_type);
        state
            .builder
            .branch(condition_value, true_block, false_block, join);
        state.builder.switch_to(true_block);
        let true_value = self.lower_expression(state, when_true)?;
        state.builder.jump(join, vec![true_value]);
        state.builder.switch_to(false_block);
        let false_value = self.lower_expression(state, when_false)?;
        state.builder.jump(join, vec![false_value]);
        state.builder.switch_to(join);
        Ok(result)
    }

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
        state.builder.branch(left_value, if_true, if_false, join);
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
        state
            .builder
            .branch(is_error, error_block, ok_block, ok_block);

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
        if state.is_check {
            // В `test`/`benchmark` `try` при ошибке печатает место и проваливает проверку.
            let source_file = self.files[state.file.0].source_file;
            let position = source_file.locate(expression.span.start);
            let message = format!(
                "{}:{}: `try` failed with an error",
                source_file.name(),
                position.line
            );
            let text = self.constant(state, Constant::Text(message), IrType::Text);
            self.append(
                state,
                Operation::Print {
                    value: Some(text),
                    fraction_digits: None,
                    newline: true,
                },
                IrType::Unit,
            );
            state.builder.terminate(Terminator::Trap(
                intermediate_representation::TrapCode::ExpectationFailed,
            ));
        } else {
            let return_type = state.return_type.clone();
            let return_layout = self.enum_layout(&return_type, expression.span)?;
            let return_error_index = self.result_variant(return_layout, "Error");
            // `try` сам оборачивает пришедшую ошибку в единственный вариант ошибки функции.
            let location = name_resolution::Location {
                file: state.file,
                span: expression.span,
            };
            let error = if let Some(&variant) = self.typed.try_wrappings.get(&location) {
                let error_type = self.module.enums[return_layout.0].variants[return_error_index]
                    .payload[0]
                    .clone();
                let IrType::Enum(error_layout) = error_type else {
                    return unsupported(expression.span, "the function's error is not an enum");
                };
                self.append(
                    state,
                    Operation::MakeVariant {
                        layout: error_layout,
                        variant,
                        payload: vec![error],
                    },
                    IrType::Enum(error_layout),
                )
            } else {
                error
            };
            let returned = self.append(
                state,
                Operation::MakeVariant {
                    layout: return_layout,
                    variant: return_error_index,
                    payload: vec![error],
                },
                IrType::Enum(return_layout),
            );
            self.clean_on_exit(state, expression.span)?;
            self.release_regions(state, 0);
            state.builder.terminate(Terminator::Return(Some(returned)));
        }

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
        if let Type::Primitive(primitive) = &value_type
            && primitive.is_vector()
        {
            return self.lower_vector_literal(state, *primitive, fields, expression);
        }
        // Типизированный литерал `uint8{200}`: одно значение, в IR это просто оно.
        if let Type::Primitive(primitive) = &value_type
            && !primitive.is_vector()
        {
            let Some(field) = fields.first() else {
                return unsupported(expression.span, "an empty typed literal");
            };
            return self.lower_expression(state, &field.value);
        }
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
        let field_index = |name: &str| {
            declared
                .iter()
                .position(|info| info.name.as_deref() == Some(name))
        };
        for (position, field) in fields.iter().enumerate() {
            let index = match &field.name {
                Some(name) => field_index(&name.text).unwrap_or(position),
                None => {
                    // Сокращение `Point{x, y}`: проверка типов записала поле на месте значения.
                    let location = name_resolution::Location {
                        file: state.file,
                        span: field.value.span,
                    };
                    match self.typed.field_targets.get(&location) {
                        Some((_, name)) => field_index(name).unwrap_or(position),
                        None => position,
                    }
                }
            };
            let lowered = self.lower_expression(state, &field.value)?;
            if index < values.len() {
                values[index] = Some(lowered);
            }
        }
        // Ненаписанные поля со значением по умолчанию: константа из файла структуры.
        for (index, slot) in values.iter_mut().enumerate() {
            if slot.is_none()
                && let Some(name) = declared[index].name.clone()
                && let Some((file, default)) =
                    self.typed.field_defaults.get(&(*symbol, name)).cloned()
            {
                let saved_file = state.file;
                state.file = file;
                let value = self.lower_expression(state, &default)?;
                state.file = saved_file;
                *slot = Some(value);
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

    /// `vector3_float32{x: 1.0, y: 2.0, z: 3.0}`: числа вычисляются в порядке записи и
    /// встают на места своих компонентов.
    fn lower_vector_literal(
        &mut self,
        state: &mut FunctionState,
        primitive: Primitive,
        fields: &[Argument],
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        let components = primitive.vector_components();
        let mut lanes: Vec<Option<ValueId>> = vec![None; components.len()];
        for field in fields {
            let lane = field.name.as_ref().and_then(|name| {
                components
                    .iter()
                    .position(|component| *component == name.text)
            });
            let value = self.lower_expression(state, &field.value)?;
            if let Some(lane) = lane {
                lanes[lane] = Some(value);
            }
        }
        let Some(lanes) = lanes.into_iter().collect::<Option<Vec<ValueId>>>() else {
            return unsupported(expression.span, "a vector with missing numbers");
        };
        let vector_type = IrType::Vector(components.len() as u8);
        Ok(self.append(state, Operation::MakeVector { lanes }, vector_type))
    }

    // ----- Вызовы -----

    /// Вызов. Тексты со значениями в аргументах (`builder.Append($"…{x}…")`) живут во временной
    /// памяти только во время вызова: перед аргументами запоминается место, после вызова
    /// память возвращается к нему. Выход из функции посреди аргументов (`try`) возвращает её
    /// в конце функции (`FunctionState::temporary_mark`).
    fn lower_call(
        &mut self,
        state: &mut FunctionState,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        let has_temporary = arguments.iter().any(|argument| {
            self.typed.temporary_texts.contains(&Location {
                file: state.file,
                span: argument.value.span,
            })
        });
        if !has_temporary {
            return self.lower_call_here(state, callee, arguments, expression);
        }
        let mark = self.append(
            state,
            Operation::TextTemporaryMark,
            IrType::Integer(IntegerType::INDEX),
        );
        let result = self.lower_call_here(state, callee, arguments, expression)?;
        if !state.builder.is_current_terminated() {
            self.append(
                state,
                Operation::TextTemporaryRelease { mark },
                IrType::Unit,
            );
        }
        Ok(result)
    }

    fn lower_call_here(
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
        // `controller.controllerStatus.Read()`: обращение к регистру устройства.
        if let Some(value) = self.lower_register_call(state, callee, arguments)? {
            return Ok(value);
        }
        let result_type = self.expression_ir_type(state, expression)?;
        // `less(a, b)`, `this.compare(a, b)`: вызов функции-значения.
        if !self.typed.call_targets.contains_key(&location)
            && let Type::Function(function) = self.expression_type(state, callee)
        {
            let mut lowered_arguments = Vec::new();
            for (argument, (passing, _)) in arguments.iter().zip(&function.parameters) {
                lowered_arguments.push(self.lower_argument(state, &argument.value, *passing)?);
            }
            // Специализация под захватывающую лямбду: вызов через параметр-функцию — прямой
            // вызов поднятой лямбды с захваченными значениями (без косвенного вызова).
            if let Some(specialization) = &state.lambda_call
                && let Some(Resolution::Reference(symbol)) =
                    self.resolution(state.file, callee.span)
                && *symbol == specialization.parameter
            {
                lowered_arguments.extend(specialization.values.iter().copied());
                return Ok(self.append(
                    state,
                    Operation::Call {
                        function: specialization.function,
                        arguments: lowered_arguments,
                    },
                    result_type,
                ));
            }
            let callee_value = match &callee.kind {
                ExpressionKind::Member { object, member }
                    if self.resolution(state.file, member.span).is_none() =>
                {
                    self.lower_field_read(state, object, member, callee)?
                }
                _ => self.lower_expression(state, callee)?,
            };
            return Ok(self.append(
                state,
                Operation::CallIndirect {
                    callee: callee_value,
                    arguments: lowered_arguments,
                },
                result_type,
            ));
        }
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
        // `shape.Area()` у `dynamic Shape`: вызов через адрес из значения.
        if let SymbolKind::Method { owner } = self.program.symbol(target).kind
            && self.program.symbol(owner).kind == SymbolKind::Contract
            && let ExpressionKind::Member { object, .. } = &callee.kind
            && let Type::Dynamic(contract) = self.expression_type(state, object)
        {
            return self.lower_dynamic_call(
                state,
                contract,
                target,
                object,
                arguments,
                expression,
                result_type,
            );
        }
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
        let (function, lowered_arguments) =
            self.lower_call_parts(state, target, callee, arguments, expression)?;
        Ok(self.append(
            state,
            Operation::Call {
                function,
                arguments: lowered_arguments,
            },
            result_type,
        ))
    }

    /// Вызываемая функция (копия обобщённой — для типов этого вызова) и вычисленные
    /// аргументы в порядке параметров. Сам вызов не создаётся: его делает `lower_call`
    /// или блок `parallel`.
    pub(crate) fn lower_call_parts(
        &mut self,
        state: &mut FunctionState,
        target: SymbolId,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
    ) -> LoweringResult<(FunctionId, Vec<ValueId>)> {
        let location = Location {
            file: state.file,
            span: expression.span,
        };
        // Значения параметров типа вызова — в терминах текущей копии.
        let mut substitution = Substitution::new();
        if let Some(recorded) = self.typed.call_type_arguments.get(&location) {
            for (parameter, argument) in recorded {
                substitution.insert(*parameter, substitute(argument, &state.substitution));
            }
        }
        // Вызов через контракт (`shape.Area()` при `<Shape T>`): в этой копии `T` уже
        // известен, поэтому вызывается метод самого типа — без косвенного вызова.
        let mut target = target;
        if let SymbolKind::Method { owner } = self.program.symbol(target).kind
            && self.program.symbol(owner).kind == SymbolKind::Contract
        {
            let ExpressionKind::Member { object, .. } = &callee.kind else {
                return unsupported(callee.span, "a contract method without a value");
            };
            let Type::Named {
                symbol: concrete,
                arguments: concrete_arguments,
            } = self.expression_type(state, object)
            else {
                return unsupported(callee.span, "a contract method of an unknown type");
            };
            let method_name = &self.program.symbol(target).name;
            let Some(&implementation) = self
                .program
                .methods
                .get(&concrete)
                .and_then(|methods| methods.get(method_name))
            else {
                return unsupported(callee.span, "a type without the contract's method");
            };
            // Свои параметры типа метода (`Pick<T>`) — по порядку: `T` контракта становится
            // `T` реализации.
            let mut method_substitution = Substitution::new();
            if let (Some(wanted), Some(written)) = (
                self.typed.functions.get(&target),
                self.typed.functions.get(&implementation),
            ) {
                for (wanted, written) in wanted
                    .explicit_parameters
                    .iter()
                    .zip(&written.explicit_parameters)
                {
                    if let Some(argument) = substitution.get(wanted) {
                        method_substitution.insert(*written, argument.clone());
                    }
                }
            }
            target = implementation;
            substitution = method_substitution;
            for (index, argument) in concrete_arguments.into_iter().enumerate() {
                substitution.insert(
                    type_checking::TypeParameter {
                        owner: concrete,
                        index,
                    },
                    argument,
                );
            }
        }
        let Some(signature) = self.typed.functions.get(&target).cloned() else {
            return unsupported(expression.span, "a call of an unknown function");
        };
        let ordered = order_arguments(arguments, &signature.parameters);
        // Захватывающая лямбда аргументом: вызываемый разворачивается под неё — своя копия
        // функции, захваченные переменные передаются скрытыми параметрами, вызовы через
        // параметр-функцию становятся прямыми вызовами поднятой лямбды.
        let mut lambda_position = None;
        let mut forwarded = false;
        for (position, argument) in ordered.iter().enumerate() {
            let Some(argument) = argument else { continue };
            let is_capturing_lambda = match &argument.value.kind {
                ExpressionKind::Lambda { .. } => self
                    .typed
                    .lambda_captures
                    .get(&Location {
                        file: state.file,
                        span: argument.value.span,
                    })
                    .is_some_and(|captures| !captures.is_empty()),
                // Передача своего параметра-функции дальше (`SortBy` → `SiftDownBy`):
                // получатель разворачивается под ту же лямбду с теми же захватами.
                ExpressionKind::Name(name) => {
                    state.lambda_call.as_ref().is_some_and(|specialization| {
                        self.symbol_at(state.file, name.span) == Some(specialization.parameter)
                    })
                }
                _ => false,
            };
            if is_capturing_lambda {
                if lambda_position.is_some() {
                    return unsupported(
                        argument.value.span,
                        "two capturing lambdas in one call are not supported yet",
                    );
                }
                lambda_position = Some(position);
                forwarded = matches!(argument.value.kind, ExpressionKind::Name(_));
            }
        }
        let mut specialization = None;
        let function = if let Some(position) = lambda_position {
            let argument = ordered[position].expect("позиция лямбды найдена среди аргументов");
            if self.program.symbol(target).kind == SymbolKind::Task {
                return unsupported(
                    argument.value.span,
                    "a capturing lambda as a task argument is not supported yet",
                );
            }
            let (lambda_function, captures, forwarded_values) = if forwarded {
                let current = state
                    .lambda_call
                    .as_ref()
                    .expect("передаётся параметр текущей специализации");
                (
                    current.function,
                    current.captures.clone(),
                    Some(current.values.clone()),
                )
            } else {
                let ExpressionKind::Lambda { parameters, body } = &argument.value.kind else {
                    unreachable!("позиция лямбды указывает на лямбду");
                };
                let Type::Function(function_type) = self.expression_type(state, &argument.value)
                else {
                    return unsupported(argument.value.span, "a lambda without a function type");
                };
                let location = Location {
                    file: state.file,
                    span: argument.value.span,
                };
                let captured_variables = self
                    .typed
                    .lambda_captures
                    .get(&location)
                    .cloned()
                    .unwrap_or_default();
                // Типы захваченного — в контексте этой копии вызывающего.
                let captures: Vec<LambdaCapture> = captured_variables
                    .iter()
                    .map(|captured| {
                        let capture_type = self
                            .typed
                            .local_types
                            .get(&captured.symbol)
                            .cloned()
                            .unwrap_or(Type::Error);
                        LambdaCapture {
                            symbol: captured.symbol,
                            value_type: substitute(&capture_type, &state.substitution),
                            is_mutated: captured.is_mutated,
                        }
                    })
                    .collect();
                let lambda_function = self.lower_lambda_function(
                    state.file,
                    parameters,
                    body,
                    &function_type,
                    &captures,
                    &state.substitution,
                    argument.value.span,
                )?;
                (lambda_function, captures, None)
            };
            // Символ параметра-функции в объявлении вызываемого: вызовы через него в копии
            // станут прямыми вызовами поднятой лямбды.
            let Some(&(declaration_file, declaration)) = self.functions.get(&target) else {
                return unsupported(expression.span, "a call of an unknown function");
            };
            let Some(parameter) = declaration.parameters.get(position) else {
                return unsupported(argument.value.span, "a lambda for an unknown parameter");
            };
            let Some(parameter_symbol) = self.symbol_at(declaration_file, parameter.name.span)
            else {
                return unsupported(argument.value.span, "a lambda for an unknown parameter");
            };
            let function = self.request_function_with_lambda(
                target,
                &substitution,
                parameter_symbol,
                lambda_function,
                &captures,
            )?;
            specialization = Some((lambda_function, captures, forwarded_values));
            function
        } else {
            self.request_function(target, &substitution)
        };

        let mut lowered_arguments = Vec::new();
        if let Some((passing, _)) = &signature.receiver {
            let ExpressionKind::Member { object, .. } = &callee.kind else {
                return unsupported(callee.span, "a method call without a value");
            };
            lowered_arguments.push(self.lower_argument(state, object, *passing)?);
        }
        let mut capture_values = Vec::new();
        for (position, (argument, parameter)) in
            ordered.into_iter().zip(&signature.parameters).enumerate()
        {
            let Some(argument) = argument else {
                return unsupported(expression.span, "a call with a missing argument");
            };
            if Some(position) == lambda_position
                && let Some((lambda_function, captures, forwarded_values)) = &specialization
            {
                // Место параметра-функции занимает адрес поднятой лямбды (вызовы через
                // параметр в копии прямые); захваченные значения читаются на месте аргумента
                // (при пробросе это уже скрытые параметры текущей копии).
                let value_type = self.function_value_type(*lambda_function);
                lowered_arguments.push(self.append(
                    state,
                    Operation::FunctionAddress {
                        function: *lambda_function,
                    },
                    value_type,
                ));
                match forwarded_values {
                    Some(values) => capture_values.extend(values.iter().copied()),
                    None => {
                        for capture in captures {
                            // Изменяемое — указателем на место вызывающего: изменение доедет.
                            let value = if capture.is_mutated {
                                match state.locals.get(&capture.symbol) {
                                    Some(Local::Pointer(pointer)) => *pointer,
                                    _ => {
                                        return unsupported(
                                            argument.value.span,
                                            "a changed capture without a place in memory",
                                        );
                                    }
                                }
                            } else {
                                self.read_local(state, capture.symbol, argument.value.span)?
                            };
                            capture_values.push(value);
                        }
                    }
                }
                continue;
            }
            lowered_arguments.push(self.lower_argument(
                state,
                &argument.value,
                parameter.passing,
            )?);
        }
        lowered_arguments.extend(capture_values);
        Ok((function, lowered_arguments))
    }

    /// `exclusive` — указатель на место, остальное — значение.
    pub(crate) fn lower_argument(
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

    /// `Hash.Of(value)`: отпечаток `u64`. Целое перемешивается (финал splitmix64), текст —
    /// FNV-1a по байтам, структура — поля по очереди, вариант — номер и его данные. Только
    /// сложения, сдвиги и умножения — ответ одинаков в интерпретаторе и машинном коде.
    fn lower_hash(
        &mut self,
        state: &mut FunctionState,
        value: ValueId,
        value_type: &IrType,
        span: Span,
    ) -> LoweringResult<ValueId> {
        let word = IrType::Integer(IntegerType::INDEX);
        match value_type {
            IrType::Integer(integer) => {
                let wide = if *integer == IntegerType::INDEX {
                    value
                } else {
                    self.append(
                        state,
                        Operation::Convert {
                            value,
                            mode: ConversionMode::Wrapping,
                        },
                        word.clone(),
                    )
                };
                Ok(self.mix_hash(state, wide))
            }
            IrType::Boolean => {
                let join = state.builder.create_block();
                let result = state.builder.add_block_parameter(join, word.clone());
                let when_true = state.builder.create_block();
                let when_false = state.builder.create_block();
                state.builder.branch(value, when_true, when_false, join);
                for (block, number) in [(when_true, 1), (when_false, 2)] {
                    state.builder.switch_to(block);
                    let constant = self.constant(state, Constant::Integer(number), word.clone());
                    let mixed = self.mix_hash(state, constant);
                    state.builder.jump(join, vec![mixed]);
                }
                state.builder.switch_to(join);
                Ok(result)
            }
            IrType::Text => Ok(self.append(state, Operation::TextHash { text: value }, word)),
            IrType::Struct(layout) => {
                let field_types: Vec<IrType> = self.module.structs[layout.0]
                    .fields
                    .iter()
                    .map(|(_, field_type)| field_type.clone())
                    .collect();
                let mut hash = self.constant(state, Constant::Integer(0x5175_0f1c), word.clone());
                for (field, field_type) in field_types.iter().enumerate() {
                    let part = self.append(
                        state,
                        Operation::ExtractField { value, field },
                        field_type.clone(),
                    );
                    let part_hash = self.lower_hash(state, part, field_type, span)?;
                    hash = self.combine_hashes(state, hash, part_hash);
                }
                Ok(hash)
            }
            IrType::Enum(layout) => {
                let tag = self.append(
                    state,
                    Operation::VariantTag { value },
                    IrType::Integer(IntegerType::TAG),
                );
                let tag_hash =
                    self.lower_hash(state, tag, &IrType::Integer(IntegerType::TAG), span)?;
                let variants: Vec<Vec<IrType>> = self.module.enums[layout.0]
                    .variants
                    .iter()
                    .map(|variant| variant.payload.clone())
                    .collect();
                if variants.iter().all(Vec::is_empty) {
                    return Ok(tag_hash);
                }
                let mut chain = self.chain_start(Some(word.clone()));
                for (variant, payload) in variants.iter().enumerate() {
                    if payload.is_empty() {
                        continue;
                    }
                    let number = self.constant(
                        state,
                        Constant::Integer(variant as i128),
                        IrType::Integer(IntegerType::TAG),
                    );
                    let is_this = self.append(
                        state,
                        Operation::Compare {
                            comparison: Comparison::Equal,
                            left: tag,
                            right: number,
                        },
                        IrType::Boolean,
                    );
                    self.chain_case(state, &mut chain, is_this);
                    let mut hash = tag_hash;
                    for (field, field_type) in payload.iter().enumerate() {
                        let part = self.append(
                            state,
                            Operation::ExtractVariantField {
                                value,
                                variant,
                                field,
                            },
                            field_type.clone(),
                        );
                        let part_hash = self.lower_hash(state, part, field_type, span)?;
                        hash = self.combine_hashes(state, hash, part_hash);
                    }
                    self.chain_case_end(state, &chain, Some(hash));
                }
                Ok(self
                    .chain_finish(state, chain, Some(tag_hash))
                    .unwrap_or(tag_hash))
            }
            _ => unsupported(span, "`Hash.Of` of this type"),
        }
    }

    /// Следующий отпечаток цепочки: `mix(previous · 31 + part)` по модулю 2⁶⁴.
    fn combine_hashes(
        &mut self,
        state: &mut FunctionState,
        previous: ValueId,
        part: ValueId,
    ) -> ValueId {
        let word = IrType::Integer(IntegerType::INDEX);
        let factor = self.constant(state, Constant::Integer(31), word.clone());
        let scaled = self.wrapping(state, BinaryOperator::Multiply, previous, factor);
        let sum = self.wrapping(state, BinaryOperator::Add, scaled, part);
        self.mix_hash(state, sum)
    }

    /// Финал splitmix64: каждый бит входа влияет на все биты выхода.
    fn mix_hash(&mut self, state: &mut FunctionState, value: ValueId) -> ValueId {
        let word = IrType::Integer(IntegerType::INDEX);
        let mut current = value;
        for (shift, multiplier) in [
            (30, Some(0xbf58_476d_1ce4_e5b9_u64)),
            (27, Some(0x94d0_49bb_1331_11eb_u64)),
            (31, None),
        ] {
            let amount = self.constant(state, Constant::Integer(shift), word.clone());
            let shifted = self.wrapping(state, BinaryOperator::ShiftRight, current, amount);
            current = self.wrapping(state, BinaryOperator::BitwiseXor, current, shifted);
            if let Some(multiplier) = multiplier {
                let factor = self.constant(
                    state,
                    Constant::Integer(i128::from(multiplier)),
                    word.clone(),
                );
                current = self.wrapping(state, BinaryOperator::Multiply, current, factor);
            }
        }
        current
    }

    fn wrapping(
        &mut self,
        state: &mut FunctionState,
        operator: BinaryOperator,
        left: ValueId,
        right: ValueId,
    ) -> ValueId {
        self.append(
            state,
            Operation::Binary {
                operator,
                mode: ArithmeticMode::Wrapping,
                left,
                right,
            },
            IrType::Integer(IntegerType::INDEX),
        )
    }

    /// `frame.NewAtomic(initial)`: ячейка — массив из одного элемента в регионе; значение
    /// `Atomic<T>` — адрес этого элемента.
    fn lower_new_atomic(
        &mut self,
        state: &mut FunctionState,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let (ExpressionKind::Member { object, .. }, [initial]) = (&callee.kind, arguments) else {
            return unsupported(callee.span, "`NewAtomic` without a region or a value");
        };
        let IrType::Enum(atomic_result) = result_type else {
            return unsupported(expression.span, "`NewAtomic` without a `Result`");
        };
        let Type::Named {
            arguments: result_arguments,
            ..
        } = self.expression_type(state, expression)
        else {
            return unsupported(expression.span, "`NewAtomic` without a `Result`");
        };
        let (
            Some(Type::Named {
                arguments: cell_arguments,
                ..
            }),
            Some(memory_error),
        ) = (
            result_arguments.first().cloned(),
            result_arguments.get(1).cloned(),
        )
        else {
            return unsupported(expression.span, "`NewAtomic` of an unknown type");
        };
        let initial = self.lower_expression(state, &initial.value)?;
        self.allocate_cell(
            state,
            object,
            initial,
            &cell_arguments[0],
            memory_error,
            atomic_result,
            expression.span,
            &mut |_, _, cell| Ok(cell),
        )
    }

    /// `counter.Load()`, `counter.AddWrapping(1)`, `flag.ExchangeIfEqual(false, true)`.
    fn lower_atomic_method(
        &mut self,
        state: &mut FunctionState,
        name: &str,
        callee: &Expression,
        arguments: &[Argument],
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        use intermediate_representation::{AtomicOperation, MemoryOrdering};
        let ExpressionKind::Member { object, .. } = &callee.kind else {
            return unsupported(callee.span, "an atomic operation without a cell");
        };
        let pointer = self.lower_expression(state, object)?;
        let mut values = Vec::new();
        for argument in arguments {
            values.push(self.lower_expression(state, &argument.value)?);
        }
        let ordering = if name.ends_with("Acquire") {
            MemoryOrdering::Acquire
        } else if name.ends_with("Release") {
            MemoryOrdering::Release
        } else if name.ends_with("Relaxed") {
            MemoryOrdering::Relaxed
        } else {
            MemoryOrdering::SequentiallyConsistent
        };
        let base = name
            .trim_end_matches("Acquire")
            .trim_end_matches("Release")
            .trim_end_matches("Relaxed");
        let operation = match (base, values.as_slice()) {
            ("Load", []) => Operation::AtomicLoad { pointer, ordering },
            ("Store", [value]) => Operation::AtomicStore {
                pointer,
                value: *value,
                ordering,
            },
            ("Exchange" | "AddWrapping" | "SubtractWrapping", [value]) => Operation::AtomicUpdate {
                pointer,
                operation: match base {
                    "Exchange" => AtomicOperation::Exchange,
                    "AddWrapping" => AtomicOperation::WrappingAdd,
                    _ => AtomicOperation::WrappingSubtract,
                },
                value: *value,
                ordering,
            },
            ("ExchangeIfEqual", [expected, desired]) => Operation::AtomicCompareExchange {
                pointer,
                expected: *expected,
                desired: *desired,
            },
            _ => return unsupported(callee.span, format!("`{name}` with wrong values")),
        };
        Ok(self.append(state, operation, result_type))
    }

    /// `Test.Expect(condition)` и `Test.ExpectEqual(actual, expected)`: если ожидание не
    /// сбылось — строка «файл:строка: ...» в вывод и `trap ExpectationFailed`.
    fn lower_expectation(
        &mut self,
        state: &mut FunctionState,
        method_name: &str,
        arguments: &[Argument],
        expression: &Expression,
    ) -> LoweringResult<()> {
        let (holds, shown) = match (method_name, arguments) {
            ("Expect", [condition]) => (self.lower_expression(state, &condition.value)?, None),
            ("ExpectEqual", [actual, expected]) => {
                let actual = self.lower_expression(state, &actual.value)?;
                let expected = self.lower_expression(state, &expected.value)?;
                let holds = self.append(
                    state,
                    Operation::Compare {
                        comparison: Comparison::Equal,
                        left: actual,
                        right: expected,
                    },
                    IrType::Boolean,
                );
                (holds, Some((actual, expected)))
            }
            _ => {
                return unsupported(
                    expression.span,
                    format!("`Test.{method_name}` with wrong values"),
                );
            }
        };
        let failed_block = state.builder.create_block();
        let continue_block = state.builder.create_block();
        state
            .builder
            .branch(holds, continue_block, failed_block, continue_block);
        state.builder.switch_to(failed_block);
        let source_file = self.files[state.file.0].source_file;
        let position = source_file.locate(expression.span.start);
        let print_text = |lowerer: &mut Self, state: &mut FunctionState, text: String| {
            let value = lowerer.constant(state, Constant::Text(text), IrType::Text);
            lowerer.append(
                state,
                Operation::Print {
                    value: Some(value),
                    fraction_digits: None,
                    newline: false,
                },
                IrType::Unit,
            );
        };
        let place = format!(
            "{}:{}: `Test.{method_name}` failed",
            source_file.name(),
            position.line
        );
        match shown {
            None => print_text(self, state, place),
            Some((actual, expected)) => {
                print_text(self, state, format!("{place}: expected "));
                self.append(
                    state,
                    Operation::Print {
                        value: Some(expected),
                        fraction_digits: None,
                        newline: false,
                    },
                    IrType::Unit,
                );
                print_text(self, state, ", found ".to_string());
                self.append(
                    state,
                    Operation::Print {
                        value: Some(actual),
                        fraction_digits: None,
                        newline: false,
                    },
                    IrType::Unit,
                );
            }
        }
        self.append(
            state,
            Operation::Print {
                value: None,
                fraction_digits: None,
                newline: true,
            },
            IrType::Unit,
        );
        state.builder.terminate(Terminator::Trap(
            intermediate_representation::TrapCode::ExpectationFailed,
        ));
        state.builder.switch_to(continue_block);
        Ok(())
    }

    /// `Trace.Hit()` и `Trace.Value(label, value)`: отладочные отметки (`flick trace`).
    /// Одна команда IR; интерпретатор записывает её, машинный код игнорирует.
    fn lower_trace(
        &mut self,
        state: &mut FunctionState,
        method_name: &str,
        arguments: &[Argument],
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        let (label, value) = match (method_name, arguments) {
            ("Hit", []) => (
                self.constant(state, Constant::Text(String::new()), IrType::Text),
                None,
            ),
            ("Value", [label, value]) => (
                self.lower_expression(state, &label.value)?,
                Some(self.lower_expression(state, &value.value)?),
            ),
            _ => {
                return unsupported(
                    expression.span,
                    format!("`Trace.{method_name}` with wrong values"),
                );
            }
        };
        Ok(self.append(state, Operation::Trace { label, value }, IrType::Unit))
    }

    /// `int64.From(x)`, `int8.FromChecked(x)`, `count.AddWrapping(1)` и другие встроенные методы.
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
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && self.program.symbol(owner).name == "Test"
        {
            self.lower_expectation(state, &name, arguments, expression)?;
            return Ok(self.constant(state, Constant::Unit, IrType::Unit));
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && self.program.symbol(owner).name == "Trace"
        {
            return self.lower_trace(state, &name, arguments, expression);
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && matches!(
                self.program.symbol(owner).name.as_str(),
                "Gpu"
                    | "GpuArray"
                    | "GpuArrayAtomic"
                    | "GroupValues"
                    | "GpuTexture"
                    | "GpuTextureFloat"
                    | "GpuDepthBuffer"
            )
        {
            let owner_name = self.program.symbol(owner).name.clone();
            return self.lower_gpu_method(
                state,
                &owner_name,
                &name,
                callee,
                arguments,
                expression,
                result_type,
            );
        }
        if name == "NewArray" {
            return self.lower_new_array(state, callee, arguments, expression, result_type);
        }
        if name == "GrowArray" {
            return self.lower_grow_array(state, callee, arguments, expression, result_type);
        }
        if let Some((width, big_endian, is_write)) = type_checking::byte_method(&name)
            && let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && self.program.symbol(owner).name == "Array"
        {
            let ExpressionKind::Member { object, .. } = &callee.kind else {
                return unsupported(expression.span, format!("`{name}` without bytes"));
            };
            let array = self.lower_expression(state, object)?;
            let Some(at) = arguments.first() else {
                return unsupported(expression.span, format!("`{name}` without a number"));
            };
            let index = self.lower_expression(state, &at.value)?;
            if is_write {
                let Some(value) = arguments.get(1) else {
                    return unsupported(expression.span, format!("`{name}` without a value"));
                };
                let value = self.lower_expression(state, &value.value)?;
                self.append(
                    state,
                    Operation::WriteBytes {
                        array,
                        index,
                        value,
                        width,
                        big_endian,
                    },
                    IrType::Unit,
                );
                return Ok(self.constant(state, Constant::Unit, IrType::Unit));
            }
            return Ok(self.append(
                state,
                Operation::ReadBytes {
                    array,
                    index,
                    width,
                    big_endian,
                },
                result_type,
            ));
        }
        if name == "Take"
            && let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && self.program.symbol(owner).name == "Array"
        {
            return self.lower_array_take(state, callee, arguments, expression, result_type);
        }
        if name == "NewColumns" {
            return self.lower_new_columns(state, callee, arguments, expression, result_type);
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && self.program.symbol(owner).name == "Hash"
        {
            let [argument] = arguments else {
                return unsupported(expression.span, "`Hash.Of` without a value");
            };
            let value = self.lower_expression(state, &argument.value)?;
            let value_type = state.builder.value_type(value).clone();
            return self.lower_hash(state, value, &value_type, expression.span);
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && matches!(
                self.program.symbol(owner).name.as_str(),
                "Option" | "Result"
            )
        {
            return self.lower_option_method(state, &name, callee, arguments, result_type);
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && Some(owner) == self.text_symbol
        {
            let ExpressionKind::Member { object, .. } = &callee.kind else {
                return unsupported(callee.span, format!("`{name}` without a text"));
            };
            let text = self.lower_expression(state, object)?;
            if name == "Part" {
                let ordered = order_arguments(
                    arguments,
                    &[
                        type_checking::FieldInfo::new(Some("start".to_string()), Type::Error),
                        type_checking::FieldInfo::new(Some("end".to_string()), Type::Error),
                    ],
                );
                let (Some(start), Some(end)) = (ordered[0], ordered[1]) else {
                    return unsupported(expression.span, "`Part` without its bounds");
                };
                let start = self.lower_expression(state, &start.value)?;
                let end = self.lower_expression(state, &end.value)?;
                return Ok(self.append(
                    state,
                    Operation::TextPart { text, start, end },
                    result_type,
                ));
            }
            return Ok(match name.as_str() {
                "Bytes" => self.append(state, Operation::TextBytes { text }, result_type),
                // Символы — тот же текст; `for` раскладывает его на коды Unicode.
                _ => text,
            });
        }
        if name == "NewPartition" {
            let (ExpressionKind::Member { object, .. }, [capacity]) = (&callee.kind, arguments)
            else {
                return unsupported(callee.span, "`NewPartition` without a region or a capacity");
            };
            let IrType::Enum(result) = result_type else {
                return unsupported(expression.span, "`NewPartition` without a `Result`");
            };
            let region = self.lower_expression(state, object)?;
            let capacity = self.lower_expression(state, &capacity.value)?;
            return Ok(self.append(
                state,
                Operation::RegionPartition {
                    region,
                    capacity,
                    result,
                },
                result_type,
            ));
        }
        if matches!(name.as_str(), "ReadFile" | "ReadFileText" | "ReadFolder") {
            let (ExpressionKind::Member { object, .. }, [path]) = (&callee.kind, arguments) else {
                return unsupported(callee.span, "reading a file without a region or a path");
            };
            let IrType::Enum(result) = result_type else {
                return unsupported(expression.span, "reading a file without a `Result`");
            };
            let region = self.lower_expression(state, object)?;
            let path = self.lower_expression(state, &path.value)?;
            return Ok(self.append(
                state,
                Operation::FileRead {
                    region,
                    path,
                    contents: match name.as_str() {
                        "ReadFileText" => FileContents::Text,
                        "ReadFolder" => FileContents::Folder,
                        _ => FileContents::Bytes,
                    },
                    result,
                },
                result_type,
            ));
        }
        if name == "TextFromBytes" {
            let (ExpressionKind::Member { object, .. }, [bytes]) = (&callee.kind, arguments) else {
                return unsupported(callee.span, "`TextFromBytes` without a region or bytes");
            };
            let IrType::Enum(result) = result_type else {
                return unsupported(expression.span, "`TextFromBytes` without a `Result`");
            };
            let region = self.lower_expression(state, object)?;
            let bytes = self.lower_expression(state, &bytes.value)?;
            return Ok(self.append(
                state,
                Operation::TextFromBytes {
                    region,
                    bytes,
                    result,
                },
                result_type,
            ));
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && self.program.symbol(owner).name == "RegionDma"
        {
            return self.lower_dma_method(state, &name, callee, arguments, expression, result_type);
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && self.program.symbol(owner).name == "Port"
        {
            let mut values = Vec::new();
            for argument in arguments {
                values.push(self.lower_expression(state, &argument.value)?);
            }
            return match (name.as_str(), values.as_slice()) {
                ("Read", [port]) => {
                    Ok(self.append(state, Operation::PortRead { port: *port }, result_type))
                }
                ("Write", [port, value]) => {
                    self.append(
                        state,
                        Operation::PortWrite {
                            port: *port,
                            value: *value,
                        },
                        IrType::Unit,
                    );
                    Ok(self.constant(state, Constant::Unit, IrType::Unit))
                }
                _ => unsupported(expression.span, format!("`Port.{name}`")),
            };
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && matches!(self.program.symbol(owner).name.as_str(), "File" | "Clock")
        {
            let mut values = Vec::new();
            for argument in arguments {
                values.push(self.lower_expression(state, &argument.value)?);
            }
            let result_layout = match &result_type {
                IrType::Enum(layout) => Some(*layout),
                _ => None,
            };
            let operation = match (name.as_str(), values.as_slice(), result_layout) {
                ("Write" | "WriteText", [path, data], Some(result)) => Operation::FileWrite {
                    path: *path,
                    data: *data,
                    result,
                },
                ("Exists" | "IsFolder", [path], _) => Operation::FileExists {
                    path: *path,
                    folder: name == "IsFolder",
                },
                ("Delete" | "CreateFolder" | "DeleteFolder", [path], Some(result)) => {
                    Operation::FileChange {
                        change: match name.as_str() {
                            "CreateFolder" => FileChange::CreateFolder,
                            "DeleteFolder" => FileChange::DeleteFolder,
                            _ => FileChange::Delete,
                        },
                        path: *path,
                        other: None,
                        result,
                    }
                }
                ("Rename", [path, other], Some(result)) => Operation::FileChange {
                    change: FileChange::Rename,
                    path: *path,
                    other: Some(*other),
                    result,
                },
                ("Nanoseconds", [], _) => Operation::ClockRead {
                    reading: ClockReading::Monotonic,
                },
                ("UnixNanoseconds", [], _) => Operation::ClockRead {
                    reading: ClockReading::Unix,
                },
                ("LocalOffsetSeconds", [], _) => Operation::ClockRead {
                    reading: ClockReading::LocalOffset,
                },
                ("Sleep", [microseconds], _) => {
                    self.append(
                        state,
                        Operation::ClockSleep {
                            microseconds: *microseconds,
                        },
                        IrType::Unit,
                    );
                    return Ok(self.constant(state, Constant::Unit, IrType::Unit));
                }
                _ => return unsupported(expression.span, format!("`{name}` of files or time")),
            };
            return Ok(self.append(state, operation, result_type));
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && self.program.symbol(owner).name == "Screen"
        {
            return self.lower_screen_method(state, &name, arguments, expression, result_type);
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && self.program.symbol(owner).name == "Gamepad"
        {
            return self.lower_gamepad_method(state, &name, arguments, expression, result_type);
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && self.program.symbol(owner).name == "Network"
        {
            return self.lower_network_method(state, &name, arguments, expression, result_type);
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && self.program.symbol(owner).name == "AudioOutput"
        {
            return self.lower_audio_output_method(
                state,
                &name,
                arguments,
                expression,
                result_type,
            );
        }
        if name == "NewDynamic" {
            return self.lower_new_dynamic(state, callee, arguments, expression, result_type);
        }
        if name == "NewAtomic" {
            return self.lower_new_atomic(state, callee, arguments, expression, result_type);
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).name == "Atomic"
        {
            return self.lower_atomic_method(state, &name, callee, arguments, result_type);
        }
        if name == "CopyOf" {
            let (ExpressionKind::Member { object, .. }, [source]) = (&callee.kind, arguments)
            else {
                return unsupported(callee.span, "`CopyOf` without a region or an array");
            };
            let IrType::Enum(result) = result_type else {
                return unsupported(expression.span, "`CopyOf` without a `Result`");
            };
            let region = self.lower_expression(state, object)?;
            let array = self.lower_expression(state, &source.value)?;
            return Ok(self.append(
                state,
                Operation::RegionCopyArray {
                    region,
                    array,
                    result,
                },
                IrType::Enum(result),
            ));
        }
        if name == "Concatenate" || name == "TextOf" {
            let ExpressionKind::Member { object, .. } = &callee.kind else {
                return unsupported(callee.span, format!("`{name}` without a region"));
            };
            let IrType::Enum(result) = result_type else {
                return unsupported(expression.span, format!("`{name}` without a `Result`"));
            };
            let region = self.lower_expression(state, object)?;
            if name == "TextOf"
                && let [argument] = arguments
                && let ExpressionKind::TextTemplate(parts) = &argument.value.kind
            {
                let (values, fraction_digits) =
                    self.template_pieces(state, parts)?.into_iter().unzip();
                return Ok(self.append(
                    state,
                    Operation::TextFormat {
                        region,
                        values,
                        fraction_digits,
                        result,
                    },
                    result_type,
                ));
            }
            let mut values = Vec::new();
            for argument in arguments {
                values.push(self.lower_expression(state, &argument.value)?);
            }
            let operation = match (name.as_str(), values.as_slice()) {
                ("Concatenate", [first, second]) => Operation::TextConcatenate {
                    region,
                    first: *first,
                    second: *second,
                    result,
                },
                ("TextOf", [value]) => Operation::TextFormat {
                    region,
                    values: vec![*value],
                    fraction_digits: vec![None],
                    result,
                },
                _ => return unsupported(expression.span, format!("`{name}` with wrong values")),
            };
            return Ok(self.append(state, operation, result_type));
        }
        if name == "Parse" {
            let Some(argument) = arguments.first() else {
                return unsupported(expression.span, "`Parse` without a text");
            };
            let IrType::Enum(result) = result_type else {
                return unsupported(expression.span, "`Parse` without an `Option`");
            };
            let text = self.lower_expression(state, &argument.value)?;
            return Ok(self.append(state, Operation::TextParse { text, result }, result_type));
        }
        if (name == "Print" || name == "PrintLine")
            && let [argument] = arguments
            && let ExpressionKind::TextTemplate(parts) = &argument.value.kind
        {
            // `Console.Print($"Счёт: {score}")`: части по очереди, без памяти.
            let pieces = self.template_pieces(state, parts)?;
            let last = pieces.len().saturating_sub(1);
            for (position, (piece, fraction_digits)) in pieces.into_iter().enumerate() {
                self.append(
                    state,
                    Operation::Print {
                        value: Some(piece),
                        fraction_digits,
                        newline: name == "PrintLine" && position == last,
                    },
                    IrType::Unit,
                );
            }
            return Ok(self.constant(state, Constant::Unit, IrType::Unit));
        }
        if name == "PrintUtf8"
            && let [argument] = arguments
        {
            let bytes = self.lower_expression(state, &argument.value)?;
            self.append(
                state,
                Operation::Print {
                    value: Some(bytes),
                    fraction_digits: None,
                    newline: false,
                },
                IrType::Unit,
            );
            return Ok(self.constant(state, Constant::Unit, IrType::Unit));
        }
        if name == "Print" || name == "PrintLine" {
            match arguments.first() {
                Some(argument) => {
                    let value = self.lower_expression(state, &argument.value)?;
                    self.lower_print_value(state, value, None, name == "PrintLine")?;
                }
                None => {
                    self.append(
                        state,
                        Operation::Print {
                            value: None,
                            fraction_digits: None,
                            newline: true,
                        },
                        IrType::Unit,
                    );
                }
            }
            return Ok(self.constant(state, Constant::Unit, IrType::Unit));
        }
        if let SymbolKind::Method { owner } = self.program.symbol(method).kind
            && self.program.symbol(owner).location.is_none()
            && self.program.symbol(owner).name == "Benchmark"
        {
            let [argument] = arguments else {
                return unsupported(expression.span, "`Benchmark.Keep` without a value");
            };
            let value = self.lower_expression(state, &argument.value)?;
            self.append(state, Operation::KeepValue { value }, IrType::Unit);
            return Ok(self.constant(state, Constant::Unit, IrType::Unit));
        }
        if name == "WaitUntil" {
            return self.lower_wait_until(state, arguments, expression, result_type);
        }
        if name == "InterruptEntryAddress" {
            let [handler] = arguments else {
                return unsupported(
                    expression.span,
                    "`Processor.InterruptEntryAddress` without a handler",
                );
            };
            let entry = self.lower_expression(state, &handler.value)?;
            return Ok(self.append(
                state,
                Operation::InterruptEntryAddress { entry },
                result_type,
            ));
        }
        if matches!(
            name.as_str(),
            "ReadTimestampCounter" | "Pause" | "Features" | "MemoryBarrier"
        ) {
            let operation = match name.as_str() {
                "Pause" => Operation::PauseProcessor,
                "MemoryBarrier" => Operation::MemoryBarrier,
                "Features" => Operation::ProcessorFeatures,
                _ => Operation::ReadTimestampCounter,
            };
            return Ok(self.append(state, operation, result_type));
        }
        if name == "At" {
            // `NvmeControllerRegisters.At(address)`: регистры — это адрес начала их блока.
            let Some(address) = arguments.first() else {
                return unsupported(expression.span, "`At` without an address");
            };
            return self.lower_expression(state, &address.value);
        }
        if matches!(
            name.as_str(),
            "From" | "FromChecked" | "Filled" | "FromWrapping" | "FromNearest" | "FromBits"
        ) {
            // Методы, вызванные через тип: `int64.From(x)`, `vector3_float32.Filled(0.0)`.
            let Some(argument) = arguments.first() else {
                return unsupported(expression.span, format!("`{name}` without a value"));
            };
            let argument = self.lower_expression(state, &argument.value)?;
            let operation = match (name.as_str(), &result_type) {
                ("From", _) => Operation::Convert {
                    value: argument,
                    mode: ConversionMode::Exact,
                },
                ("FromWrapping", _) => Operation::Convert {
                    value: argument,
                    mode: ConversionMode::Wrapping,
                },
                ("FromNearest", _) => Operation::Convert {
                    value: argument,
                    mode: ConversionMode::Nearest,
                },
                ("FromBits", _) => Operation::Convert {
                    value: argument,
                    mode: ConversionMode::Bits,
                },
                ("FromChecked", IrType::Enum(layout)) => Operation::Convert {
                    value: argument,
                    mode: ConversionMode::Checked(*layout),
                },
                ("Filled", IrType::Vector(lanes)) => Operation::MakeVector {
                    lanes: vec![argument; usize::from(*lanes)],
                },
                _ => return unsupported(expression.span, format!("this use of `{name}`")),
            };
            return Ok(self.append(state, operation, result_type));
        }

        // Методы значения: сначала само значение, затем аргументы — в порядке записи.
        let ExpressionKind::Member { object, .. } = &callee.kind else {
            return unsupported(callee.span, format!("`{name}` without a value"));
        };
        let receiver = self.lower_expression(state, object)?;
        let receiver_type = state.builder.value_type(receiver).clone();
        let mut values = vec![receiver];
        for argument in arguments {
            values.push(self.lower_expression(state, &argument.value)?);
        }
        if name == "Bits" {
            return Ok(self.append(
                state,
                Operation::Convert {
                    value: receiver,
                    mode: ConversionMode::Bits,
                },
                result_type,
            ));
        }
        // Модуль целого: большее из `x` и `0 - x`. Вычитание проверяемое, поэтому у
        // наименьшего числа типа — та же остановка по переполнению, что у `-x`.
        if name == "Absolute" && matches!(receiver_type, IrType::Integer(_)) {
            let zero = self.constant(state, Constant::Integer(0), receiver_type.clone());
            let negated = self.append(
                state,
                Operation::Binary {
                    operator: BinaryOperator::Subtract,
                    mode: ArithmeticMode::Checked,
                    left: zero,
                    right: receiver,
                },
                receiver_type.clone(),
            );
            return Ok(self.append(
                state,
                Operation::Math {
                    function: MathFunction::Maximum,
                    arguments: vec![receiver, negated],
                },
                receiver_type,
            ));
        }
        let math = match name.as_str() {
            "SquareRoot" => Some(MathFunction::SquareRoot),
            "Absolute" => Some(MathFunction::Absolute),
            "Floor" => Some(MathFunction::Floor),
            "Ceiling" => Some(MathFunction::Ceiling),
            "Round" => Some(MathFunction::Round),
            "Truncate" => Some(MathFunction::Truncate),
            "Minimum" => Some(MathFunction::Minimum),
            "Maximum" => Some(MathFunction::Maximum),
            "Dot" => Some(MathFunction::Dot),
            "OnesCount" => Some(MathFunction::CountOnes),
            "LeadingZerosCount" => Some(MathFunction::LeadingZeros),
            "TrailingZerosCount" => Some(MathFunction::TrailingZeros),
            _ => None,
        };
        if let Some(function) = math {
            return Ok(self.append(
                state,
                Operation::Math {
                    function,
                    arguments: values,
                },
                result_type,
            ));
        }
        match (name.as_str(), &receiver_type) {
            // Длина: квадратный корень из скалярного произведения вектора на себя.
            ("Length", IrType::Vector(_)) => {
                let dot = self.append(
                    state,
                    Operation::Math {
                        function: MathFunction::Dot,
                        arguments: vec![receiver, receiver],
                    },
                    IrType::Float32,
                );
                return Ok(self.append(
                    state,
                    Operation::Math {
                        function: MathFunction::SquareRoot,
                        arguments: vec![dot],
                    },
                    IrType::Float32,
                ));
            }
            // Умножение на число: число размножается по всем местам вектора.
            ("Scaled", IrType::Vector(lanes)) => {
                let Some(&factor) = values.get(1) else {
                    return unsupported(expression.span, "`Scaled` without a factor");
                };
                let factors = self.append(
                    state,
                    Operation::MakeVector {
                        lanes: vec![factor; usize::from(*lanes)],
                    },
                    receiver_type.clone(),
                );
                return Ok(self.append(
                    state,
                    Operation::Binary {
                        operator: BinaryOperator::Multiply,
                        mode: ArithmeticMode::Checked,
                        left: receiver,
                        right: factors,
                    },
                    receiver_type,
                ));
            }
            _ => {}
        }

        let Some(&argument) = values.get(1) else {
            return unsupported(expression.span, format!("`{name}` without a value"));
        };
        let (operator, mode) = match name.as_str() {
            "AddWrapping" => (BinaryOperator::Add, ArithmeticMode::Wrapping),
            "SubtractWrapping" => (BinaryOperator::Subtract, ArithmeticMode::Wrapping),
            "MultiplyWrapping" => (BinaryOperator::Multiply, ArithmeticMode::Wrapping),
            "AddSaturating" => (BinaryOperator::Add, ArithmeticMode::Saturating),
            "SubtractSaturating" => (BinaryOperator::Subtract, ArithmeticMode::Saturating),
            "AddChecked" | "SubtractChecked" | "MultiplyChecked" => {
                let IrType::Enum(layout) = result_type else {
                    return unsupported(expression.span, "a checked operation without an `Option`");
                };
                let operator = match name.as_str() {
                    "AddChecked" => BinaryOperator::Add,
                    "SubtractChecked" => BinaryOperator::Subtract,
                    _ => BinaryOperator::Multiply,
                };
                (operator, ArithmeticMode::Optional(layout))
            }
            _ => return unsupported(expression.span, format!("the built-in method `{name}`")),
        };
        let result_type = if matches!(mode, ArithmeticMode::Optional(_)) {
            result_type
        } else {
            receiver_type
        };
        Ok(self.append(
            state,
            Operation::Binary {
                operator,
                mode,
                left: receiver,
                right: argument,
            },
            result_type,
        ))
    }
}

impl Lowerer<'_> {
    /// `found.IsSome()`, `IsNone()`, `IsOk()`, `IsError()` — сравнение номера варианта;
    /// `found.Or(fallback)` — развилка: значение варианта `Some`/`Ok` или запасное.
    fn lower_option_method(
        &mut self,
        state: &mut FunctionState,
        name: &str,
        callee: &Expression,
        arguments: &[Argument],
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let ExpressionKind::Member { object, .. } = &callee.kind else {
            return unsupported(callee.span, format!("`{name}` without a value"));
        };
        let value = self.lower_expression(state, object)?;
        let IrType::Enum(layout) = state.builder.value_type(value).clone() else {
            return unsupported(
                object.span,
                format!("`{name}` of a value that is not an enum"),
            );
        };
        let filled_variant = match self.module.enums[layout.0]
            .variants
            .iter()
            .position(|variant| variant.name == "Some" || variant.name == "Ok")
        {
            Some(variant) => variant,
            None => return unsupported(callee.span, format!("`{name}` of this value")),
        };
        let tag = self.append(
            state,
            Operation::VariantTag { value },
            IrType::Integer(IntegerType::TAG),
        );
        let filled_tag = self.constant(
            state,
            Constant::Integer(filled_variant as i128),
            IrType::Integer(IntegerType::TAG),
        );
        if name != "Or" {
            let comparison = if matches!(name, "IsSome" | "IsOk") {
                Comparison::Equal
            } else {
                Comparison::NotEqual
            };
            return Ok(self.append(
                state,
                Operation::Compare {
                    comparison,
                    left: tag,
                    right: filled_tag,
                },
                IrType::Boolean,
            ));
        }
        let [fallback] = arguments else {
            return unsupported(callee.span, "`Or` without a fallback");
        };
        let fallback = self.lower_expression(state, &fallback.value)?;
        let is_filled = self.append(
            state,
            Operation::Compare {
                comparison: Comparison::Equal,
                left: tag,
                right: filled_tag,
            },
            IrType::Boolean,
        );
        let filled_block = state.builder.create_block();
        let empty_block = state.builder.create_block();
        let join = state.builder.create_block();
        let result = state.builder.add_block_parameter(join, result_type.clone());
        state
            .builder
            .branch(is_filled, filled_block, empty_block, join);
        state.builder.switch_to(filled_block);
        let inner = self.append(
            state,
            Operation::ExtractVariantField {
                value,
                variant: filled_variant,
                field: 0,
            },
            result_type,
        );
        state.builder.jump(join, vec![inner]);
        state.builder.switch_to(empty_block);
        state.builder.jump(join, vec![fallback]);
        state.builder.switch_to(join);
        Ok(result)
    }

    /// `frame.GrowArray(array, count, filler)`: продлить массив на месте, если он — последнее
    /// выделение региона и места хватает; иначе `Error(RegionFull)` (вызывающий сам выделяет
    /// новый блок и копирует). Новые элементы — копии `filler`.
    fn lower_grow_array(
        &mut self,
        state: &mut FunctionState,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let ExpressionKind::Member { object, .. } = &callee.kind else {
            return unsupported(callee.span, "`GrowArray` without a region");
        };
        let IrType::Enum(result) = result_type else {
            return unsupported(expression.span, "`GrowArray` without a `Result`");
        };
        let region = self.lower_expression(state, object)?;
        let parameters = [
            type_checking::FieldInfo::new(Some("array".to_string()), Type::Error),
            type_checking::FieldInfo::new(Some("count".to_string()), Type::Error),
            type_checking::FieldInfo::new(Some("filler".to_string()), Type::Error),
        ];
        let ordered = order_arguments(arguments, &parameters);
        let (Some(array), Some(count), Some(filler)) = (ordered[0], ordered[1], ordered[2]) else {
            return unsupported(
                expression.span,
                "`GrowArray` without an array, a count or a filler",
            );
        };
        let array = self.lower_expression(state, &array.value)?;
        let count = self.lower_expression(state, &count.value)?;
        let initial = self.lower_expression(state, &filler.value)?;
        Ok(self.append(
            state,
            Operation::RegionGrowArray {
                region,
                array,
                count,
                initial,
                result,
            },
            IrType::Enum(result),
        ))
    }

    /// `frame.NewArray(count, initial)`: массив в регионе.
    fn lower_new_array(
        &mut self,
        state: &mut FunctionState,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let ExpressionKind::Member { object, .. } = &callee.kind else {
            return unsupported(callee.span, "`NewArray` without a region");
        };
        let IrType::Enum(result) = result_type else {
            return unsupported(expression.span, "`NewArray` without a `Result`");
        };
        let region = self.lower_expression(state, object)?;
        let parameters = [
            type_checking::FieldInfo::new(Some("count".to_string()), Type::Error),
            type_checking::FieldInfo::new(Some("initial".to_string()), Type::Error),
        ];
        let ordered = order_arguments(arguments, &parameters);
        let Some(count) = ordered[0] else {
            return unsupported(expression.span, "`NewArray` without a count");
        };
        let count = self.lower_expression(state, &count.value)?;
        let initial = if let Some(initial) = ordered[1] {
            self.lower_expression(state, &initial.value)?
        } else {
            // `NewArray<T>(count)` без заполнителя: нули типа `T`.
            let location = name_resolution::Location {
                file: state.file,
                span: expression.span,
            };
            if !self.typed.zero_filled_arrays.contains(&location) {
                return unsupported(expression.span, "`NewArray` with missing values");
            }
            let ok = self.result_variant(result, "Ok");
            let array_type = self.module.enums[result.0].variants[ok].payload[0].clone();
            let IrType::Array(element) = array_type else {
                return unsupported(expression.span, "`NewArray` without an array");
            };
            self.zero_value(state, &element, expression.span)?
        };
        Ok(self.append(
            state,
            Operation::RegionAllocateArray {
                region,
                count,
                initial,
                result,
            },
            IrType::Enum(result),
        ))
    }
}

/// Аргументы в порядке параметров: сначала позиционные, затем именованные.
pub(crate) fn order_arguments<'e>(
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

impl Lowerer<'_> {
    /// Части текста со значениями по порядку: непустые куски текста — постоянными, значения
    /// — вычисленными (`Console.Print` и `frame.TextOf` показывают каждое как обычно), у
    /// каждой — цифры после точки (`{time:2}`).
    fn template_pieces(
        &mut self,
        state: &mut FunctionState,
        parts: &[TemplatePart],
    ) -> LoweringResult<Vec<(ValueId, Option<u8>)>> {
        let mut pieces = Vec::new();
        for part in parts {
            match part {
                TemplatePart::Text(written) => {
                    let text = unescape(written);
                    if !text.is_empty() {
                        let constant = self.constant(state, Constant::Text(text), IrType::Text);
                        pieces.push((constant, None));
                    }
                }
                TemplatePart::Value {
                    value,
                    fraction_digits,
                } => {
                    let digits = fraction_digits
                        .as_ref()
                        .and_then(|digits| digits.text.replace('_', "").parse::<u8>().ok());
                    pieces.push((self.lower_expression(state, value)?, digits));
                }
            }
        }
        Ok(pieces)
    }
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

/// `start..end` (в скобках или без): индекс среза.
fn is_range(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::Binary {
            operator: syntax_tree::BinaryOperator::Range,
            ..
        } => true,
        ExpressionKind::Parenthesized(inner) => is_range(inner),
        _ => false,
    }
}

fn range_bounds(expression: &Expression) -> (&Expression, &Expression) {
    match &expression.kind {
        ExpressionKind::Binary { left, right, .. } => (left, right),
        ExpressionKind::Parenthesized(inner) => range_bounds(inner),
        _ => (expression, expression),
    }
}

/// Место в тексте для команд IR.
pub(crate) fn source_position(
    file: source_files::FileId,
    offset: usize,
) -> intermediate_representation::SourcePosition {
    intermediate_representation::SourcePosition {
        file: u32::try_from(file.0).unwrap_or(u32::MAX),
        offset: u32::try_from(offset).unwrap_or(u32::MAX),
    }
}
