//! Перевод одной функции IR в функцию Cranelift.

use std::collections::{HashMap, HashSet};

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block as MachineBlock, BlockArg, FuncRef, InstBuilder, MemFlagsData, StackSlotData,
    StackSlotKind, TrapCode, Value, types,
};
use cranelift_codegen::isa::TargetFrontendConfig;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId, Linkage, Module as CodeModule};
use intermediate_representation::{
    ArithmeticMode, BinaryOperator, BlockId, Comparison, Constant, ConversionMode, DataLayout,
    EnumId, Function, FunctionId, IntegerType, IrType, Module, Operation, Terminator,
    TrapCode as IrTrapCode, UnaryOperator, ValueId,
};

use crate::{CompiledFunctions, RuntimeTrap, is_aggregate, machine_type};

type TranslationResult<T> = Result<T, String>;

/// Функции среды выполнения и других модулей, которые вызывает переводимая функция.
struct ExternalFunctions {
    callees: HashMap<FunctionId, FuncRef>,
    trap_handler: FuncRef,
    /// Остаток от деления дробных: в процессоре такой команды нет, его считает среда выполнения.
    float32_remainder: Option<FuncRef>,
    float64_remainder: Option<FuncRef>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn translate_function<M: CodeModule>(
    target: &mut M,
    module: &Module,
    layout: &DataLayout,
    compiled: &CompiledFunctions,
    trap_handler: FuncId,
    function_id: FunctionId,
    context: &mut Context,
    builder_context: &mut FunctionBuilderContext,
) -> TranslationResult<()> {
    let function = &module.functions[function_id.0];
    let external = declare_external_functions(target, compiled, trap_handler, function, context)?;
    let frontend = target.target_config();
    let builder = FunctionBuilder::new(&mut context.func, builder_context);
    let mut translator = Translator {
        builder,
        module,
        layout,
        function,
        frontend,
        pointer: frontend.pointer_type(),
        values: HashMap::new(),
        blocks: Vec::new(),
        aggregate_parameter_slots: HashMap::new(),
        external,
        return_pointer: None,
    };
    translator.translate()?;
    translator.builder.seal_all_blocks();
    translator.builder.finalize(frontend);
    Ok(())
}

fn declare_external_functions<M: CodeModule>(
    target: &mut M,
    compiled: &CompiledFunctions,
    trap_handler: FuncId,
    function: &Function,
    context: &mut Context,
) -> TranslationResult<ExternalFunctions> {
    let mut callees = HashMap::new();
    let mut remainder_types = HashSet::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            match &instruction.operation {
                Operation::Call {
                    function: callee, ..
                } => {
                    let Some(id) = compiled.functions.get(callee) else {
                        return Err(format!("calls function {} that was not compiled", callee.0));
                    };
                    if let std::collections::hash_map::Entry::Vacant(entry) = callees.entry(*callee)
                    {
                        entry.insert(target.declare_func_in_func(*id, &mut context.func));
                    }
                }
                Operation::Binary {
                    operator: BinaryOperator::Remainder,
                    left,
                    ..
                } => {
                    let left_type = function.value_type(*left);
                    if matches!(left_type, IrType::Float32 | IrType::Float64) {
                        remainder_types.insert(left_type.clone());
                    }
                }
                _ => {}
            }
        }
    }
    let mut declare_remainder =
        |name: &str, float_type: types::Type| -> TranslationResult<FuncRef> {
            let mut signature = target.make_signature();
            signature.params.push(AbiParam::new(float_type));
            signature.params.push(AbiParam::new(float_type));
            signature.returns.push(AbiParam::new(float_type));
            let id = target
                .declare_function(name, Linkage::Import, &signature)
                .map_err(|error| error.to_string())?;
            Ok(target.declare_func_in_func(id, &mut context.func))
        };
    let float32_remainder = if remainder_types.contains(&IrType::Float32) {
        Some(declare_remainder(
            crate::FLOAT32_REMAINDER_NAME,
            types::F32,
        )?)
    } else {
        None
    };
    let float64_remainder = if remainder_types.contains(&IrType::Float64) {
        Some(declare_remainder(
            crate::FLOAT64_REMAINDER_NAME,
            types::F64,
        )?)
    } else {
        None
    };
    let trap_handler = target.declare_func_in_func(trap_handler, &mut context.func);
    Ok(ExternalFunctions {
        callees,
        trap_handler,
        float32_remainder,
        float64_remainder,
    })
}

struct Translator<'a, 'b> {
    builder: FunctionBuilder<'b>,
    module: &'a Module,
    layout: &'a DataLayout,
    function: &'a Function,
    frontend: TargetFrontendConfig,
    pointer: types::Type,
    /// Значение машинного кода для каждого значения IR (у `unit` его нет).
    values: HashMap<ValueId, Value>,
    blocks: Vec<MachineBlock>,
    /// Место в памяти для каждого составного параметра блока.
    aggregate_parameter_slots: HashMap<ValueId, cranelift_codegen::ir::StackSlot>,
    external: ExternalFunctions,
    /// Куда писать составной результат функции.
    return_pointer: Option<Value>,
}

fn memory_flags() -> MemFlagsData {
    // Обращения к своей памяти функции и к местам, адрес которых проверен: без ловушек.
    MemFlagsData::new().with_notrap()
}

impl Translator<'_, '_> {
    // ----- Общие помощники -----

    fn value(&self, value: ValueId) -> TranslationResult<Value> {
        self.values
            .get(&value)
            .copied()
            .ok_or_else(|| format!("v{} has no machine value", value.0))
    }

    fn ir_type(&self, value: ValueId) -> &IrType {
        self.function.value_type(value)
    }

    fn machine_type_of(&self, value_type: &IrType) -> TranslationResult<types::Type> {
        machine_type(value_type, self.pointer).ok_or_else(|| "a value of type `unit`".to_string())
    }

    fn integer_constant(&mut self, machine: types::Type, value: i128) -> Value {
        // Imm64 хранит 64 бита: числа без знака больше i64::MAX записываются тем же битовым видом.
        self.builder.ins().iconst(machine, value as i64)
    }

    fn size_and_alignment(&self, value_type: &IrType) -> (u64, u64) {
        let layout = self.layout.layout_of(value_type);
        (layout.size, layout.alignment)
    }

    /// Новое место в памяти функции; возвращает его адрес.
    fn new_slot(&mut self, value_type: &IrType) -> Value {
        let slot = self.create_slot(value_type);
        self.builder.ins().stack_addr(self.pointer, slot, 0)
    }

    fn create_slot(&mut self, value_type: &IrType) -> cranelift_codegen::ir::StackSlot {
        let (size, alignment) = self.size_and_alignment(value_type);
        let size = u32::try_from(size.max(1)).expect("значение помещается в память функции");
        let alignment_shift = alignment.max(1).trailing_zeros() as u8;
        self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            size,
            alignment_shift,
        ))
    }

    fn copy_memory(&mut self, destination: Value, source: Value, value_type: &IrType) {
        let (size, alignment) = self.size_and_alignment(value_type);
        let alignment = u8::try_from(alignment.min(128)).unwrap_or(8);
        self.builder.emit_small_memory_copy(
            self.frontend,
            destination,
            source,
            size,
            alignment,
            alignment,
            true,
            memory_flags(),
        );
    }

    /// Пишет значение типа `value_type` по адресу `address + offset`.
    fn store_value(&mut self, address: Value, offset: u64, value: Value, value_type: &IrType) {
        if is_aggregate(value_type) {
            let destination = self.offset_address(address, offset);
            self.copy_memory(destination, value, value_type);
        } else {
            self.builder
                .ins()
                .store(memory_flags(), value, address, offset as i32);
        }
    }

    /// Читает значение: простое — в регистр, составное — адрес внутри `address`.
    fn read_value(
        &mut self,
        address: Value,
        offset: u64,
        value_type: &IrType,
    ) -> TranslationResult<Value> {
        if is_aggregate(value_type) {
            return Ok(self.offset_address(address, offset));
        }
        let machine = self.machine_type_of(value_type)?;
        Ok(self
            .builder
            .ins()
            .load(machine, memory_flags(), address, offset as i32))
    }

    fn offset_address(&mut self, address: Value, offset: u64) -> Value {
        if offset == 0 {
            return address;
        }
        let offset = self.integer_constant(self.pointer, i128::from(offset));
        self.builder.ins().iadd(address, offset)
    }

    /// Вызывает обработчик остановки; блок после этого завершён.
    fn emit_trap(&mut self, trap: RuntimeTrap) {
        let code = self.builder.ins().iconst(types::I32, trap as i64);
        self.builder.ins().call(self.external.trap_handler, &[code]);
        self.builder.ins().trap(TrapCode::unwrap_user(1));
    }

    /// Если `condition` истинно — остановка; иначе выполнение продолжается.
    fn trap_if(&mut self, condition: Value, trap: RuntimeTrap) {
        let trap_block = self.builder.create_block();
        let continue_block = self.builder.create_block();
        self.builder.set_cold_block(trap_block);
        self.builder
            .ins()
            .brif(condition, trap_block, &[], continue_block, &[]);
        self.builder.switch_to_block(trap_block);
        self.emit_trap(trap);
        self.builder.switch_to_block(continue_block);
    }

    // ----- Функция и блоки -----

    fn translate(&mut self) -> TranslationResult<()> {
        let function = self.function;
        self.blocks = function
            .blocks
            .iter()
            .map(|_| self.builder.create_block())
            .collect();
        let entry = self.blocks[0];
        self.builder.append_block_params_for_function_params(entry);
        let mut parameters = self.builder.block_params(entry).to_vec().into_iter();
        if is_aggregate(&function.return_type) {
            self.return_pointer = parameters.next();
        }
        for parameter in &function.parameters {
            if machine_type(function.value_type(*parameter), self.pointer).is_some() {
                let value = parameters
                    .next()
                    .ok_or_else(|| "the signature has too few parameters".to_string())?;
                self.values.insert(*parameter, value);
            }
        }
        // Параметры остальных блоков: простые — параметры блока Cranelift, составные — места.
        for (index, block) in function.blocks.iter().enumerate().skip(1) {
            for parameter in &block.parameters {
                let parameter_type = function.value_type(*parameter).clone();
                if is_aggregate(&parameter_type) {
                    let slot = self.create_slot(&parameter_type);
                    self.aggregate_parameter_slots.insert(*parameter, slot);
                } else if let Some(machine) = machine_type(&parameter_type, self.pointer) {
                    let value = self.builder.append_block_param(self.blocks[index], machine);
                    self.values.insert(*parameter, value);
                }
            }
        }

        for (index, block) in function.blocks.iter().enumerate() {
            self.builder.switch_to_block(self.blocks[index]);
            for parameter in &block.parameters {
                if let Some(slot) = self.aggregate_parameter_slots.get(parameter).copied() {
                    let address = self.builder.ins().stack_addr(self.pointer, slot, 0);
                    self.values.insert(*parameter, address);
                }
            }
            for instruction in &block.instructions {
                self.translate_operation(instruction.result, &instruction.operation)?;
            }
            self.translate_terminator(&block.terminator)?;
        }
        Ok(())
    }

    fn translate_terminator(&mut self, terminator: &Terminator) -> TranslationResult<()> {
        match terminator {
            Terminator::Jump { target, arguments } => self.translate_jump(*target, arguments)?,
            Terminator::Branch {
                condition,
                if_true,
                if_false,
            } => {
                let condition = self.value(*condition)?;
                let (if_true, if_false) = (self.blocks[if_true.0], self.blocks[if_false.0]);
                self.builder
                    .ins()
                    .brif(condition, if_true, &[], if_false, &[]);
            }
            Terminator::Return(value) => {
                let returned = match value {
                    Some(value) if self.values.contains_key(value) => {
                        let machine_value = self.value(*value)?;
                        match self.return_pointer {
                            Some(destination) => {
                                let value_type = self.ir_type(*value).clone();
                                self.copy_memory(destination, machine_value, &value_type);
                                Vec::new()
                            }
                            None => vec![machine_value],
                        }
                    }
                    _ => Vec::new(),
                };
                self.builder.ins().return_(&returned);
            }
            Terminator::Unreachable => self.emit_trap(RuntimeTrap::UnreachableReached),
            Terminator::Trap(IrTrapCode::IterationLimitExceeded) => {
                self.emit_trap(RuntimeTrap::IterationLimitExceeded);
            }
        }
        Ok(())
    }

    /// Переход с аргументами. Составные копируются в места параметров через промежуточные
    /// места: иначе `jump b(y, x)` записал бы новое `x` раньше, чем прочитал старое.
    fn translate_jump(&mut self, target: BlockId, arguments: &[ValueId]) -> TranslationResult<()> {
        let parameters = self.function.blocks[target.0].parameters.clone();
        let mut machine_arguments = Vec::new();
        let mut aggregate_copies = Vec::new();
        for (argument, parameter) in arguments.iter().zip(&parameters) {
            if let Some(slot) = self.aggregate_parameter_slots.get(parameter).copied() {
                let value_type = self.ir_type(*parameter).clone();
                let source = self.value(*argument)?;
                let temporary = self.new_slot(&value_type);
                self.copy_memory(temporary, source, &value_type);
                aggregate_copies.push((slot, temporary, value_type));
            } else if self.values.contains_key(parameter) {
                machine_arguments.push(BlockArg::Value(self.value(*argument)?));
            }
        }
        for (slot, temporary, value_type) in aggregate_copies {
            let destination = self.builder.ins().stack_addr(self.pointer, slot, 0);
            self.copy_memory(destination, temporary, &value_type);
        }
        self.builder
            .ins()
            .jump(self.blocks[target.0], &machine_arguments);
        Ok(())
    }

    // ----- Команды -----

    fn translate_operation(
        &mut self,
        result: ValueId,
        operation: &Operation,
    ) -> TranslationResult<()> {
        let result_type = self.ir_type(result).clone();
        let value = match operation {
            Operation::Constant(constant) => self.translate_constant(constant, &result_type)?,
            Operation::Unary { operator, operand } => {
                Some(self.translate_unary(*operator, *operand, &result_type)?)
            }
            Operation::Binary {
                operator,
                mode,
                left,
                right,
            } => Some(self.translate_binary(*operator, *mode, *left, *right, &result_type)?),
            Operation::Compare {
                comparison,
                left,
                right,
            } => Some(self.translate_compare(*comparison, *left, *right)?),
            Operation::Convert { value, mode } => {
                Some(self.translate_conversion(*value, *mode, &result_type)?)
            }
            Operation::MakeStruct { layout, fields } => {
                let address = self.new_slot(&result_type);
                let placement = self.layout.structs[layout.0].clone();
                let field_types: Vec<IrType> = self.module.structs[layout.0]
                    .fields
                    .iter()
                    .map(|(_, field_type)| field_type.clone())
                    .collect();
                for ((field, offset), field_type) in fields
                    .iter()
                    .zip(&placement.field_offsets)
                    .zip(&field_types)
                {
                    if let Some(value) = self.values.get(field).copied() {
                        self.store_value(address, *offset, value, field_type);
                    }
                }
                Some(address)
            }
            Operation::ExtractField { value, field } => {
                let IrType::Struct(layout) = self.ir_type(*value).clone() else {
                    return Err("`field` of a value that is not a struct".to_string());
                };
                let offset = self.layout.structs[layout.0].field_offsets[*field];
                let address = self.value(*value)?;
                Some(self.read_value(address, offset, &result_type)?)
            }
            Operation::MakeVariant {
                layout,
                variant,
                payload,
            } => {
                let payload: Vec<Value> = payload
                    .iter()
                    .map(|value| self.value(*value))
                    .collect::<TranslationResult<_>>()?;
                Some(self.make_variant(*layout, *variant, &payload))
            }
            Operation::VariantTag { value } => {
                let IrType::Enum(layout) = self.ir_type(*value).clone() else {
                    return Err("`tag` of a value that is not an enum".to_string());
                };
                let address = self.value(*value)?;
                Some(self.load_tag(layout, address))
            }
            Operation::ExtractVariantField {
                value,
                variant,
                field,
            } => {
                let IrType::Enum(layout) = self.ir_type(*value).clone() else {
                    return Err("`variant_field` of a value that is not an enum".to_string());
                };
                let offset = self.layout.enums[layout.0].variant_field_offsets[*variant][*field];
                let address = self.value(*value)?;
                Some(self.read_value(address, offset, &result_type)?)
            }
            Operation::StackSlot { slot_type } => Some(self.new_slot(slot_type)),
            Operation::Load { pointer } => {
                let address = self.value(*pointer)?;
                if is_aggregate(&result_type) {
                    // Снимок: место, на которое указывает адрес, может измениться позже.
                    let copy = self.new_slot(&result_type);
                    self.copy_memory(copy, address, &result_type);
                    Some(copy)
                } else if result_type == IrType::Unit {
                    None
                } else {
                    Some(self.read_value(address, 0, &result_type)?)
                }
            }
            Operation::Store { pointer, value } => {
                if let Some(machine_value) = self.values.get(value).copied() {
                    let address = self.value(*pointer)?;
                    let value_type = self.ir_type(*value).clone();
                    self.store_value(address, 0, machine_value, &value_type);
                }
                None
            }
            Operation::FieldAddress { pointer, field } => {
                let Some(IrType::Struct(layout)) = self.ir_type(*pointer).pointee().cloned() else {
                    return Err("`field_address` of a pointer that is not to a struct".to_string());
                };
                let offset = self.layout.structs[layout.0].field_offsets[*field];
                let address = self.value(*pointer)?;
                Some(self.offset_address(address, offset))
            }
            Operation::ArrayCount { array } => {
                let handle = self.value(*array)?;
                Some(
                    self.builder
                        .ins()
                        .load(types::I64, memory_flags(), handle, 8),
                )
            }
            Operation::ArrayElementAddress { array, index } => {
                let IrType::Array(element_type) = self.ir_type(*array).clone() else {
                    return Err("`element_address` of a value that is not an array".to_string());
                };
                let handle = self.value(*array)?;
                let index = self.value(*index)?;
                let count = self
                    .builder
                    .ins()
                    .load(types::I64, memory_flags(), handle, 8);
                let is_outside =
                    self.builder
                        .ins()
                        .icmp(IntCC::UnsignedGreaterThanOrEqual, index, count);
                self.trap_if(is_outside, RuntimeTrap::IndexOutOfBounds);
                let data = self
                    .builder
                    .ins()
                    .load(self.pointer, memory_flags(), handle, 0);
                let (element_size, _) = self.size_and_alignment(&element_type);
                let element_size = self.integer_constant(self.pointer, i128::from(element_size));
                let offset = self.builder.ins().imul(index, element_size);
                Some(self.builder.ins().iadd(data, offset))
            }
            Operation::Call {
                function,
                arguments,
            } => self.translate_call(*function, arguments, &result_type)?,
        };
        if let Some(value) = value {
            self.values.insert(result, value);
        }
        Ok(())
    }

    fn translate_constant(
        &mut self,
        constant: &Constant,
        result_type: &IrType,
    ) -> TranslationResult<Option<Value>> {
        Ok(Some(match (constant, result_type) {
            (Constant::Unit, _) => return Ok(None),
            (Constant::Boolean(value), _) => {
                self.builder.ins().iconst(types::I8, i64::from(*value))
            }
            (Constant::Integer(value), _) => {
                let machine = self.machine_type_of(result_type)?;
                self.integer_constant(machine, *value)
            }
            (Constant::Float(value), IrType::Float32) => self.builder.ins().f32const(*value as f32),
            (Constant::Float(value), _) => self.builder.ins().f64const(*value),
            (Constant::Text(_), _) => {
                return Err("text values are not supported in machine code yet".to_string());
            }
        }))
    }

    fn make_variant(&mut self, layout: EnumId, variant: usize, payload: &[Value]) -> Value {
        let enum_type = IrType::Enum(layout);
        let address = self.new_slot(&enum_type);
        let placement = self.layout.enums[layout.0].clone();
        let tag_type = tag_machine_type(placement.tag_size);
        let tag = self.integer_constant(tag_type, variant as i128);
        self.builder.ins().store(memory_flags(), tag, address, 0);
        let field_types = self.module.enums[layout.0].variants[variant]
            .payload
            .clone();
        for ((value, offset), field_type) in payload
            .iter()
            .zip(&placement.variant_field_offsets[variant])
            .zip(&field_types)
        {
            self.store_value(address, *offset, *value, field_type);
        }
        address
    }

    /// Номер варианта как `u32` (тип `tag` в IR), из байта, двух или четырёх байт памяти.
    fn load_tag(&mut self, layout: EnumId, address: Value) -> Value {
        let tag_type = tag_machine_type(self.layout.enums[layout.0].tag_size);
        let tag = self
            .builder
            .ins()
            .load(tag_type, memory_flags(), address, 0);
        if tag_type == types::I32 {
            tag
        } else {
            self.builder.ins().uextend(types::I32, tag)
        }
    }

    fn variant_index(&self, layout: EnumId, name: &str) -> TranslationResult<usize> {
        self.module.enums[layout.0]
            .variants
            .iter()
            .position(|variant| variant.name == name)
            .ok_or_else(|| {
                format!(
                    "`{}` has no variant `{name}`",
                    self.module.enums[layout.0].name
                )
            })
    }

    /// `Option`: `Some(value)`, если `is_present`, иначе `None` — без ветвлений.
    fn make_option(
        &mut self,
        layout: EnumId,
        is_present: Value,
        value: Value,
    ) -> TranslationResult<Value> {
        let some = self.variant_index(layout, "Some")?;
        let none = self.variant_index(layout, "None")?;
        let some_value = self.make_variant(layout, some, &[value]);
        let none_value = self.make_variant(layout, none, &[]);
        Ok(self
            .builder
            .ins()
            .select(is_present, some_value, none_value))
    }

    fn translate_call(
        &mut self,
        function: FunctionId,
        arguments: &[ValueId],
        result_type: &IrType,
    ) -> TranslationResult<Option<Value>> {
        let callee = self.external.callees[&function];
        let mut machine_arguments = Vec::new();
        let result_slot = if is_aggregate(result_type) {
            let address = self.new_slot(result_type);
            machine_arguments.push(address);
            Some(address)
        } else {
            None
        };
        for argument in arguments {
            if let Some(value) = self.values.get(argument).copied() {
                machine_arguments.push(value);
            }
        }
        let call = self.builder.ins().call(callee, &machine_arguments);
        if result_slot.is_some() {
            return Ok(result_slot);
        }
        Ok(self.builder.inst_results(call).first().copied())
    }

    // ----- Арифметика -----

    fn translate_unary(
        &mut self,
        operator: UnaryOperator,
        operand: ValueId,
        result_type: &IrType,
    ) -> TranslationResult<Value> {
        let value = self.value(operand)?;
        Ok(match (operator, result_type) {
            (UnaryOperator::Negate, IrType::Integer(integer)) => {
                // `-x` переполняется только для наименьшего числа со знаком и для любого
                // ненулевого числа без знака.
                let machine = self.machine_type_of(result_type)?;
                let is_overflow = if integer.is_signed {
                    let minimum = self.integer_constant(machine, integer.minimum());
                    self.builder.ins().icmp(IntCC::Equal, value, minimum)
                } else {
                    let zero = self.integer_constant(machine, 0);
                    self.builder.ins().icmp(IntCC::NotEqual, value, zero)
                };
                self.trap_if(is_overflow, RuntimeTrap::Overflow);
                self.builder.ins().ineg(value)
            }
            (UnaryOperator::Negate, _) => self.builder.ins().fneg(value),
            (UnaryOperator::BitwiseNot, _) => self.builder.ins().bnot(value),
            (UnaryOperator::LogicalNot, _) => {
                let one = self.builder.ins().iconst(types::I8, 1);
                self.builder.ins().bxor(value, one)
            }
        })
    }

    fn translate_binary(
        &mut self,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        left: ValueId,
        right: ValueId,
        result_type: &IrType,
    ) -> TranslationResult<Value> {
        let operand_type = self.ir_type(left).clone();
        let left_value = self.value(left)?;
        let right_value = self.value(right)?;
        match operand_type {
            IrType::Integer(integer) => self.integer_binary(
                operator,
                mode,
                left_value,
                right_value,
                right,
                integer,
                result_type,
            ),
            IrType::Float32 | IrType::Float64 => {
                self.float_binary(operator, left_value, right_value, &operand_type)
            }
            other => Err(format!("arithmetic on `{other:?}`")),
        }
    }

    fn float_binary(
        &mut self,
        operator: BinaryOperator,
        left: Value,
        right: Value,
        float_type: &IrType,
    ) -> TranslationResult<Value> {
        let instructions = self.builder.ins();
        Ok(match operator {
            BinaryOperator::Add => instructions.fadd(left, right),
            BinaryOperator::Subtract => instructions.fsub(left, right),
            BinaryOperator::Multiply => instructions.fmul(left, right),
            BinaryOperator::Divide => instructions.fdiv(left, right),
            BinaryOperator::Remainder => {
                let function = if *float_type == IrType::Float32 {
                    self.external.float32_remainder
                } else {
                    self.external.float64_remainder
                }
                .ok_or_else(|| "the remainder function was not declared".to_string())?;
                let call = self.builder.ins().call(function, &[left, right]);
                self.builder.inst_results(call)[0]
            }
            _ => return Err("a bitwise operation on floats".to_string()),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn integer_binary(
        &mut self,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        left: Value,
        right: Value,
        right_id: ValueId,
        integer: IntegerType,
        result_type: &IrType,
    ) -> TranslationResult<Value> {
        let machine = self.machine_type_of(&IrType::Integer(integer))?;
        match operator {
            BinaryOperator::Add | BinaryOperator::Subtract | BinaryOperator::Multiply => {
                if mode == ArithmeticMode::Wrapping {
                    let instructions = self.builder.ins();
                    return Ok(match operator {
                        BinaryOperator::Add => instructions.iadd(left, right),
                        BinaryOperator::Subtract => instructions.isub(left, right),
                        _ => instructions.imul(left, right),
                    });
                }
                let (result, is_overflow) = {
                    let instructions = self.builder.ins();
                    match (operator, integer.is_signed) {
                        (BinaryOperator::Add, true) => instructions.sadd_overflow(left, right),
                        (BinaryOperator::Add, false) => instructions.uadd_overflow(left, right),
                        (BinaryOperator::Subtract, true) => instructions.ssub_overflow(left, right),
                        (BinaryOperator::Subtract, false) => {
                            instructions.usub_overflow(left, right)
                        }
                        (_, true) => instructions.smul_overflow(left, right),
                        (_, false) => instructions.umul_overflow(left, right),
                    }
                };
                match mode {
                    ArithmeticMode::Checked => {
                        self.trap_if(is_overflow, RuntimeTrap::Overflow);
                        Ok(result)
                    }
                    ArithmeticMode::Saturating => {
                        let saturated =
                            self.saturation_bound(operator, left, right, integer, machine);
                        Ok(self.builder.ins().select(is_overflow, saturated, result))
                    }
                    ArithmeticMode::Optional(layout) => {
                        let is_present = {
                            let one = self.builder.ins().iconst(types::I8, 1);
                            self.builder.ins().bxor(is_overflow, one)
                        };
                        let _ = result_type;
                        self.make_option(layout, is_present, result)
                    }
                    ArithmeticMode::Wrapping => unreachable!("обработано выше"),
                }
            }
            BinaryOperator::Divide | BinaryOperator::Remainder => {
                let zero = self.integer_constant(machine, 0);
                let is_zero = self.builder.ins().icmp(IntCC::Equal, right, zero);
                self.trap_if(is_zero, RuntimeTrap::DivisionByZero);
                if !integer.is_signed {
                    return Ok(if operator == BinaryOperator::Divide {
                        self.builder.ins().udiv(left, right)
                    } else {
                        self.builder.ins().urem(left, right)
                    });
                }
                let minus_one = self.integer_constant(machine, -1);
                let is_minus_one = self.builder.ins().icmp(IntCC::Equal, right, minus_one);
                if operator == BinaryOperator::Divide {
                    // Наименьшее / -1 не помещается в тип.
                    let minimum = self.integer_constant(machine, integer.minimum());
                    let is_minimum = self.builder.ins().icmp(IntCC::Equal, left, minimum);
                    let is_overflow = self.builder.ins().band(is_minimum, is_minus_one);
                    self.trap_if(is_overflow, RuntimeTrap::Overflow);
                    Ok(self.builder.ins().sdiv(left, right))
                } else {
                    // x % -1 == 0 всегда; деление на 1 даёт тот же ответ без особого случая
                    // процессора (наименьшее % -1).
                    let one = self.integer_constant(machine, 1);
                    let divisor = self.builder.ins().select(is_minus_one, one, right);
                    Ok(self.builder.ins().srem(left, divisor))
                }
            }
            BinaryOperator::BitwiseAnd => Ok(self.builder.ins().band(left, right)),
            BinaryOperator::BitwiseOr => Ok(self.builder.ins().bor(left, right)),
            BinaryOperator::BitwiseXor => Ok(self.builder.ins().bxor(left, right)),
            BinaryOperator::ShiftLeft | BinaryOperator::ShiftRight => {
                // Величина сдвига — любое целое; отрицательная как число без знака огромна.
                let IrType::Integer(amount_type) = self.ir_type(right_id).clone() else {
                    return Err("a shift by a value that is not an integer".to_string());
                };
                let amount_machine = self.machine_type_of(&IrType::Integer(amount_type))?;
                let bits = self.integer_constant(amount_machine, i128::from(integer.bits));
                let is_too_large =
                    self.builder
                        .ins()
                        .icmp(IntCC::UnsignedGreaterThanOrEqual, right, bits);
                self.trap_if(is_too_large, RuntimeTrap::ShiftTooLarge);
                Ok(match (operator, integer.is_signed) {
                    (BinaryOperator::ShiftLeft, _) => self.builder.ins().ishl(left, right),
                    (_, true) => self.builder.ins().sshr(left, right),
                    (_, false) => self.builder.ins().ushr(left, right),
                })
            }
        }
    }

    /// Граница, к которой «прилипает» результат при переполнении в режиме насыщения
    /// (те же правила, что `arithmetic::integer_binary`: ниже наименьшего — наименьшее).
    fn saturation_bound(
        &mut self,
        operator: BinaryOperator,
        left: Value,
        right: Value,
        integer: IntegerType,
        machine: types::Type,
    ) -> Value {
        let maximum = self.integer_constant(machine, integer.maximum());
        let minimum = self.integer_constant(machine, integer.minimum());
        if !integer.is_signed {
            return if operator == BinaryOperator::Subtract {
                minimum
            } else {
                maximum
            };
        }
        let zero = self.integer_constant(machine, 0);
        let goes_up = match operator {
            BinaryOperator::Add => {
                self.builder
                    .ins()
                    .icmp(IntCC::SignedGreaterThanOrEqual, right, zero)
            }
            BinaryOperator::Subtract => self.builder.ins().icmp(IntCC::SignedLessThan, right, zero),
            _ => {
                // Произведение положительно, если знаки множителей совпадают.
                let signs = self.builder.ins().bxor(left, right);
                self.builder
                    .ins()
                    .icmp(IntCC::SignedGreaterThanOrEqual, signs, zero)
            }
        };
        self.builder.ins().select(goes_up, maximum, minimum)
    }

    fn translate_compare(
        &mut self,
        comparison: Comparison,
        left: ValueId,
        right: ValueId,
    ) -> TranslationResult<Value> {
        let operand_type = self.ir_type(left).clone();
        let mut left_value = self.value(left)?;
        let mut right_value = self.value(right)?;
        match operand_type {
            IrType::Float32 | IrType::Float64 => {
                let condition = match comparison {
                    Comparison::Equal => FloatCC::Equal,
                    Comparison::NotEqual => FloatCC::NotEqual,
                    Comparison::Less => FloatCC::LessThan,
                    Comparison::LessOrEqual => FloatCC::LessThanOrEqual,
                    Comparison::Greater => FloatCC::GreaterThan,
                    Comparison::GreaterOrEqual => FloatCC::GreaterThanOrEqual,
                };
                return Ok(self.builder.ins().fcmp(condition, left_value, right_value));
            }
            IrType::Enum(layout) => {
                let has_payload = self.module.enums[layout.0]
                    .variants
                    .iter()
                    .any(|variant| !variant.payload.is_empty());
                if has_payload {
                    return Err(
                        "comparing enums with data is not supported in machine code yet"
                            .to_string(),
                    );
                }
                left_value = self.load_tag(layout, left_value);
                right_value = self.load_tag(layout, right_value);
            }
            IrType::Integer(_) | IrType::Boolean | IrType::Pointer(_) => {}
            other => {
                return Err(format!(
                    "comparing `{other:?}` is not supported in machine code yet"
                ));
            }
        }
        let is_signed = matches!(operand_type, IrType::Integer(integer) if integer.is_signed);
        let condition = match (comparison, is_signed) {
            (Comparison::Equal, _) => IntCC::Equal,
            (Comparison::NotEqual, _) => IntCC::NotEqual,
            (Comparison::Less, true) => IntCC::SignedLessThan,
            (Comparison::Less, false) => IntCC::UnsignedLessThan,
            (Comparison::LessOrEqual, true) => IntCC::SignedLessThanOrEqual,
            (Comparison::LessOrEqual, false) => IntCC::UnsignedLessThanOrEqual,
            (Comparison::Greater, true) => IntCC::SignedGreaterThan,
            (Comparison::Greater, false) => IntCC::UnsignedGreaterThan,
            (Comparison::GreaterOrEqual, true) => IntCC::SignedGreaterThanOrEqual,
            (Comparison::GreaterOrEqual, false) => IntCC::UnsignedGreaterThanOrEqual,
        };
        Ok(self.builder.ins().icmp(condition, left_value, right_value))
    }

    // ----- Преобразования чисел (правила — `arithmetic::convert_number`) -----

    fn translate_conversion(
        &mut self,
        value: ValueId,
        mode: ConversionMode,
        result_type: &IrType,
    ) -> TranslationResult<Value> {
        let source_type = self.ir_type(value).clone();
        let source = self.value(value)?;
        let target_type = match mode {
            ConversionMode::Exact => result_type.clone(),
            ConversionMode::Checked(layout) => {
                let some = self.variant_index(layout, "Some")?;
                self.module.enums[layout.0].variants[some].payload[0].clone()
            }
        };
        let (converted, fits) = self.convert_number(source, &source_type, &target_type)?;
        match mode {
            ConversionMode::Exact => Ok(converted),
            ConversionMode::Checked(layout) => {
                let fits = match fits {
                    Some(fits) => fits,
                    None => self.builder.ins().iconst(types::I8, 1),
                };
                self.make_option(layout, fits, converted)
            }
        }
    }

    /// Возвращает преобразованное значение и условие «помещается» (`None` — всегда).
    fn convert_number(
        &mut self,
        source: Value,
        source_type: &IrType,
        target_type: &IrType,
    ) -> TranslationResult<(Value, Option<Value>)> {
        let target_machine = self.machine_type_of(target_type)?;
        match (source_type, target_type) {
            (IrType::Integer(from), IrType::Integer(to)) => {
                let fits = self.integer_fits(source, *from, *to);
                let converted = self.resize_integer(source, *from, target_machine);
                Ok((converted, fits))
            }
            (IrType::Integer(from), IrType::Float32 | IrType::Float64) => {
                let converted = if from.is_signed {
                    self.builder.ins().fcvt_from_sint(target_machine, source)
                } else {
                    self.builder.ins().fcvt_from_uint(target_machine, source)
                };
                if from.bits == 64 {
                    // Обратная проверка для 64-битных чисел требует 128-битной арифметики.
                    return Err("`TryFrom` from a 64-bit integer to a float is not supported in machine code yet".to_string());
                }
                // Точность проверяется обратным преобразованием в 64-битное целое.
                let back = self.builder.ins().fcvt_to_sint_sat(types::I64, converted);
                let wide = if from.is_signed {
                    self.builder.ins().sextend(types::I64, source)
                } else {
                    self.builder.ins().uextend(types::I64, source)
                };
                let fits = self.builder.ins().icmp(IntCC::Equal, back, wide);
                Ok((converted, Some(fits)))
            }
            (IrType::Float32 | IrType::Float64, IrType::Integer(to)) => {
                let truncated = self.builder.ins().trunc(source);
                let float_machine = self.machine_type_of(source_type)?;
                let (minimum, maximum) = if float_machine == types::F32 {
                    (
                        self.builder.ins().f32const(to.minimum() as f32),
                        self.builder.ins().f32const(to.maximum() as f32),
                    )
                } else {
                    (
                        self.builder.ins().f64const(to.minimum() as f64),
                        self.builder.ins().f64const(to.maximum() as f64),
                    )
                };
                // Сравнения с NaN ложны, поэтому NaN «не помещается»; бесконечность — тоже.
                let above_minimum =
                    self.builder
                        .ins()
                        .fcmp(FloatCC::GreaterThanOrEqual, truncated, minimum);
                let below_maximum =
                    self.builder
                        .ins()
                        .fcmp(FloatCC::LessThanOrEqual, truncated, maximum);
                let fits = self.builder.ins().band(above_minimum, below_maximum);
                let converted = if to.is_signed {
                    self.builder
                        .ins()
                        .fcvt_to_sint_sat(target_machine, truncated)
                } else {
                    self.builder
                        .ins()
                        .fcvt_to_uint_sat(target_machine, truncated)
                };
                Ok((converted, Some(fits)))
            }
            (IrType::Float32, IrType::Float64) => {
                Ok((self.builder.ins().fpromote(types::F64, source), None))
            }
            (IrType::Float64, IrType::Float32) => {
                let narrowed = self.builder.ins().fdemote(types::F32, source);
                // Помещается, если результат конечен или исходное уже не было конечным.
                let infinity = self.builder.ins().f32const(f32::INFINITY);
                let narrowed_absolute = self.builder.ins().fabs(narrowed);
                let narrowed_is_finite =
                    self.builder
                        .ins()
                        .fcmp(FloatCC::LessThan, narrowed_absolute, infinity);
                let wide_infinity = self.builder.ins().f64const(f64::INFINITY);
                let source_absolute = self.builder.ins().fabs(source);
                let source_is_finite =
                    self.builder
                        .ins()
                        .fcmp(FloatCC::LessThan, source_absolute, wide_infinity);
                let source_is_not_finite = {
                    let one = self.builder.ins().iconst(types::I8, 1);
                    self.builder.ins().bxor(source_is_finite, one)
                };
                let fits = self
                    .builder
                    .ins()
                    .bor(narrowed_is_finite, source_is_not_finite);
                Ok((narrowed, Some(fits)))
            }
            (from, to) if from == to => Ok((source, None)),
            (from, to) => Err(format!("converting `{from:?}` to `{to:?}`")),
        }
    }

    /// Условие «целое типа `from` помещается в `to`»; `None`, если помещается всегда.
    fn integer_fits(&mut self, source: Value, from: IntegerType, to: IntegerType) -> Option<Value> {
        let needs_lower = from.minimum() < to.minimum();
        let needs_upper = from.maximum() > to.maximum();
        if !needs_lower && !needs_upper {
            return None;
        }
        // Сравниваем в 64 битах: знаковое число — со знаком, беззнаковое — без.
        let wide = if from.bits == 64 {
            source
        } else if from.is_signed {
            self.builder.ins().sextend(types::I64, source)
        } else {
            self.builder.ins().uextend(types::I64, source)
        };
        let mut fits: Option<Value> = None;
        if needs_lower {
            // Нижняя граница нужна только у знакового источника; у цели она ≤ 0.
            let minimum = self.integer_constant(types::I64, to.minimum());
            fits = Some(
                self.builder
                    .ins()
                    .icmp(IntCC::SignedGreaterThanOrEqual, wide, minimum),
            );
        }
        if needs_upper {
            let maximum = self.integer_constant(types::I64, to.maximum());
            let condition = if from.is_signed {
                IntCC::SignedLessThanOrEqual
            } else {
                IntCC::UnsignedLessThanOrEqual
            };
            let below = self.builder.ins().icmp(condition, wide, maximum);
            fits = Some(match fits {
                Some(above) => self.builder.ins().band(above, below),
                None => below,
            });
        }
        fits
    }

    fn resize_integer(&mut self, source: Value, from: IntegerType, target: types::Type) -> Value {
        let source_bits = from.bits;
        let target_bits = target.bits();
        if source_bits == target_bits {
            source
        } else if source_bits > target_bits {
            self.builder.ins().ireduce(target, source)
        } else if from.is_signed {
            self.builder.ins().sextend(target, source)
        } else {
            self.builder.ins().uextend(target, source)
        }
    }
}

fn tag_machine_type(tag_size: u64) -> types::Type {
    match tag_size {
        1 => types::I8,
        2 => types::I16,
        _ => types::I32,
    }
}

/// Переходник для запуска из Rust (см. `define_entry_trampoline`).
pub(crate) fn build_trampoline<M: CodeModule>(
    target: &mut M,
    function: &Function,
    callee: FuncId,
    context: &mut Context,
    builder_context: &mut FunctionBuilderContext,
) -> TranslationResult<()> {
    let pointer = target.target_config().pointer_type();
    let frontend = target.target_config();
    let callee = target.declare_func_in_func(callee, &mut context.func);
    let mut builder = FunctionBuilder::new(&mut context.func, builder_context);
    let entry = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let arguments_address = builder.block_params(entry)[0];
    let result_address = builder.block_params(entry)[1];

    let mut arguments = Vec::new();
    for (index, parameter) in function.parameters.iter().enumerate() {
        let offset = (index * 8) as i32;
        let parameter_type = function.value_type(*parameter);
        let value =
            match parameter_type {
                IrType::Boolean | IrType::Integer(_) => {
                    let wide =
                        builder
                            .ins()
                            .load(types::I64, memory_flags(), arguments_address, offset);
                    let machine = machine_type(parameter_type, pointer).expect("простой тип");
                    if machine == types::I64 {
                        wide
                    } else {
                        builder.ins().ireduce(machine, wide)
                    }
                }
                IrType::Float64 => {
                    builder
                        .ins()
                        .load(types::F64, memory_flags(), arguments_address, offset)
                }
                IrType::Float32 => {
                    let wide =
                        builder
                            .ins()
                            .load(types::F64, memory_flags(), arguments_address, offset);
                    builder.ins().fdemote(types::F32, wide)
                }
                _ => return Err(
                    "only numbers and booleans can be passed to a function started from outside"
                        .to_string(),
                ),
            };
        arguments.push(value);
    }
    let call = builder.ins().call(callee, &arguments);
    let result = builder.inst_results(call).first().copied();
    match (&function.return_type, result) {
        (IrType::Unit, _) => {}
        (IrType::Float32, Some(value)) => {
            let wide = builder.ins().fpromote(types::F64, value);
            builder.ins().store(memory_flags(), wide, result_address, 0);
        }
        (IrType::Float64, Some(value)) => {
            builder
                .ins()
                .store(memory_flags(), value, result_address, 0);
        }
        (IrType::Integer(integer), Some(value)) => {
            let wide = if integer.bits == 64 {
                value
            } else if integer.is_signed {
                builder.ins().sextend(types::I64, value)
            } else {
                builder.ins().uextend(types::I64, value)
            };
            builder.ins().store(memory_flags(), wide, result_address, 0);
        }
        (IrType::Boolean, Some(value)) => {
            let wide = builder.ins().uextend(types::I64, value);
            builder.ins().store(memory_flags(), wide, result_address, 0);
        }
        _ => return Err("only numbers and booleans can be returned to the outside".to_string()),
    }
    builder.ins().return_(&[]);
    builder.seal_all_blocks();
    builder.finalize(frontend);
    Ok(())
}
