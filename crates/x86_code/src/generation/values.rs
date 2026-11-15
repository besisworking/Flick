//! Составные значения (структуры, перечисления, текст), память по указателю, вывод и
//! простые обращения к среде выполнения.

use intermediate_representation::{ClockReading, Comparison, EnumId, IrType, Operation, ValueId};
use runtime_interface::{
    CLOCK_READ_NAME, CLOCK_SLEEP_NAME, KEEP_VALUE_NAME, PRINT_BOOLEAN_NAME, PRINT_FLOAT_NAME,
    PRINT_INTEGER_NAME, PRINT_NEWLINE_NAME, PRINT_TEXT_NAME, PROCESSOR_FEATURES_NAME,
    TEXT_HASH_NAME, TEXT_ORDER_NAME, TIMESTAMP_COUNTER_FREQUENCY_NAME,
};

use super::function::{FunctionGenerator, RuntimeArgument};
use super::numbers::{OptionPayload, integer_condition};
use super::{GenerationResult, ValueClass, class_of};
use crate::encoding::{
    ArithmeticOperation, Condition, FloatKind, Memory, Register, ShiftOperation, VectorRegister,
    Width,
};

/// Сколько байт копировать командами `mov` (больше — `rep movsb`).
const UNROLLED_COPY_LIMIT: u64 = 128;

impl FunctionGenerator<'_> {
    pub(super) fn generate_value_operation(
        &mut self,
        result: ValueId,
        operation: &Operation,
    ) -> GenerationResult<()> {
        match operation {
            Operation::MakeStruct { layout, fields } => {
                let storage = self.storage(result)?;
                self.assembler.load_address(Register::Rdi, storage);
                let offsets = self.layout.structs[layout.0].field_offsets.clone();
                for (field, offset) in fields.iter().zip(offsets) {
                    let field_type = self.function.value_type(*field).clone();
                    self.write_to_memory(
                        Memory::at(Register::Rdi, offset as i32),
                        *field,
                        &field_type,
                    )?;
                }
                self.set_home_to_storage(result)
            }
            Operation::ExtractField { value, field } => {
                let IrType::Struct(layout) = self.function.value_type(*value) else {
                    return Err("`field` of a value that is not a struct".to_string());
                };
                let offset = self.layout.structs[layout.0].field_offsets[*field];
                // Адрес структуры — прямо из её регистра (или через `rax`): рабочие `rsi` и
                // `rdi` могут держать значения.
                let base = self.address_register(*value, Register::Rax)?;
                self.read_from_memory(result, Memory::at(base, offset as i32))
            }
            Operation::MakeVariant {
                layout,
                variant,
                payload,
            } => {
                let storage = self.storage(result)?;
                self.assembler.load_address(Register::Rdi, storage);
                let placement = self.layout.enums[layout.0].clone();
                self.assembler.store_immediate(
                    tag_width(placement.tag_size),
                    Memory::at(Register::Rdi, 0),
                    *variant as i32,
                );
                for (value, offset) in payload
                    .iter()
                    .zip(&placement.variant_field_offsets[*variant])
                {
                    let value_type = self.function.value_type(*value).clone();
                    self.write_to_memory(
                        Memory::at(Register::Rdi, *offset as i32),
                        *value,
                        &value_type,
                    )?;
                }
                self.set_home_to_storage(result)
            }
            Operation::VariantTag { value } => {
                let IrType::Enum(layout) = self.function.value_type(*value) else {
                    return Err("`tag` of a value that is not an enum".to_string());
                };
                let layout = *layout;
                self.load(Register::Rsi, *value)?;
                self.load_tag(layout, Register::Rax, Register::Rsi);
                self.store(result, Register::Rax)
            }
            Operation::ExtractVariantField {
                value,
                variant,
                field,
            } => {
                let IrType::Enum(layout) = self.function.value_type(*value) else {
                    return Err("`variant_field` of a value that is not an enum".to_string());
                };
                let offset = self.layout.enums[layout.0].variant_field_offsets[*variant][*field];
                self.load(Register::Rsi, *value)?;
                self.read_from_memory(result, Memory::at(Register::Rsi, offset as i32))
            }
            Operation::StackSlot { .. } => self.set_home_to_storage(result),
            Operation::Load { pointer } => {
                if self.classes[result.0] == ValueClass::Unit {
                    return Ok(());
                }
                if self.folded[pointer.0].is_some() {
                    let source = self.folded_element(*pointer, Register::Rax)?;
                    return self.read_from_memory(result, source);
                }
                // Составное копируется через `rax`: адрес — в `rsi`. Простое — через `rax`.
                let scratch = if self.classes[result.0] == ValueClass::Composite {
                    Register::Rsi
                } else {
                    Register::Rax
                };
                let base = self.address_register(*pointer, scratch)?;
                if self.classes[result.0] == ValueClass::Composite {
                    // Снимок: место, на которое указывает адрес, может измениться позже.
                    let size = self.type_layout(self.function.value_type(result)).size;
                    let storage = self.storage(result)?;
                    self.copy_memory(storage, Memory::at(base, 0), size);
                    return self.set_home_to_storage(result);
                }
                self.read_from_memory(result, Memory::at(base, 0))
            }
            Operation::Store { pointer, value } => {
                if self.classes[value.0] == ValueClass::Unit {
                    return Ok(());
                }
                let value_type = self.function.value_type(*value).clone();
                if self.folded[pointer.0].is_some() {
                    let destination = self.folded_element(*pointer, Register::Rcx)?;
                    return self.write_to_memory(destination, *value, &value_type);
                }
                // Простое значение пишется из своего регистра или через `rax`: адрес — в
                // `rcx`. Составное копируется через `rax`, `rcx`, `rsi`: адрес — в `rdi`.
                let scratch = match self.classes[value.0] {
                    ValueClass::Composite | ValueClass::Vector(_) => Register::Rdi,
                    _ => Register::Rcx,
                };
                let base = self.address_register(*pointer, scratch)?;
                self.write_to_memory(Memory::at(base, 0), *value, &value_type)
            }
            Operation::FieldAddress { pointer, field } => {
                let Some(IrType::Struct(layout)) = self.function.value_type(*pointer).pointee()
                else {
                    return Err("`field_address` of a pointer that is not to a struct".to_string());
                };
                let offset = self.layout.structs[layout.0].field_offsets[*field];
                let base = self.address_register(*pointer, Register::Rax)?;
                let target = self.register_of(result).unwrap_or(Register::Rax);
                if offset != 0 {
                    self.assembler
                        .load_address(target, Memory::at(base, offset as i32));
                } else if target != base {
                    self.assembler.move_register(Width::Quad, target, base);
                }
                self.store(result, target)
            }
            Operation::PointerCast { pointer } => {
                self.load(Register::Rax, *pointer)?;
                self.store(result, Register::Rax)
            }
            Operation::TextByteCount { text } | Operation::ArrayCount { array: text } => {
                let handle = self.address_register(*text, Register::Rax)?;
                let target = self.register_of(result).unwrap_or(Register::Rax);
                self.assembler
                    .load(Width::Quad, target, Memory::at(handle, 8));
                self.store(result, target)
            }
            Operation::TextHash { text } => {
                self.load(Register::Rax, *text)?;
                self.assembler
                    .store(Width::Quad, self.scratch(0), Register::Rax);
                self.assembler
                    .load(Width::Quad, Register::Rax, Memory::at(Register::Rax, 0));
                self.assembler
                    .store(Width::Quad, self.scratch(1), Register::Rax);
                self.load(Register::Rax, *text)?;
                self.assembler
                    .load(Width::Quad, Register::Rax, Memory::at(Register::Rax, 8));
                self.assembler
                    .store(Width::Quad, self.scratch(2), Register::Rax);
                let arguments = [
                    RuntimeArgument::Word(self.scratch(1)),
                    RuntimeArgument::Word(self.scratch(2)),
                ];
                self.call_runtime(TEXT_HASH_NAME, &arguments)?;
                self.store(result, Register::Rax)
            }
            // Ручка текста — те же два слова, что у ручки массива байтов.
            Operation::TextBytes { text } => {
                self.load(Register::Rax, *text)?;
                self.store(result, Register::Rax)
            }
            Operation::MemoryBarrier => {
                self.assembler.memory_fence();
                Ok(())
            }
            Operation::Assembly {
                commands,
                inputs,
                outputs,
                clobbers,
            } => self.generate_assembly(commands, inputs, outputs, clobbers),
            Operation::PauseProcessor => {
                self.assembler.pause();
                Ok(())
            }
            Operation::ReadTimestampCounter => {
                self.assembler.read_timestamp_counter();
                self.assembler.shift_immediate(
                    ShiftOperation::ShiftLeft,
                    Width::Quad,
                    Register::Rdx,
                    32,
                );
                self.assembler.arithmetic(
                    ArithmeticOperation::Or,
                    Width::Quad,
                    Register::Rax,
                    Register::Rdx,
                );
                self.store(result, Register::Rax)
            }
            Operation::TimestampCounterFrequency => {
                self.call_runtime(TIMESTAMP_COUNTER_FREQUENCY_NAME, &[])?;
                self.store(result, Register::Rax)
            }
            Operation::ProcessorFeatures => {
                self.call_runtime(PROCESSOR_FEATURES_NAME, &[])?;
                self.store(result, Register::Rax)
            }
            Operation::KeepValue { value } => {
                if self.classes[value.0] == ValueClass::Unit {
                    return Ok(());
                }
                let argument = self.word_argument(*value)?;
                self.call_runtime(KEEP_VALUE_NAME, &[argument])
            }
            Operation::ClockRead { reading } => {
                let number = RuntimeArgument::Immediate(i64::from(reading.number()));
                self.call_runtime(CLOCK_READ_NAME, &[number])?;
                if *reading == ClockReading::LocalOffset {
                    self.assembler
                        .sign_extend(Width::Double, Register::Rax, Register::Rax);
                }
                self.store(result, Register::Rax)
            }
            Operation::ClockSleep { microseconds } => {
                let argument = self.word_argument(*microseconds)?;
                self.call_runtime(CLOCK_SLEEP_NAME, &[argument])
            }
            other => {
                if self.generate_vector_operation(result, other)?
                    || self.generate_array_operation(result, other)?
                    || self.generate_service_operation(result, other)?
                {
                    return Ok(());
                }
                Err(format!(
                    "the operation `{}` is not supported yet",
                    operation_name(other)
                ))
            }
        }
    }

    /// Пишет значение в память по адресу `destination` (основа — не `rax`, `rsi`):
    /// простое — шириной своего типа, составное — копией содержимого.
    pub(super) fn write_to_memory(
        &mut self,
        destination: Memory,
        value: ValueId,
        value_type: &IrType,
    ) -> GenerationResult<()> {
        let class = self.classes[value.0];
        // Дробное в регистре SIMD — прямо оттуда.
        if let Some(register) = self.vector_register_of(value)
            && let ValueClass::Float32 | ValueClass::Float64 = class
        {
            let kind = if class == ValueClass::Float32 {
                FloatKind::Single
            } else {
                FloatKind::Double
            };
            self.assembler.store_float(kind, destination, register);
            return Ok(());
        }
        match class.memory_width() {
            // Число — прямо в команду записи; значение в регистре — прямо из него.
            Some(width) if let Some(bits) = self.constant_of(value) => match i32::try_from(bits) {
                Ok(short) => self.assembler.store_immediate(width, destination, short),
                Err(_) => {
                    self.assembler.move_immediate(Register::Rax, bits);
                    self.assembler.store(width, destination, Register::Rax);
                }
            },
            Some(width) => {
                let source = match self.register_of(value) {
                    Some(register) => register,
                    None => {
                        self.load(Register::Rax, value)?;
                        Register::Rax
                    }
                };
                self.assembler.store(width, destination, source);
            }
            None if class == ValueClass::Unit => {}
            None if let ValueClass::Vector(lanes) = class => {
                self.write_vector_to_memory(destination, value, lanes)?;
            }
            None => {
                let size = self.type_layout(value_type).size;
                self.load(Register::Rsi, value)?;
                self.copy_memory(destination, Memory::at(Register::Rsi, 0), size);
            }
        }
        Ok(())
    }

    /// Читает значение `result` из памяти: простое — с расширением до 64 бит по типу,
    /// составное — его адрес (значение внутри другого не копируется: значения SSA не
    /// меняются).
    pub(super) fn read_from_memory(
        &mut self,
        result: ValueId,
        source: Memory,
    ) -> GenerationResult<()> {
        // Дробное с регистром SIMD — прямо в него.
        if let Some(register) = self.vector_register_of(result)
            && let class @ (ValueClass::Float32 | ValueClass::Float64) = self.classes[result.0]
        {
            let kind = if class == ValueClass::Float32 {
                FloatKind::Single
            } else {
                FloatKind::Double
            };
            self.assembler.load_float(kind, register, source);
            return Ok(());
        }
        // Прямо в регистр значения, если он есть.
        let target = self.register_of(result).unwrap_or(Register::Rax);
        match self.classes[result.0] {
            ValueClass::Unit => return Ok(()),
            ValueClass::Vector(lanes) => {
                return self.read_vector_from_memory(result, source, lanes);
            }
            ValueClass::Composite => self.assembler.load_address(target, source),
            ValueClass::Boolean => self.assembler.zero_extend(Width::Byte, target, source),
            ValueClass::Integer(integer) => {
                let width = Width::of_bits(integer.bits).expect("checked in class_of");
                if integer.is_signed {
                    self.assembler.sign_extend(width, target, source);
                } else {
                    self.assembler.zero_extend(width, target, source);
                }
            }
            ValueClass::Float32 => self.assembler.zero_extend(Width::Double, target, source),
            ValueClass::Float64 | ValueClass::Address => {
                self.assembler.load(Width::Quad, target, source);
            }
        }
        self.store(result, target)
    }

    /// Копирует `size` байт. Портит `rax`, `rcx`; основы адресов сохраняются.
    pub(super) fn copy_memory(&mut self, destination: Memory, source: Memory, size: u64) {
        if size > UNROLLED_COPY_LIMIT {
            self.assembler.load_address(Register::Rax, source);
            self.assembler.load_address(Register::Rcx, destination);
            self.assembler.push(Register::Rsi);
            self.assembler.push(Register::Rdi);
            self.assembler
                .move_register(Width::Quad, Register::Rsi, Register::Rax);
            self.assembler
                .move_register(Width::Quad, Register::Rdi, Register::Rcx);
            self.assembler.move_immediate(Register::Rcx, size as i64);
            self.assembler.repeat_move_bytes();
            self.assembler.pop(Register::Rdi);
            self.assembler.pop(Register::Rsi);
            return;
        }
        let mut offset = 0;
        for width in [Width::Quad, Width::Double, Width::Word, Width::Byte] {
            let step = u64::from(width.bytes());
            while offset + step <= size {
                self.assembler
                    .load(width, Register::Rax, source.offset(offset as i32));
                self.assembler
                    .store(width, destination.offset(offset as i32), Register::Rax);
                offset += step;
            }
        }
    }

    /// Номер варианта (как `u32`) из начала значения по адресу `address`.
    pub(super) fn load_tag(&mut self, layout: EnumId, destination: Register, address: Register) {
        let width = tag_width(self.layout.enums[layout.0].tag_size);
        self.assembler
            .zero_extend(width, destination, Memory::at(address, 0));
    }

    /// `Option` в место `result`: `Some(значение)`, если `present` (0 или 1) — 1, иначе
    /// `None`. Значение — в `rax` или `xmm0`.
    pub(super) fn write_option(
        &mut self,
        result: ValueId,
        layout: EnumId,
        present: Register,
        payload: OptionPayload,
    ) -> GenerationResult<()> {
        let some = self.variant_number(layout, "Some")?;
        let none = self.variant_number(layout, "None")?;
        let placement = self.layout.enums[layout.0].clone();
        let payload_type = self.option_payload_type(layout)?;
        let storage = self.storage(result)?;
        self.assembler.load_address(Register::Rdi, storage);
        let offset = placement.variant_field_offsets[some][0] as i32;
        match payload {
            OptionPayload::Integer => {
                let width = class_of(&payload_type)?
                    .memory_width()
                    .ok_or("an `Option` of a composite value")?;
                self.assembler
                    .store(width, Memory::at(Register::Rdi, offset), Register::Rax);
            }
            OptionPayload::Float(kind) => {
                self.assembler.store_float(
                    kind,
                    Memory::at(Register::Rdi, offset),
                    VectorRegister(0),
                );
            }
        }
        self.assembler.move_immediate(Register::R11, none as i64);
        self.assembler.move_immediate(Register::Rsi, some as i64);
        self.assembler.test(Width::Quad, present, present);
        self.assembler.conditional_move(
            Condition::NotEqual,
            Width::Quad,
            Register::R11,
            Register::Rsi,
        );
        self.assembler.store(
            tag_width(placement.tag_size),
            Memory::at(Register::Rdi, 0),
            Register::R11,
        );
        self.set_home_to_storage(result)
    }

    /// Текстовая константа: байты — в данных программы, ручка — в своём месте.
    pub(super) fn generate_text_constant(
        &mut self,
        result: ValueId,
        text: &str,
    ) -> GenerationResult<()> {
        let symbol = self.program.text(text);
        let storage = self.storage(result)?;
        self.assembler
            .load_address(Register::Rax, Memory::symbol(symbol, 0));
        self.assembler.store(Width::Quad, storage, Register::Rax);
        self.assembler
            .move_immediate(Register::Rax, text.len() as i64);
        self.assembler
            .store(Width::Quad, storage.offset(8), Register::Rax);
        self.set_home_to_storage(result)
    }

    /// Сравнение составных: перечисления без данных — по номеру варианта, тексты — по
    /// байтам (равенство) или функцией среды (порядок).
    pub(super) fn generate_composite_compare(
        &mut self,
        result: ValueId,
        comparison: Comparison,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<()> {
        match self.function.value_type(left).clone() {
            IrType::Enum(layout) => {
                let has_payload = self.module.enums[layout.0]
                    .variants
                    .iter()
                    .any(|variant| !variant.payload.is_empty());
                if has_payload {
                    return Err("comparing enums with data".to_string());
                }
                self.load(Register::Rsi, left)?;
                self.load_tag(layout, Register::Rax, Register::Rsi);
                self.load(Register::Rsi, right)?;
                self.load_tag(layout, Register::Rcx, Register::Rsi);
                self.assembler.arithmetic(
                    ArithmeticOperation::Compare,
                    Width::Quad,
                    Register::Rax,
                    Register::Rcx,
                );
                self.set_compare_result(result, integer_condition(comparison, false))
            }
            IrType::Text if matches!(comparison, Comparison::Equal | Comparison::NotEqual) => {
                self.texts_equal(left, right)?;
                if comparison == Comparison::NotEqual {
                    self.assembler.arithmetic_immediate(
                        ArithmeticOperation::Xor,
                        Width::Double,
                        Register::Rax,
                        1,
                    );
                }
                self.store(result, Register::Rax)
            }
            IrType::Text => {
                // Порядок: функция среды даёт −1, 0 или 1; его сравнивают с нулём.
                for (number, text) in [left, right].into_iter().enumerate() {
                    self.load(Register::Rsi, text)?;
                    for part in 0..2 {
                        self.assembler.load(
                            Width::Quad,
                            Register::Rax,
                            Memory::at(Register::Rsi, 8 * part),
                        );
                        let slot = self.scratch(2 * number as i32 + part);
                        self.assembler.store(Width::Quad, slot, Register::Rax);
                    }
                }
                let arguments =
                    [0, 1, 2, 3].map(|number| RuntimeArgument::Word(self.scratch(number)));
                self.call_runtime(TEXT_ORDER_NAME, &arguments)?;
                self.assembler.arithmetic_immediate(
                    ArithmeticOperation::Compare,
                    Width::Quad,
                    Register::Rax,
                    0,
                );
                self.set_compare_result(result, integer_condition(comparison, true))
            }
            other => Err(format!("comparing `{other:?}`")),
        }
    }

    /// `rax` = 1, если тексты равны: одинаковое число байтов и одинаковые байты.
    fn texts_equal(&mut self, left: ValueId, right: ValueId) -> GenerationResult<()> {
        let (bytes, different, done) = (
            self.assembler.new_label(),
            self.assembler.new_label(),
            self.assembler.new_label(),
        );
        self.load(Register::Rsi, left)?;
        self.load(Register::Rdi, right)?;
        self.assembler
            .load(Width::Quad, Register::Rcx, Memory::at(Register::Rsi, 8));
        self.assembler.arithmetic_from(
            ArithmeticOperation::Compare,
            Width::Quad,
            Register::Rcx,
            Memory::at(Register::Rdi, 8),
        );
        self.assembler.jump_if(Condition::NotEqual, different);
        self.assembler
            .load(Width::Quad, Register::Rsi, Memory::at(Register::Rsi, 0));
        self.assembler
            .load(Width::Quad, Register::Rdi, Memory::at(Register::Rdi, 0));
        self.assembler.bind(bytes);
        self.assembler
            .test(Width::Quad, Register::Rcx, Register::Rcx);
        let equal = self.assembler.new_label();
        self.assembler.jump_if(Condition::Equal, equal);
        self.assembler
            .load(Width::Byte, Register::Rax, Memory::at(Register::Rsi, 0));
        self.assembler.arithmetic_from(
            ArithmeticOperation::Compare,
            Width::Byte,
            Register::Rax,
            Memory::at(Register::Rdi, 0),
        );
        self.assembler.jump_if(Condition::NotEqual, different);
        for register in [Register::Rsi, Register::Rdi] {
            self.assembler
                .arithmetic_immediate(ArithmeticOperation::Add, Width::Quad, register, 1);
        }
        self.assembler.arithmetic_immediate(
            ArithmeticOperation::Subtract,
            Width::Quad,
            Register::Rcx,
            1,
        );
        self.assembler.jump(bytes);
        self.assembler.bind(equal);
        self.assembler.move_immediate(Register::Rax, 1);
        self.assembler.jump(done);
        self.assembler.bind(different);
        self.assembler.move_immediate(Register::Rax, 0);
        self.assembler.bind(done);
        Ok(())
    }

    /// `Console.Print`: функция среды для своего вида значения; потом, если нужно, —
    /// перевод строки.
    pub(super) fn generate_print(
        &mut self,
        value: Option<ValueId>,
        fraction_digits: Option<u8>,
        newline: bool,
    ) -> GenerationResult<()> {
        let digits_code = fraction_digits.map_or(0, |digits| i64::from(digits) + 1);
        if let Some(value) = value {
            match self.function.value_type(value).clone() {
                IrType::Integer(integer) => {
                    let arguments = [
                        self.word_argument(value)?,
                        RuntimeArgument::Immediate(i64::from(integer.is_signed)),
                    ];
                    self.call_runtime(PRINT_INTEGER_NAME, &arguments)?;
                }
                value_type @ (IrType::Float32 | IrType::Float64) => {
                    let is_float32 = value_type == IrType::Float32;
                    // Число выводится как `float64`.
                    let wide = if is_float32 {
                        self.load_float(FloatKind::Single, VectorRegister(1), value)?;
                        self.assembler.convert_float(
                            FloatKind::Single,
                            VectorRegister(1),
                            VectorRegister(1),
                        );
                        let slot = self.scratch(0);
                        self.assembler
                            .store_float(FloatKind::Double, slot, VectorRegister(1));
                        slot
                    } else {
                        let slot = self.scratch(0);
                        self.load(Register::Rax, value)?;
                        self.assembler.store(Width::Quad, slot, Register::Rax);
                        slot
                    };
                    let arguments = [
                        RuntimeArgument::Float64(wide),
                        RuntimeArgument::Immediate(i64::from(is_float32) | digits_code << 1),
                    ];
                    self.call_runtime(PRINT_FLOAT_NAME, &arguments)?;
                }
                IrType::Boolean => {
                    self.call_runtime(PRINT_BOOLEAN_NAME, &[self.word_argument(value)?])?;
                }
                // `Console.PrintUtf8(bytes)`: ручка массива устроена как ручка текста.
                IrType::Text | IrType::Array(_) => {
                    self.load(Register::Rax, value)?;
                    for part in 0..2 {
                        self.assembler.load(
                            Width::Quad,
                            Register::Rcx,
                            Memory::at(Register::Rax, 8 * part),
                        );
                        let slot = self.scratch(part);
                        self.assembler.store(Width::Quad, slot, Register::Rcx);
                    }
                    let arguments = [
                        RuntimeArgument::Word(self.scratch(0)),
                        RuntimeArgument::Word(self.scratch(1)),
                    ];
                    self.call_runtime(PRINT_TEXT_NAME, &arguments)?;
                }
                IrType::Vector(lanes) => self.print_vector(value, lanes, digits_code)?,
                other => return Err(format!("printing `{other:?}`")),
            }
        }
        if newline {
            self.call_runtime(PRINT_NEWLINE_NAME, &[])?;
        }
        Ok(())
    }
}

/// Ширина номера варианта в памяти.
pub(super) fn tag_width(tag_size: u64) -> Width {
    match tag_size {
        1 => Width::Byte,
        2 => Width::Word,
        _ => Width::Double,
    }
}

/// Имя команды IR для сообщений (`Operation::Load { .. }` → `Load`).
pub(super) fn operation_name(operation: &Operation) -> String {
    let text = format!("{operation:?}");
    text.split([' ', '(', '{'])
        .next()
        .unwrap_or_default()
        .to_string()
}
