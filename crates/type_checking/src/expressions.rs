//! Типы выражений.
//!
//! Проверка двусторонняя: в выражение передаётся ожидаемый тип (если он известен),
//! а обратно возвращается фактический. Ожидание нужно литералам (`uint8 x = 5`) и обобщениям
//! (`Option.None` там, где ожидается `Option<int32>`). Сама функция `check_expression`
//! о несовпадении с ожиданием не сообщает — это делает `check_expression_against`.

use diagnostics::codes;
use name_resolution::{Resolution, SymbolId, SymbolKind};
use source_files::Span;
use syntax_tree::{
    Argument, BinaryOperator, Expression, ExpressionKind, MatchArmBody, Name, StatementKind,
    TemplatePart, TypeReference, UnaryOperator,
};

use crate::checker::{Checker, FieldInfo};
use crate::literals::{parse_float32, parse_integer};
use crate::types::{Contract, Inference, Primitive, Type, TypeParameter};

/// Наибольшее целое, которое `float32` и `float64` хранят без потери точности.
const LARGEST_EXACT_FLOAT32_INTEGER: u128 = 1 << 24;
const LARGEST_EXACT_FLOAT64_INTEGER: u128 = 1 << 53;
/// Сколько цифр после точки можно попросить в `{time:2}`: `float64` точен до 17 значащих.
const MOST_FRACTION_DIGITS: u128 = 17;
/// Наибольшее целое, которое помещается в любой числовой тип (`int8`).
const SMALLEST_NUMBER_MAXIMUM: u128 = 127;

impl Checker<'_> {
    /// Тип выражения. Ожидаемый тип только подсказывает (литералам и обобщениям).
    pub(crate) fn check_expression(
        &mut self,
        expression: &Expression,
        expected: Option<&Type>,
    ) -> Type {
        let expression_type = self.check_expression_kind(expression, expected);
        let location = self.location(expression.span);
        self.expression_types
            .insert(location, expression_type.clone());
        expression_type
    }

    /// Проверяет, что выражение имеет нужный тип, и сообщает, если нет.
    pub(crate) fn check_expression_against(
        &mut self,
        expression: &Expression,
        expected: &Type,
    ) -> Type {
        let actual = self.check_expression(expression, Some(expected));
        if !actual.is_compatible_with(expected)
            && !self.note_widening(expression.span, &actual, expected)
        {
            self.report_type_mismatch(expression.span, expected, &actual);
        }
        actual
    }

    /// Неявное расширение без потерь: узкий примитив идёт в широкий примитив. Записывает
    /// целевой тип на месте выражения (lowering вставит `Convert Exact`). Не для `distinct`
    /// и не для вывода параметров типа — только конкретные примитивы.
    pub(crate) fn note_widening(&mut self, span: Span, actual: &Type, expected: &Type) -> bool {
        if let (Type::Primitive(from), Type::Primitive(to)) = (actual, expected)
            && from != to
            && from.converts_losslessly_to(*to)
        {
            self.widening_conversions.insert(self.location(span), *to);
            return true;
        }
        false
    }

    fn check_expression_kind(&mut self, expression: &Expression, expected: Option<&Type>) -> Type {
        match &expression.kind {
            ExpressionKind::IntegerLiteral(text) => {
                self.integer_literal(text, false, expected, expression.span)
            }
            ExpressionKind::FloatLiteral(text) => {
                self.float_literal(text, false, expected, expression.span)
            }
            ExpressionKind::StringLiteral(_) => self.text_type(),
            ExpressionKind::TextTemplate(parts) => {
                for part in parts {
                    let TemplatePart::Value {
                        value,
                        fraction_digits,
                    } = part
                    else {
                        continue;
                    };
                    let value_type = self.check_expression(value, None);
                    if !self.is_text_value(&value_type) {
                        let message = format!(
                            "a text shows numbers, `boolean`, `Text` and vectors, found `{}`",
                            self.describe(&value_type)
                        );
                        self.error(codes::INVALID_TEXT_VALUE, value.span, message, None);
                        continue;
                    }
                    let Some(digits) = fraction_digits else {
                        continue;
                    };
                    let is_fraction = self
                        .underlying_primitive(&value_type)
                        .is_some_and(|primitive| primitive.is_float() || primitive.is_vector());
                    if !is_fraction {
                        let message = format!(
                            "digits after the point are for fractions, but this is `{}`",
                            self.describe(&value_type)
                        );
                        self.error(
                            codes::INVALID_TEXT_VALUE,
                            digits.span,
                            message,
                            Some("remove `:` and the number".to_string()),
                        );
                    }
                    if parse_integer(&digits.text).is_none_or(|count| count > MOST_FRACTION_DIGITS)
                    {
                        self.error(
                            codes::INVALID_TEXT_VALUE,
                            digits.span,
                            format!(
                                "a text shows at most {MOST_FRACTION_DIGITS} digits after the point"
                            ),
                            None,
                        );
                    }
                }
                if self.template_allowed_at != Some(expression.span) {
                    self.error(codes::INVALID_TEXT_VALUE,
                        expression.span,
                        "a text with values has no memory of its own, so it is written only as an argument".to_string(),
                        Some(
                            "pass it to a `Text` parameter (`builder.Append($\"...\")`), print it (`Console.Print($\"...\")`) or make it in a region: `try frame.TextOf($\"...\")`"
                                .to_string(),
                        ),
                    );
                }
                self.text_type()
            }
            ExpressionKind::BooleanLiteral(_) => Type::boolean(),
            ExpressionKind::Name(name) => self.named_value(name, expected),
            ExpressionKind::Member { object, member } => self.member(object, member, expected),
            ExpressionKind::Call {
                callee,
                type_arguments,
                arguments,
            } => self.call(callee, type_arguments, arguments, expected, expression.span),
            ExpressionKind::Index { object, index } => {
                let object_type = self.check_expression(object, None);
                if object_type.is_error() {
                    self.check_expression(index, Some(&Type::index()));
                    return Type::Error;
                }
                if let Some(element) = self.gpu_array_element(&object_type) {
                    // Элементы массива видеокарты — по номеру `uint32`, и только в ядре или
                    // шейдере: на процессоре массив читают и пишут `Read`/`Write`.
                    self.check_expression_against(index, &Type::Primitive(Primitive::UInt32));
                    if !self.in_kernel && !self.in_shader {
                        self.error(
                            codes::GPU_CALL,
                            expression.span,
                            "elements of a `GpuArray` are indexed only inside a kernel or shader"
                                .to_string(),
                            Some(
                                "on the processor use `array.Read(i)` and `array.Write(i, value)`"
                                    .to_string(),
                            ),
                        );
                    }
                    return element;
                }
                // `values[i]`: значение потока номер `i` группы (`localIndex`).
                if let Some(element) = self.group_values_element(&object_type) {
                    self.check_expression_against(index, &Type::Primitive(Primitive::UInt32));
                    return element;
                }
                if self.gpu_atomic_array_element(&object_type).is_some() {
                    self.check_expression_against(index, &Type::Primitive(Primitive::UInt32));
                    self.error(
                        codes::GPU_CALL,
                        expression.span,
                        "elements of a `GpuArrayAtomic` change only through its atomic operations"
                            .to_string(),
                        Some("`counts.Load(i)`, `counts.AddWrapping(i, 1)`".to_string()),
                    );
                    return Type::Error;
                }
                // `particles[i]`: элемент, собранный из столбцов (`particles[i].position` —
                // только свой столбец).
                if let Some(element) = self.columns_element(&object_type) {
                    if is_range(index) {
                        let (start, end) = range_bounds(index);
                        self.check_expression_against(start, &Type::index());
                        self.check_expression_against(end, &Type::index());
                        self.error(
                            codes::INVALID_INDEX,
                            index.span,
                            "`Columns` has no slices".to_string(),
                            Some("slice one column: `particles.position[start..end]`".to_string()),
                        );
                        return Type::Error;
                    }
                    self.check_expression_against(index, &Type::index());
                    return element;
                }
                match self.array_element(&object_type) {
                    // `values[start..end]`: срез — ручка на часть тех же элементов.
                    Some(element) if is_range(index) => {
                        let (start, end) = range_bounds(index);
                        self.check_expression_against(start, &Type::index());
                        self.check_expression_against(end, &Type::index());
                        if self.is_resource(&element) {
                            // Срез — вторая ручка на те же элементы: у ресурса был бы второй
                            // владелец.
                            self.error(codes::INVALID_INDEX,
                                index.span,
                                "an array of resources has no slices: its elements would get a second owner".to_string(),
                                Some("pass the whole array, or take an element: `slots.Take(i)`".to_string()),
                            );
                            return Type::Error;
                        }
                        object_type
                    }
                    Some(element) => {
                        self.check_expression_against(index, &Type::index());
                        element
                    }
                    None => {
                        self.check_expression(index, None);
                        let message =
                            format!("`{}` cannot be indexed", self.describe(&object_type));
                        self.error(
                            codes::INVALID_INDEX,
                            object.span,
                            message,
                            Some("only an `Array` has elements `[...]`".to_string()),
                        );
                        Type::Error
                    }
                }
            }
            ExpressionKind::Unary { operator, operand } => {
                self.unary(*operator, operand, expected, expression.span)
            }
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => self.binary(*operator, left, right, expected, expression.span),
            ExpressionKind::Conditional {
                condition,
                when_true,
                when_false,
            } => self.conditional(condition, when_true, when_false, expected),
            ExpressionKind::Try(inner) => self.try_expression(inner, expected, expression.span),
            ExpressionKind::Parenthesized(inner) => self.check_expression(inner, expected),
            ExpressionKind::ValueLiteral {
                type_reference,
                fields,
            } => self.value_literal(type_reference, fields, expected, expression.span),
            ExpressionKind::Success(value) => {
                self.result_constructor(value.as_deref(), true, expected, expression.span)
            }
            ExpressionKind::Failure(value) => {
                self.result_constructor(Some(value), false, expected, expression.span)
            }
            ExpressionKind::Match(match_expression) => {
                self.check_match(match_expression, expected, false)
            }
            ExpressionKind::Lambda { parameters, body } => {
                self.lambda(parameters, body, expected, expression.span)
            }
            ExpressionKind::ArrayLiteral(elements) => {
                self.array_literal(elements, expected, expression.span)
            }
            ExpressionKind::This => match self.resolution(expression.span) {
                Some(Resolution::Reference(receiver)) => self
                    .local_types
                    .get(receiver)
                    .cloned()
                    .unwrap_or(Type::Error),
                _ => Type::Error,
            },
        }
    }

    /// Лямбда `(a, b) => тело`: типы параметров — из типа параметра-функции, куда она
    /// передаётся; тело проверяется как функция с этими параметрами и результатом. Захваченные
    /// имена тела уже разрешены анализом имён во внешние локальные; изменение захваченного
    /// в теле делает захват `exclusive` (указателем). Полный вывод эффектов и проверка памяти
    /// захвата — продолжение пакета 3.2.
    fn lambda(
        &mut self,
        parameters: &[syntax_tree::Name],
        body: &syntax_tree::LambdaBody,
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let function = match expected.map(|expected| self.underlying(expected)) {
            Some(Type::Function(function)) => function,
            _ => {
                self.error(
                    codes::INVALID_VALUE_LITERAL,
                    span,
                    "a lambda is only an argument to a function parameter".to_string(),
                    Some("pass it where a function is expected, for example `SortBy(values, (a, b) => a < b)`".to_string()),
                );
                return Type::Error;
            }
        };
        if function.parameters.len() != parameters.len() {
            self.error(
                codes::INVALID_VALUE_LITERAL,
                span,
                format!(
                    "the function takes {} parameter(s), but the lambda has {}",
                    function.parameters.len(),
                    parameters.len()
                ),
                None,
            );
            return Type::Error;
        }
        for (parameter, (passing, parameter_type)) in parameters.iter().zip(&function.parameters) {
            if let Some(symbol) = self.symbol_at(parameter.span) {
                self.local_types.insert(symbol, parameter_type.clone());
                self.local_access.insert(
                    symbol,
                    crate::statements::access_for_passing(
                        *passing,
                        crate::checker::ReadOnlyReason::SharedParameter,
                    ),
                );
            }
        }
        // Захват: свободные имена тела — внешние локальные (не параметры лямбды).
        let parameter_symbols: std::collections::HashSet<SymbolId> = parameters
            .iter()
            .filter_map(|parameter| self.symbol_at(parameter.span))
            .collect();
        let mut captures = Vec::new();
        match body {
            syntax_tree::LambdaBody::Expression(expression) => {
                self.collect_captures(expression, &parameter_symbols, &mut captures);
            }
            syntax_tree::LambdaBody::Block(block) => {
                self.collect_captures_block(block, &parameter_symbols, &mut captures);
            }
        }
        // Захваченное сохраняет доступ внешней переменной: изменение изменяемого (`var`,
        // `exclusive`) разрешено и делает захват указателем; изменение `let` — ошибка с её
        // причиной. Отметки изменений собирает `require_changeable` через кадр тела лямбды.
        self.lambda_capture_frames
            .push(captures.iter().map(|&symbol| (symbol, false)).collect());
        let saved_return = self.current_return_type.clone();
        self.current_return_type = function.return_type.clone();
        match body {
            syntax_tree::LambdaBody::Expression(expression) => {
                self.check_expression_against(expression, &function.return_type);
            }
            syntax_tree::LambdaBody::Block(block) => self.check_block(block),
        }
        self.current_return_type = saved_return;
        let frame = self
            .lambda_capture_frames
            .pop()
            .expect("кадр тела лямбды добавлен выше");
        let captured: Vec<crate::CapturedVariable> = captures
            .iter()
            .map(|&symbol| crate::CapturedVariable {
                symbol,
                is_mutated: frame.get(&symbol).copied().unwrap_or(false),
            })
            .collect();
        self.lambda_captures.insert(self.location(span), captured);
        expected.cloned().unwrap_or(Type::Error)
    }

    /// Свободные локальные имена выражения (захват лямбды): локальные символы вне `parameters`.
    fn collect_captures(
        &mut self,
        expression: &Expression,
        parameters: &std::collections::HashSet<SymbolId>,
        captures: &mut Vec<SymbolId>,
    ) {
        match &expression.kind {
            ExpressionKind::Name(name) => {
                if let Some(symbol) = self.symbol_at(name.span)
                    && self.symbol_kind(symbol).is_local()
                    && !parameters.contains(&symbol)
                    && !captures.contains(&symbol)
                {
                    captures.push(symbol);
                }
            }
            ExpressionKind::This => {
                if let Some(Resolution::Reference(symbol)) = self.resolution(expression.span)
                    && !parameters.contains(symbol)
                    && !captures.contains(symbol)
                {
                    captures.push(*symbol);
                }
            }
            ExpressionKind::Member { object, .. } => {
                self.collect_captures(object, parameters, captures);
            }
            ExpressionKind::Index { object, index } => {
                self.collect_captures(object, parameters, captures);
                self.collect_captures(index, parameters, captures);
            }
            ExpressionKind::Call {
                callee, arguments, ..
            } => {
                self.collect_captures(callee, parameters, captures);
                for argument in arguments {
                    self.collect_captures(&argument.value, parameters, captures);
                }
            }
            ExpressionKind::Unary { operand, .. } => {
                self.collect_captures(operand, parameters, captures);
            }
            ExpressionKind::Binary { left, right, .. } => {
                self.collect_captures(left, parameters, captures);
                self.collect_captures(right, parameters, captures);
            }
            ExpressionKind::Conditional {
                condition,
                when_true,
                when_false,
            } => {
                self.collect_captures(condition, parameters, captures);
                self.collect_captures(when_true, parameters, captures);
                self.collect_captures(when_false, parameters, captures);
            }
            ExpressionKind::Try(inner) | ExpressionKind::Parenthesized(inner) => {
                self.collect_captures(inner, parameters, captures);
            }
            ExpressionKind::ValueLiteral { fields, .. } => {
                for field in fields {
                    self.collect_captures(&field.value, parameters, captures);
                }
            }
            ExpressionKind::Success(value) => {
                if let Some(value) = value {
                    self.collect_captures(value, parameters, captures);
                }
            }
            ExpressionKind::Failure(value) => {
                self.collect_captures(value, parameters, captures);
            }
            ExpressionKind::ArrayLiteral(elements) => {
                for element in elements {
                    self.collect_captures(element, parameters, captures);
                }
            }
            ExpressionKind::TextTemplate(parts) => {
                for value in ExpressionKind::template_values(parts) {
                    self.collect_captures(value, parameters, captures);
                }
            }
            ExpressionKind::Match(match_expression) => {
                for scrutinee in &match_expression.scrutinees {
                    self.collect_captures(scrutinee, parameters, captures);
                }
                for arm in &match_expression.arms {
                    if let Some(guard) = &arm.guard {
                        self.collect_captures(guard, parameters, captures);
                    }
                    match &arm.body {
                        MatchArmBody::Expression(expression) => {
                            self.collect_captures(expression, parameters, captures);
                        }
                        MatchArmBody::Block(block) => {
                            self.collect_captures_block(block, parameters, captures);
                        }
                    }
                }
            }
            ExpressionKind::Lambda {
                parameters: inner_parameters,
                body,
            } => {
                // Параметры вложенной лямбды — её собственные, не захват внешней.
                let mut inside = parameters.clone();
                for parameter in inner_parameters {
                    if let Some(symbol) = self.symbol_at(parameter.span) {
                        inside.insert(symbol);
                    }
                }
                match body.as_ref() {
                    syntax_tree::LambdaBody::Expression(expression) => {
                        self.collect_captures(expression, &inside, captures);
                    }
                    syntax_tree::LambdaBody::Block(block) => {
                        self.collect_captures_block(block, &inside, captures);
                    }
                }
            }
            ExpressionKind::IntegerLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::StringLiteral(_)
            | ExpressionKind::BooleanLiteral(_) => {}
        }
    }

    /// Захват в блоке тела лямбды: локальные объявления блока — не захват.
    fn collect_captures_block(
        &mut self,
        block: &syntax_tree::Block,
        parameters: &std::collections::HashSet<SymbolId>,
        captures: &mut Vec<SymbolId>,
    ) {
        let mut inside = parameters.clone();
        for statement in &block.statements {
            match &statement.kind {
                StatementKind::VariableDeclaration(declaration) => {
                    self.collect_captures(&declaration.initializer, &inside, captures);
                    if let Some(symbol) = self.symbol_at(declaration.name.span) {
                        inside.insert(symbol);
                    }
                }
                StatementKind::Assignment { target, value, .. } => {
                    self.collect_captures(target, &inside, captures);
                    self.collect_captures(value, &inside, captures);
                }
                StatementKind::Expression(expression) => {
                    self.collect_captures(expression, &inside, captures);
                }
                StatementKind::If(if_statement) => {
                    self.collect_captures(&if_statement.condition, &inside, captures);
                    self.collect_captures_block(&if_statement.then_block, &inside, captures);
                    match &if_statement.else_branch {
                        Some(syntax_tree::ElseBranch::Block(block)) => {
                            self.collect_captures_block(block, &inside, captures);
                        }
                        Some(syntax_tree::ElseBranch::If(inner)) => {
                            self.collect_captures(&inner.condition, &inside, captures);
                            self.collect_captures_block(&inner.then_block, &inside, captures);
                        }
                        None => {}
                    }
                }
                StatementKind::For(for_statement) => {
                    self.collect_captures(&for_statement.iterable, &inside, captures);
                    let mut body_inside = inside.clone();
                    if let Some(symbol) = self.symbol_at(for_statement.variable.name.span) {
                        body_inside.insert(symbol);
                    }
                    self.collect_captures_block(&for_statement.body, &body_inside, captures);
                }
                StatementKind::While(while_statement) => {
                    self.collect_captures(&while_statement.condition, &inside, captures);
                    self.collect_captures_block(&while_statement.body, &inside, captures);
                }
                StatementKind::Loop(block)
                | StatementKind::Hardware(block)
                | StatementKind::Parallel(block) => {
                    self.collect_captures_block(block, &inside, captures);
                }
                StatementKind::Region(region) => {
                    self.collect_captures_block(&region.body, &inside, captures);
                }
                StatementKind::Return(Some(expression)) => {
                    self.collect_captures(expression, &inside, captures);
                }
                _ => {}
            }
        }
    }

    // ----- Литералы -----

    /// `[a, b, c]`: постоянная таблица `Array<T>`. Тип элементов — из ожидаемого типа или
    /// по первому элементу. Элементы должны быть известны при компиляции.
    fn array_literal(
        &mut self,
        elements: &[Expression],
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let Some(array) = self.library.array else {
            return Type::Error;
        };
        let mut element_type = expected.and_then(|expected| self.array_element(expected));
        for element in elements {
            let actual = match &element_type {
                Some(element_type) => self.check_expression_against(element, &element_type.clone()),
                None => {
                    let actual = self.check_expression(element, None);
                    element_type = Some(actual.clone());
                    actual
                }
            };
            if !actual.is_error() && !self.is_known_at_compile_time(element) {
                self.error(codes::ARRAY_LITERAL,
                    element.span,
                    "an element of `[...]` must be known at compile time".to_string(),
                    Some(
                        "use literals and constants, or declare a `constant` that calls `compile_time` functions; for changing data use `frame.NewArray(count, initial)`"
                            .to_string(),
                    ),
                );
            }
        }
        let Some(element_type) = element_type else {
            self.error(
                codes::CANNOT_INFER_TYPE,
                span,
                "the element type of `[]` is unknown".to_string(),
                Some("write the type: `Array<int32> empty = []`".to_string()),
            );
            return Type::Error;
        };
        Type::Named {
            symbol: array,
            arguments: vec![element_type],
        }
    }

    /// Известно ли значение при компиляции: литералы, константы, варианты перечислений,
    /// действия над ними, структуры, векторы и таблицы из них.
    pub(crate) fn is_known_at_compile_time(&self, expression: &Expression) -> bool {
        let is_constant_name = |span: Span| {
            matches!(
                self.resolution(span),
                Some(Resolution::Reference(symbol))
                    if matches!(
                        self.symbol_kind(*symbol),
                        SymbolKind::Constant | SymbolKind::EnumVariant { .. }
                    )
            )
        };
        match &expression.kind {
            ExpressionKind::IntegerLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::StringLiteral(_)
            | ExpressionKind::BooleanLiteral(_) => true,
            ExpressionKind::TextTemplate(_) => false,
            ExpressionKind::Name(name) => is_constant_name(name.span),
            ExpressionKind::Member { member, .. } => is_constant_name(member.span),
            ExpressionKind::Parenthesized(inner) => self.is_known_at_compile_time(inner),
            ExpressionKind::Unary { operand, .. } => self.is_known_at_compile_time(operand),
            ExpressionKind::Binary { left, right, .. } => {
                self.is_known_at_compile_time(left) && self.is_known_at_compile_time(right)
            }
            ExpressionKind::Conditional {
                condition,
                when_true,
                when_false,
            } => {
                self.is_known_at_compile_time(condition)
                    && self.is_known_at_compile_time(when_true)
                    && self.is_known_at_compile_time(when_false)
            }
            ExpressionKind::ValueLiteral { fields, .. } => fields
                .iter()
                .all(|field| self.is_known_at_compile_time(&field.value)),
            ExpressionKind::ArrayLiteral(elements) => elements
                .iter()
                .all(|element| self.is_known_at_compile_time(element)),
            ExpressionKind::Call {
                callee, arguments, ..
            } => {
                let constructor = match &callee.kind {
                    ExpressionKind::Name(name) => Some(name.span),
                    ExpressionKind::Member { member, .. } => Some(member.span),
                    _ => None,
                };
                // Вызов функции — только в константе: её значение считает компилятор.
                let callable = |kind: SymbolKind| {
                    matches!(kind, SymbolKind::EnumVariant { .. })
                        || (self.is_in_constant
                            && matches!(kind, SymbolKind::Function | SymbolKind::Method { .. }))
                };
                constructor.is_some_and(|span| {
                    matches!(
                        self.resolution(span),
                        Some(Resolution::Reference(symbol)) if callable(self.symbol_kind(*symbol))
                    )
                }) && arguments
                    .iter()
                    .all(|argument| self.is_known_at_compile_time(&argument.value))
            }
            _ => false,
        }
    }

    fn integer_literal(
        &mut self,
        text: &str,
        is_negative: bool,
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let written = if is_negative {
            format!("-{text}")
        } else {
            text.to_string()
        };
        let Some(magnitude) = parse_integer(text) else {
            self.error(
                codes::NUMBER_OUT_OF_RANGE,
                span,
                format!("`{written}` is too large for any integer type"),
                None,
            );
            return Type::Error;
        };

        // `first + 1` при `<Number T>`: литерал становится `T`, если помещается в любой
        // числовой тип (`int8` и `uint8` — самые узкие), то есть от 0 до 127. Проверка одна
        // на обобщённый код, а не на каждую подстановку.
        if let Some(parameter) = expected
            && matches!(parameter, Type::Parameter(_))
            && self.parameter_has(parameter, Contract::Number)
        {
            if is_negative || magnitude > SMALLEST_NUMBER_MAXIMUM {
                let message = format!(
                    "`{written}` may not fit in `{}`, which can be any number type",
                    self.describe(parameter)
                );
                self.error(codes::NUMBER_OUT_OF_RANGE,
                    span,
                    message,
                    Some(format!(
                        "a number in generic code must fit every number type: from 0 to {SMALLEST_NUMBER_MAXIMUM}"
                    )),
                );
            }
            return parameter.clone();
        }

        // Литерал принимает ожидаемый тип, если это число. Иначе — `int32`.
        let target = expected
            .filter(|expected| self.is_numeric(expected))
            .cloned()
            .unwrap_or(Type::Primitive(Primitive::Int32));
        let Some(primitive) = self.underlying_primitive(&target) else {
            return target;
        };

        if primitive.is_float() {
            let largest_exact = if primitive == Primitive::Float32 {
                LARGEST_EXACT_FLOAT32_INTEGER
            } else {
                LARGEST_EXACT_FLOAT64_INTEGER
            };
            if magnitude > largest_exact {
                let message = format!(
                    "`{written}` cannot be stored exactly in `{}`",
                    self.describe(&target)
                );
                self.error(
                    codes::NUMBER_OUT_OF_RANGE,
                    span,
                    message,
                    Some("write it as a fraction, for example `16777216.0`".to_string()),
                );
            }
            return target;
        }

        if let Some((minimum, maximum)) = primitive.integer_range() {
            let value = i128::try_from(magnitude).unwrap_or(i128::MAX);
            let value = if is_negative { -value } else { value };
            if value < minimum || value > maximum {
                let message = format!("`{written}` does not fit in `{}`", self.describe(&target));
                let help = format!(
                    "`{}` holds values from {minimum} to {maximum}",
                    primitive.name()
                );
                self.error(codes::NUMBER_OUT_OF_RANGE, span, message, Some(help));
            }
        }
        target
    }

    fn float_literal(
        &mut self,
        text: &str,
        is_negative: bool,
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        if let Some(parameter) = expected
            && matches!(parameter, Type::Parameter(_))
            && self.parameter_has(parameter, Contract::Number)
        {
            let written = if is_negative {
                format!("-{text}")
            } else {
                text.to_string()
            };
            let message = format!(
                "`{written}` is a fraction, but `{}` can be an integer type",
                self.describe(parameter)
            );
            self.error(codes::NUMBER_OUT_OF_RANGE,
                span,
                message,
                Some("generic code takes only whole numbers from 0 to 127; pass the fraction as a `T` parameter".to_string()),
            );
            return parameter.clone();
        }
        let target = expected
            .filter(|expected| {
                self.underlying_primitive(expected)
                    .is_some_and(Primitive::is_float)
            })
            .cloned()
            .unwrap_or(Type::Primitive(Primitive::Float32));
        // Слишком большое — то, что округляется до бесконечности: `3.4028235e38` — это
        // наибольший `float32`, хотя записанное число чуть больше него.
        if let Some(value) = parse_float32(text)
            && self.underlying_primitive(&target) == Some(Primitive::Float32)
            && value.is_infinite()
        {
            let written = if is_negative {
                format!("-{text}")
            } else {
                text.to_string()
            };
            self.error(
                codes::NUMBER_OUT_OF_RANGE,
                span,
                format!("`{written}` is too large for `float32`"),
                None,
            );
        }
        target
    }

    // ----- Имена -----

    /// Значение, названное именем или путём: переменная, константа, вариант без данных.
    fn named_value(&mut self, name: &Name, expected: Option<&Type>) -> Type {
        let Some(Resolution::Reference(symbol)) = self.resolution(name.span) else {
            return Type::Error;
        };
        let symbol = *symbol;
        if let Some((_, inner)) = self
            .lent_regions
            .iter()
            .rev()
            .find(|(lent, _)| *lent == symbol)
            .cloned()
        {
            self.error(codes::VALUE_LENT,
                name.span,
                format!(
                    "`{}` is lent to the region `{inner}` until the end of its block",
                    name.text
                ),
                Some(format!(
                    "allocate in `{inner}`: what is allocated there is returned to `{}` when the block ends",
                    name.text
                )),
            );
        }
        match self.symbol_kind(symbol) {
            SymbolKind::Parameter
            | SymbolKind::Variable { .. }
            | SymbolKind::LoopVariable
            | SymbolKind::PatternBinding
            | SymbolKind::Region => self
                .local_types
                .get(&symbol)
                .cloned()
                .unwrap_or(Type::Error),
            SymbolKind::Constant => self
                .constant_types
                .get(&symbol)
                .cloned()
                .unwrap_or(Type::Error),
            SymbolKind::EnumVariant { enumeration } => {
                self.variant_value(symbol, enumeration, expected, name.span)
            }
            SymbolKind::Receiver => self
                .local_types
                .get(&symbol)
                .cloned()
                .unwrap_or(Type::Error),
            SymbolKind::Function | SymbolKind::Method { .. } => {
                self.function_value(symbol, name.span, expected)
            }
            SymbolKind::Task => {
                let function_name = self.symbol_name(symbol);
                self.error(
                    codes::WRONG_KIND_OF_NAME,
                    name.span,
                    format!("`{function_name}` is a function, not a value"),
                    Some(format!("call it: `{function_name}(...)`")),
                );
                Type::Error
            }
            kind if kind.is_type() => {
                let type_name = self.symbol_name(symbol);
                self.error(
                    codes::WRONG_KIND_OF_NAME,
                    name.span,
                    format!("`{type_name}` is a type, not a value"),
                    None,
                );
                Type::Error
            }
            _ => Type::Error,
        }
    }

    /// `IsLess` без вызова: функция как значение. Обобщённая функция берёт параметры типа
    /// из ожидаемого типа (`function int32(int32, int32) pick = Max`).
    fn function_value(&mut self, symbol: SymbolId, span: Span, expected: Option<&Type>) -> Type {
        let name = self.symbol_name(symbol);
        let Some(signature) = self.functions.get(&symbol).cloned() else {
            return Type::Error;
        };
        let is_contract_method = matches!(self.symbol_kind(symbol),
            SymbolKind::Method { owner } if self.symbol_kind(owner) == SymbolKind::Contract);
        if signature.receiver.is_some() || is_contract_method {
            self.error(
                codes::INVALID_FUNCTION_VALUE,
                span,
                format!("`{name}` works on a value (`this`), so it cannot be a function value"),
                Some(
                    "write a function that takes the value as a parameter and calls the method"
                        .to_string(),
                ),
            );
            return Type::Error;
        }
        let effects = self
            .function_effects
            .get(&symbol)
            .copied()
            .unwrap_or_default();
        let own_type = Type::Function(Box::new(crate::types::FunctionType {
            effects,
            parameters: signature
                .parameters
                .iter()
                .map(|parameter| {
                    (
                        crate::types::normalized_passing(parameter.passing),
                        parameter.field_type.clone(),
                    )
                })
                .collect(),
            return_type: signature.return_type.clone(),
        }));
        let expected_function = match expected {
            Some(Type::Function(function)) => Some(function.as_ref().clone()),
            _ => None,
        };
        let mut value_type = own_type.clone();
        if !signature.inferred_parameters.is_empty() {
            let mut inference = Inference::new(signature.inferred_parameters.clone());
            let solved = expected.is_some_and(|expected| inference.unify(&own_type, expected))
                && inference.unknown_parameters().is_empty();
            if !solved {
                self.error(codes::INVALID_FUNCTION_VALUE,
                    span,
                    format!("the types of generic function `{name}` are not known here"),
                    Some(format!(
                        "give the value a function type: `function int32(int32, int32) choose = {name}`"
                    )),
                );
                return Type::Error;
            }
            let values: Vec<(TypeParameter, Type)> = signature
                .inferred_parameters
                .iter()
                .map(|parameter| (*parameter, inference.apply(&Type::Parameter(*parameter))))
                .collect();
            self.check_contracts(&values, span, name);
            let location = self.location(span);
            self.call_type_arguments.insert(location, values);
            value_type = inference.apply(&own_type);
        }
        // Эффекты функции должны подходить к эффектам значения.
        if let Some(target) = expected_function
            && let Type::Function(function) = &value_type
            && function.parameters.len() == target.parameters.len()
        {
            if !effects.fits(target.effects) {
                let reason = if effects.interrupt_handler != target.effects.interrupt_handler {
                    if effects.interrupt_handler {
                        format!(
                            "`{name}` is an interrupt handler, so the function value must be `interrupt_handler`"
                        )
                    } else {
                        format!(
                            "`{name}` is not an interrupt handler, but the function value must be"
                        )
                    }
                } else if target.effects.realtime && !effects.realtime {
                    format!("`{name}` is not `realtime`, but the function value must be")
                } else if effects.may_block && !target.effects.may_block {
                    format!("`{name}` may block, so the function value must be `may_block`")
                } else {
                    format!(
                        "`{name}` touches hardware, so the function value must be `touches_hardware`"
                    )
                };
                self.error(codes::INVALID_FUNCTION_VALUE, span, reason, None);
                return Type::Error;
            }
            let mut adjusted = function.as_ref().clone();
            adjusted.effects = target.effects;
            value_type = Type::Function(Box::new(adjusted));
        }
        value_type
    }

    /// Вариант без данных как значение: `InputEvent.WindowLostFocus`, `Option.None`.
    fn variant_value(
        &mut self,
        variant: SymbolId,
        enumeration: SymbolId,
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let has_payload = self
            .variant_info(enumeration, variant)
            .is_some_and(|info| !info.payload.is_empty());
        let variant_name = self.symbol_name(variant);
        if has_payload {
            self.error(
                codes::VARIANT_DATA,
                span,
                format!("variant `{variant_name}` carries data"),
                Some(format!("create it with its values: `{variant_name}(...)`")),
            );
            return Type::Error;
        }

        let parameter_count = self
            .type_parameter_counts
            .get(&enumeration)
            .copied()
            .unwrap_or(0);
        if parameter_count == 0 {
            return Type::Named {
                symbol: enumeration,
                arguments: Vec::new(),
            };
        }
        match expected {
            Some(expected @ Type::Named { symbol, .. }) if *symbol == enumeration => {
                expected.clone()
            }
            _ => {
                let enumeration_name = self.symbol_name(enumeration);
                self.error(codes::CANNOT_INFER_TYPE,
                    span,
                    format!("the type arguments of `{enumeration_name}` cannot be inferred here"),
                    Some(format!(
                        "state the type where the value goes, for example `{enumeration_name}<int32> value = {enumeration_name}.{variant_name}`"
                    )),
                );
                Type::Error
            }
        }
    }

    pub(crate) fn variant_info(
        &self,
        enumeration: SymbolId,
        variant: SymbolId,
    ) -> Option<&crate::checker::VariantInfo> {
        self.enum_variants
            .get(&enumeration)?
            .iter()
            .find(|info| info.symbol == variant)
    }

    /// `object.member`: путь к объявлению (`engine.math.Pi`, `InputEvent.WindowLostFocus`)
    /// или поле значения (`state.buttons`).
    fn member(&mut self, object: &Expression, member: &Name, expected: Option<&Type>) -> Type {
        match self.resolution(member.span) {
            Some(Resolution::Reference(_)) => return self.named_value(member, expected),
            Some(Resolution::ModulePath(_)) => return Type::Error,
            _ => {}
        }
        if let Some(type_symbol) = self.referenced_type(object) {
            let type_name = self.symbol_name(type_symbol);
            self.error(
                codes::UNKNOWN_MEMBER,
                member.span,
                format!("`{type_name}` has no member `{}`", member.text),
                None,
            );
            return Type::Error;
        }
        let object_type = self.check_expression(object, None);
        self.field_type(&object_type, member)
    }

    /// Символ типа, если выражение — это имя типа (`int64` в `int64.From`).
    pub(crate) fn referenced_type(&self, expression: &Expression) -> Option<SymbolId> {
        let symbol = self.referenced_symbol(expression)?;
        self.symbol_kind(symbol).is_type().then_some(symbol)
    }

    /// Символ, который называет выражение-имя или выражение-путь.
    pub(crate) fn referenced_symbol(&self, expression: &Expression) -> Option<SymbolId> {
        let name = match &expression.kind {
            ExpressionKind::Name(name) => name,
            ExpressionKind::Member { member, .. } => member,
            _ => return None,
        };
        match self.resolution(name.span)? {
            Resolution::Reference(symbol) => Some(*symbol),
            _ => None,
        }
    }

    /// Тип поля `member` значения типа `object_type`.
    pub(crate) fn field_type(&mut self, object_type: &Type, member: &Name) -> Type {
        let underlying = self.underlying(object_type);
        if let Some(block) = self.device_registers_block(&underlying) {
            return self.register_used_as_value(block, member);
        }
        match &underlying {
            Type::Error => return Type::Error,
            Type::RegisterValue { block, register } => {
                return self.register_value_field(*block, *register, member);
            }
            Type::Named { symbol, arguments } => {
                if let Some(fields) = self.struct_fields.get(symbol) {
                    if let Some(field) = fields
                        .iter()
                        .find(|field| field.name.as_deref() == Some(member.text.as_str()))
                    {
                        let field_type = field.field_type.substitute(*symbol, arguments);
                        self.check_field_visibility(*symbol, member);
                        self.field_targets
                            .insert(self.location(member.span), (*symbol, member.text.clone()));
                        return field_type;
                    }
                    let names: Vec<String> = fields
                        .iter()
                        .filter_map(|field| field.name.clone())
                        .collect();
                    self.report_unknown_member(object_type, member, &names);
                    return Type::Error;
                }
                if Some(*symbol) == self.library.array && member.text == "count" {
                    return Type::index();
                }
                // `particles.count` — элементов; `particles.position` — столбец поля:
                // `Array` тех же данных, без копии.
                if Some(*symbol) == self.library.columns && arguments.len() == 1 {
                    if member.text == "count" {
                        return Type::index();
                    }
                    if let Type::Named {
                        symbol: element,
                        arguments: element_arguments,
                    } = &arguments[0]
                        && let Some(field) = self.struct_fields.get(element).and_then(|fields| {
                            fields
                                .iter()
                                .find(|field| field.name.as_deref() == Some(member.text.as_str()))
                        })
                    {
                        let field_type = field.field_type.substitute(*element, element_arguments);
                        self.check_field_visibility(*element, member);
                        return Type::Named {
                            symbol: self.library.array.unwrap_or(*symbol),
                            arguments: vec![field_type],
                        };
                    }
                }
                // Длина текста — в байтах UTF-8 (русская буква — 2 байта), поэтому имя прямое.
                if Some(*symbol) == self.library.text && member.text == "byteCount" {
                    return Type::index();
                }
            }
            Type::Primitive(primitive)
                if primitive
                    .vector_components()
                    .contains(&member.text.as_str()) =>
            {
                return Type::Primitive(Primitive::Float32);
            }
            _ => {}
        }
        self.report_unknown_member(object_type, member, &[]);
        Type::Error
    }

    /// Закрытое поле видно только в модуле, где объявлена структура: так структура
    /// хранит свои правила (например, `count` очереди меняют только её методы).
    fn check_field_visibility(&mut self, structure: SymbolId, member: &Name) {
        if !self
            .private_fields
            .contains(&(structure, member.text.clone()))
            || self.is_own_module(structure)
        {
            return;
        }
        let type_name = self.symbol_name(structure);
        let module_path = self.module_path_of(structure);
        self.error(codes::NOT_PUBLIC,
            member.span,
            format!("field `{}` of `{type_name}` is not public", member.text),
            Some(format!(
                "use a method of `{type_name}`, or add `public` to the field in module `{module_path}`"
            )),
        );
    }

    /// Объявлен ли символ в модуле проверяемого файла.
    pub(crate) fn is_own_module(&self, symbol: SymbolId) -> bool {
        self.program.symbol(symbol).module == self.file_modules[self.current_file.0]
    }

    pub(crate) fn module_path_of(&self, symbol: SymbolId) -> String {
        self.program
            .symbol(symbol)
            .module
            .map_or(String::new(), |module| {
                self.program.modules[module.0].path.clone()
            })
    }

    fn report_unknown_member(&mut self, object_type: &Type, member: &Name, known: &[String]) {
        if self.has_method(object_type, &member.text) {
            self.error(
                codes::WRONG_KIND_OF_NAME,
                member.span,
                format!("`{}` is a method, not a field", member.text),
                Some(format!("call it: `{}(...)`", member.text)),
            );
            return;
        }
        let help =
            most_similar(&member.text, known).map(|similar| format!("did you mean `{similar}`?"));
        let message = format!(
            "`{}` has no field `{}`",
            self.describe(object_type),
            member.text
        );
        self.error(codes::UNKNOWN_MEMBER, member.span, message, help);
    }

    // ----- Операции -----

    fn unary(
        &mut self,
        operator: UnaryOperator,
        operand: &Expression,
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        match operator {
            UnaryOperator::LogicalNot => {
                self.check_expression_against(operand, &Type::boolean());
                Type::boolean()
            }
            UnaryOperator::Negate => {
                // `-128` — это литерал со знаком, а не минус, применённый к `128`.
                match &operand.kind {
                    ExpressionKind::IntegerLiteral(text) => {
                        let literal_type = self.integer_literal(text, true, expected, span);
                        let location = self.location(operand.span);
                        self.expression_types.insert(location, literal_type.clone());
                        return literal_type;
                    }
                    ExpressionKind::FloatLiteral(text) => {
                        let literal_type = self.float_literal(text, true, expected, span);
                        let location = self.location(operand.span);
                        self.expression_types.insert(location, literal_type.clone());
                        return literal_type;
                    }
                    _ => {}
                }
                let operand_type = self.check_expression(operand, expected);
                // `-rotation`: знак математического типа.
                if let Some(methods) = self.operator_candidates(
                    &operand_type,
                    syntax_tree::OverloadedOperator::Subtract,
                    true,
                ) {
                    let method = methods[0];
                    self.call_targets.insert(self.location(span), method);
                    return self
                        .functions
                        .get(&method)
                        .map_or(Type::Error, |signature| signature.return_type.clone());
                }
                if !operand_type.is_error() && !self.supports_negation(&operand_type) {
                    self.report_operator_not_supported("-", &operand_type, span);
                    return Type::Error;
                }
                operand_type
            }
            UnaryOperator::BitwiseNot => {
                let operand_type = self.check_expression(operand, expected);
                if !operand_type.is_error() && !self.is_integer(&operand_type) {
                    self.report_operator_not_supported("~", &operand_type, span);
                    return Type::Error;
                }
                operand_type
            }
        }
    }

    fn binary(
        &mut self,
        operator: BinaryOperator,
        left: &Expression,
        right: &Expression,
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        use BinaryOperator as Operator;
        let symbol = operator.symbol();
        match operator {
            Operator::LogicalAnd | Operator::LogicalOr => {
                self.check_expression_against(left, &Type::boolean());
                self.check_expression_against(right, &Type::boolean());
                Type::boolean()
            }
            Operator::ShiftLeft | Operator::ShiftRight => {
                let left_type = self.check_expression(left, expected);
                // Величина сдвига может быть любым целым; литерал берёт тип левой части.
                let right_type = if is_untyped_literal(right) {
                    self.check_expression(right, Some(&left_type))
                } else {
                    self.check_expression(right, None)
                };
                for (operand_type, operand) in [(&left_type, left), (&right_type, right)] {
                    if !operand_type.is_error() && !self.is_integer(operand_type) {
                        self.report_operator_not_supported(symbol, operand_type, operand.span);
                        return Type::Error;
                    }
                }
                left_type
            }
            Operator::Add
            | Operator::Subtract
            | Operator::Multiply
            | Operator::Divide
            | Operator::Remainder
            | Operator::BitwiseAnd
            | Operator::BitwiseOr
            | Operator::BitwiseXor => {
                let (left_type, right_type) = if is_untyped_literal(left) {
                    self.check_operands(left, right, expected)
                } else {
                    let left_type = self.check_expression(left, expected);
                    // `a * b` у математического типа — вызов его метода-знака.
                    let overloaded = match operator {
                        Operator::Add => Some(syntax_tree::OverloadedOperator::Add),
                        Operator::Subtract => Some(syntax_tree::OverloadedOperator::Subtract),
                        Operator::Multiply => Some(syntax_tree::OverloadedOperator::Multiply),
                        Operator::Divide => Some(syntax_tree::OverloadedOperator::Divide),
                        _ => None,
                    };
                    if let Some(overloaded) = overloaded
                        && let Some(methods) =
                            self.operator_candidates(&left_type, overloaded, false)
                    {
                        return self.operator_call(&methods, &left_type, symbol, right, span);
                    }
                    let right_type = self.check_expression(right, Some(&left_type));
                    (left_type, right_type)
                };
                let Some(operand_type) = self.common_operand_type(
                    symbol,
                    &left_type,
                    &right_type,
                    Some(left.span),
                    Some(right.span),
                    span,
                ) else {
                    return Type::Error;
                };
                let is_supported = match operator {
                    Operator::BitwiseAnd | Operator::BitwiseOr | Operator::BitwiseXor => {
                        self.is_integer(&operand_type)
                    }
                    Operator::Remainder => self.supports_arithmetic(&operand_type, true),
                    _ => self.supports_arithmetic(&operand_type, false),
                };
                if !operand_type.is_error() && !is_supported {
                    self.report_operator_not_supported(symbol, &operand_type, span);
                    return Type::Error;
                }
                operand_type
            }
            Operator::Equal | Operator::NotEqual => {
                let (left_type, right_type) = self.check_operands(left, right, None);
                if let Some(operand_type) = self.common_operand_type(
                    symbol,
                    &left_type,
                    &right_type,
                    Some(left.span),
                    Some(right.span),
                    span,
                ) && !self.supports_equality(&operand_type)
                {
                    self.report_operator_not_supported(symbol, &operand_type, span);
                }
                Type::boolean()
            }
            Operator::Less
            | Operator::LessOrEqual
            | Operator::Greater
            | Operator::GreaterOrEqual => {
                let (left_type, right_type) = self.check_operands(left, right, None);
                if let Some(operand_type) = self.common_operand_type(
                    symbol,
                    &left_type,
                    &right_type,
                    Some(left.span),
                    Some(right.span),
                    span,
                ) && !operand_type.is_error()
                    && !self.supports_ordering(&operand_type)
                {
                    self.report_operator_not_supported(symbol, &operand_type, span);
                }
                Type::boolean()
            }
            Operator::Range => {
                // `for (index count in 0..40)`: числа диапазона берут тип переменной цикла.
                let bound_hint = match expected {
                    Some(Type::Range(bound)) => Some((**bound).clone()),
                    _ => None,
                };
                let (left_type, right_type) = self.check_operands(left, right, bound_hint.as_ref());
                let Some(bound) = self.common_operand_type(
                    symbol,
                    &left_type,
                    &right_type,
                    Some(left.span),
                    Some(right.span),
                    span,
                ) else {
                    return Type::Error;
                };
                if !bound.is_error() && !self.is_integer(&bound) {
                    self.report_operator_not_supported(symbol, &bound, span);
                    return Type::Error;
                }
                Type::Range(Box::new(bound))
            }
        }
    }

    /// `условие ? a : b`: условие — `boolean`, ветви — один тип (ожидание идёт в обе).
    fn conditional(
        &mut self,
        condition: &Expression,
        when_true: &Expression,
        when_false: &Expression,
        expected: Option<&Type>,
    ) -> Type {
        self.check_expression_against(condition, &Type::boolean());
        let true_type = self.check_expression(when_true, expected);
        let hint = expected.or(Some(&true_type));
        let false_type = self.check_expression(when_false, hint);
        if true_type.is_error() || false_type.is_error() {
            return Type::Error;
        }
        if true_type.is_compatible_with(&false_type) {
            false_type
        } else if false_type.is_compatible_with(&true_type) {
            true_type
        } else {
            self.report_type_mismatch(when_false.span, &true_type, &false_type);
            Type::Error
        }
    }

    /// Составное присваивание `x op= y`: правила операции те же, что у `x = x op y`,
    /// результат обязан подходить типу места. Тип места уже проверен вызывающим.
    pub(crate) fn check_compound_assignment(
        &mut self,
        operator: BinaryOperator,
        target_type: &Type,
        value: &Expression,
        span: Span,
    ) {
        use BinaryOperator as Operator;
        let symbol = operator.symbol();
        if matches!(operator, Operator::ShiftLeft | Operator::ShiftRight) {
            // Величина сдвига — любое целое; литерал берёт тип места.
            let right_type = if is_untyped_literal(value) {
                self.check_expression(value, Some(target_type))
            } else {
                self.check_expression(value, None)
            };
            for (operand_type, operand_span) in [(target_type, span), (&right_type, value.span)] {
                if !operand_type.is_error() && !self.is_integer(operand_type) {
                    self.report_operator_not_supported(symbol, operand_type, operand_span);
                    return;
                }
            }
            return;
        }
        let overloaded = match operator {
            Operator::Add => Some(syntax_tree::OverloadedOperator::Add),
            Operator::Subtract => Some(syntax_tree::OverloadedOperator::Subtract),
            Operator::Multiply => Some(syntax_tree::OverloadedOperator::Multiply),
            Operator::Divide => Some(syntax_tree::OverloadedOperator::Divide),
            _ => None,
        };
        // `m *= other` у математического типа — вызов его метода-знака, как `m = m * other`.
        if let Some(overloaded) = overloaded
            && let Some(methods) = self.operator_candidates(target_type, overloaded, false)
        {
            let result = self.operator_call(&methods, target_type, symbol, value, span);
            if !result.is_error() && !result.is_compatible_with(target_type) {
                self.report_type_mismatch(span, target_type, &result);
            }
            return;
        }
        let right_type = self.check_expression(value, Some(target_type));
        let Some(operand_type) = self.common_operand_type(
            symbol,
            target_type,
            &right_type,
            None,
            Some(value.span),
            span,
        ) else {
            return;
        };
        // Результат операции записывается обратно в место: он обязан подходить его типу.
        if !operand_type.is_error() && !operand_type.is_compatible_with(target_type) {
            self.report_type_mismatch(span, target_type, &operand_type);
            return;
        }
        let is_supported = match operator {
            Operator::BitwiseAnd | Operator::BitwiseOr | Operator::BitwiseXor => {
                self.is_integer(&operand_type)
            }
            Operator::Remainder => self.supports_arithmetic(&operand_type, true),
            _ => self.supports_arithmetic(&operand_type, false),
        };
        if !operand_type.is_error() && !is_supported {
            self.report_operator_not_supported(symbol, &operand_type, span);
        }
    }

    /// Методы-знаки типа значения (`None`, если их нет).
    pub(crate) fn operator_candidates(
        &self,
        value_type: &Type,
        operator: syntax_tree::OverloadedOperator,
        unary: bool,
    ) -> Option<Vec<SymbolId>> {
        let Type::Named { symbol, .. } = self.underlying(value_type) else {
            return None;
        };
        self.operator_methods
            .get(&(symbol, operator, unary))
            .filter(|methods| !methods.is_empty())
            .cloned()
    }

    /// `a * b` через метод-знак: метод выбирается по типу правой части.
    fn operator_call(
        &mut self,
        methods: &[SymbolId],
        left_type: &Type,
        symbol: &str,
        right: &Expression,
        span: Span,
    ) -> Type {
        let parameter_of = |checker: &Self, method: SymbolId| {
            checker
                .functions
                .get(&method)
                .and_then(|signature| signature.parameters.first())
                .map(|info| info.field_type.clone())
                .unwrap_or(Type::Error)
        };
        let method = if let [method] = methods {
            let parameter = parameter_of(self, *method);
            self.check_expression_against(right, &parameter);
            *method
        } else {
            let right_type = self.check_expression(right, None);
            let found = methods.iter().copied().find(|method| {
                self.underlying(&parameter_of(self, *method)) == self.underlying(&right_type)
            });
            match found {
                Some(method) => method,
                None => {
                    if !right_type.is_error() {
                        let message = format!(
                            "`{}` has no `operator({symbol})` that takes `{}`",
                            self.describe(left_type),
                            self.describe(&right_type)
                        );
                        self.error(codes::OPERATOR_NOT_SUPPORTED, span, message, None);
                    }
                    return Type::Error;
                }
            }
        };
        self.call_targets.insert(self.location(span), method);
        self.functions
            .get(&method)
            .map_or(Type::Error, |signature| signature.return_type.clone())
    }

    /// Типы двух операндов. Литерал подстраивается под другую сторону: в `count + 1`
    /// единица получает тип `count`, а в `1 + count` сначала проверяется `count`.
    fn check_operands(
        &mut self,
        left: &Expression,
        right: &Expression,
        expected: Option<&Type>,
    ) -> (Type, Type) {
        if is_untyped_literal(left) && !is_untyped_literal(right) {
            let right_type = self.check_expression(right, expected);
            let left_type = self.check_expression(left, Some(&right_type));
            (left_type, right_type)
        } else {
            let left_type = self.check_expression(left, expected);
            let right_type = self.check_expression(right, Some(&left_type));
            (left_type, right_type)
        }
    }

    /// Общий тип операндов. `None`, если типы разные (ошибка уже выдана).
    fn common_operand_type(
        &mut self,
        symbol: &str,
        left: &Type,
        right: &Type,
        left_span: Option<Span>,
        right_span: Option<Span>,
        span: Span,
    ) -> Option<Type> {
        if left.is_error() {
            return Some(right.clone());
        }
        if right.is_error() || left.is_compatible_with(right) {
            return Some(left.clone());
        }
        // Расширение без потерь: узкий операнд расширяется до широкого.
        if let (Type::Primitive(from), Type::Primitive(to)) = (left, right) {
            if from.converts_losslessly_to(*to) {
                if let Some(at) = left_span {
                    self.widening_conversions.insert(self.location(at), *to);
                }
                return Some(right.clone());
            }
            if to.converts_losslessly_to(*from) {
                if let Some(at) = right_span {
                    self.widening_conversions.insert(self.location(at), *from);
                }
                return Some(left.clone());
            }
        }
        let message = format!(
            "`{symbol}` needs both sides of the same type, found `{}` and `{}`",
            self.describe(left),
            self.describe(right)
        );
        self.error(
            codes::OPERAND_TYPES_DIFFER,
            span,
            message,
            Some(
                "no lossless common type; convert one side explicitly with `From`/`FromChecked`"
                    .to_string(),
            ),
        );
        None
    }

    fn report_operator_not_supported(&mut self, symbol: &str, operand_type: &Type, span: Span) {
        let help = self.is_type_parameter(operand_type).then(|| {
            let parameter = self.describe(operand_type);
            match symbol {
                "==" | "!=" => format!("declare the type parameter as `<Equatable {parameter}>`"),
                "<" | "<=" | ">" | ">=" => {
                    format!("declare the type parameter as `<Comparable {parameter}>`")
                }
                "+" | "-" | "*" | "/" | "%" => {
                    format!("declare the type parameter as `<Number {parameter}>`")
                }
                _ => format!("`{symbol}` is not available for type parameters"),
            }
        });
        let message = format!(
            "`{symbol}` cannot be applied to `{}`",
            self.describe(operand_type)
        );
        self.error(codes::OPERATOR_NOT_SUPPORTED, span, message, help);
    }

    // ----- try, ok, error -----

    fn try_expression(&mut self, inner: &Expression, expected: Option<&Type>, span: Span) -> Type {
        let function_result = self.result_parts(&self.current_return_type);
        // Подсказка внутрь: `let header = try Read()` ждёт `Result<..., ошибка функции>`.
        let inner_expected = match (expected, &function_result, self.library.result) {
            (Some(value), Some((_, error)), Some(result)) => Some(Type::Named {
                symbol: result,
                arguments: vec![value.clone(), error.clone()],
            }),
            _ => None,
        };
        let inner_type = self.check_expression(inner, inner_expected.as_ref());
        if inner_type.is_error() {
            return Type::Error;
        }
        let Some((value, error)) = self.result_parts(&inner_type) else {
            let message = format!(
                "`try` needs a `Result`, found `{}`",
                self.describe(&inner_type)
            );
            self.error(codes::INVALID_TRY, inner.span, message, None);
            return Type::Error;
        };
        match function_result {
            None if self.current_is_check => {
                // В `test`/`benchmark` `try` при ошибке проваливает проверку (ошибка печатается).
            }
            None => {
                let message = format!(
                    "`try` can only be used in a function that returns a `Result`; this one returns `{}`",
                    self.describe(&self.current_return_type.clone())
                );
                self.error(codes::INVALID_TRY, span, message, None);
                return Type::Error;
            }
            Some((_, function_error)) if !function_error.is_compatible_with(&error) => {
                // Ошибка функции — перечисление с единственным вариантом из одного поля
                // типа пришедшей ошибки: `try` оборачивает сам (`FileError` → `LoadError.File(…)`).
                if let Some(variant) = self.try_wrapping_variant(&function_error, &error) {
                    self.try_wrappings.insert(self.location(span), variant);
                } else {
                    let message = format!(
                        "`try` passes on an error of type `{}`, but the function returns errors of type `{}`",
                        self.describe(&error),
                        self.describe(&function_error)
                    );
                    self.error(
                        codes::INVALID_TRY,
                        span,
                        message,
                        Some("convert the error explicitly with `match`".to_string()),
                    );
                }
            }
            Some(_) => {}
        }
        value
    }

    /// Единственный вариант ошибки функции с одним полем типа пришедшей ошибки —
    /// `try` оборачивает пришедшую ошибку в этот вариант сам. Возвращает номер варианта.
    fn try_wrapping_variant(&self, function_error: &Type, error: &Type) -> Option<usize> {
        let Type::Named { symbol, arguments } = function_error else {
            return None;
        };
        let variants = self.enum_variants.get(symbol)?;
        let [variant] = variants.as_slice() else {
            return None;
        };
        let [field] = variant.payload.as_slice() else {
            return None;
        };
        let field_type = field.field_type.substitute(*symbol, arguments);
        if field_type.is_compatible_with(error) {
            Some(0)
        } else {
            None
        }
    }

    /// `ok(value)`, `ok()` и `error(value)`: тип берётся из ожидаемого `Result`.
    fn result_constructor(
        &mut self,
        value: Option<&Expression>,
        is_success: bool,
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let keyword = if is_success { "ok" } else { "error" };
        let Some(expected) = expected.filter(|expected| self.result_parts(expected).is_some())
        else {
            if let Some(value) = value {
                self.check_expression(value, None);
            }
            if expected.is_none_or(|expected| !expected.is_error()) {
                self.error(
                    codes::CANNOT_INFER_TYPE,
                    span,
                    format!("the type of `{keyword}(...)` is unknown here"),
                    Some(
                        "use it where a `Result` is expected, for example after `return`"
                            .to_string(),
                    ),
                );
            }
            return Type::Error;
        };
        let (value_type, error_type) = self
            .result_parts(expected)
            .unwrap_or((Type::Error, Type::Error));
        let inner_type = if is_success { value_type } else { error_type };
        match value {
            Some(value) => {
                self.check_expression_against(value, &inner_type);
            }
            None if !inner_type.is_void() && !inner_type.is_error() => {
                let message = format!(
                    "`ok()` needs a value of type `{}`",
                    self.describe(&inner_type)
                );
                self.error(codes::INVALID_RETURN, span, message, None);
            }
            None => {}
        }
        expected.clone()
    }

    // ----- Литералы значений -----

    /// `Vector3{x: 1.0, y: 0.0, z: 0.0}`, `Microseconds{500}`, `Box<int32>{5}`.
    fn value_literal(
        &mut self,
        type_reference: &TypeReference,
        fields: &[Argument],
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let symbol =
            type_reference
                .path
                .segments
                .last()
                .and_then(|last| match self.resolution(last.span) {
                    Some(Resolution::Reference(symbol)) => Some(*symbol),
                    _ => None,
                });
        let Some(symbol) = symbol else {
            self.check_loose_arguments(fields);
            return Type::Error;
        };

        // Псевдоним раскрывается, остальным типам аргументы можно не писать — их выведет компилятор.
        let (target_symbol, mut inferred): (SymbolId, Vec<Option<Type>>) =
            match self.symbol_kind(symbol) {
                SymbolKind::TypeAlias => {
                    let arguments = type_reference
                        .arguments
                        .iter()
                        .map(|argument| self.lower_type(argument))
                        .collect();
                    match self.named_type(symbol, arguments, type_reference.span) {
                        Type::Named { symbol, arguments } => {
                            (symbol, arguments.into_iter().map(Some).collect())
                        }
                        Type::Error => {
                            self.check_loose_arguments(fields);
                            return Type::Error;
                        }
                        other => {
                            let message = format!(
                                "values of `{}` cannot be created with braces",
                                self.describe(&other)
                            );
                            self.error(codes::INVALID_VALUE_LITERAL, span, message, None);
                            self.check_loose_arguments(fields);
                            return Type::Error;
                        }
                    }
                }
                _ => {
                    let count = self
                        .type_parameter_counts
                        .get(&symbol)
                        .copied()
                        .unwrap_or(0);
                    if type_reference.arguments.is_empty() {
                        (symbol, vec![None; count])
                    } else {
                        let arguments: Vec<Type> = type_reference
                            .arguments
                            .iter()
                            .map(|argument| self.lower_type(argument))
                            .collect();
                        if arguments.len() != count {
                            let name = self.symbol_name(symbol);
                            self.report_type_argument_count(
                                type_reference.span,
                                name,
                                count,
                                arguments.len(),
                            );
                            self.check_loose_arguments(fields);
                            return Type::Error;
                        }
                        (symbol, arguments.into_iter().map(Some).collect())
                    }
                }
            };
        // Аргументы, взятые из ожидаемого типа, уже проверены там, где этот тип написан.
        let mut taken_from_expected: Vec<usize> = Vec::new();
        if let Some(Type::Named {
            symbol: expected_symbol,
            arguments,
        }) = expected
            && *expected_symbol == target_symbol
            && arguments.len() == inferred.len()
        {
            for (index, (slot, argument)) in inferred.iter_mut().zip(arguments).enumerate() {
                if slot.is_none() {
                    *slot = Some(argument.clone());
                    taken_from_expected.push(index);
                }
            }
        }

        let type_name = self.symbol_name(target_symbol);
        // Вектор SIMD создаётся как структура из компонентов: `vector3_float32{x: 1.0, y: 0.0, z: 0.0}`.
        let vector = self
            .primitive_of_symbol(target_symbol)
            .filter(|primitive| primitive.is_vector());
        // Структуру с закрытыми полями собирает только её модуль: снаружи — её функции.
        if self.struct_fields.contains_key(&target_symbol)
            && !self.is_own_module(target_symbol)
            && self
                .private_fields
                .iter()
                .any(|(structure, _)| *structure == target_symbol)
        {
            let module_path = self.module_path_of(target_symbol);
            self.error(codes::NOT_PUBLIC,
                span,
                format!("`{type_name}` has fields that are not public, so only module `{module_path}` can create it with braces"),
                Some(format!("call a function of `{type_name}` that creates it, or make its fields `public`")),
            );
        }
        let mut scalar_primitive = None;
        let field_list: Vec<FieldInfo> =
            if let Some(fields) = self.struct_fields.get(&target_symbol) {
                fields.clone()
            } else if let Some(base) = self.distinct_bases.get(&target_symbol) {
                vec![FieldInfo::new(None, base.clone())]
            } else if let Some(vector) = vector {
                vector
                    .vector_components()
                    .iter()
                    .map(|component| {
                        FieldInfo::new(
                            Some((*component).to_string()),
                            Type::Primitive(Primitive::Float32),
                        )
                    })
                    .collect()
            } else if let Some(primitive) =
                self.primitive_of_symbol(target_symbol).filter(|primitive| {
                    primitive.is_integer()
                        || matches!(primitive, Primitive::Float32 | Primitive::Float64)
                })
            {
                // Типизированный литерал `uint8{200}`, `float64{1.5}` — как у `distinct`.
                scalar_primitive = Some(primitive);
                vec![FieldInfo::new(None, Type::Primitive(primitive))]
            } else {
                let help = self
                    .enum_variants
                    .contains_key(&target_symbol)
                    .then(|| format!("create an enum value with a variant: `{type_name}.Variant`"));
                self.error(
                    codes::INVALID_VALUE_LITERAL,
                    span,
                    format!("values of `{type_name}` cannot be created with braces"),
                    help,
                );
                self.check_loose_arguments(fields);
                return Type::Error;
            };
        let is_distinct = self.distinct_bases.contains_key(&target_symbol);

        // Сокращение полей `Point{x, y}`: голое имя, совпадающее с именем поля, — `x: x`.
        // У типов с одним полем позиционная запись остаётся (`Meters{value}`).
        let shorthand: Vec<Argument>;
        let fields: &[Argument] = if !is_distinct
            && field_list.len() > 1
            && fields.iter().any(|field| field.name.is_none())
        {
            shorthand = fields
                .iter()
                .map(|field| {
                    if field.name.is_none()
                        && let ExpressionKind::Name(name) = &field.value.kind
                        && field_list
                            .iter()
                            .any(|info| info.name.as_deref() == Some(name.text.as_str()))
                    {
                        return Argument {
                            name: Some(name.clone()),
                            value: field.value.clone(),
                            is_split: field.is_split,
                        };
                    }
                    field.clone()
                })
                .collect();
            &shorthand
        } else {
            fields
        };

        let all_positional = fields.iter().all(|field| field.name.is_none());
        let mut assigned: Vec<Option<&Argument>> = vec![None; field_list.len()];
        if all_positional && !fields.is_empty() {
            if field_list.len() != 1 || fields.len() != 1 {
                let help = if is_distinct || field_list.len() == 1 {
                    format!("`{type_name}` holds one value: `{type_name}{{value}}`")
                } else {
                    let names: Vec<String> = field_list
                        .iter()
                        .filter_map(|field| field.name.clone())
                        .collect();
                    format!(
                        "`{type_name}` has {} fields; name each of them: `{type_name}{{{}: ...}}`",
                        field_list.len(),
                        names.first().cloned().unwrap_or_default()
                    )
                };
                self.error(
                    codes::INVALID_VALUE_LITERAL,
                    span,
                    "values without field names are only for types with one field".to_string(),
                    Some(help),
                );
                self.check_loose_arguments(fields);
                return Type::Error;
            }
            assigned[0] = Some(&fields[0]);
        } else {
            for field in fields {
                let Some(name) = &field.name else {
                    continue;
                };
                if is_distinct {
                    self.error(
                        codes::INVALID_VALUE_LITERAL,
                        name.span,
                        format!("`{type_name}` holds one value without a name"),
                        Some(format!("write `{type_name}{{value}}`")),
                    );
                    self.check_expression(&field.value, None);
                    continue;
                }
                match field_list
                    .iter()
                    .position(|info| info.name.as_deref() == Some(name.text.as_str()))
                {
                    Some(position) if assigned[position].is_some() => {
                        self.error(
                            codes::INVALID_VALUE_LITERAL,
                            name.span,
                            format!("field `{}` is given twice", name.text),
                            None,
                        );
                        self.check_expression(&field.value, None);
                    }
                    Some(position) => {
                        assigned[position] = Some(field);
                        self.field_targets
                            .insert(self.location(name.span), (target_symbol, name.text.clone()));
                    }
                    None => {
                        let known: Vec<String> = field_list
                            .iter()
                            .filter_map(|info| info.name.clone())
                            .collect();
                        let help = most_similar(&name.text, &known)
                            .map(|similar| format!("did you mean `{similar}`?"));
                        self.error(
                            codes::UNKNOWN_MEMBER,
                            name.span,
                            format!("`{type_name}` has no field `{}`", name.text),
                            help,
                        );
                        self.check_expression(&field.value, None);
                    }
                }
            }
        }

        let mut missing = Vec::new();
        for (info, field) in field_list.iter().zip(&assigned) {
            let Some(field) = field else {
                // Поле со значением по умолчанию можно не писать.
                if info.name.as_ref().is_some_and(|name| {
                    self.field_defaults
                        .contains_key(&(target_symbol, name.clone()))
                }) {
                    continue;
                }
                missing.push(info.name.clone().unwrap_or_else(|| "value".to_string()));
                continue;
            };
            let expected_field = info.field_type.substitute_known(target_symbol, &inferred);
            let actual = self.check_expression(&field.value, expected_field.as_ref());
            if !info
                .field_type
                .infer_parameters(&actual, target_symbol, &mut inferred)
            {
                let expected_type = info
                    .field_type
                    .substitute_known(target_symbol, &inferred)
                    .unwrap_or_else(|| info.field_type.clone());
                self.report_type_mismatch(field.value.span, &expected_type, &actual);
            }
        }
        if !missing.is_empty() && !(is_distinct && !fields.is_empty()) {
            let message = if is_distinct {
                format!("`{type_name}` needs a value: `{type_name}{{value}}`")
            } else {
                format!(
                    "missing field{} {} in `{type_name}`",
                    if missing.len() == 1 { "" } else { "s" },
                    quote_list(&missing)
                )
            };
            self.error(
                codes::INVALID_VALUE_LITERAL,
                span,
                message,
                Some(
                    "write every field, or give a field a default: `float32 mass = 1.0`"
                        .to_string(),
                ),
            );
        }

        if let Some(vector) = vector {
            return Type::Primitive(vector);
        }
        let arguments: Vec<Type> = inferred
            .into_iter()
            .map(|argument| argument.unwrap_or(Type::Error))
            .collect();
        if !matches!(self.symbol_kind(symbol), SymbolKind::TypeAlias) {
            // Аргументы псевдонима проверены при его раскрытии; остальные проверяются здесь.
            let values: Vec<(crate::types::TypeParameter, Type)> = arguments
                .iter()
                .enumerate()
                .filter(|(index, _)| !taken_from_expected.contains(index))
                .map(|(index, argument)| {
                    (
                        crate::types::TypeParameter {
                            owner: target_symbol,
                            index,
                        },
                        argument.clone(),
                    )
                })
                .collect();
            self.check_contracts(&values, span, type_name);
        }
        if let Some(primitive) = scalar_primitive {
            return Type::Primitive(primitive);
        }
        Type::Named {
            symbol: target_symbol,
            arguments,
        }
    }
}

/// Литерал без своего типа: число, которое подстроится под соседа.
pub(crate) fn is_untyped_literal(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::IntegerLiteral(_) | ExpressionKind::FloatLiteral(_) => true,
        ExpressionKind::Unary {
            operator: UnaryOperator::Negate,
            operand,
        }
        | ExpressionKind::Parenthesized(operand) => is_untyped_literal(operand),
        _ => false,
    }
}

/// `` `a`, `b` and `c` ``.
pub(crate) fn quote_list(names: &[String]) -> String {
    let quoted: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    match quoted.as_slice() {
        [] => String::new(),
        [single] => single.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Похожее имя для подсказки «did you mean».
pub(crate) fn most_similar<'a>(name: &str, candidates: &'a [String]) -> Option<&'a str> {
    // Для коротких имён (до трёх букв) подсказка по опечатке была бы угадыванием.
    let allowed = name.chars().count() / 3;
    candidates
        .iter()
        .map(|candidate| (edit_distance(name, candidate), candidate.as_str()))
        .filter(|(distance, candidate)| *distance <= allowed && *candidate != name)
        .min()
        .map(|(_, candidate)| candidate)
}

fn edit_distance(first: &str, second: &str) -> usize {
    let second: Vec<char> = second.chars().collect();
    let mut previous: Vec<usize> = (0..=second.len()).collect();
    for (row, first_character) in first.chars().enumerate() {
        let mut current = vec![row + 1];
        for (column, second_character) in second.iter().enumerate() {
            let cost = usize::from(first_character != *second_character);
            current.push(
                (previous[column] + cost)
                    .min(previous[column + 1] + 1)
                    .min(current[column] + 1),
            );
        }
        previous = current;
    }
    previous[second.len()]
}

/// `start..end` (в скобках или без).
pub(crate) fn is_range(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::Binary {
            operator: BinaryOperator::Range,
            ..
        } => true,
        ExpressionKind::Parenthesized(inner) => is_range(inner),
        _ => false,
    }
}

/// Границы `start..end`; вызывается только для `is_range`.
pub(crate) fn range_bounds(expression: &Expression) -> (&Expression, &Expression) {
    match &expression.kind {
        ExpressionKind::Binary { left, right, .. } => (left, right),
        ExpressionKind::Parenthesized(inner) => range_bounds(inner),
        _ => (expression, expression),
    }
}
