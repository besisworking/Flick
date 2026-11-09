//! `dynamic Contract`: значение любого типа, который выполняет контракт.
//!
//! В IR это структура: адрес копии значения в регионе (`ptr<unit>`) и адреса
//! **переходников** — по одному на метод контракта, в порядке имён методов. Переходник
//! знает настоящий тип: он возвращает адресу тип и вызывает метод этого типа. Таблицы
//! методов в данных программы нет: адреса лежат прямо в значении (у контракта обычно
//! мало методов), поэтому вызов — одно чтение поля и косвенный вызов.
//!
//! У `resource contract` за методами — ещё поле `cleanup`: переходник, который освобождает
//! значение своего типа (его метод `cleanup` или части). Ручка — ресурс: когда кончается
//! её владелец, компилятор вызывает этот переходник.

use intermediate_representation::{
    Constant, EnumId, FunctionBuilder, FunctionId, FunctionPointerType, IntegerType, IrType,
    Operation, StructId, StructLayout, Terminator, ValueId,
};
use name_resolution::SymbolId;
use source_files::Span;
use syntax_tree::{Argument, Expression, ExpressionKind, PassingMode};
use type_checking::{Type, TypeParameter};

use crate::lowerer::{FunctionState, Lowerer, LoweringResult, Substitution, unsupported};

/// Адрес без типа: так `dynamic` хранит адрес копии значения.
fn untyped_pointer() -> IrType {
    IrType::pointer_to(IrType::Unit)
}

/// Подпись переходника освобождения: адрес значения, без результата.
fn cleanup_thunk_type() -> FunctionPointerType {
    FunctionPointerType {
        parameters: vec![untyped_pointer()],
        return_type: IrType::Unit,
    }
}

impl Lowerer<'_> {
    /// Методы контракта в постоянном порядке (по именам).
    fn contract_methods(&self, contract: SymbolId) -> Vec<(String, SymbolId)> {
        self.program
            .methods
            .get(&contract)
            .map(|methods| {
                methods
                    .iter()
                    .map(|(name, symbol)| (name.clone(), *symbol))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Подпись переходника метода: адрес значения, затем параметры метода.
    fn thunk_type(&mut self, method: SymbolId, span: Span) -> LoweringResult<FunctionPointerType> {
        let Some(signature) = self.typed.functions.get(&method).cloned() else {
            return unsupported(span, "a contract method without a signature");
        };
        let mut parameters = vec![untyped_pointer()];
        for parameter in &signature.parameters {
            let parameter_type = self.lower_type(&parameter.field_type, span)?;
            parameters.push(crate::lowerer::passed_type(
                parameter.passing,
                parameter_type,
            ));
        }
        let return_type = self.lower_type(&signature.return_type, span)?;
        Ok(FunctionPointerType {
            parameters,
            return_type,
        })
    }

    /// Раскладка `dynamic Contract`: поле `data` и по полю на метод.
    pub(crate) fn dynamic_layout(
        &mut self,
        contract: SymbolId,
        span: Span,
    ) -> LoweringResult<StructId> {
        if let Some(&id) = self.dynamic_layouts.get(&contract) {
            return Ok(id);
        }
        let id = StructId(self.module.structs.len());
        self.module.structs.push(StructLayout {
            name: format!("dynamic {}", self.program.symbol(contract).name),
            fields: Vec::new(),
        });
        self.dynamic_layouts.insert(contract, id);
        let mut fields = vec![("data".to_string(), untyped_pointer())];
        for (name, method) in self.contract_methods(contract) {
            let thunk = self.thunk_type(method, span)?;
            fields.push((name, IrType::Function(Box::new(thunk))));
        }
        if self.typed.resource_contracts.contains(&contract) {
            fields.push((
                "cleanup".to_string(),
                IrType::Function(Box::new(cleanup_thunk_type())),
            ));
        }
        self.module.structs[id.0].fields = fields;
        Ok(id)
    }

    /// Переходник освобождения: адрес без типа → значение `concrete` → его освобождение
    /// (как в конце владельца). Тип без ресурсов внутри — пустой переходник.
    fn cleanup_thunk(
        &mut self,
        state: &FunctionState,
        concrete: &Type,
        span: Span,
    ) -> LoweringResult<FunctionId> {
        let key = format!("{concrete:?}");
        if let Some(&thunk) = self.dynamic_cleanups.get(&key) {
            return Ok(thunk);
        }
        let value_type = self.lower_type(concrete, span)?;
        let name = format!("{}.dynamic_cleanup", self.typed_name(concrete));
        let builder = FunctionBuilder::new(name, vec![untyped_pointer()], IrType::Unit);
        let mut thunk_state = FunctionState::new(
            builder,
            state.file,
            Type::Primitive(type_checking::Primitive::Void),
        );
        let pointer = thunk_state.builder.parameters()[0];
        let typed = thunk_state.builder.append(
            Operation::PointerCast { pointer },
            IrType::pointer_to(value_type.clone()),
        );
        let value = thunk_state
            .builder
            .append(Operation::Load { pointer: typed }, value_type);
        self.clean_value(&mut thunk_state, value, concrete, span)?;
        thunk_state.builder.terminate(Terminator::Return(None));
        let thunk = FunctionId(self.module.functions.len());
        self.module.functions.push(thunk_state.builder.finish());
        self.dynamic_cleanups.insert(key, thunk);
        Ok(thunk)
    }

    /// Имя типа для имени переходника.
    fn typed_name(&self, concrete: &Type) -> String {
        match concrete {
            Type::Named { symbol, .. } => self.program.symbol(*symbol).name.clone(),
            _ => "value".to_string(),
        }
    }

    /// `dynamic` ресурсного контракта в конце владельца: переходник `cleanup` из ручки.
    pub(crate) fn clean_dynamic(
        &mut self,
        state: &mut FunctionState,
        dynamic: ValueId,
        contract: SymbolId,
        span: Span,
    ) -> LoweringResult<()> {
        let layout = self.dynamic_layout(contract, span)?;
        let cleanup_field = self.module.structs[layout.0].fields.len() - 1;
        let data = self.append(
            state,
            Operation::ExtractField {
                value: dynamic,
                field: 0,
            },
            untyped_pointer(),
        );
        let thunk = self.append(
            state,
            Operation::ExtractField {
                value: dynamic,
                field: cleanup_field,
            },
            IrType::Function(Box::new(cleanup_thunk_type())),
        );
        self.append(
            state,
            Operation::CallIndirect {
                callee: thunk,
                arguments: vec![data],
            },
            IrType::Unit,
        );
        Ok(())
    }

    /// Метод типа `concrete`, который выполняет метод контракта, — для его типов.
    fn implementation(
        &mut self,
        concrete: &Type,
        method_name: &str,
        span: Span,
    ) -> LoweringResult<FunctionId> {
        let Type::Named { symbol, arguments } = concrete else {
            return unsupported(span, "a `dynamic` value of an unknown type");
        };
        let Some(&implementation) = self
            .program
            .methods
            .get(symbol)
            .and_then(|methods| methods.get(method_name))
        else {
            return unsupported(span, "a type without the contract's method");
        };
        let mut substitution = Substitution::new();
        for (index, argument) in arguments.iter().enumerate() {
            substitution.insert(
                TypeParameter {
                    owner: *symbol,
                    index,
                },
                argument.clone(),
            );
        }
        Ok(self.request_function(implementation, &substitution))
    }

    /// Переходник: адрес без типа → адрес значения `concrete` → вызов его метода.
    fn thunk(
        &mut self,
        concrete: &Type,
        method: SymbolId,
        method_name: &str,
        span: Span,
    ) -> LoweringResult<FunctionId> {
        let implementation = self.implementation(concrete, method_name, span)?;
        if let Some(&thunk) = self.dynamic_thunks.get(&implementation) {
            return Ok(thunk);
        }
        let thunk_type = self.thunk_type(method, span)?;
        let value_type = self.lower_type(concrete, span)?;
        let receiver_passing = self
            .typed
            .functions
            .get(&method)
            .and_then(|signature| signature.receiver.as_ref())
            .and_then(|(passing, _)| *passing);
        let name = format!(
            "{}.dynamic",
            self.module.functions[implementation.0].name.clone()
        );
        let mut builder = FunctionBuilder::new(
            name,
            thunk_type.parameters.clone(),
            thunk_type.return_type.clone(),
        );
        let parameters = builder.parameters().to_vec();
        let typed = builder.append(
            Operation::PointerCast {
                pointer: parameters[0],
            },
            IrType::pointer_to(value_type.clone()),
        );
        let receiver = if receiver_passing == Some(PassingMode::Exclusive) {
            typed
        } else {
            builder.append(Operation::Load { pointer: typed }, value_type)
        };
        let mut arguments = vec![receiver];
        arguments.extend_from_slice(&parameters[1..]);
        let result = builder.append(
            Operation::Call {
                function: implementation,
                arguments,
            },
            thunk_type.return_type.clone(),
        );
        builder.terminate(Terminator::Return(
            (thunk_type.return_type != IrType::Unit).then_some(result),
        ));
        let thunk = FunctionId(self.module.functions.len());
        self.module.functions.push(builder.finish());
        self.dynamic_thunks.insert(implementation, thunk);
        Ok(thunk)
    }

    /// `frame.NewDynamic(circle)`: копия в регионе и адреса переходников.
    pub(crate) fn lower_new_dynamic(
        &mut self,
        state: &mut FunctionState,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let (ExpressionKind::Member { object, .. }, [value]) = (&callee.kind, arguments) else {
            return unsupported(callee.span, "`NewDynamic` without a region or a value");
        };
        let IrType::Enum(dynamic_result) = result_type else {
            return unsupported(expression.span, "`NewDynamic` without a `Result`");
        };
        let Type::Named {
            arguments: result_arguments,
            ..
        } = self.expression_type(state, expression)
        else {
            return unsupported(expression.span, "`NewDynamic` without a `Result`");
        };
        let (Some(Type::Dynamic(contract)), Some(memory_error)) = (
            result_arguments.first().cloned(),
            result_arguments.get(1).cloned(),
        ) else {
            return unsupported(expression.span, "`NewDynamic` of an unknown contract");
        };
        let concrete = self.expression_type(state, &value.value);
        let layout = self.dynamic_layout(contract, expression.span)?;
        let mut thunks = Vec::new();
        for (name, method) in self.contract_methods(contract) {
            thunks.push(self.thunk(&concrete, method, &name, expression.span)?);
        }
        if self.typed.resource_contracts.contains(&contract) {
            thunks.push(self.cleanup_thunk(state, &concrete, expression.span)?);
        }
        let initial = self.lower_expression(state, &value.value)?;
        self.allocate_cell(
            state,
            object,
            initial,
            &concrete,
            memory_error,
            dynamic_result,
            expression.span,
            &mut |lowerer, state, cell| {
                let data = lowerer.append(
                    state,
                    Operation::PointerCast { pointer: cell },
                    untyped_pointer(),
                );
                let mut fields = vec![data];
                for (index, thunk) in thunks.iter().enumerate() {
                    let field_type = lowerer.module.structs[layout.0].fields[index + 1].1.clone();
                    fields.push(lowerer.append(
                        state,
                        Operation::FunctionAddress { function: *thunk },
                        field_type,
                    ));
                }
                Ok(lowerer.append(
                    state,
                    Operation::MakeStruct { layout, fields },
                    IrType::Struct(layout),
                ))
            },
        )
    }

    /// `shape.Area()` у `dynamic Shape`: адрес переходника из значения и косвенный вызов.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lower_dynamic_call(
        &mut self,
        state: &mut FunctionState,
        contract: SymbolId,
        method: SymbolId,
        object: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let layout = self.dynamic_layout(contract, expression.span)?;
        let method_name = self.program.symbol(method).name.clone();
        let Some(field) = self
            .contract_methods(contract)
            .iter()
            .position(|(name, _)| *name == method_name)
        else {
            return unsupported(expression.span, "a method that the contract does not have");
        };
        let dynamic = self.lower_expression(state, object)?;
        let data = self.append(
            state,
            Operation::ExtractField {
                value: dynamic,
                field: 0,
            },
            untyped_pointer(),
        );
        let thunk_type = self.module.structs[layout.0].fields[field + 1].1.clone();
        let thunk = self.append(
            state,
            Operation::ExtractField {
                value: dynamic,
                field: field + 1,
            },
            thunk_type,
        );
        let Some(signature) = self.typed.functions.get(&method).cloned() else {
            return unsupported(expression.span, "a contract method without a signature");
        };
        let mut lowered = vec![data];
        let ordered = crate::expressions::order_arguments(arguments, &signature.parameters);
        for (argument, parameter) in ordered.into_iter().zip(&signature.parameters) {
            let Some(argument) = argument else {
                return unsupported(expression.span, "a call with a missing argument");
            };
            lowered.push(self.lower_argument(state, &argument.value, parameter.passing)?);
        }
        Ok(self.append(
            state,
            Operation::CallIndirect {
                callee: thunk,
                arguments: lowered,
            },
            result_type,
        ))
    }

    /// Одно значение `cell_type` в регионе `region`: `Result` с раскладкой `result`, в
    /// `Ok` — то, что сделает `make_ok` из адреса места; если места нет —
    /// `Error(RegionFull)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn allocate_cell(
        &mut self,
        state: &mut FunctionState,
        region: &Expression,
        initial: ValueId,
        cell_type: &Type,
        memory_error: Type,
        result: EnumId,
        span: Span,
        make_ok: &mut dyn FnMut(&mut Self, &mut FunctionState, ValueId) -> LoweringResult<ValueId>,
    ) -> LoweringResult<ValueId> {
        let (Some(array_symbol), Some(result_symbol)) = (self.array_symbol, self.result_symbol)
        else {
            return unsupported(span, "a region allocation without the library types");
        };
        let array_result = Type::Named {
            symbol: result_symbol,
            arguments: vec![
                Type::Named {
                    symbol: array_symbol,
                    arguments: vec![cell_type.clone()],
                },
                memory_error,
            ],
        };
        let array_layout = self.enum_layout(&array_result, span)?;
        let cell_ir_type = self.lower_type(cell_type, span)?;
        let region = self.lower_expression(state, region)?;
        let one = self.constant(
            state,
            Constant::Integer(1),
            IrType::Integer(IntegerType::INDEX),
        );
        let allocated = self.append(
            state,
            Operation::RegionAllocateArray {
                region,
                count: one,
                initial,
                result: array_layout,
            },
            IrType::Enum(array_layout),
        );
        let array_ok = self.result_variant(array_layout, "Ok");
        let array_error = self.result_variant(array_layout, "Error");
        let cell_ok = self.result_variant(result, "Ok");
        let cell_error = self.result_variant(result, "Error");
        let tag = self.append(
            state,
            Operation::VariantTag { value: allocated },
            IrType::Integer(IntegerType::TAG),
        );
        let ok_number = self.constant(
            state,
            Constant::Integer(array_ok as i128),
            IrType::Integer(IntegerType::TAG),
        );
        let is_ok = self.append(
            state,
            Operation::Compare {
                comparison: intermediate_representation::Comparison::Equal,
                left: tag,
                right: ok_number,
            },
            IrType::Boolean,
        );
        let ok_block = state.builder.create_block();
        let error_block = state.builder.create_block();
        let join = state.builder.create_block();
        let joined = state
            .builder
            .add_block_parameter(join, IrType::Enum(result));
        state.builder.branch(is_ok, ok_block, error_block, join);

        state.builder.switch_to(ok_block);
        let array = self.append(
            state,
            Operation::ExtractVariantField {
                value: allocated,
                variant: array_ok,
                field: 0,
            },
            IrType::Array(Box::new(cell_ir_type.clone())),
        );
        let zero = self.constant(
            state,
            Constant::Integer(0),
            IrType::Integer(IntegerType::INDEX),
        );
        let cell = self.append(
            state,
            Operation::ArrayElementAddress { array, index: zero },
            IrType::pointer_to(cell_ir_type),
        );
        let payload = make_ok(self, state, cell)?;
        let made = self.append(
            state,
            Operation::MakeVariant {
                layout: result,
                variant: cell_ok,
                payload: vec![payload],
            },
            IrType::Enum(result),
        );
        state.builder.jump(join, vec![made]);

        state.builder.switch_to(error_block);
        let error_type = self.module.enums[array_layout.0].variants[array_error].payload[0].clone();
        let reason = self.append(
            state,
            Operation::ExtractVariantField {
                value: allocated,
                variant: array_error,
                field: 0,
            },
            error_type,
        );
        let failed = self.append(
            state,
            Operation::MakeVariant {
                layout: result,
                variant: cell_error,
                payload: vec![reason],
            },
            IrType::Enum(result),
        );
        state.builder.jump(join, vec![failed]);
        state.builder.switch_to(join);
        Ok(joined)
    }
}
