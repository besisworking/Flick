//! Вызовы: функции, конструкторы вариантов, методы и встроенные преобразования чисел.

use diagnostics::codes;
use name_resolution::{Resolution, SymbolId, SymbolKind};
use source_files::Span;
use syntax_tree::{
    Argument, Expression, ExpressionKind, Name, PassingMode, ShaderStage, TypeReference,
};

use crate::checker::{Checker, FieldInfo, Signature};
use crate::expressions::{is_untyped_literal, most_similar, quote_list};
use crate::types::{Inference, Primitive, Type, TypeParameter};

/// Встроенные методы преобразования чисел: `int64.From(x)` и `int8.FromChecked(x)`.
const CONVERSION_METHODS: [&str; 4] = ["From", "FromChecked", "FromWrapping", "FromNearest"];

impl Checker<'_> {
    pub(crate) fn call(
        &mut self,
        callee: &Expression,
        type_arguments: &[TypeReference],
        arguments: &[Argument],
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let result = self.call_unchecked(callee, type_arguments, arguments, expected, span);
        if let Some(problem) = self.resource_array_problem(callee, arguments, &result) {
            self.error(
                codes::INVALID_TYPE_ARGUMENT,
                span,
                problem.0,
                Some(problem.1),
            );
            return Type::Error;
        }
        // `frame.NewColumns(count, initial)`: столбцами хранятся только поля структуры.
        if let Type::Named {
            arguments: result_arguments,
            ..
        } = &result
            && let Some(element) = result_arguments
                .first()
                .and_then(|columns| self.columns_element(columns))
            && matches!(&callee.kind, ExpressionKind::Member { member, .. } if member.text == "NewColumns")
            && let Some(problem) = self.columns_problem(&element)
        {
            self.error(codes::INVALID_TYPE_ARGUMENT, span, problem, None);
            return Type::Error;
        }
        result
    }

    /// Массив ресурсов создаётся пустым (`frame.NewArray(count, Option.None)`), а `Take`
    /// бывает только у массива из `Option`: иначе на месте взятого не осталось бы ничего.
    fn resource_array_problem(
        &self,
        callee: &Expression,
        arguments: &[Argument],
        result: &Type,
    ) -> Option<(String, String)> {
        let ExpressionKind::Member { object, member } = &callee.kind else {
            return None;
        };
        match member.text.as_str() {
            "NewArray" => {
                let Type::Named {
                    symbol,
                    arguments: result_arguments,
                } = result
                else {
                    return None;
                };
                if Some(*symbol) != self.library.result {
                    return None;
                }
                let element = self.array_element(result_arguments.first()?)?;
                if !self.is_resource(&element) {
                    return None;
                }
                let initial = arguments
                    .iter()
                    .find(|argument| {
                        argument
                            .name
                            .as_ref()
                            .is_some_and(|name| name.text == "initial")
                    })
                    .or_else(|| arguments.get(1))?;
                let is_none = matches!(&initial.value.kind,
                    ExpressionKind::Member { object, member }
                        if member.text == "None"
                            && matches!(&object.kind, ExpressionKind::Name(name) if name.text == "Option"));
                (!is_none).then(|| {
                    (
                        format!(
                            "an array of `{}` starts empty: a resource cannot be copied into every element",
                            self.describe(&element)
                        ),
                        "make an array of `Option`: `frame.NewArray(count, Option.None)`, then put each resource in: `slots[i] = Option.Some(resource)`".to_string(),
                    )
                })
            }
            name if byte_method(name).is_some() => {
                let object_type = self
                    .expression_types
                    .get(&self.location(object.span))?
                    .clone();
                let element = self.array_element(&object_type)?;
                let is_byte =
                    matches!(self.underlying(&element), Type::Primitive(Primitive::UInt8));
                (!is_byte).then(|| {
                    (
                        format!(
                            "`{name}` reads bytes, but the elements are `{}`",
                            self.describe(&element)
                        ),
                        "it is a method of `Array<uint8>`: numbers are put together from bytes of a file or a stream".to_string(),
                    )
                })
            }
            "Take" => {
                let object_type = self
                    .expression_types
                    .get(&self.location(object.span))?
                    .clone();
                let element = self.array_element(&object_type)?;
                let is_option = matches!(self.underlying(&element),
                    Type::Named { symbol, .. } if Some(symbol) == self.library.option);
                (!is_option).then(|| {
                    (
                        format!(
                            "`Take` needs an array of `Option`, but the elements are `{}`",
                            self.describe(&element)
                        ),
                        "`Take` leaves `Option.None` in the place it takes from".to_string(),
                    )
                })
            }
            _ => None,
        }
    }

    fn call_unchecked(
        &mut self,
        callee: &Expression,
        type_arguments: &[TypeReference],
        arguments: &[Argument],
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let target = self.referenced_symbol(callee);
        if let Some(symbol) = target
            && matches!(
                self.symbol_kind(symbol),
                SymbolKind::Function | SymbolKind::Task | SymbolKind::Method { .. }
            )
        {
            let location = self.location(span);
            self.call_targets.insert(location, symbol);
        }
        match target.map(|symbol| (symbol, self.symbol_kind(symbol))) {
            Some((symbol, SymbolKind::Function | SymbolKind::Task)) => {
                let Some(signature) = self.functions.get(&symbol).cloned() else {
                    self.check_loose_arguments(arguments);
                    return Type::Error;
                };
                let name = self.symbol_name(symbol);
                let inference = Inference::new(signature.inferred_parameters.clone());
                self.check_call_arguments(
                    &signature,
                    name,
                    type_arguments,
                    arguments,
                    expected,
                    span,
                    inference,
                )
            }
            Some((symbol, SymbolKind::EnumVariant { enumeration })) => self.variant_constructor(
                symbol,
                enumeration,
                callee,
                type_arguments,
                arguments,
                expected,
                span,
            ),
            Some((method, SymbolKind::Method { owner })) => self.static_method_call(
                method,
                owner,
                callee,
                type_arguments,
                arguments,
                expected,
                span,
            ),
            Some((symbol, kind @ (SymbolKind::Test | SymbolKind::Benchmark))) => {
                let name = self.symbol_name(symbol);
                let (what, command) = if kind == SymbolKind::Test {
                    ("a test", "tests are run by `flick test`")
                } else {
                    ("a benchmark", "benchmarks are run by `flick benchmark`")
                };
                self.error(
                    codes::NOT_CALLABLE,
                    callee.span,
                    format!("`{name}` is {what}, so it cannot be called"),
                    Some(format!("{command}; move shared code into a function")),
                );
                self.check_loose_arguments(arguments);
                Type::Error
            }
            Some((_, kind)) if kind.is_type() => {
                // Об этой ошибке уже сообщил анализ имён: тип нельзя вызвать.
                self.check_loose_arguments(arguments);
                Type::Error
            }
            Some(_) | None => {
                if let ExpressionKind::Member { object, member } = &callee.kind
                    && target.is_none()
                    && !matches!(
                        self.resolution(member.span),
                        Some(Resolution::ModulePath(_))
                    )
                {
                    if let Some(type_symbol) = self.referenced_type(object) {
                        let type_name = self.symbol_name(type_symbol);
                        self.error(
                            codes::UNKNOWN_MEMBER,
                            member.span,
                            format!("`{type_name}` has no method `{}`", member.text),
                            self.similar_method_hint(type_symbol, &member.text),
                        );
                    } else {
                        return self.method_call(
                            object,
                            member,
                            type_arguments,
                            arguments,
                            expected,
                            span,
                        );
                    }
                } else if target.is_some() || !matches!(callee.kind, ExpressionKind::Name(_)) {
                    let callee_type = self.check_expression(callee, None);
                    if let Type::Function(function) = self.underlying(&callee_type) {
                        return self.function_value_call(&function, arguments, expected, span);
                    }
                    if !callee_type.is_error() {
                        let message = format!(
                            "a value of type `{}` cannot be called",
                            self.describe(&callee_type)
                        );
                        self.error(codes::NOT_CALLABLE, callee.span, message, None);
                    }
                }
                self.check_loose_arguments(arguments);
                Type::Error
            }
        }
    }

    /// `frame.NewDynamic(circle)` → `Result<dynamic Shape, MemoryError>`: копия значения в
    /// регионе и таблица его методов. Какой контракт — из ожидаемого типа
    /// (`dynamic Shape shape = try frame.NewDynamic(circle)`).
    fn new_dynamic_call(
        &mut self,
        type_arguments: &[TypeReference],
        arguments: &[Argument],
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        // `frame.NewDynamic<dynamic Shape>(circle)` — контракт записан явно.
        let explicit = match type_arguments {
            [] => None,
            [type_reference] => match self.lower_type(type_reference) {
                Type::Dynamic(contract) => Some(contract),
                Type::Error => return Type::Error,
                _ => {
                    self.error(
                        codes::BUILTIN_CALL,
                        type_reference.span,
                        "`NewDynamic` takes a `dynamic` type: `NewDynamic<dynamic Shape>`"
                            .to_string(),
                        None,
                    );
                    return Type::Error;
                }
            },
            _ => {
                self.error(
                    codes::BUILTIN_CALL,
                    span,
                    "`NewDynamic` takes one type: `NewDynamic<dynamic Shape>`".to_string(),
                    None,
                );
                return Type::Error;
            }
        };
        let from_expected = match expected.map(|expected| self.underlying(expected)) {
            Some(Type::Named {
                symbol,
                arguments: expected_arguments,
            }) if Some(symbol) == self.library.result => match expected_arguments.first() {
                Some(Type::Dynamic(contract)) => Some(*contract),
                _ => None,
            },
            Some(Type::Dynamic(contract)) => Some(contract),
            _ => None,
        };
        let contract = explicit.or(from_expected);
        let [argument] = arguments else {
            self.error(
                codes::BUILTIN_CALL,
                span,
                "`NewDynamic` takes one value".to_string(),
                None,
            );
            self.check_loose_arguments(arguments);
            return Type::Error;
        };
        let value_type = self.check_expression(&argument.value, None);
        let Some(contract) = contract else {
            self.error(codes::BUILTIN_CALL,
                span,
                "the contract of `NewDynamic` is not known here".to_string(),
                Some(
                    "write the type: `dynamic Shape shape = try frame.NewDynamic(circle)` or `frame.NewDynamic<dynamic Shape>(circle)`"
                        .to_string(),
                ),
            );
            return Type::Error;
        };
        if value_type.is_error() {
            return Type::Error;
        }
        let contract_name = self.symbol_name(contract);
        let fulfills = matches!(self.underlying(&value_type), Type::Named { symbol, .. }
            if self.fulfillments.contains(&(symbol, contract)));
        if !fulfills {
            let message = format!(
                "`{}` does not fulfill `{contract_name}`, so it cannot be a `dynamic {contract_name}`",
                self.describe(&value_type)
            );
            self.error(
                codes::CONTRACT_NOT_FULFILLED,
                argument.value.span,
                message,
                Some(format!(
                    "add `fulfills {contract_name}` to an `extend {}` block",
                    self.describe(&value_type)
                )),
            );
            return Type::Error;
        }
        // Ресурс может лежать только в `dynamic` ресурсного контракта: у такой ручки один
        // владелец, и в конце она освобождает то, что держит.
        if self.is_resource(&value_type) && !self.resource_contracts.contains(&contract) {
            self.error(codes::CONTRACT_NOT_FULFILLED,
                argument.value.span,
                format!(
                    "`{}` is a resource, but `{contract_name}` is not a `resource contract`",
                    self.describe(&value_type)
                ),
                Some(format!(
                    "declare `resource contract {contract_name}`: its `dynamic` values have one owner and release what they hold"
                )),
            );
        }
        match (self.library.result, self.library.memory_error) {
            (Some(result), Some(memory_error)) => Type::Named {
                symbol: result,
                arguments: vec![
                    Type::Dynamic(contract),
                    Type::Named {
                        symbol: memory_error,
                        arguments: Vec::new(),
                    },
                ],
            },
            _ => Type::Error,
        }
    }

    /// Вызов функции-значения: `less(a, b)`, `this.compare(a, b)`.
    pub(crate) fn function_value_call(
        &mut self,
        function: &crate::types::FunctionType,
        arguments: &[Argument],
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let signature = Signature {
            inferred_parameters: Vec::new(),
            explicit_parameters: Vec::new(),
            receiver: None,
            parameters: function
                .parameters
                .iter()
                .map(|(passing, parameter_type)| FieldInfo {
                    name: None,
                    field_type: parameter_type.clone(),
                    passing: *passing,
                })
                .collect(),
            return_type: function.return_type.clone(),
        };
        self.check_call_arguments(
            &signature,
            "this function",
            &[],
            arguments,
            expected,
            span,
            Inference::new(Vec::new()),
        )
    }

    /// Аргументы вызова, о котором уже сообщено как об ошибке: проверяются, чтобы найти ошибки внутри.
    pub(crate) fn check_loose_arguments(&mut self, arguments: &[Argument]) {
        for argument in arguments {
            self.check_expression(&argument.value, None);
        }
    }

    /// `InputEvent.MouseMoved(1, 2)`, `Option.Some(value)`.
    #[allow(clippy::too_many_arguments)]
    fn variant_constructor(
        &mut self,
        variant: SymbolId,
        enumeration: SymbolId,
        callee: &Expression,
        type_arguments: &[TypeReference],
        arguments: &[Argument],
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let Some(info) = self.variant_info(enumeration, variant).cloned() else {
            self.check_loose_arguments(arguments);
            return Type::Error;
        };
        let name = self.symbol_name(variant);
        if info.payload.is_empty() {
            self.error(
                codes::VARIANT_DATA,
                callee.span,
                format!("variant `{name}` carries no data"),
                Some(format!("write it without parentheses: `{name}`")),
            );
            self.check_loose_arguments(arguments);
            return Type::Error;
        }
        let count = self
            .type_parameter_counts
            .get(&enumeration)
            .copied()
            .unwrap_or(0);
        let parameters: Vec<TypeParameter> = (0..count)
            .map(|index| TypeParameter {
                owner: enumeration,
                index,
            })
            .collect();
        let signature = Signature {
            inferred_parameters: parameters.clone(),
            explicit_parameters: parameters.clone(),
            receiver: None,
            parameters: info.payload,
            return_type: Type::Named {
                symbol: enumeration,
                arguments: parameters
                    .iter()
                    .map(|parameter| Type::Parameter(*parameter))
                    .collect(),
            },
        };
        let inference = Inference::new(parameters);
        self.check_call_arguments(
            &signature,
            name,
            type_arguments,
            arguments,
            expected,
            span,
            inference,
        )
    }

    // ----- Методы -----

    /// `Vector3.Zero()`, `int64.From(x)`: метод, вызванный через имя типа.
    #[allow(clippy::too_many_arguments)]
    fn static_method_call(
        &mut self,
        method: SymbolId,
        owner: SymbolId,
        callee: &Expression,
        type_arguments: &[TypeReference],
        arguments: &[Argument],
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let method_name = self.symbol_name(method);
        if let Some(primitive) = self.primitive_of_symbol(owner)
            && method_name == "Parse"
        {
            return self.parse_call(primitive, arguments, span);
        }
        if let Some(primitive) = self.primitive_of_symbol(owner)
            && CONVERSION_METHODS.contains(&method_name)
        {
            return self.conversion_call(primitive, method_name, arguments, span);
        }
        if Some(owner) == self.library.console {
            return self.console_call(method_name, arguments, span);
        }
        if Some(owner) == self.library.test {
            return self.test_call(method_name, arguments, span);
        }
        if Some(owner) == self.library.trace {
            return self.trace_call(method_name, arguments, span);
        }
        if Some(owner) == self.library.hash {
            return self.hash_call(arguments, span);
        }
        if Some(owner) == self.library.processor && method_name == "InterruptEntryAddress" {
            return self.interrupt_entry_call(arguments, span);
        }
        if Some(owner) == self.library.benchmark {
            return self.keep_call(arguments, span);
        }
        if Some(owner) == self.library.gpu && method_name == "Run" {
            return self.gpu_run_call(arguments, expected, span);
        }
        if Some(owner) == self.library.gpu
            && let Some(kind) = DrawKind::of(method_name)
        {
            return self.gpu_draw_call(arguments, expected, span, kind);
        }
        let Some(signature) = self.method_signature(method, owner) else {
            self.check_loose_arguments(arguments);
            return Type::Error;
        };
        if self.symbol_kind(owner) == SymbolKind::Registers
            || Some(owner) == self.library.dma_region
            || Some(owner) == self.library.port
        {
            self.require_hardware_block(span);
        }
        let display_name = format!("{}.{method_name}", self.symbol_name(owner));
        if signature.receiver.is_some() {
            self.error(
                codes::METHOD_RECEIVER,
                callee.span,
                format!("`{display_name}` works on a value"),
                Some(format!("call it on a value: `value.{method_name}(...)`")),
            );
            self.check_loose_arguments(arguments);
            return Type::Error;
        }
        let inference = Inference::new(signature.inferred_parameters.clone());
        let result = self.check_call_arguments(
            &signature,
            &display_name,
            type_arguments,
            arguments,
            expected,
            span,
            inference,
        );
        // Порт передаёт 8, 16 или 32 бита.
        if Some(owner) == self.library.port {
            let element = self
                .call_type_arguments
                .get(&self.location(span))
                .and_then(|values| values.first())
                .map(|(_, value)| value.clone());
            if let Some(element) = element
                && !element.is_error()
                && !matches!(
                    self.underlying_primitive(&element),
                    Some(Primitive::UInt8 | Primitive::UInt16 | Primitive::UInt32)
                )
            {
                let message = format!(
                    "a port passes `uint8`, `uint16` or `uint32`, not `{}`",
                    self.describe(&element)
                );
                self.error(
                    codes::HARDWARE_ACCESS,
                    span,
                    message,
                    Some("write the width: `Port.Read<uint8>(port)`".to_string()),
                );
                return Type::Error;
            }
        }
        // Неделимые операции видеокарты — над 32-битными целыми.
        if Some(owner) == self.library.gpu
            && method_name == "NewArrayAtomic"
            && let Type::Named {
                arguments: parts, ..
            } = &result
            && let Some(element) = parts
                .first()
                .and_then(|array| self.gpu_atomic_array_element(array))
            && !element.is_error()
            && !matches!(
                self.underlying_primitive(&element),
                Some(Primitive::Int32 | Primitive::UInt32)
            )
        {
            let message = format!(
                "`GpuArrayAtomic` holds `int32` or `uint32`, not `{}`",
                self.describe(&element)
            );
            self.error(
                codes::GPU_CALL,
                span,
                message,
                Some("GPU atomic operations work on 32-bit integers".to_string()),
            );
            return Type::Error;
        }
        result
    }

    /// `vector.Length()`: метод, вызванный у значения.
    fn method_call(
        &mut self,
        object: &Expression,
        member: &Name,
        type_arguments: &[TypeReference],
        arguments: &[Argument],
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let object_type = match &object.kind {
            // `controller.controllerStatus.Read()`: у регистра устройства свои методы.
            // Тип `object` считается так же, как в `member`, но регистр сначала узнаётся.
            ExpressionKind::Member {
                object: inner,
                member: register_name,
            } if self.resolution(register_name.span).is_none()
                && self.referenced_type(inner).is_none() =>
            {
                let inner_type = self.check_expression(inner, None);
                if let Some(block) = self.device_registers_block(&self.underlying(&inner_type)) {
                    return self.register_call(block, register_name, member, arguments, span);
                }
                let object_type = self.field_type(&inner_type, register_name);
                let location = self.location(object.span);
                self.expression_types.insert(location, object_type.clone());
                object_type
            }
            _ => self.check_expression(object, None),
        };
        if object_type.is_error() {
            self.check_loose_arguments(arguments);
            return Type::Error;
        }
        let mut owner = self.method_owner_named(&object_type, &member.text);
        let mut method = owner.and_then(|owner| {
            self.program
                .methods
                .get(&owner)
                .and_then(|methods| methods.get(&member.text))
                .copied()
        });
        // `duration.AddWrapping(step)` у `distinct type Nanoseconds = uint64`: встроенные
        // методы основы-числа работают и с `distinct`-типом (и дают его же).
        let mut distinct_over = None;
        if method.is_none()
            && let Type::Named { symbol, .. } = &object_type
            && self.distinct_bases.contains_key(symbol)
            && let Type::Primitive(base) = self.underlying(&object_type)
            && let Some(&primitive_symbol) = self.primitive_symbols.get(&base)
            && let Some(&base_method) = self
                .program
                .methods
                .get(&primitive_symbol)
                .and_then(|methods| methods.get(&member.text))
            && !CONVERSION_METHODS.contains(&member.text.as_str())
        {
            owner = Some(primitive_symbol);
            method = Some(base_method);
            distinct_over = Some((Type::Primitive(base), object_type.clone()));
        }
        let (Some(owner), Some(method)) = (owner, method) else {
            // `this.compare(a, b)`: поле с функцией-значением.
            if self.has_field(&object_type, &member.text) {
                let field_type = self.field_type(&object_type, member);
                if let Type::Function(function) = self.underlying(&field_type) {
                    // Тип самого поля — для перевода в IR: вызывается прочитанное значение.
                    let callee_span = Span::new(object.span.start, member.span.end);
                    let location = self.location(callee_span);
                    self.expression_types.insert(location, field_type.clone());
                    return self.function_value_call(&function, arguments, expected, span);
                }
            }
            let type_name = self.describe(&object_type);
            let message = if self.has_field(&object_type, &member.text) {
                format!(
                    "`{}` is a field of `{type_name}`, not a method",
                    member.text
                )
            } else {
                format!("`{type_name}` has no method `{}`", member.text)
            };
            let help = owner.and_then(|owner| self.similar_method_hint(owner, &member.text));
            self.error(codes::UNKNOWN_MEMBER, member.span, message, help);
            self.check_loose_arguments(arguments);
            return Type::Error;
        };

        self.check_method_visibility(method, member.span);
        let location = self.location(span);
        self.call_targets.insert(location, method);
        let method_name = &member.text;
        let type_name = self.symbol_name(owner);
        if Some(owner) == self.library.region && method_name == "TextOf" {
            self.check_text_of_argument(arguments, span);
            return self
                .method_signature(method, owner)
                .map_or(Type::Error, |signature| signature.return_type);
        }
        if Some(owner) == self.library.region && method_name == "NewDynamic" {
            return self.new_dynamic_call(type_arguments, arguments, expected, span);
        }
        let signature = if CONVERSION_METHODS.contains(&method_name.as_str()) {
            None
        } else {
            self.method_signature(method, owner)
        };
        let signature = match (signature, &distinct_over) {
            (Some(signature), Some((base, distinct))) => {
                Some(replace_in_signature(signature, base, distinct))
            }
            (signature, _) => signature,
        };
        let Some(signature) = signature.filter(|signature| signature.receiver.is_some()) else {
            self.error(
                codes::METHOD_RECEIVER,
                member.span,
                format!("`{method_name}` does not take `this`"),
                Some(format!(
                    "call it through the type: `{type_name}.{method_name}(...)`"
                )),
            );
            self.check_loose_arguments(arguments);
            return Type::Error;
        };
        if let Some((Some(PassingMode::Exclusive), _)) = signature.receiver {
            self.require_changeable(object, Some(format!("`{method_name}` changes its value")));
        }
        if Some(owner) == self.library.gpu_thread
            && method_name == "ShareWithGroup"
            && !self.in_kernel
        {
            self.error(codes::GROUP_SHARING,
                member.span,
                "only a kernel shares values with its group of threads".to_string(),
                Some(
                    "call `thread.ShareWithGroup(value)` in the kernel itself: the whole group waits there"
                        .to_string(),
                ),
            );
        }
        if Some(owner) == self.library.atomic
            && method_name.contains("Wrapping")
            && let Type::Named { arguments, .. } = &object_type
            && arguments.first().is_some_and(|element| {
                self.underlying_primitive(element) == Some(Primitive::Boolean)
            })
        {
            self.error(
                codes::BUILTIN_CALL,
                member.span,
                format!("`{method_name}` needs an integer `Atomic`, not `Atomic<boolean>`"),
                Some("use `Store` or `Exchange` for a flag".to_string()),
            );
        }

        let mut inference = Inference::new(signature.inferred_parameters.clone());
        if let Type::Named {
            arguments: object_arguments,
            ..
        } = &object_type
        {
            for (index, argument) in object_arguments.iter().enumerate() {
                inference
                    .values
                    .insert(TypeParameter { owner, index }, argument.clone());
            }
        }
        let display_name = format!("{type_name}.{method_name}");
        let is_device_memory = Some(owner) == self.library.dma_region;
        if is_device_memory {
            self.require_hardware_block(span);
        }
        let result = self.check_call_arguments(
            &signature,
            &display_name,
            type_arguments,
            arguments,
            expected,
            span,
            inference,
        );
        // `buffer.Read<uint32>(offset)`: устройство видит память байтами, поэтому читать и
        // писать можно только целые.
        if is_device_memory && matches!(method_name.as_str(), "Read" | "Write") {
            let element = self
                .call_type_arguments
                .get(&self.location(span))
                .and_then(|values| values.first())
                .map(|(_, value)| value.clone());
            if let Some(element) = element
                && !element.is_error()
                && !self
                    .underlying_primitive(&element)
                    .is_some_and(Primitive::is_integer)
            {
                let message = format!(
                    "device memory holds integers, not `{}`",
                    self.describe(&element)
                );
                self.error(
                    codes::HARDWARE_ACCESS,
                    span,
                    message,
                    Some("write the type: `buffer.Read<uint32>(offset)`".to_string()),
                );
                return Type::Error;
            }
        }
        // `frame.NewAtomic(1.5)`: тип ячейки выводится из значения — проверяем его здесь.
        if Some(owner) == self.library.region
            && method_name == "NewAtomic"
            && let Type::Named {
                arguments: parts, ..
            } = &result
            && let Some(Type::Named {
                arguments: cell, ..
            }) = parts.first()
            && let Some(element) = cell.first()
            && !element.is_error()
            && !matches!(self.underlying_primitive(element), Some(primitive)
                if primitive.is_integer() || primitive == Primitive::Boolean)
        {
            let message = format!(
                "`Atomic` holds an integer or `boolean`, not `{}`",
                self.describe(element)
            );
            self.error(
                codes::INVALID_TYPE_ARGUMENT,
                span,
                message,
                Some("share bigger data between tasks through a queue".to_string()),
            );
            return Type::Error;
        }
        result
    }

    /// Тип, в котором ищутся методы значения: сама структура или встроенный тип примитива.
    pub(crate) fn method_owner(&self, value_type: &Type) -> Option<SymbolId> {
        match value_type {
            Type::Named { symbol, .. } => Some(*symbol),
            // `shape.Area()` при `<Shape T>`: методы ищутся в контракте (первом своём, если
            // их несколько; нужный по имени выбирает `method_owner_named`).
            Type::Parameter(_) => {
                self.contracts_of(value_type)
                    .iter()
                    .find_map(|contract| match contract {
                        crate::types::Contract::User(contract) => Some(*contract),
                        _ => None,
                    })
            }
            Type::Primitive(primitive) => self.primitive_symbols.get(primitive).copied(),
            // `shape.Area()` у `dynamic Shape`: методы контракта.
            Type::Dynamic(contract) => Some(*contract),
            _ => None,
        }
    }

    /// Как `method_owner`, но у `<Shape + Named T>` — тот свой контракт, где есть метод
    /// `name`.
    pub(crate) fn method_owner_named(&self, value_type: &Type, name: &str) -> Option<SymbolId> {
        if matches!(value_type, Type::Parameter(_)) {
            let has_method = |contract: SymbolId| {
                self.program
                    .methods
                    .get(&contract)
                    .is_some_and(|methods| methods.contains_key(name))
            };
            let found = self
                .contracts_of(value_type)
                .iter()
                .find_map(|contract| match contract {
                    crate::types::Contract::User(contract) if has_method(*contract) => {
                        Some(*contract)
                    }
                    _ => None,
                });
            if found.is_some() {
                return found;
            }
        }
        self.method_owner(value_type)
    }

    pub(crate) fn primitive_of_symbol(&self, symbol: SymbolId) -> Option<Primitive> {
        (self.symbol_kind(symbol) == SymbolKind::BuiltinType)
            .then(|| Primitive::from_name(self.symbol_name(symbol)))
            .flatten()
    }

    /// Можно ли заполнить значение нулями: числа, `boolean`, `index`, векторы и структуры
    /// из них (и `distinct` над ними). Ресурсы, перечисления, текст, массивы — нельзя.
    pub(crate) fn is_zeroable(&self, value_type: &Type) -> bool {
        if self.is_resource(value_type) {
            return false;
        }
        match value_type {
            Type::Primitive(primitive) => !matches!(primitive, Primitive::Void),
            Type::Named { symbol, arguments } => {
                if let Some(base) = self.distinct_bases.get(symbol) {
                    return self.is_zeroable(&base.substitute(*symbol, arguments));
                }
                if let Some(fields) = self.struct_fields.get(symbol) {
                    return fields.iter().all(|field| {
                        self.is_zeroable(&field.field_type.substitute(*symbol, arguments))
                    });
                }
                false
            }
            _ => false,
        }
    }

    /// Сигнатура метода из `extend` или встроенного метода целых чисел.
    pub(crate) fn method_signature(&self, method: SymbolId, owner: SymbolId) -> Option<Signature> {
        if let Some(signature) = self.functions.get(&method) {
            return Some(signature.clone());
        }
        if Some(owner) == self.library.region {
            return self.region_method_signature(method);
        }
        if Some(owner) == self.library.atomic {
            return self.atomic_method_signature(method, owner);
        }
        if Some(owner) == self.library.text {
            return self.text_method_signature(method);
        }
        if Some(owner) == self.library.dma_region {
            return self.dma_method_signature(method, owner);
        }
        if Some(owner) == self.library.file || Some(owner) == self.library.clock {
            return self.system_method_signature(method, owner);
        }
        if Some(owner) == self.library.screen {
            return self.screen_method_signature(method);
        }
        if Some(owner) == self.library.gamepad {
            return self.gamepad_method_signature(method);
        }
        if Some(owner) == self.library.audio_output {
            return self.audio_output_method_signature(method);
        }
        if Some(owner) == self.library.network {
            return self.network_method_signature(method);
        }
        if Some(owner) == self.library.option || Some(owner) == self.library.result {
            return self.option_method_signature(method, owner);
        }
        if Some(owner) == self.library.gpu_array {
            return self.gpu_array_method_signature(method, owner);
        }
        // `bytes.ReadLittleEndian32(at)`, `bytes.WriteBigEndian16(at, value)`.
        if Some(owner) == self.library.array
            && let Some((width, _, is_write)) = byte_method(self.symbol_name(method))
        {
            let element = TypeParameter { owner, index: 0 };
            let number = Type::Primitive(match width {
                2 => Primitive::UInt16,
                4 => Primitive::UInt32,
                _ => Primitive::UInt64,
            });
            let mut parameters = vec![FieldInfo::new(Some("at".to_string()), Type::index())];
            if is_write {
                parameters.push(FieldInfo::new(Some("value".to_string()), number.clone()));
            }
            return Some(Signature {
                inferred_parameters: vec![element],
                explicit_parameters: Vec::new(),
                receiver: Some((
                    is_write.then_some(PassingMode::Exclusive),
                    Type::Named {
                        symbol: owner,
                        arguments: vec![Type::Parameter(element)],
                    },
                )),
                parameters,
                return_type: if is_write { Type::void() } else { number },
            });
        }
        // `slots.Take(i)`: элемент массива ресурсов уходит вызывающему, на его месте — `None`.
        if Some(owner) == self.library.array && self.symbol_name(method) == "Take" {
            let element = TypeParameter { owner, index: 0 };
            return Some(Signature {
                inferred_parameters: vec![element],
                explicit_parameters: Vec::new(),
                receiver: Some((
                    Some(PassingMode::Exclusive),
                    Type::Named {
                        symbol: owner,
                        arguments: vec![Type::Parameter(element)],
                    },
                )),
                parameters: vec![FieldInfo::new(Some("index".to_string()), Type::index())],
                return_type: Type::Parameter(element),
            });
        }
        if Some(owner) == self.library.gpu_atomic_array {
            return self.gpu_atomic_array_method_signature(method, owner);
        }
        if Some(owner) == self.library.gpu_texture || Some(owner) == self.library.gpu_float_texture
        {
            return self.gpu_texture_method_signature(method, owner);
        }
        if Some(owner) == self.library.gpu_depth_buffer {
            let coordinate = |name: &str| {
                FieldInfo::new(Some(name.to_string()), Type::Primitive(Primitive::UInt32))
            };
            let (passing, parameters, return_type) = match self.symbol_name(method) {
                "Read" => (
                    None,
                    vec![coordinate("x"), coordinate("y")],
                    Type::Primitive(Primitive::Float32),
                ),
                "Clear" => (Some(PassingMode::Exclusive), Vec::new(), Type::void()),
                "Width" | "Height" => (None, Vec::new(), Type::Primitive(Primitive::UInt32)),
                "Release" => (Some(PassingMode::Owned), Vec::new(), Type::void()),
                _ => return None,
            };
            return Some(Signature {
                inferred_parameters: Vec::new(),
                explicit_parameters: Vec::new(),
                receiver: Some((
                    passing,
                    Type::Named {
                        symbol: owner,
                        arguments: Vec::new(),
                    },
                )),
                parameters,
                return_type,
            });
        }
        // `Gpu.NewDepthBuffer(width, height)`: глубина 1 (дальняя плоскость) во всех точках.
        if Some(owner) == self.library.gpu && self.symbol_name(method) == "NewDepthBuffer" {
            let size = |name: &str| {
                FieldInfo::new(Some(name.to_string()), Type::Primitive(Primitive::UInt32))
            };
            return Some(Signature {
                inferred_parameters: Vec::new(),
                explicit_parameters: Vec::new(),
                receiver: None,
                parameters: vec![size("width"), size("height")],
                return_type: self.gpu_result(Type::Named {
                    symbol: self.library.gpu_depth_buffer?,
                    arguments: Vec::new(),
                })?,
            });
        }
        // `Gpu.NewTexture(width, height, color)`: текстура, залитая одним цветом
        // (`NewTextureFloat` — дробная).
        if Some(owner) == self.library.gpu
            && matches!(
                self.symbol_name(method),
                "NewTexture" | "NewTextureSrgb" | "NewTextureFloat"
            )
        {
            let texture = if self.symbol_name(method) != "NewTextureFloat" {
                self.library.gpu_texture?
            } else {
                self.library.gpu_float_texture?
            };
            let size = |name: &str| {
                FieldInfo::new(Some(name.to_string()), Type::Primitive(Primitive::UInt32))
            };
            return Some(Signature {
                inferred_parameters: Vec::new(),
                explicit_parameters: Vec::new(),
                receiver: None,
                parameters: vec![
                    size("width"),
                    size("height"),
                    FieldInfo::new(
                        Some("color".to_string()),
                        Type::Primitive(Primitive::Vector4Float32),
                    ),
                ],
                return_type: self.gpu_result(Type::Named {
                    symbol: texture,
                    arguments: Vec::new(),
                })?,
            });
        }
        // `thread.ShareWithGroup(value)`: значения всех потоков группы.
        if Some(owner) == self.library.gpu_thread && self.symbol_name(method) == "ShareWithGroup" {
            let element = TypeParameter {
                owner: method,
                index: 0,
            };
            return Some(Signature {
                inferred_parameters: vec![element],
                explicit_parameters: Vec::new(),
                receiver: Some((
                    None,
                    Type::Named {
                        symbol: owner,
                        arguments: Vec::new(),
                    },
                )),
                parameters: vec![FieldInfo::new(
                    Some("value".to_string()),
                    Type::Parameter(element),
                )],
                return_type: Type::Named {
                    symbol: self.library.group_values?,
                    arguments: vec![Type::Parameter(element)],
                },
            });
        }
        if Some(owner) == self.library.group_values && self.symbol_name(method) == "Count" {
            let element = TypeParameter { owner, index: 0 };
            return Some(Signature {
                inferred_parameters: vec![element],
                explicit_parameters: Vec::new(),
                receiver: Some((
                    None,
                    Type::Named {
                        symbol: owner,
                        arguments: vec![Type::Parameter(element)],
                    },
                )),
                parameters: Vec::new(),
                return_type: Type::Primitive(Primitive::UInt32),
            });
        }
        if Some(owner) == self.library.gpu
            && matches!(self.symbol_name(method), "NewArray" | "NewArrayAtomic")
        {
            let element = TypeParameter {
                owner: method,
                index: 0,
            };
            let array = if self.symbol_name(method) == "NewArray" {
                self.library.gpu_array?
            } else {
                self.library.gpu_atomic_array?
            };
            return Some(Signature {
                inferred_parameters: vec![element],
                explicit_parameters: vec![element],
                receiver: None,
                parameters: vec![
                    FieldInfo::new(
                        Some("count".to_string()),
                        Type::Primitive(Primitive::UInt32),
                    ),
                    FieldInfo::new(Some("initial".to_string()), Type::Parameter(element)),
                ],
                return_type: self.gpu_result(Type::Named {
                    symbol: array,
                    arguments: vec![Type::Parameter(element)],
                })?,
            });
        }
        if Some(owner) == self.library.port {
            let element = TypeParameter {
                owner: method,
                index: 0,
            };
            let port = FieldInfo::new(Some("port".to_string()), Type::Primitive(Primitive::UInt16));
            let (parameters, return_type) = match self.symbol_name(method) {
                "Read" => (vec![port], Type::Parameter(element)),
                "Write" => (
                    vec![
                        port,
                        FieldInfo::new(Some("value".to_string()), Type::Parameter(element)),
                    ],
                    Type::void(),
                ),
                _ => return None,
            };
            return Some(Signature {
                inferred_parameters: vec![element],
                explicit_parameters: vec![element],
                receiver: None,
                parameters,
                return_type,
            });
        }
        if Some(owner) == self.library.processor {
            let (parameters, return_type) = match self.symbol_name(method) {
                "ReadTimestampCounter" => (Vec::new(), Type::Primitive(Primitive::UInt64)),
                "Pause" | "MemoryBarrier" => (Vec::new(), Type::void()),
                // Биты возможностей процессора; разбирает их `standard.processor`.
                "Features" => (Vec::new(), Type::Primitive(Primitive::UInt64)),
                // `Processor.WaitUntil(status.Read().ready, timeoutMicroseconds: 500)`:
                // условие вычисляется заново на каждом шаге ожидания.
                "WaitUntil" => (
                    vec![
                        FieldInfo::new(Some("condition".to_string()), Type::boolean()),
                        FieldInfo::new(
                            Some("timeoutMicroseconds".to_string()),
                            Type::Primitive(Primitive::UInt64),
                        ),
                    ],
                    Type::Named {
                        symbol: self.library.result?,
                        arguments: vec![
                            Type::void(),
                            Type::Named {
                                symbol: self.library.wait_error?,
                                arguments: Vec::new(),
                            },
                        ],
                    },
                ),
                _ => return None,
            };
            return Some(Signature {
                inferred_parameters: Vec::new(),
                explicit_parameters: Vec::new(),
                receiver: None,
                parameters,
                return_type,
            });
        }
        if self.symbol_kind(owner) == SymbolKind::Registers {
            return self.registers_at_signature(owner);
        }
        let primitive = self.primitive_of_symbol(owner)?;
        let value = Type::Primitive(primitive);
        let float32 = Type::Primitive(Primitive::Float32);
        let name = self.symbol_name(method);
        let other = || vec![FieldInfo::new(Some("other".to_string()), value.clone())];
        // (есть ли `this`, параметры, результат)
        let (takes_this, parameters, return_type) = if primitive.is_integer() {
            match name {
                "AddWrapping" | "SubtractWrapping" | "MultiplyWrapping" | "AddSaturating"
                | "SubtractSaturating" => (true, other(), value.clone()),
                "AddChecked" | "SubtractChecked" | "MultiplyChecked" => {
                    (true, other(), self.option_of(value.clone()))
                }
                "Minimum" | "Maximum" => (true, other(), value.clone()),
                "OnesCount" | "LeadingZerosCount" | "TrailingZerosCount" => {
                    (true, Vec::new(), value.clone())
                }
                // Модуль — только у чисел со знаком; у наименьшего числа модуля в типе нет,
                // и это переполнение, как у `-x`.
                "Absolute" if !primitive.is_unsigned_integer() => (true, Vec::new(), value.clone()),
                _ => return None,
            }
        } else if primitive.is_float() {
            match name {
                "SquareRoot" | "Absolute" | "Floor" | "Ceiling" | "Round" | "Truncate" => {
                    (true, Vec::new(), value.clone())
                }
                // Биты числа: `float32` ↔ `uint32`, `float64` ↔ `uint64`.
                "Bits" => (true, Vec::new(), Type::Primitive(bits_type(primitive))),
                "FromBits" => (
                    false,
                    vec![FieldInfo::new(
                        Some("raw".to_string()),
                        Type::Primitive(bits_type(primitive)),
                    )],
                    value.clone(),
                ),
                "Minimum" | "Maximum" => (true, other(), value.clone()),
                _ => return None,
            }
        } else if primitive.is_vector() {
            match name {
                "Filled" => (
                    false,
                    vec![FieldInfo::new(Some("value".to_string()), float32)],
                    value.clone(),
                ),
                "Dot" => (true, other(), float32),
                "Length" => (true, Vec::new(), float32),
                "Scaled" => (
                    true,
                    vec![FieldInfo::new(Some("factor".to_string()), float32)],
                    value.clone(),
                ),
                "Minimum" | "Maximum" => (true, other(), value.clone()),
                "Absolute" | "SquareRoot" => (true, Vec::new(), value.clone()),
                _ => return None,
            }
        } else {
            return None;
        };
        Some(Signature {
            inferred_parameters: Vec::new(),
            explicit_parameters: Vec::new(),
            receiver: takes_this.then(|| (None, value.clone())),
            parameters,
            return_type,
        })
    }

    /// Файлы целиком и время.
    fn system_method_signature(&self, method: SymbolId, owner: SymbolId) -> Option<Signature> {
        let text = || Type::Named {
            symbol: self.library.text.expect("Text есть всегда"),
            arguments: Vec::new(),
        };
        let path = || FieldInfo::new(Some("path".to_string()), text());
        let file_result = |value: Type| -> Option<Type> {
            Some(Type::Named {
                symbol: self.library.result?,
                arguments: vec![
                    value,
                    Type::Named {
                        symbol: self.library.file_error?,
                        arguments: Vec::new(),
                    },
                ],
            })
        };
        let (parameters, return_type) = if Some(owner) == self.library.clock {
            match self.symbol_name(method) {
                "Nanoseconds" => (Vec::new(), Type::Primitive(Primitive::UInt64)),
                "UnixNanoseconds" => (Vec::new(), Type::Primitive(Primitive::Int64)),
                "LocalOffsetSeconds" => (Vec::new(), Type::Primitive(Primitive::Int32)),
                "Sleep" => (
                    vec![FieldInfo::new(
                        Some("microseconds".to_string()),
                        Type::Primitive(Primitive::UInt64),
                    )],
                    Type::void(),
                ),
                _ => return None,
            }
        } else {
            match self.symbol_name(method) {
                "Write" => (
                    vec![
                        path(),
                        FieldInfo::new(
                            Some("bytes".to_string()),
                            Type::Named {
                                symbol: self.library.array?,
                                arguments: vec![Type::Primitive(Primitive::UInt8)],
                            },
                        ),
                    ],
                    file_result(Type::void())?,
                ),
                "WriteText" => (
                    vec![path(), FieldInfo::new(Some("text".to_string()), text())],
                    file_result(Type::void())?,
                ),
                "Exists" | "IsFolder" => (vec![path()], Type::boolean()),
                "Delete" | "CreateFolder" | "DeleteFolder" => {
                    (vec![path()], file_result(Type::void())?)
                }
                "Rename" => (
                    vec![path(), FieldInfo::new(Some("newPath".to_string()), text())],
                    file_result(Type::void())?,
                ),
                _ => return None,
            }
        };
        Some(Signature {
            inferred_parameters: Vec::new(),
            explicit_parameters: Vec::new(),
            receiver: None,
            parameters,
            return_type,
        })
    }

    /// Геймпады: `Gamepad.IsConnected(player)`, кнопки, стики, курки, вибрация.
    fn gamepad_method_signature(&self, method: SymbolId) -> Option<Signature> {
        let player = || {
            FieldInfo::new(
                Some("player".to_string()),
                Type::Primitive(Primitive::UInt32),
            )
        };
        let button = || -> Option<FieldInfo> {
            Some(FieldInfo::new(
                Some("button".to_string()),
                Type::Named {
                    symbol: self.library.gamepad_button?,
                    arguments: Vec::new(),
                },
            ))
        };
        let float = |name: &str| {
            FieldInfo::new(Some(name.to_string()), Type::Primitive(Primitive::Float32))
        };
        let (parameters, return_type) = match self.symbol_name(method) {
            "IsConnected" => (vec![player()], Type::boolean()),
            "IsButtonDown" | "WasButtonPressed" => (vec![player(), button()?], Type::boolean()),
            "StickLeft" | "StickRight" => {
                (vec![player()], Type::Primitive(Primitive::Vector2Float32))
            }
            "TriggerLeft" | "TriggerRight" => (vec![player()], Type::Primitive(Primitive::Float32)),
            "Vibrate" => (vec![player(), float("low"), float("high")], Type::void()),
            _ => return None,
        };
        Some(Signature {
            inferred_parameters: Vec::new(),
            explicit_parameters: Vec::new(),
            receiver: None,
            parameters,
            return_type,
        })
    }

    /// Вывод звука: `AudioOutput.Open(sampleRate)`, `FramesWanted()`, `Write(samples)`,
    /// `IsOpen()`, `Close()`.
    fn audio_output_method_signature(&self, method: SymbolId) -> Option<Signature> {
        let (parameters, return_type) = match self.symbol_name(method) {
            "Open" => (
                vec![FieldInfo::new(
                    Some("sampleRate".to_string()),
                    Type::Primitive(Primitive::UInt32),
                )],
                Type::Named {
                    symbol: self.library.result?,
                    arguments: vec![
                        Type::void(),
                        Type::Named {
                            symbol: self.library.audio_error?,
                            arguments: Vec::new(),
                        },
                    ],
                },
            ),
            "FramesWanted" => (Vec::new(), Type::index()),
            "Write" => (
                vec![FieldInfo::new(
                    Some("samples".to_string()),
                    Type::Named {
                        symbol: self.library.array?,
                        arguments: vec![Type::Primitive(Primitive::Float32)],
                    },
                )],
                Type::index(),
            ),
            "IsOpen" => (Vec::new(), Type::boolean()),
            "Close" => (Vec::new(), Type::void()),
            _ => return None,
        };
        Some(Signature {
            inferred_parameters: Vec::new(),
            explicit_parameters: Vec::new(),
            receiver: None,
            parameters,
            return_type,
        })
    }

    /// Сеть (основа `standard.network`): `Network.UdpOpen(port)`, `UdpPort(socket)`,
    /// `UdpSend(socket, high, low, port, bytes)`, `UdpReceive(socket, buffer)`,
    /// `UdpSender(part)`, `UdpClose(socket)`, `Resolve(name)`, `ResolvedAddress(number, part)`.
    /// Ответ — `int64` (см. `NETWORK_METHODS`), части адреса — `uint64`.
    fn network_method_signature(&self, method: SymbolId) -> Option<Signature> {
        let number = |name: &str, primitive: Primitive| {
            FieldInfo::new(Some(name.to_string()), Type::Primitive(primitive))
        };
        let array = |name: &str, element: Primitive, exclusive: bool| -> Option<FieldInfo> {
            let mut field = FieldInfo::new(
                Some(name.to_string()),
                Type::Named {
                    symbol: self.library.array?,
                    arguments: vec![Type::Primitive(element)],
                },
            );
            if exclusive {
                field.passing = Some(PassingMode::Exclusive);
            }
            Some(field)
        };
        let socket = || number("socket", Primitive::UInt64);
        let answer = Type::Primitive(Primitive::Int64);
        let (parameters, return_type) = match self.symbol_name(method) {
            "UdpOpen" => (vec![number("port", Primitive::UInt32)], answer),
            "UdpPort" => (vec![socket()], answer),
            "UdpSend" => (
                vec![
                    socket(),
                    number("high", Primitive::UInt64),
                    number("low", Primitive::UInt64),
                    number("port", Primitive::UInt32),
                    array("bytes", Primitive::UInt8, false)?,
                ],
                answer,
            ),
            "UdpReceive" => (
                vec![socket(), array("buffer", Primitive::UInt8, true)?],
                answer,
            ),
            "UdpSender" => (
                vec![number("part", Primitive::UInt32)],
                Type::Primitive(Primitive::UInt64),
            ),
            "UdpClose" => (vec![socket()], Type::void()),
            "Resolve" => (
                vec![FieldInfo::new(
                    Some("name".to_string()),
                    Type::Named {
                        symbol: self.library.text?,
                        arguments: Vec::new(),
                    },
                )],
                answer,
            ),
            "ResolvedAddress" => (
                vec![
                    number("number", Primitive::UInt32),
                    number("part", Primitive::UInt32),
                ],
                Type::Primitive(Primitive::UInt64),
            ),
            "TcpListen" => (vec![number("port", Primitive::UInt32)], answer),
            "TcpAccept" | "TcpState" | "TcpPort" => (vec![socket()], answer),
            "TcpConnect" => (
                vec![
                    number("high", Primitive::UInt64),
                    number("low", Primitive::UInt64),
                    number("port", Primitive::UInt32),
                ],
                answer,
            ),
            "TcpSend" => (
                vec![socket(), array("bytes", Primitive::UInt8, false)?],
                answer,
            ),
            "TcpReceive" => (
                vec![socket(), array("buffer", Primitive::UInt8, true)?],
                answer,
            ),
            "TcpPeer" => (
                vec![socket(), number("part", Primitive::UInt32)],
                Type::Primitive(Primitive::UInt64),
            ),
            "TcpClose" => (vec![socket()], Type::void()),
            _ => return None,
        };
        Some(Signature {
            inferred_parameters: Vec::new(),
            explicit_parameters: Vec::new(),
            receiver: None,
            parameters,
            return_type,
        })
    }

    /// Экран и ввод: `Screen.Open(width, height, title)`, `Screen.Show(texture)`, вопросы о
    /// клавишах и мыши, `Screen.Close()`.
    fn screen_method_signature(&self, method: SymbolId) -> Option<Signature> {
        let screen_result = || -> Option<Type> {
            Some(Type::Named {
                symbol: self.library.result?,
                arguments: vec![
                    Type::void(),
                    Type::Named {
                        symbol: self.library.screen_error?,
                        arguments: Vec::new(),
                    },
                ],
            })
        };
        let key = || -> Option<FieldInfo> {
            Some(FieldInfo::new(
                Some("key".to_string()),
                Type::Named {
                    symbol: self.library.key?,
                    arguments: Vec::new(),
                },
            ))
        };
        let uint32 =
            |name: &str| FieldInfo::new(Some(name.to_string()), Type::Primitive(Primitive::UInt32));
        let (parameters, return_type) = match self.symbol_name(method) {
            "Open" => (
                vec![
                    uint32("width"),
                    uint32("height"),
                    FieldInfo::new(
                        Some("title".to_string()),
                        Type::Named {
                            symbol: self.library.text?,
                            arguments: Vec::new(),
                        },
                    ),
                ],
                screen_result()?,
            ),
            "Show" => (
                vec![FieldInfo::new(
                    Some("texture".to_string()),
                    Type::Named {
                        symbol: self.library.gpu_texture?,
                        arguments: Vec::new(),
                    },
                )],
                screen_result()?,
            ),
            "IsOpen" | "IsInBackground" => (Vec::new(), Type::boolean()),
            "IsKeyDown" | "WasKeyPressed" => (vec![key()?], Type::boolean()),
            "MouseX" | "MouseY" | "MouseWheel" | "MouseMovementX" | "MouseMovementY" => {
                (Vec::new(), Type::Primitive(Primitive::Float32))
            }
            // Набранный текст — новый текст, поэтому в регионе вызывающего, как `Concatenate`.
            "TypedText" => (
                vec![FieldInfo::new(
                    Some("frame".to_string()),
                    Type::Named {
                        symbol: self.library.region?,
                        arguments: Vec::new(),
                    },
                )],
                Type::Named {
                    symbol: self.library.result?,
                    arguments: vec![
                        Type::Named {
                            symbol: self.library.text?,
                            arguments: Vec::new(),
                        },
                        Type::Named {
                            symbol: self.library.memory_error?,
                            arguments: Vec::new(),
                        },
                    ],
                },
            ),
            "MouseCapture" => (
                vec![FieldInfo::new(
                    Some("captured".to_string()),
                    Type::boolean(),
                )],
                Type::void(),
            ),
            "Close" => (Vec::new(), Type::void()),
            _ => return None,
        };
        Some(Signature {
            inferred_parameters: Vec::new(),
            explicit_parameters: Vec::new(),
            receiver: None,
            parameters,
            return_type,
        })
    }

    /// Память устройства (правило F): только чтение и запись чисел по значению.
    fn dma_method_signature(&self, method: SymbolId, owner: SymbolId) -> Option<Signature> {
        let region = Type::Named {
            symbol: owner,
            arguments: Vec::new(),
        };
        let element = TypeParameter {
            owner: method,
            index: 0,
        };
        let offset = || FieldInfo::new(Some("offset".to_string()), Type::index());
        let (receiver, inferred, explicit, parameters, return_type) = match self.symbol_name(method)
        {
            "Allocate" => (
                None,
                Vec::new(),
                Vec::new(),
                vec![FieldInfo::new(Some("byteCount".to_string()), Type::index())],
                Type::Named {
                    symbol: self.library.result?,
                    arguments: vec![
                        region.clone(),
                        Type::Named {
                            symbol: self.library.memory_error?,
                            arguments: Vec::new(),
                        },
                    ],
                },
            ),
            "ByteCount" => (
                Some(None),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Type::index(),
            ),
            "DeviceAddress" => (
                Some(None),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Type::Primitive(Primitive::UInt64),
            ),
            "Read" => (
                Some(None),
                vec![element],
                vec![element],
                vec![offset()],
                Type::Parameter(element),
            ),
            "Write" => (
                Some(None),
                vec![element],
                vec![element],
                vec![
                    offset(),
                    FieldInfo::new(Some("value".to_string()), Type::Parameter(element)),
                ],
                Type::void(),
            ),
            "Release" => (
                Some(Some(PassingMode::Owned)),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Type::void(),
            ),
            _ => return None,
        };
        Some(Signature {
            inferred_parameters: inferred,
            explicit_parameters: explicit,
            receiver: receiver.map(|passing| (passing, region)),
            parameters,
            return_type,
        })
    }

    /// `name.Bytes()`: байты UTF-8 только для чтения (`Array<uint8>`, без копирования).
    /// `name.Characters()`: символы текста для `for` — коды Unicode (`uint32`).
    fn text_method_signature(&self, method: SymbolId) -> Option<Signature> {
        let text = Type::Named {
            symbol: self.library.text?,
            arguments: Vec::new(),
        };
        let mut parameters = Vec::new();
        let return_type = match self.symbol_name(method) {
            // `name.Part(start, end)`: байты `start..end` того же текста, без копирования.
            "Part" => {
                parameters = vec![
                    FieldInfo::new(Some("start".to_string()), Type::index()),
                    FieldInfo::new(Some("end".to_string()), Type::index()),
                ];
                text.clone()
            }
            "Bytes" => Type::Named {
                symbol: self.library.array?,
                arguments: vec![Type::Primitive(Primitive::UInt8)],
            },
            "Characters" => Type::Named {
                symbol: self.library.text_characters?,
                arguments: Vec::new(),
            },
            _ => return None,
        };
        Some(Signature {
            inferred_parameters: Vec::new(),
            explicit_parameters: Vec::new(),
            receiver: Some((None, text)),
            parameters,
            return_type,
        })
    }

    /// `frame.NewArray(count, initial)`: массив из `count` копий `initial` в регионе.
    /// Результат — `Result<Array<T>, MemoryError>`: регион может быть заполнен (правило B).
    fn region_method_signature(&self, method: SymbolId) -> Option<Signature> {
        let text = Type::Named {
            symbol: self.library.text?,
            arguments: Vec::new(),
        };
        let text_result = Type::Named {
            symbol: self.library.result?,
            arguments: vec![
                text.clone(),
                Type::Named {
                    symbol: self.library.memory_error?,
                    arguments: Vec::new(),
                },
            ],
        };
        match self.symbol_name(method) {
            // `frame.Concatenate(first, second)`: новый текст в регионе — байты обоих подряд.
            "Concatenate" => {
                return Some(Signature {
                    inferred_parameters: Vec::new(),
                    explicit_parameters: Vec::new(),
                    receiver: Some((None, self.region_type())),
                    parameters: vec![
                        FieldInfo::new(Some("first".to_string()), text.clone()),
                        FieldInfo::new(Some("second".to_string()), text),
                    ],
                    return_type: text_result,
                });
            }
            // `frame.TextOf(value)`: значение видом, как его показывает `Console.Print`.
            // Принимает разные типы, поэтому проверяется отдельно (`text_of_call`).
            "TextOf" => {
                return Some(Signature {
                    inferred_parameters: Vec::new(),
                    explicit_parameters: Vec::new(),
                    receiver: Some((None, self.region_type())),
                    parameters: vec![FieldInfo::new(Some("value".to_string()), Type::Error)],
                    return_type: text_result,
                });
            }
            // `frame.NewPartition(capacity)`: раздел — кусок региона со своим счётчиком
            // занятого (правило E): разделы разных задач выделяют память параллельно.
            "NewPartition" => {
                return Some(Signature {
                    inferred_parameters: Vec::new(),
                    explicit_parameters: Vec::new(),
                    receiver: Some((None, self.region_type())),
                    parameters: vec![FieldInfo::new(Some("capacity".to_string()), Type::index())],
                    return_type: Type::Named {
                        symbol: self.library.result?,
                        arguments: vec![
                            self.region_type(),
                            Type::Named {
                                symbol: self.library.memory_error?,
                                arguments: Vec::new(),
                            },
                        ],
                    },
                });
            }
            // `frame.ReadFile(path)`, `frame.ReadFileText(path)`: файл целиком в регионе;
            // `frame.ReadFolder(path)` — имена в папке текстом.
            "ReadFile" | "ReadFileText" | "ReadFolder" => {
                let value = if self.symbol_name(method) == "ReadFile" {
                    Type::Named {
                        symbol: self.library.array?,
                        arguments: vec![Type::Primitive(Primitive::UInt8)],
                    }
                } else {
                    text.clone()
                };
                return Some(Signature {
                    inferred_parameters: Vec::new(),
                    explicit_parameters: Vec::new(),
                    receiver: Some((None, self.region_type())),
                    parameters: vec![FieldInfo::new(Some("path".to_string()), text)],
                    return_type: Type::Named {
                        symbol: self.library.result?,
                        arguments: vec![
                            value,
                            Type::Named {
                                symbol: self.library.file_error?,
                                arguments: Vec::new(),
                            },
                        ],
                    },
                });
            }
            // `frame.TextFromBytes(bytes)`: копия байтов в регионе, если это UTF-8.
            "TextFromBytes" => {
                return Some(Signature {
                    inferred_parameters: Vec::new(),
                    explicit_parameters: Vec::new(),
                    receiver: Some((None, self.region_type())),
                    parameters: vec![FieldInfo::new(
                        Some("bytes".to_string()),
                        Type::Named {
                            symbol: self.library.array?,
                            arguments: vec![Type::Primitive(Primitive::UInt8)],
                        },
                    )],
                    return_type: Type::Named {
                        symbol: self.library.result?,
                        arguments: vec![
                            text,
                            Type::Named {
                                symbol: self.library.text_error?,
                                arguments: Vec::new(),
                            },
                        ],
                    },
                });
            }
            "NewArray" | "CopyOf" | "NewAtomic" | "NewColumns" | "GrowArray" => {}
            _ => return None,
        }
        let element_parameter = TypeParameter {
            owner: method,
            index: 0,
        };
        let element = Type::Parameter(element_parameter);
        let array = Type::Named {
            symbol: self.library.array?,
            arguments: vec![element.clone()],
        };
        let memory_error = Type::Named {
            symbol: self.library.memory_error?,
            arguments: Vec::new(),
        };
        Some(Signature {
            inferred_parameters: vec![element_parameter],
            // `frame.NewArray<Option<GpuTexture>>(count, Option.None)`: тип элемента можно
            // написать, когда из `initial` его не узнать.
            explicit_parameters: vec![element_parameter],
            receiver: Some((None, self.region_type())),
            // `frame.CopyOf(array)`: копия элементов в регионе — изменяемая, даже если
            // исходный массив — постоянная таблица.
            parameters: if self.symbol_name(method) == "CopyOf" {
                vec![FieldInfo::new(Some("array".to_string()), array.clone())]
            } else if self.symbol_name(method) == "GrowArray" {
                // `frame.GrowArray(array, count, filler)`: продлить на месте, если массив —
                // последнее выделение региона; новые элементы — копии `filler`.
                vec![
                    FieldInfo::new(Some("array".to_string()), array.clone()),
                    FieldInfo::new(Some("count".to_string()), Type::index()),
                    FieldInfo::new(Some("filler".to_string()), element.clone()),
                ]
            } else if self.symbol_name(method) == "NewAtomic" {
                vec![FieldInfo::new(Some("initial".to_string()), element.clone())]
            } else {
                vec![
                    FieldInfo::new(Some("count".to_string()), Type::index()),
                    FieldInfo::new(Some("initial".to_string()), element.clone()),
                ]
            },
            return_type: Type::Named {
                symbol: self.library.result?,
                arguments: vec![
                    match self.symbol_name(method) {
                        "NewAtomic" => Type::Named {
                            symbol: self.library.atomic?,
                            arguments: vec![element.clone()],
                        },
                        "NewColumns" => Type::Named {
                            symbol: self.library.columns?,
                            arguments: vec![element.clone()],
                        },
                        _ => array,
                    },
                    memory_error,
                ],
            },
        })
    }

    /// `counter.Load()`, `counter.AddWrapping(1)`: значение ячейки `Atomic<T>` — `T`.
    /// `Gpu.Run(Scale, 1024, numbers, 2.0)`: ядро, число потоков по каждому измерению его
    /// группы, затем аргументы ядра после `GpuThread`. Массивы ядро одалживает на время
    /// запуска; один массив нельзя дать запуску дважды, если хотя бы раз он `exclusive`.
    fn gpu_run_call(
        &mut self,
        arguments: &[Argument],
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let kernel = arguments.first().and_then(|first| {
            let name_span = match &first.value.kind {
                ExpressionKind::Name(name) => name.span,
                ExpressionKind::Member { member, .. } => member.span,
                _ => return None,
            };
            match self.resolution(name_span) {
                Some(name_resolution::Resolution::Reference(symbol))
                    if self.kernels.contains_key(symbol) =>
                {
                    Some(*symbol)
                }
                _ => None,
            }
        });
        let Some(kernel) = kernel else {
            let at = arguments.first().map_or(span, |first| first.value.span);
            self.error(codes::GPU_CALL,
                at,
                "`Gpu.Run` starts a kernel: its first argument is a function declared `kernel(...)`"
                    .to_string(),
                Some("`Gpu.Run(Scale, 1024, numbers, 2.0)`".to_string()),
            );
            self.check_loose_arguments(arguments.get(1..).unwrap_or_default());
            return Type::Error;
        };
        self.gpu_runs.insert(self.location(span), kernel);
        let dimensions = self.kernels[&kernel].len();
        let Some(kernel_signature) = self.functions.get(&kernel).cloned() else {
            return Type::Error;
        };
        let count_names: &[&str] = match dimensions {
            1 => &["threads"],
            2 => &["width", "height"],
            _ => &["width", "height", "depth"],
        };
        let mut parameters: Vec<FieldInfo> = count_names
            .iter()
            .map(|name| {
                FieldInfo::new(
                    Some((*name).to_string()),
                    Type::Primitive(Primitive::UInt32),
                )
            })
            .collect();
        parameters.extend(kernel_signature.parameters.iter().skip(1).cloned());
        let Some(return_type) = self.gpu_result(Type::void()) else {
            return Type::Error;
        };
        let signature = Signature {
            inferred_parameters: Vec::new(),
            explicit_parameters: Vec::new(),
            receiver: None,
            parameters,
            return_type,
        };
        let kernel_name = self.symbol_name(kernel).to_string();
        let result = self.check_call_arguments(
            &signature,
            &format!("Gpu.Run({kernel_name})"),
            &[],
            &arguments[1..],
            expected,
            span,
            Inference::new(Vec::new()),
        );
        // Гонки: массив, в который ядро пишет, больше никак не передаётся этому запуску.
        let mut passed: Vec<(SymbolId, bool, Span)> = Vec::new();
        for (argument, parameter) in arguments[1 + dimensions.min(arguments.len() - 1)..]
            .iter()
            .zip(kernel_signature.parameters.iter().skip(1))
        {
            if self.gpu_array_element(&parameter.field_type).is_none()
                && !self.is_gpu_texture(&parameter.field_type)
            {
                continue;
            }
            let ExpressionKind::Name(name) = &argument.value.kind else {
                continue;
            };
            let Some(symbol) = self.symbol_at(name.span) else {
                continue;
            };
            let writes = parameter.passing == Some(PassingMode::Exclusive);
            if let Some((_, other_writes, _)) = passed.iter().find(|(other, _, _)| *other == symbol)
                && (writes || *other_writes)
            {
                self.error(
                    codes::GPU_CALL,
                    argument.value.span,
                    format!(
                        "`{}` is passed to `{kernel_name}` twice, and the kernel writes into it",
                        name.text
                    ),
                    Some(
                        "threads would read elements that other threads are writing; pass a copy"
                            .to_string(),
                    ),
                );
            }
            passed.push((symbol, writes, argument.value.span));
        }
        result
    }

    /// Шейдер, названный аргументом (`Place`), и его вид.
    fn named_shader(&self, argument: Option<&Argument>) -> Option<(SymbolId, ShaderStage)> {
        let name_span = match &argument?.value.kind {
            ExpressionKind::Name(name) => name.span,
            ExpressionKind::Member { member, .. } => member.span,
            _ => return None,
        };
        match self.resolution(name_span) {
            Some(name_resolution::Resolution::Reference(symbol)) => {
                self.shaders.get(symbol).map(|stage| (*symbol, *stage))
            }
            _ => None,
        }
    }

    /// `Gpu.Draw(Place, Shade, corners, frame, значения вершинного…, значения пиксельного…)`:
    /// треугольники из вершин массива (по три подряд) рисуются в текстуру. Вершинный шейдер
    /// берёт элемент массива, пиксельный — то, что вершинный возвращает. Массив и текстуры
    /// рисование одалживает на время вызова. `Gpu.DrawInstances(Place, Shade, corners, units,
    /// frame, …)` рисует треугольники столько раз, сколько элементов в `units`: вершинный
    /// шейдер (`vertex(instance: unit)`) получает вторым параметром данные своей копии.
    fn gpu_draw_call(
        &mut self,
        arguments: &[Argument],
        expected: Option<&Type>,
        span: Span,
        kind: DrawKind,
    ) -> Type {
        let DrawKind {
            with_depth,
            instanced,
            indexed,
        } = kind;
        let call_name = format!("Gpu.{}", kind.name());
        let call_name = call_name.as_str();
        let vertex = self.named_shader(arguments.first());
        let fragment = self.named_shader(arguments.get(1));
        let (Some((vertex, ShaderStage::Vertex)), Some((fragment, ShaderStage::Fragment))) =
            (vertex, fragment)
        else {
            let at = arguments.first().map_or(span, |first| first.value.span);
            self.error(codes::GPU_CALL,
                at,
                format!(
                    "`{call_name}` draws with two shaders: first a `vertex function`, then a `fragment function`"
                ),
                Some(format!(
                    "`{call_name}(Place, Shade, corners{}{}, frame{})`",
                    if instanced { ", units" } else { "" },
                    if indexed { ", indices" } else { "" },
                    if with_depth { ", depth" } else { "" }
                )),
            );
            self.check_loose_arguments(arguments.get(2..).unwrap_or_default());
            return Type::Error;
        };
        self.gpu_draws
            .insert(self.location(span), (vertex, fragment));
        let (Some(vertex_signature), Some(fragment_signature)) = (
            self.functions.get(&vertex).cloned(),
            self.functions.get(&fragment).cloned(),
        ) else {
            return Type::Error;
        };
        let vertex_name = self.symbol_name(vertex).to_string();
        let fragment_name = self.symbol_name(fragment).to_string();
        let is_instanced = self.instanced_shaders.contains(&vertex);
        if is_instanced != instanced {
            let (message, help) = if instanced {
                (
                    format!("`{call_name}` needs a vertex shader with the data of a copy: `{vertex_name}` has none"),
                    "declare it `vertex(instance: unit) function Painted Place(Corner corner, Unit unit)`, or draw with `Gpu.Draw`".to_string(),
                )
            } else {
                (
                    format!(
                        "`{vertex_name}` takes the data of a copy, so it draws with `Gpu.DrawInstances`"
                    ),
                    format!(
                        "`Gpu.DrawInstances({vertex_name}, …, corners, units, frame)`: `units` — one element per copy"
                    ),
                )
            };
            self.error(
                codes::GPU_CALL,
                arguments[0].value.span,
                message,
                Some(help),
            );
            self.check_loose_arguments(arguments.get(2..).unwrap_or_default());
            return Type::Error;
        }
        let (Some(vertex_input), Some(fragment_input)) = (
            vertex_signature.parameters.first(),
            fragment_signature.parameters.first(),
        ) else {
            return Type::Error;
        };
        if vertex_signature.return_type != fragment_input.field_type
            && !vertex_signature.return_type.is_error()
            && !fragment_input.field_type.is_error()
        {
            let message = format!(
                "`{fragment_name}` takes `{}`, but `{vertex_name}` returns `{}`",
                self.describe(&fragment_input.field_type),
                self.describe(&vertex_signature.return_type)
            );
            self.error(
                codes::GPU_CALL,
                arguments[1].value.span,
                message,
                Some(
                    "the pixel shader takes exactly the struct the vertex shader returns"
                        .to_string(),
                ),
            );
        }
        let (Some(gpu_array), Some(gpu_texture)) =
            (self.library.gpu_array, self.library.gpu_texture)
        else {
            return Type::Error;
        };
        // Цель — `GpuTexture` или дробная `GpuTextureFloat` (HDR): вид — по переменной цели.
        let target_position = 3 + usize::from(is_instanced) + usize::from(indexed);
        let target_symbol = arguments
            .get(target_position)
            .and_then(|argument| match &argument.value.kind {
                ExpressionKind::Name(name) => self.symbol_at(name.span),
                _ => None,
            })
            .and_then(|symbol| self.local_types.get(&symbol))
            .and_then(|target_type| match self.underlying(target_type) {
                Type::Named { symbol, .. } if Some(symbol) == self.library.gpu_float_texture => {
                    Some(symbol)
                }
                _ => None,
            })
            .unwrap_or(gpu_texture);
        let mut target = FieldInfo::new(
            Some("target".to_string()),
            Type::Named {
                symbol: target_symbol,
                arguments: Vec::new(),
            },
        );
        target.passing = Some(PassingMode::Exclusive);
        let mut parameters = vec![FieldInfo::new(
            Some("vertices".to_string()),
            Type::Named {
                symbol: gpu_array,
                arguments: vec![vertex_input.field_type.clone()],
            },
        )];
        // Данные копий — массив элементов типа второго параметра вершинного шейдера.
        let mut vertex_values = 1;
        if is_instanced && let Some(unit) = vertex_signature.parameters.get(1) {
            parameters.push(FieldInfo::new(
                Some("instances".to_string()),
                Type::Named {
                    symbol: gpu_array,
                    arguments: vec![unit.field_type.clone()],
                },
            ));
            vertex_values = 2;
        }
        // Номера вершин (`Gpu.DrawIndexed…`): по три на треугольник.
        if indexed {
            parameters.push(FieldInfo::new(
                Some("indices".to_string()),
                Type::Named {
                    symbol: gpu_array,
                    arguments: vec![Type::Primitive(Primitive::UInt32)],
                },
            ));
        }
        parameters.push(target);
        if with_depth {
            let Some(depth_buffer) = self.library.gpu_depth_buffer else {
                return Type::Error;
            };
            let mut depth = FieldInfo::new(
                Some("depth".to_string()),
                Type::Named {
                    symbol: depth_buffer,
                    arguments: Vec::new(),
                },
            );
            depth.passing = Some(PassingMode::Exclusive);
            parameters.push(depth);
        }
        parameters.extend(
            vertex_signature
                .parameters
                .iter()
                .skip(vertex_values)
                .cloned(),
        );
        parameters.extend(fragment_signature.parameters.iter().skip(1).cloned());
        let Some(return_type) = self.gpu_result(Type::void()) else {
            return Type::Error;
        };
        let signature = Signature {
            inferred_parameters: Vec::new(),
            explicit_parameters: Vec::new(),
            receiver: None,
            parameters: parameters.clone(),
            return_type,
        };
        let result = self.check_call_arguments(
            &signature,
            &format!("{call_name}({vertex_name}, {fragment_name})"),
            &[],
            &arguments[2.min(arguments.len())..],
            expected,
            span,
            Inference::new(Vec::new()),
        );
        // Текстура, в которую рисуют, не передаётся тому же рисованию ещё раз.
        let mut passed: Vec<(SymbolId, bool)> = Vec::new();
        for (argument, parameter) in arguments.iter().skip(2).zip(&parameters) {
            if !self.is_gpu_texture(&parameter.field_type) {
                continue;
            }
            let ExpressionKind::Name(name) = &argument.value.kind else {
                continue;
            };
            let Some(symbol) = self.symbol_at(name.span) else {
                continue;
            };
            let writes = parameter.passing == Some(PassingMode::Exclusive);
            if let Some((_, other_writes)) = passed.iter().find(|(other, _)| *other == symbol)
                && (writes || *other_writes)
            {
                self.error(codes::GPU_CALL,
                    argument.value.span,
                    format!(
                        "`{}` is passed to `{call_name}` twice, and the drawing writes into it",
                        name.text
                    ),
                    Some(
                        "pixels would read the picture that is being drawn; draw into another texture"
                            .to_string(),
                    ),
                );
            }
            passed.push((symbol, writes));
        }
        result
    }

    /// `Result<value, GpuError>`.
    pub(crate) fn gpu_result(&self, value: Type) -> Option<Type> {
        Some(Type::Named {
            symbol: self.library.result?,
            arguments: vec![
                value,
                Type::Named {
                    symbol: self.library.gpu_error?,
                    arguments: Vec::new(),
                },
            ],
        })
    }

    /// `GpuArray<T>` на процессоре: номера элементов — `uint32`, как на видеокарте.
    /// `Option<T>` и `Result<T, E>`: есть ли значение и значение или запасное.
    fn option_method_signature(&self, method: SymbolId, owner: SymbolId) -> Option<Signature> {
        let is_option = Some(owner) == self.library.option;
        let parameter_count = if is_option { 1 } else { 2 };
        let type_parameters: Vec<TypeParameter> = (0..parameter_count)
            .map(|index| TypeParameter { owner, index })
            .collect();
        let value = Type::Parameter(type_parameters[0]);
        let (parameters, return_type) = match (self.symbol_name(method), is_option) {
            ("IsSome" | "IsNone", true) | ("IsOk" | "IsError", false) => {
                (Vec::new(), Type::boolean())
            }
            ("Or", _) => (
                vec![FieldInfo::new(Some("fallback".to_string()), value.clone())],
                value,
            ),
            _ => return None,
        };
        Some(Signature {
            inferred_parameters: type_parameters.clone(),
            explicit_parameters: Vec::new(),
            receiver: Some((
                None,
                Type::Named {
                    symbol: owner,
                    arguments: type_parameters.into_iter().map(Type::Parameter).collect(),
                },
            )),
            parameters,
            return_type,
        })
    }

    fn gpu_array_method_signature(&self, method: SymbolId, owner: SymbolId) -> Option<Signature> {
        let element_parameter = TypeParameter { owner, index: 0 };
        let element = Type::Parameter(element_parameter);
        let index = || {
            FieldInfo::new(
                Some("index".to_string()),
                Type::Primitive(Primitive::UInt32),
            )
        };
        let (passing, parameters, return_type) = match self.symbol_name(method) {
            "Read" => (None, vec![index()], element.clone()),
            "Write" => (
                Some(PassingMode::Exclusive),
                vec![
                    index(),
                    FieldInfo::new(Some("value".to_string()), element.clone()),
                ],
                Type::void(),
            ),
            "Count" => (None, Vec::new(), Type::Primitive(Primitive::UInt32)),
            "Release" => (Some(PassingMode::Owned), Vec::new(), Type::void()),
            _ => return None,
        };
        Some(Signature {
            inferred_parameters: vec![element_parameter],
            explicit_parameters: Vec::new(),
            receiver: Some((
                passing,
                Type::Named {
                    symbol: owner,
                    arguments: vec![element],
                },
            )),
            parameters,
            return_type,
        })
    }

    /// `GpuTexture`: точки по номерам `x`, `y` (`uint32`), цвет — `vector4_float32`.
    fn gpu_texture_method_signature(&self, method: SymbolId, owner: SymbolId) -> Option<Signature> {
        let coordinate =
            |name: &str| FieldInfo::new(Some(name.to_string()), Type::Primitive(Primitive::UInt32));
        let color = Type::Primitive(Primitive::Vector4Float32);
        let (passing, parameters, return_type) = match self.symbol_name(method) {
            "Read" => (None, vec![coordinate("x"), coordinate("y")], color),
            "Write" => (
                Some(PassingMode::Exclusive),
                vec![
                    coordinate("x"),
                    coordinate("y"),
                    FieldInfo::new(Some("color".to_string()), color),
                ],
                Type::void(),
            ),
            "Sample" | "SampleNearest" | "SampleClamped" | "SampleNearestClamped" => (
                None,
                vec![FieldInfo::new(
                    Some("point".to_string()),
                    Type::Primitive(Primitive::Vector2Float32),
                )],
                color,
            ),
            "SampleLevel"
            | "SampleNearestLevel"
            | "SampleClampedLevel"
            | "SampleNearestClampedLevel" => (
                None,
                vec![
                    FieldInfo::new(
                        Some("point".to_string()),
                        Type::Primitive(Primitive::Vector2Float32),
                    ),
                    FieldInfo::new(
                        Some("level".to_string()),
                        Type::Primitive(Primitive::Float32),
                    ),
                ],
                color,
            ),
            "BuildMipmaps" => (
                Some(PassingMode::Exclusive),
                Vec::new(),
                self.gpu_result(Type::void())?,
            ),
            "Levels" => (None, Vec::new(), Type::Primitive(Primitive::UInt32)),
            "WritePixels" => (
                Some(PassingMode::Exclusive),
                vec![FieldInfo::new(
                    Some("pixels".to_string()),
                    Type::Named {
                        symbol: self.library.array?,
                        arguments: vec![Type::Primitive(Primitive::UInt8)],
                    },
                )],
                Type::Primitive(Primitive::Boolean),
            ),
            "Width" | "Height" => (None, Vec::new(), Type::Primitive(Primitive::UInt32)),
            "Release" => (Some(PassingMode::Owned), Vec::new(), Type::void()),
            _ => return None,
        };
        Some(Signature {
            inferred_parameters: Vec::new(),
            explicit_parameters: Vec::new(),
            receiver: Some((
                passing,
                Type::Named {
                    symbol: owner,
                    arguments: Vec::new(),
                },
            )),
            parameters,
            return_type,
        })
    }

    /// `GpuArrayAtomic<T>`: те же операции, что у `Atomic<T>`, с номером элемента
    /// (`uint32`) впереди.
    fn gpu_atomic_array_method_signature(
        &self,
        method: SymbolId,
        owner: SymbolId,
    ) -> Option<Signature> {
        let element_parameter = TypeParameter { owner, index: 0 };
        let element = Type::Parameter(element_parameter);
        let index = FieldInfo::new(
            Some("index".to_string()),
            Type::Primitive(Primitive::UInt32),
        );
        let value = || FieldInfo::new(Some("value".to_string()), element.clone());
        let (passing, parameters, return_type) = match self.symbol_name(method) {
            "Load" => (None, vec![index], element.clone()),
            "Store" => (None, vec![index, value()], Type::void()),
            "Exchange" | "AddWrapping" | "SubtractWrapping" | "Minimum" | "Maximum" => {
                (None, vec![index, value()], element.clone())
            }
            "ExchangeIfEqual" => (
                None,
                vec![
                    index,
                    FieldInfo::new(Some("expected".to_string()), element.clone()),
                    FieldInfo::new(Some("desired".to_string()), element.clone()),
                ],
                element.clone(),
            ),
            "Count" => (None, Vec::new(), Type::Primitive(Primitive::UInt32)),
            "Release" => (Some(PassingMode::Owned), Vec::new(), Type::void()),
            _ => return None,
        };
        Some(Signature {
            inferred_parameters: vec![element_parameter],
            explicit_parameters: Vec::new(),
            receiver: Some((
                passing,
                Type::Named {
                    symbol: owner,
                    arguments: vec![element],
                },
            )),
            parameters,
            return_type,
        })
    }

    fn atomic_method_signature(&self, method: SymbolId, owner: SymbolId) -> Option<Signature> {
        let element_parameter = TypeParameter { owner, index: 0 };
        let element = Type::Parameter(element_parameter);
        let value = || FieldInfo::new(Some("value".to_string()), element.clone());
        let (parameters, return_type) = match self.symbol_name(method) {
            "Load" | "LoadAcquire" | "LoadRelaxed" => (Vec::new(), element.clone()),
            "Store" | "StoreRelease" | "StoreRelaxed" => (vec![value()], Type::void()),
            "Exchange"
            | "AddWrapping"
            | "SubtractWrapping"
            | "AddWrappingRelaxed"
            | "SubtractWrappingRelaxed" => (vec![value()], element.clone()),
            "ExchangeIfEqual" => (
                vec![
                    FieldInfo::new(Some("expected".to_string()), element.clone()),
                    FieldInfo::new(Some("desired".to_string()), element.clone()),
                ],
                element.clone(),
            ),
            _ => return None,
        };
        Some(Signature {
            inferred_parameters: vec![element_parameter],
            explicit_parameters: Vec::new(),
            receiver: Some((
                None,
                Type::Named {
                    symbol: owner,
                    arguments: vec![element],
                },
            )),
            parameters,
            return_type,
        })
    }

    pub(crate) fn region_type(&self) -> Type {
        self.library
            .region
            .map_or(Type::Error, |region| Type::Named {
                symbol: region,
                arguments: Vec::new(),
            })
    }

    pub(crate) fn option_of(&self, value_type: Type) -> Type {
        self.library
            .option
            .map_or(Type::Error, |option| Type::Named {
                symbol: option,
                arguments: vec![value_type],
            })
    }

    fn has_field(&self, value_type: &Type, name: &str) -> bool {
        match self.underlying(value_type) {
            Type::Named { symbol, .. } => self.struct_fields.get(&symbol).is_some_and(|fields| {
                fields
                    .iter()
                    .any(|field| field.name.as_deref() == Some(name))
            }),
            Type::Primitive(primitive) => primitive.vector_components().contains(&name),
            _ => false,
        }
    }

    pub(crate) fn has_method(&self, value_type: &Type, name: &str) -> bool {
        self.method_owner_named(value_type, name)
            .is_some_and(|owner| {
                self.program
                    .methods
                    .get(&owner)
                    .is_some_and(|methods| methods.contains_key(name))
            })
    }

    fn similar_method_hint(&self, owner: SymbolId, name: &str) -> Option<String> {
        let methods = self.program.methods.get(&owner)?;
        let names: Vec<String> = methods.keys().cloned().collect();
        most_similar(name, &names).map(|similar| format!("did you mean `{similar}`?"))
    }

    /// Закрытый метод можно вызывать только в модуле, где объявлен тип.
    fn check_method_visibility(&mut self, method: SymbolId, span: Span) {
        let symbol = self.program.symbol(method);
        if symbol.is_public || symbol.module == self.file_modules[self.current_file.0] {
            return;
        }
        let module_path = symbol.module.map_or(String::new(), |module| {
            self.program.modules[module.0].path.clone()
        });
        self.error(
            codes::NOT_PUBLIC,
            span,
            format!("method `{}` is not public", symbol.name),
            Some(format!(
                "add `public` to the method in module `{module_path}`"
            )),
        );
    }

    // ----- Вывод -----

    /// `Console.Print(value)` и `Console.PrintLine(value)`: одно значение, которое можно
    /// показать человеку — число, `boolean`, текст, вектор (и `distinct`-тип над ними).
    /// `Console.PrintLine()` — только перевод строки.
    fn console_call(&mut self, method_name: &str, arguments: &[Argument], span: Span) -> Type {
        let callee = format!("Console.{method_name}");
        // `Console.PrintUtf8(bytes)`: байты, собранные в буфере (`TextBuilder`, таблица), —
        // текстом, без копии в регион.
        if method_name == "PrintUtf8" {
            let Some(array) = self.library.array else {
                return Type::void();
            };
            let bytes = Type::Named {
                symbol: array,
                arguments: vec![Type::Primitive(Primitive::UInt8)],
            };
            match arguments {
                [argument] => {
                    self.check_expression_against(&argument.value, &bytes);
                }
                _ => {
                    self.error(
                        codes::BUILTIN_CALL,
                        span,
                        format!("`{callee}` takes one `Array<uint8>`"),
                        None,
                    );
                    self.check_loose_arguments(arguments);
                }
            }
            return Type::void();
        }
        match arguments {
            [] if method_name == "PrintLine" => {}
            [argument] => {
                if let Some(name) = &argument.name {
                    self.error(
                        codes::BUILTIN_CALL,
                        name.span,
                        format!("`{callee}` takes one value without a name"),
                        None,
                    );
                }
                self.template_allowed_at = Some(argument.value.span);
                let value_type = self.check_expression(&argument.value, None);
                if !self.is_printable(&value_type) {
                    let message = format!(
                        "`{callee}` shows numbers, `boolean`, `Text`, vectors, structs, enums and arrays, found `{}`",
                        self.describe(&value_type)
                    );
                    self.error(
                        codes::BUILTIN_CALL,
                        argument.value.span,
                        message,
                        Some("print the fields one by one".to_string()),
                    );
                }
            }
            _ => {
                let expected = if method_name == "PrintLine" {
                    "one value or none"
                } else {
                    "one value"
                };
                self.error(
                    codes::BUILTIN_CALL,
                    span,
                    format!("`{callee}` takes {expected}"),
                    None,
                );
                self.check_loose_arguments(arguments);
            }
        }
        Type::void()
    }

    /// `Test.Expect(condition)` и `Test.ExpectEqual(actual, expected)`. Значения
    /// `ExpectEqual` сравниваются `==` и при несовпадении показываются, поэтому их тип
    /// должен поддерживать и то, и другое.
    fn test_call(&mut self, method_name: &str, arguments: &[Argument], span: Span) -> Type {
        let callee = format!("Test.{method_name}");
        match (method_name, arguments) {
            ("Expect", [condition]) => {
                self.check_expression_against(&condition.value, &Type::boolean());
            }
            ("ExpectEqual", [actual, expected]) => {
                let actual_type = self.check_expression(&actual.value, None);
                self.check_expression_against(&expected.value, &actual_type);
                let is_vector = self
                    .underlying_primitive(&actual_type)
                    .is_some_and(Primitive::is_vector);
                if is_vector
                    || !self.supports_equality(&actual_type)
                    || !self.is_text_value(&actual_type)
                {
                    let message = format!(
                        "`{callee}` compares numbers, `boolean` and `Text`, found `{}`",
                        self.describe(&actual_type)
                    );
                    self.error(
                        codes::BUILTIN_CALL,
                        actual.value.span,
                        message,
                        Some("compare the fields one by one".to_string()),
                    );
                }
            }
            _ => {
                let expected = if method_name == "Expect" {
                    "one condition"
                } else {
                    "two values: the actual one and the expected one"
                };
                self.error(
                    codes::BUILTIN_CALL,
                    span,
                    format!("`{callee}` takes {expected}"),
                    None,
                );
                self.check_loose_arguments(arguments);
            }
        }
        Type::void()
    }

    /// `Trace.Hit()` и `Trace.Value(label, value)`: отладочные отметки (`flick trace`).
    /// Интерпретатор их записывает, машинный код игнорирует; на вывод программы они
    /// не влияют. Значение показывается видом литерала Flick, поэтому функции-значения,
    /// `dynamic` и регион показать нельзя.
    fn trace_call(&mut self, method_name: &str, arguments: &[Argument], span: Span) -> Type {
        let callee = format!("Trace.{method_name}");
        match (method_name, arguments) {
            ("Hit", []) => {}
            ("Value", [label, value]) => {
                self.check_expression_against(&label.value, &self.text_type());
                let value_type = self.check_expression(&value.value, None);
                let is_region = matches!(&value_type,
                    Type::Named { symbol, .. } if Some(*symbol) == self.library.region);
                if matches!(
                    value_type,
                    Type::Function(_)
                        | Type::Dynamic(_)
                        | Type::Range(_)
                        | Type::RegisterValue { .. }
                ) || is_region
                {
                    let message = format!(
                        "`{callee}` shows values as Flick literals, `{}` has no literal form",
                        self.describe(&value_type)
                    );
                    self.error(
                        codes::BUILTIN_CALL,
                        value.value.span,
                        message,
                        Some("show its fields or elements one by one".to_string()),
                    );
                }
            }
            _ => {
                let expected = if method_name == "Hit" {
                    "no arguments"
                } else {
                    "two values: a text label and the value to show"
                };
                self.error(
                    codes::BUILTIN_CALL,
                    span,
                    format!("`{callee}` takes {expected}"),
                    None,
                );
                self.check_loose_arguments(arguments);
            }
        }
        Type::void()
    }

    /// `Hash.Of(value)` → `uint64`: равные значения дают равные отпечатки.
    fn hash_call(&mut self, arguments: &[Argument], span: Span) -> Type {
        let [argument] = arguments else {
            self.error(
                codes::BUILTIN_CALL,
                span,
                "`Hash.Of` takes one value".to_string(),
                None,
            );
            self.check_loose_arguments(arguments);
            return Type::Primitive(Primitive::UInt64);
        };
        let value_type = self.check_expression(&argument.value, None);
        if !self.supports_hashing(&value_type) {
            let message = format!(
                "`Hash.Of` takes integers, `boolean`, `Text` and structs and enums made of them, found `{}`",
                self.describe(&value_type)
            );
            self.error(
                codes::BUILTIN_CALL,
                argument.value.span,
                message,
                Some("a fraction is not a good key: `0.0 == -0.0`, but `NaN != NaN`".to_string()),
            );
        }
        Type::Primitive(Primitive::UInt64)
    }

    /// `Benchmark.Keep(value)`: число или `boolean`, которые замер «использует».
    /// `Processor.InterruptEntryAddress(handler)`: адрес входа обработчика прерывания
    /// (`uint64`) — для шлюза таблицы прерываний. Только в `hardware`.
    fn interrupt_entry_call(&mut self, arguments: &[Argument], span: Span) -> Type {
        if self.hardware_depth == 0 {
            self.error(
                codes::HARDWARE_ACCESS,
                span,
                "`Processor.InterruptEntryAddress` can only be used inside `hardware`".to_string(),
                Some("wrap it: `hardware { ... }`".to_string()),
            );
        }
        let [argument] = arguments else {
            self.error(
                codes::INTERRUPT_HANDLER,
                span,
                "`Processor.InterruptEntryAddress` takes one interrupt handler".to_string(),
                None,
            );
            self.check_loose_arguments(arguments);
            return Type::Primitive(Primitive::UInt64);
        };
        let handler_type = self.check_expression(&argument.value, None);
        let is_handler = handler_type.is_error()
            || matches!(&handler_type, Type::Function(function) if function.effects.interrupt_handler);
        if !is_handler {
            let message = format!(
                "`Processor.InterruptEntryAddress` takes an interrupt handler, found `{}`",
                self.describe(&handler_type)
            );
            self.error(
                codes::INTERRUPT_HANDLER,
                argument.value.span,
                message,
                Some(
                    "declare the handler as `interrupt_handler touches_hardware function`"
                        .to_string(),
                ),
            );
        }
        Type::Primitive(Primitive::UInt64)
    }

    fn keep_call(&mut self, arguments: &[Argument], span: Span) -> Type {
        let [argument] = arguments else {
            self.error(
                codes::BUILTIN_CALL,
                span,
                "`Benchmark.Keep` takes one value".to_string(),
                None,
            );
            self.check_loose_arguments(arguments);
            return Type::void();
        };
        let value_type = self.check_expression(&argument.value, None);
        let is_simple = value_type.is_error()
            || self
                .underlying_primitive(&value_type)
                .is_some_and(|primitive| {
                    primitive.is_integer()
                        || primitive.is_float()
                        || primitive == Primitive::Boolean
                });
        if !is_simple {
            let message = format!(
                "`Benchmark.Keep` takes a number or a `boolean`, found `{}`",
                self.describe(&value_type)
            );
            self.error(
                codes::BUILTIN_CALL,
                argument.value.span,
                message,
                Some(
                    "keep a number computed from the result, for example a sum or a field"
                        .to_string(),
                ),
            );
        }
        Type::void()
    }

    /// Можно ли показать значение человеку: число, `boolean`, текст, вектор (и `distinct`
    /// над ними).
    /// Что можно показать человеку: числа, `boolean`, текст, векторы — и составные значения
    /// (структуры, перечисления, массивы) из них. Составные печатаются видом литерала Flick
    /// (разложение на части при переводе). Глубина ограничена: рекурсивные типы не печатаются.
    pub(crate) fn is_printable(&self, value_type: &Type) -> bool {
        self.printable_within(value_type, 0)
    }

    fn printable_within(&self, value_type: &Type, depth: usize) -> bool {
        if value_type.is_error() {
            return true;
        }
        if depth > 16 {
            return false;
        }
        if self.is_text_value(value_type) {
            return true;
        }
        match self.underlying(value_type) {
            Type::Named { symbol, arguments } => {
                if Some(symbol) == self.library.array {
                    return arguments
                        .first()
                        .is_some_and(|element| self.printable_within(element, depth + 1));
                }
                if let Some(fields) = self.struct_fields.get(&symbol) {
                    return fields.iter().all(|field| {
                        let field_type = field.field_type.substitute_parameters(symbol, &arguments);
                        self.printable_within(&field_type, depth + 1)
                    });
                }
                if let Some(variants) = self.enum_variants.get(&symbol) {
                    return variants.iter().all(|variant| {
                        variant.payload.iter().all(|field| {
                            let field_type =
                                field.field_type.substitute_parameters(symbol, &arguments);
                            self.printable_within(&field_type, depth + 1)
                        })
                    });
                }
                false
            }
            _ => false,
        }
    }

    /// Что помещается в текст одной командой формата (`frame.TextOf`, `$"…{x}…"`):
    /// числа, `boolean`, текст, векторы (и `distinct`-тип над ними). Составные значения
    /// печатает `Console.Print` — разложением на части, без памяти под текст.
    pub(crate) fn is_text_value(&self, value_type: &Type) -> bool {
        if value_type.is_error() {
            return true;
        }
        match self.underlying(value_type) {
            Type::Primitive(primitive) => primitive != Primitive::Void,
            Type::Named { symbol, .. } => Some(symbol) == self.library.text,
            _ => false,
        }
    }

    /// `frame.TextOf(value)`: проверка значения (тип результата — из подписи).
    fn check_text_of_argument(&mut self, arguments: &[Argument], span: Span) {
        let [argument] = arguments else {
            self.error(
                codes::BUILTIN_CALL,
                span,
                "`TextOf` takes one value".to_string(),
                None,
            );
            self.check_loose_arguments(arguments);
            return;
        };
        self.template_allowed_at = Some(argument.value.span);
        let value_type = self.check_expression(&argument.value, None);
        if !self.is_text_value(&value_type) {
            let message = format!(
                "`TextOf` shows numbers, `boolean`, `Text` and vectors, found `{}`",
                self.describe(&value_type)
            );
            self.error(
                codes::INVALID_TEXT_VALUE,
                argument.value.span,
                message,
                None,
            );
        }
    }

    /// `int32.Parse(text)`: число из текста, `Option` — `None`, если текст не число или
    /// число не помещается в тип. Целые — десятичные, со знаком `-` или `+`; дробные —
    /// как в коде (`2.5`, `-1e3`), а также `inf`, `NaN`.
    fn parse_call(&mut self, target: Primitive, arguments: &[Argument], span: Span) -> Type {
        let result = self.option_of(Type::Primitive(target));
        let callee = format!("{}.Parse", target.name());
        if !(target.is_integer() || target.is_float()) {
            self.error(
                codes::BUILTIN_CALL,
                span,
                format!("`{callee}` reads only numbers"),
                None,
            );
            self.check_loose_arguments(arguments);
            return result;
        }
        let [argument] = arguments else {
            self.error(
                codes::BUILTIN_CALL,
                span,
                format!("`{callee}` takes one text"),
                None,
            );
            self.check_loose_arguments(arguments);
            return result;
        };
        let text = self.library.text.map_or(Type::Error, |symbol| Type::Named {
            symbol,
            arguments: Vec::new(),
        });
        self.check_expression_against(&argument.value, &text);
        result
    }

    // ----- Преобразования чисел -----

    /// `int64.From(value)` — без потерь, проверяется при компиляции. Так же достаётся число
    /// из `distinct`-типа: `uint64.From(duration)`.
    /// `int8.FromChecked(value)` — `Option<int8>`: `None`, если значение не помещается
    /// (у дробных чисел отбрасывается дробная часть; `NaN` не помещается никуда).
    fn conversion_call(
        &mut self,
        target: Primitive,
        method_name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Type {
        let target_type = Type::Primitive(target);
        let result = if method_name == "FromChecked" {
            self.option_of(target_type.clone())
        } else {
            target_type.clone()
        };
        let callee = format!("{}.{method_name}", target.name());
        let [argument] = arguments else {
            self.error(
                codes::BUILTIN_CALL,
                span,
                format!("`{callee}` takes one value"),
                None,
            );
            self.check_loose_arguments(arguments);
            return result;
        };
        if let Some(name) = &argument.name {
            self.error(
                codes::BUILTIN_CALL,
                name.span,
                format!("`{callee}` takes one value without a name"),
                None,
            );
        }

        let hint = is_untyped_literal(&argument.value).then_some(&target_type);
        let source = self.check_expression(&argument.value, hint);
        if source.is_error() {
            return result;
        }
        // `uint64.From(duration)`: значение `distinct`-типа преобразуется как его основа.
        let source_primitive = match self.underlying(&source) {
            Type::Primitive(primitive) if primitive.is_integer() || primitive.is_float() => {
                primitive
            }
            _ => {
                let message = format!(
                    "`{callee}` converts numbers, found `{}`",
                    self.describe(&source)
                );
                self.error(codes::BUILTIN_CALL, argument.value.span, message, None);
                return result;
            }
        };
        // `uint8.FromWrapping(x)` — младшие биты целого; `float32.FromNearest(x)` — ближайшее
        // дробное к любому числу.
        if method_name == "FromWrapping" && !(source_primitive.is_integer() && target.is_integer())
        {
            self.error(
                codes::BUILTIN_CALL,
                span,
                format!("`{callee}` converts an integer to an integer"),
                Some(
                    "for a fraction use `FromChecked`, which drops the fractional part".to_string(),
                ),
            );
        }
        if method_name == "FromNearest" && !target.is_float() {
            self.error(
                codes::BUILTIN_CALL,
                span,
                format!("`{callee}` makes a `float32` or `float64`"),
                Some(format!(
                    "use `{}.FromChecked(value)` for an integer",
                    target.name()
                )),
            );
        }
        if method_name == "From" && !source_primitive.converts_losslessly_to(target) {
            let source_name = source_primitive.name();
            let target_name = target.name();
            self.error(codes::LOSSY_CONVERSION,
                argument.value.span,
                format!(
                    "`{callee}` cannot take `{source_name}`: not every `{source_name}` value fits in `{target_name}`"
                ),
                Some(format!(
                    "use `{target_name}.FromChecked(value)`, which gives `Option<{target_name}>`"
                )),
            );
        }
        result
    }

    // ----- Сопоставление аргументов -----

    /// Сопоставляет аргументы параметрам и выводит параметры типа обобщённой функции.
    /// Сначала идут позиционные аргументы, затем именованные; каждый параметр задаётся ровно один раз.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_call_arguments(
        &mut self,
        signature: &Signature,
        callee_name: &str,
        explicit_type_arguments: &[TypeReference],
        arguments: &[Argument],
        expected: Option<&Type>,
        span: Span,
        mut inference: Inference,
    ) -> Type {
        for argument in arguments.iter().filter(|argument| argument.is_split) {
            if !self.parallel_calls.contains(&span) {
                self.error(codes::INVALID_PARALLEL,
                    argument.value.span,
                    "`split` divides an array between the pieces of a task in `parallel`".to_string(),
                    Some("write it in a task call of a `parallel` block: `parallel { Move(split bodies) }`".to_string()),
                );
            }
        }
        if !explicit_type_arguments.is_empty() {
            let lowered: Vec<Type> = explicit_type_arguments
                .iter()
                .map(|type_reference| self.lower_type(type_reference))
                .collect();
            let explicit = &signature.explicit_parameters;
            if lowered.len() == explicit.len() {
                for (parameter, argument) in explicit.iter().zip(lowered) {
                    inference.values.insert(*parameter, argument);
                }
            } else {
                self.report_type_argument_count(span, callee_name, explicit.len(), lowered.len());
                for parameter in explicit {
                    inference.values.insert(*parameter, Type::Error);
                }
            }
        } else if let Some(expected) = expected {
            // Ожидаемый результат подсказывает параметры: `return Option.Some(x)` в функции,
            // которая возвращает `Option<Projectile>`. Несовпадение здесь не ошибка — её найдут позже.
            let mut attempt = inference.clone();
            if attempt.unify(&signature.return_type, expected) {
                inference = attempt;
            }
        }

        let parameters = &signature.parameters;
        let mut assigned: Vec<Option<&Argument>> = vec![None; parameters.len()];
        let mut seen_named = false;
        let mut reported_count = false;
        for (position, argument) in arguments.iter().enumerate() {
            match &argument.name {
                None if seen_named => {
                    self.error(
                        codes::INVALID_ARGUMENTS,
                        argument.value.span,
                        "positional arguments must come before named ones".to_string(),
                        None,
                    );
                    self.check_expression(&argument.value, None);
                }
                None if position < parameters.len() => assigned[position] = Some(argument),
                None => {
                    if !reported_count {
                        reported_count = true;
                        let message = format!(
                            "`{callee_name}` takes {} argument{}, but {} {} given",
                            parameters.len(),
                            if parameters.len() == 1 { "" } else { "s" },
                            arguments.len(),
                            if arguments.len() == 1 { "was" } else { "were" }
                        );
                        self.error(codes::INVALID_ARGUMENTS, argument.value.span, message, None);
                    }
                    self.check_expression(&argument.value, None);
                }
                Some(name) => {
                    seen_named = true;
                    let position = parameters.iter().position(|parameter| {
                        parameter.name.as_deref() == Some(name.text.as_str())
                    });
                    match position {
                        Some(position) if assigned[position].is_some() => {
                            self.error(
                                codes::INVALID_ARGUMENTS,
                                name.span,
                                format!("`{}` is given twice", name.text),
                                None,
                            );
                            self.check_expression(&argument.value, None);
                        }
                        Some(position) => assigned[position] = Some(argument),
                        None => {
                            let known: Vec<String> = parameters
                                .iter()
                                .filter_map(|parameter| parameter.name.clone())
                                .collect();
                            let help = most_similar(&name.text, &known)
                                .map(|similar| format!("did you mean `{similar}`?"));
                            self.error(
                                codes::INVALID_ARGUMENTS,
                                name.span,
                                format!("`{callee_name}` has no parameter `{}`", name.text),
                                help,
                            );
                            self.check_expression(&argument.value, None);
                        }
                    }
                }
            }
        }

        // `frame.NewArray<T>(count)` без заполнителя: нули типа `T`, если тип нулиемый.
        let zero_fill_element = (callee_name.ends_with(".NewArray")
            && explicit_type_arguments.len() == 1)
            .then(|| self.lower_type(&explicit_type_arguments[0]));
        let mut missing: Vec<String> = Vec::new();
        for (parameter, argument) in parameters.iter().zip(&assigned) {
            let Some(argument) = argument else {
                if parameter.name.as_deref() == Some("initial")
                    && let Some(element) = &zero_fill_element
                {
                    if self.is_zeroable(element) {
                        self.zero_filled_arrays.insert(self.location(span));
                        continue;
                    }
                    let message = format!(
                        "`NewArray` without a filler needs a type that can be zeroed, not `{}`",
                        self.describe(element)
                    );
                    self.error(
                        codes::INVALID_ARGUMENTS,
                        span,
                        message,
                        Some("give a filler: `NewArray(count, initial)`".to_string()),
                    );
                    continue;
                }
                missing.push(
                    parameter
                        .name
                        .clone()
                        .unwrap_or_else(|| "a value".to_string()),
                );
                continue;
            };
            let expected_argument = inference.apply_known(&parameter.field_type);
            // `builder.Append($"Счёт: {score}")`: текст со значениями в параметр `Text` живёт
            // во временной памяти, пока идёт вызов (проверка памяти следит, что функция его
            // не оставляет у себя).
            if matches!(argument.value.kind, ExpressionKind::TextTemplate(_))
                && expected_argument
                    .as_ref()
                    .is_some_and(|expected| *expected == self.text_type())
            {
                self.template_allowed_at = Some(argument.value.span);
                let location = self.location(argument.value.span);
                self.temporary_texts.insert(location);
            }
            let actual = self.check_expression(&argument.value, expected_argument.as_ref());
            if !inference.unify(&parameter.field_type, &actual) {
                let expected_type = inference
                    .apply_known(&parameter.field_type)
                    .unwrap_or_else(|| parameter.field_type.clone());
                // Расширение без потерь — только в конкретный тип, не в параметр типа.
                if !self.note_widening(argument.value.span, &actual, &expected_type) {
                    self.report_type_mismatch(argument.value.span, &expected_type, &actual);
                }
            }
            if parameter.passing == Some(PassingMode::Exclusive) {
                let parameter_name = parameter.name.as_deref().unwrap_or("value");
                self.require_changeable(
                    &argument.value,
                    Some(format!(
                        "`{callee_name}` may change `{parameter_name}` (it is `exclusive`)"
                    )),
                );
            }
        }
        if !missing.is_empty() && !reported_count {
            let message = if parameters.iter().all(|parameter| parameter.name.is_none()) {
                format!(
                    "`{callee_name}` takes {} value{}, but {} {} given",
                    parameters.len(),
                    if parameters.len() == 1 { "" } else { "s" },
                    arguments.len(),
                    if arguments.len() == 1 { "was" } else { "were" }
                )
            } else {
                format!(
                    "missing argument{} {}",
                    if missing.len() == 1 { "" } else { "s" },
                    quote_list(&missing)
                )
            };
            self.error(codes::INVALID_ARGUMENTS, span, message, None);
        }

        let known: Vec<(TypeParameter, Type)> = signature
            .inferred_parameters
            .iter()
            .filter_map(|parameter| {
                inference
                    .values
                    .get(parameter)
                    .map(|value| (*parameter, value.clone()))
            })
            .collect();
        self.check_contracts(&known, span, callee_name);
        let location = self.location(span);
        let recorded: Vec<(TypeParameter, Type)> = signature
            .inferred_parameters
            .iter()
            .map(|parameter| (*parameter, inference.apply(&Type::Parameter(*parameter))))
            .collect();
        self.call_type_arguments.insert(location, recorded);

        let unknown = inference.unknown_parameters();
        if !unknown.is_empty() {
            let names: Vec<String> = unknown
                .iter()
                .map(|parameter| {
                    self.type_parameter_names
                        .get(parameter)
                        .cloned()
                        .unwrap_or_else(|| "?".to_string())
                })
                .collect();
            self.error(
                codes::CANNOT_INFER_TYPE,
                span,
                format!(
                    "cannot infer the type of {} for `{callee_name}`",
                    quote_list(&names)
                ),
                Some(format!(
                    "write the types explicitly: `{callee_name}<...>(...)`"
                )),
            );
        }
        inference.apply(&signature.return_type)
    }
}

/// Подпись встроенного метода числа для `distinct`-типа над ним: тип основы заменяется
/// самим `distinct`-типом (`Nanoseconds.AddWrapping(Nanoseconds) -> Nanoseconds`).
fn replace_in_signature(signature: Signature, base: &Type, distinct: &Type) -> Signature {
    fn replace(value_type: &Type, base: &Type, distinct: &Type) -> Type {
        if value_type == base {
            return distinct.clone();
        }
        match value_type {
            Type::Named { symbol, arguments } => Type::Named {
                symbol: *symbol,
                arguments: arguments
                    .iter()
                    .map(|argument| replace(argument, base, distinct))
                    .collect(),
            },
            other => other.clone(),
        }
    }
    Signature {
        inferred_parameters: signature.inferred_parameters,
        explicit_parameters: signature.explicit_parameters,
        receiver: signature
            .receiver
            .map(|(passing, receiver)| (passing, replace(&receiver, base, distinct))),
        parameters: signature
            .parameters
            .into_iter()
            .map(|parameter| FieldInfo {
                field_type: replace(&parameter.field_type, base, distinct),
                ..parameter
            })
            .collect(),
        return_type: replace(&signature.return_type, base, distinct),
    }
}

/// Целое без знака той же ширины, что дробный тип.
fn bits_type(float: Primitive) -> Primitive {
    if float == Primitive::Float64 {
        Primitive::UInt64
    } else {
        Primitive::UInt32
    }
}

/// Метод чтения или записи числа байтами: ширина, старший ли байт первый, запись ли.
pub fn byte_method(name: &str) -> Option<(u8, bool, bool)> {
    let (is_write, rest) = match name.strip_prefix("Read") {
        Some(rest) => (false, rest),
        None => (true, name.strip_prefix("Write")?),
    };
    let (big_endian, bits) = match rest.strip_prefix("LittleEndian") {
        Some(bits) => (false, bits),
        None => (true, rest.strip_prefix("BigEndian")?),
    };
    let width = match bits {
        "16" => 2,
        "32" => 4,
        "64" => 8,
        _ => return None,
    };
    Some((width, big_endian, is_write))
}

/// Аргументы в порядке параметров: сначала позиционные, затем именованные.
pub(crate) fn order_arguments_of<'e>(
    arguments: &'e [Argument],
    parameters: &[FieldInfo],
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

/// Какое рисование: с глубиной, с копиями (`DrawInstances…`), по номерам вершин
/// (`…Indexed…`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawKind {
    pub with_depth: bool,
    pub instanced: bool,
    pub indexed: bool,
}

impl DrawKind {
    /// Вид по имени метода `Gpu` (`None` — не рисование).
    pub fn of(method_name: &str) -> Option<DrawKind> {
        let rest = method_name.strip_prefix("Draw")?;
        let (instanced, rest) = match rest.strip_prefix("Instances") {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        let (indexed, rest) = match rest.strip_prefix("Indexed") {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        let with_depth = match rest {
            "" => false,
            "WithDepth" => true,
            _ => return None,
        };
        Some(DrawKind {
            with_depth,
            instanced,
            indexed,
        })
    }

    /// Имя метода: `Draw`, `DrawInstancesIndexedWithDepth`…
    pub fn name(self) -> String {
        format!(
            "Draw{}{}{}",
            if self.instanced { "Instances" } else { "" },
            if self.indexed { "Indexed" } else { "" },
            if self.with_depth { "WithDepth" } else { "" }
        )
    }
}
