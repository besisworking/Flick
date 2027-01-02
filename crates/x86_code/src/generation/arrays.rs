//! Массивы, регионы, постоянные таблицы, адреса функций, части текста, байты в массиве,
//! память устройств и атомарные действия.

use std::collections::HashMap;

use intermediate_representation::{
    AtomicOperation, Constant, EnumId, IrType, MemoryOrdering, Operation, ValueId,
};
use runtime_interface::{
    GPU_REGION_CREATE_NAME, REGION_CREATE_NAME, REGION_PARTITION_NAME, REGION_RELEASE_NAME,
    RuntimeTrap,
};

use super::function::{FunctionGenerator, RuntimeArgument};
use super::values::tag_width;
use super::{GenerationResult, ValueClass};
use crate::encoding::{
    ArithmeticOperation, Condition, Memory, Register, Scale, Symbol, UnaryOperation, Width,
};

/// Чем заполнить новый массив региона.
#[derive(Clone, Copy)]
enum ArrayFill {
    /// Копиями одного значения (`frame.NewArray(count, initial)`).
    Repeat(ValueId),
    /// Элементами другого массива (`frame.CopyOf(array)`).
    CopyFrom(ValueId),
}

impl FunctionGenerator<'_> {
    pub(super) fn generate_array_operation(
        &mut self,
        result: ValueId,
        operation: &Operation,
    ) -> GenerationResult<bool> {
        match operation {
            Operation::ArrayElementAddress { array, index } => {
                self.element_address(result, *array, *index, true)?;
            }
            Operation::ArrayElementAddressInside { array, index } => {
                self.element_address(result, *array, *index, false)?;
            }
            Operation::ArraySlice { array, start, end } => {
                let size = self.element_size(*array)?;
                self.load(Register::Rsi, *array)?;
                self.load(Register::Rax, *start)?;
                self.load(Register::Rcx, *end)?;
                self.check_part(Register::Rax, Register::Rcx);
                self.assembler
                    .move_register(Width::Quad, Register::Rdx, Register::Rcx);
                self.assembler.arithmetic(
                    ArithmeticOperation::Subtract,
                    Width::Quad,
                    Register::Rdx,
                    Register::Rax,
                );
                self.multiply_by(Register::Rax, size);
                self.assembler.arithmetic_from(
                    ArithmeticOperation::Add,
                    Width::Quad,
                    Register::Rax,
                    Memory::at(Register::Rsi, 0),
                );
                self.write_handle(result, Register::Rax, Register::Rdx)?;
            }
            Operation::TextPart { text, start, end } => {
                self.generate_text_part(result, *text, *start, *end)?;
            }
            Operation::ConstantArray { elements } => {
                let data = self.constant_array_data(result)?;
                let storage = self.storage(result)?;
                self.assembler
                    .load_address(Register::Rax, Memory::symbol(Symbol::Data(data), 0));
                self.assembler.store(Width::Quad, storage, Register::Rax);
                self.assembler
                    .move_immediate(Register::Rax, elements.len() as i64);
                self.assembler
                    .store(Width::Quad, storage.offset(8), Register::Rax);
                self.set_home_to_storage(result)?;
            }
            Operation::FunctionAddress { function } => {
                let symbol = self.function_symbol(*function)?;
                self.assembler
                    .load_address(Register::Rax, Memory::symbol(symbol, 0));
                self.store(result, Register::Rax)?;
            }
            Operation::InterruptEntry { function } => {
                let symbol = self.program.interrupt_entry(*function);
                self.assembler
                    .load_address(Register::Rax, Memory::symbol(symbol, 0));
                self.store(result, Register::Rax)?;
            }
            // Значение-вход и есть адрес.
            Operation::InterruptEntryAddress { entry } => {
                self.load(Register::Rax, *entry)?;
                self.store(result, Register::Rax)?;
            }
            Operation::RegionCreate { capacity, for_gpu } => {
                let name = if *for_gpu {
                    GPU_REGION_CREATE_NAME
                } else {
                    REGION_CREATE_NAME
                };
                let argument = self.word_argument(*capacity)?;
                self.call_runtime(name, &[argument])?;
                self.store(result, Register::Rax)?;
            }
            Operation::RegionRelease { region } => {
                let argument = self.word_argument(*region)?;
                self.call_runtime(REGION_RELEASE_NAME, &[argument])?;
            }
            // Заголовок региона: `[адрес памяти, занято, ёмкость]`.
            Operation::RegionMark { region } => {
                self.load(Register::Rax, *region)?;
                self.assembler
                    .load(Width::Quad, Register::Rax, Memory::at(Register::Rax, 8));
                self.store(result, Register::Rax)?;
            }
            Operation::RegionRewind { region, mark } => {
                self.load(Register::Rax, *region)?;
                self.load(Register::Rcx, *mark)?;
                self.assembler
                    .store(Width::Quad, Memory::at(Register::Rax, 8), Register::Rcx);
            }
            Operation::RegionAllocateArray {
                region,
                count,
                initial,
                result: layout,
            } => {
                let element_type = self.function.value_type(*initial).clone();
                self.allocate_array(
                    result,
                    *region,
                    *count,
                    ArrayFill::Repeat(*initial),
                    &element_type,
                    *layout,
                )?;
            }
            Operation::RegionCopyArray {
                region,
                array,
                result: layout,
            } => {
                let IrType::Array(element_type) = self.function.value_type(*array).clone() else {
                    return Err("`region_copy_array` of a value that is not an array".to_string());
                };
                self.allocate_array(
                    result,
                    *region,
                    *array,
                    ArrayFill::CopyFrom(*array),
                    &element_type,
                    *layout,
                )?;
            }
            Operation::RegionGrowArray {
                region,
                array,
                count,
                initial,
                result: layout,
            } => {
                let element_type = self.function.value_type(*initial).clone();
                self.grow_array(
                    result,
                    *region,
                    *array,
                    *count,
                    *initial,
                    &element_type,
                    *layout,
                )?;
            }
            Operation::RegionPartition {
                region,
                capacity,
                result: layout,
            } => {
                // Среда пишет адрес заголовка раздела в рабочую ячейку и отвечает 1 или 0.
                let arguments = [
                    self.word_argument(*region)?,
                    self.word_argument(*capacity)?,
                    RuntimeArgument::Address(self.scratch(0)),
                ];
                self.call_runtime(REGION_PARTITION_NAME, &arguments)?;
                let (error, done) = (self.assembler.new_label(), self.assembler.new_label());
                self.assembler
                    .test(Width::Byte, Register::Rax, Register::Rax);
                self.assembler.jump_if(Condition::Equal, error);
                let ok = self.variant_number(*layout, "Ok")?;
                let storage = self.storage(result)?;
                let offset = self.layout.enums[layout.0].variant_field_offsets[ok][0] as i32;
                self.write_tag(storage, *layout, ok);
                let scratch = self.scratch(0);
                self.assembler.load(Width::Quad, Register::Rax, scratch);
                self.assembler
                    .store(Width::Quad, storage.offset(offset), Register::Rax);
                self.assembler.jump(done);
                self.assembler.bind(error);
                self.write_region_full(storage, *layout)?;
                self.assembler.bind(done);
                self.set_home_to_storage(result)?;
            }
            Operation::ReadBytes {
                array,
                index,
                width,
                big_endian,
            } => {
                let width = byte_width(*width)?;
                self.byte_run_address(*array, *index, width)?;
                let target = self.register_of(result).unwrap_or(Register::Rax);
                self.assembler
                    .zero_extend(width, target, Memory::at(Register::Rax, 0));
                if *big_endian {
                    self.assembler.byte_swap(width, target);
                }
                if let ValueClass::Integer(integer) = self.classes[result.0] {
                    self.normalize(target, integer);
                }
                self.store(result, target)?;
            }
            Operation::WriteBytes {
                array,
                index,
                value,
                width,
                big_endian,
            } => {
                let width = byte_width(*width)?;
                self.byte_run_address(*array, *index, width)?;
                self.load(Register::Rcx, *value)?;
                if *big_endian {
                    self.assembler.byte_swap(width, Register::Rcx);
                }
                self.assembler
                    .store(width, Memory::at(Register::Rax, 0), Register::Rcx);
            }
            Operation::DeviceRead { address, offset } => {
                self.load(Register::Rax, *address)?;
                self.read_from_memory(result, Memory::at(Register::Rax, *offset as i32))?;
            }
            Operation::DeviceWrite {
                address,
                offset,
                value,
            } => {
                // Запись в устройство — с полным порядком памяти: `xchg`.
                let width = self.classes[value.0]
                    .memory_width()
                    .ok_or("a device write of a composite value")?;
                self.load(Register::Rdi, *address)?;
                self.load(Register::Rax, *value)?;
                self.assembler.exchange(
                    width,
                    Memory::at(Register::Rdi, *offset as i32),
                    Register::Rax,
                );
            }
            Operation::AtomicLoad { pointer, .. } => {
                // На x86-64 обычное чтение уже упорядочено как «захват».
                self.load(Register::Rsi, *pointer)?;
                self.read_from_memory(result, Memory::at(Register::Rsi, 0))?;
            }
            Operation::AtomicStore {
                pointer,
                value,
                ordering,
            } => {
                let width = self.classes[value.0]
                    .memory_width()
                    .ok_or("an atomic store of a composite value")?;
                self.load(Register::Rdi, *pointer)?;
                self.load(Register::Rax, *value)?;
                // Обычная запись x86-64 не переставляется с прошлыми чтениями и записями (TSO) —
                // это `Release`; полный порядок — `xchg`.
                if *ordering == MemoryOrdering::SequentiallyConsistent {
                    self.assembler
                        .exchange(width, Memory::at(Register::Rdi, 0), Register::Rax);
                } else {
                    self.assembler
                        .store(width, Memory::at(Register::Rdi, 0), Register::Rax);
                }
            }
            Operation::AtomicUpdate {
                pointer,
                operation,
                value,
                ..
            } => self.atomic_update(result, *pointer, *operation, *value)?,
            Operation::AtomicCompareExchange {
                pointer,
                expected,
                desired,
            } => {
                let width = self.classes[result.0]
                    .memory_width()
                    .ok_or("an atomic exchange of a composite value")?;
                self.load(Register::Rdi, *pointer)?;
                self.load(Register::Rax, *expected)?;
                self.load(Register::Rcx, *desired)?;
                self.assembler.atomic_compare_exchange(
                    width,
                    Memory::at(Register::Rdi, 0),
                    Register::Rcx,
                );
                self.normalize_class(Register::Rax, result);
                self.store(result, Register::Rax)?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Расширяет младшие биты регистра до 64 по классу значения `value` (целое — по типу,
    /// `boolean` — нулями, адрес — как есть).
    fn normalize_class(&mut self, register: Register, value: ValueId) {
        match self.classes[value.0] {
            ValueClass::Integer(integer) => self.normalize(register, integer),
            ValueClass::Boolean => self.assembler.zero_extend(Width::Byte, register, register),
            _ => {}
        }
    }

    /// Размер элемента массива.
    fn element_size(&self, array: ValueId) -> GenerationResult<u64> {
        let IrType::Array(element_type) = self.function.value_type(array) else {
            return Err(format!("v{} is not an array", array.0));
        };
        Ok(self.type_layout(element_type).size)
    }

    /// Адрес элемента — в значение `result`; с проверкой границ — остановка, если номер не
    /// меньше числа элементов. Номер в регистре и элемент в 1, 2, 4 или 8 байт —
    /// `cmp номер, [ручка + 8]` и `lea адрес, [данные + номер × размер]`.
    fn element_address(
        &mut self,
        result: ValueId,
        array: ValueId,
        index: ValueId,
        checked: bool,
    ) -> GenerationResult<()> {
        let size = self.element_size(array)?;
        // Ручка — из своего регистра или через `rcx` (рабочие `rsi`, `rdi`, `r11` могут
        // держать значения).
        let handle = self.address_register(array, Register::Rcx)?;
        if let (Some(index_register), Some(scale)) = (self.register_of(index), Scale::of_size(size))
        {
            if checked {
                self.assembler.arithmetic_from(
                    ArithmeticOperation::Compare,
                    Width::Quad,
                    index_register,
                    Memory::at(handle, 8),
                );
                self.trap_if(Condition::AboveOrEqual, RuntimeTrap::IndexOutOfBounds);
            }
            let target = self.register_of(result).unwrap_or(Register::Rax);
            if let Some(data) = self.array_data_register(array) {
                self.assembler
                    .load_address(target, Memory::indexed(data, index_register, scale, 0));
                return self.store(result, target);
            }
            self.assembler
                .load(Width::Quad, target, Memory::at(handle, 0));
            self.assembler
                .load_address(target, Memory::indexed(target, index_register, scale, 0));
            return self.store(result, target);
        }
        // Номер в регистре, размер — любой 32-битный: `imul адрес, номер, размер` и
        // `add адрес, [ручка]`.
        if let (Some(index_register), Ok(short)) = (self.register_of(index), i32::try_from(size)) {
            if checked {
                self.assembler.arithmetic_from(
                    ArithmeticOperation::Compare,
                    Width::Quad,
                    index_register,
                    Memory::at(handle, 8),
                );
                self.trap_if(Condition::AboveOrEqual, RuntimeTrap::IndexOutOfBounds);
            }
            // Регистр результата может быть регистром ручки — тогда считать в `rax`.
            let target = match self.register_of(result) {
                Some(register) if register != handle => register,
                _ => Register::Rax,
            };
            self.assembler
                .multiply_immediate(Width::Quad, target, index_register, short);
            self.assembler.arithmetic_from(
                ArithmeticOperation::Add,
                Width::Quad,
                target,
                Memory::at(handle, 0),
            );
            return self.store(result, target);
        }
        if handle != Register::Rcx {
            self.assembler
                .move_register(Width::Quad, Register::Rcx, handle);
        }
        self.load(Register::Rax, index)?;
        if checked {
            self.assembler.arithmetic_from(
                ArithmeticOperation::Compare,
                Width::Quad,
                Register::Rax,
                Memory::at(Register::Rcx, 8),
            );
            self.trap_if(Condition::AboveOrEqual, RuntimeTrap::IndexOutOfBounds);
        }
        self.multiply_by(Register::Rax, size);
        self.assembler.arithmetic_from(
            ArithmeticOperation::Add,
            Width::Quad,
            Register::Rax,
            Memory::at(Register::Rcx, 0),
        );
        self.store(result, Register::Rax)
    }

    /// Место элемента слитого адреса (`folded`): проверка границ, адрес данных — в
    /// `scratch`, ответ — `[scratch + номер × размер]` (номер не в регистре — в `rdx`).
    /// Других регистров не трогает: чтение пишет результат через `rax`, запись берёт
    /// значение из `rax`.
    pub(super) fn folded_element(
        &mut self,
        address: ValueId,
        scratch: Register,
    ) -> GenerationResult<Memory> {
        let Some((array, index, checked)) = self.folded[address.0] else {
            return Err(format!("v{} is not a folded element address", address.0));
        };
        let size = self.element_size(array)?;
        let scale = Scale::of_size(size).ok_or("a folded element of an odd size")?;
        let index_register = match self.register_of(index) {
            Some(register) => register,
            None => {
                self.load(Register::Rdx, index)?;
                Register::Rdx
            }
        };
        // Адрес данных уже в регистре на время цикла: ручка нужна только проверке.
        if let Some(data) = self.array_data_register(array) {
            if checked {
                let handle = self.address_register(array, scratch)?;
                self.assembler.arithmetic_from(
                    ArithmeticOperation::Compare,
                    Width::Quad,
                    index_register,
                    Memory::at(handle, 8),
                );
                self.trap_if(Condition::AboveOrEqual, RuntimeTrap::IndexOutOfBounds);
            }
            return Ok(Memory::indexed(data, index_register, scale, 0));
        }
        let handle = self.address_register(array, scratch)?;
        if checked {
            self.assembler.arithmetic_from(
                ArithmeticOperation::Compare,
                Width::Quad,
                index_register,
                Memory::at(handle, 8),
            );
            self.trap_if(Condition::AboveOrEqual, RuntimeTrap::IndexOutOfBounds);
        }
        self.assembler
            .load(Width::Quad, scratch, Memory::at(handle, 0));
        Ok(Memory::indexed(scratch, index_register, scale, 0))
    }

    /// `register × size` (степень двойки — сдвигом). Портит `r11`.
    fn multiply_by(&mut self, register: Register, size: u64) {
        if size == 1 {
            return;
        }
        if size.is_power_of_two() {
            self.assembler.shift_immediate(
                crate::encoding::ShiftOperation::ShiftLeft,
                Width::Quad,
                register,
                size.trailing_zeros() as u8,
            );
        } else if let Ok(short) = i32::try_from(size) {
            self.assembler
                .multiply_immediate(Width::Quad, register, register, short);
        } else {
            self.assembler.move_immediate(Register::R11, size as i64);
            self.assembler
                .multiply(Width::Quad, register, Register::R11);
        }
    }

    /// Остановка «срез за границами», если `start > end` или `end` больше числа элементов
    /// (ручка — по адресу в `rsi`).
    fn check_part(&mut self, start: Register, end: Register) {
        self.assembler
            .arithmetic(ArithmeticOperation::Compare, Width::Quad, start, end);
        self.trap_if(Condition::Above, RuntimeTrap::SliceOutOfBounds);
        self.assembler.arithmetic_from(
            ArithmeticOperation::Compare,
            Width::Quad,
            end,
            Memory::at(Register::Rsi, 8),
        );
        self.trap_if(Condition::Above, RuntimeTrap::SliceOutOfBounds);
    }

    /// Ручка (адрес и число) в место `result`.
    fn write_handle(
        &mut self,
        result: ValueId,
        address: Register,
        count: Register,
    ) -> GenerationResult<()> {
        let storage = self.storage(result)?;
        self.assembler.store(Width::Quad, storage, address);
        self.assembler.store(Width::Quad, storage.offset(8), count);
        self.set_home_to_storage(result)
    }

    /// Часть текста `[start, end)`: границы внутри текста и не посреди символа UTF-8
    /// (байт на границе — не продолжение `10xxxxxx`; граница в конце допустима всегда).
    fn generate_text_part(
        &mut self,
        result: ValueId,
        text: ValueId,
        start: ValueId,
        end: ValueId,
    ) -> GenerationResult<()> {
        self.load(Register::Rsi, text)?;
        self.load(Register::Rax, start)?;
        self.load(Register::Rcx, end)?;
        self.check_part(Register::Rax, Register::Rcx);
        for position in [Register::Rax, Register::Rcx] {
            let skip = self.assembler.new_label();
            self.assembler.arithmetic_from(
                ArithmeticOperation::Compare,
                Width::Quad,
                position,
                Memory::at(Register::Rsi, 8),
            );
            self.assembler.jump_if(Condition::AboveOrEqual, skip);
            self.assembler
                .load(Width::Quad, Register::Rdx, Memory::at(Register::Rsi, 0));
            self.assembler.zero_extend(
                Width::Byte,
                Register::Rdx,
                Memory::indexed(Register::Rdx, position, Scale::One, 0),
            );
            self.assembler.arithmetic_immediate(
                ArithmeticOperation::And,
                Width::Double,
                Register::Rdx,
                0xC0,
            );
            self.assembler.arithmetic_immediate(
                ArithmeticOperation::Compare,
                Width::Double,
                Register::Rdx,
                0x80,
            );
            self.trap_if(Condition::Equal, RuntimeTrap::TextSplitsCharacter);
            self.assembler.bind(skip);
        }
        self.assembler
            .move_register(Width::Quad, Register::Rdx, Register::Rcx);
        self.assembler.arithmetic(
            ArithmeticOperation::Subtract,
            Width::Quad,
            Register::Rdx,
            Register::Rax,
        );
        self.assembler.arithmetic_from(
            ArithmeticOperation::Add,
            Width::Quad,
            Register::Rax,
            Memory::at(Register::Rsi, 0),
        );
        self.write_handle(result, Register::Rax, Register::Rdx)
    }

    /// `rax` = адрес первого из `width` байтов массива; остановка, если хоть один за концом
    /// (`index > count − width`, без переполнения при `count < width`).
    fn byte_run_address(
        &mut self,
        array: ValueId,
        index: ValueId,
        width: Width,
    ) -> GenerationResult<()> {
        // Ручка — из своего регистра или через `rdx` (рабочие `rsi`, `rdi`, `r11` могут
        // держать значения).
        let handle = self.address_register(array, Register::Rdx)?;
        self.load(Register::Rax, index)?;
        self.assembler
            .load(Width::Quad, Register::Rcx, Memory::at(handle, 8));
        self.assembler.arithmetic_immediate(
            ArithmeticOperation::Subtract,
            Width::Quad,
            Register::Rcx,
            width.bytes() as i32,
        );
        self.trap_if(Condition::Below, RuntimeTrap::IndexOutOfBounds);
        self.assembler.arithmetic(
            ArithmeticOperation::Compare,
            Width::Quad,
            Register::Rax,
            Register::Rcx,
        );
        self.trap_if(Condition::Above, RuntimeTrap::IndexOutOfBounds);
        self.assembler.arithmetic_from(
            ArithmeticOperation::Add,
            Width::Quad,
            Register::Rax,
            Memory::at(handle, 0),
        );
        Ok(())
    }

    /// Номер варианта в начало значения по адресу `destination`.
    fn write_tag(&mut self, destination: Memory, layout: EnumId, variant: usize) {
        let width = tag_width(self.layout.enums[layout.0].tag_size);
        self.assembler
            .store_immediate(width, destination, variant as i32);
    }

    /// `Error(MemoryError.RegionFull)` в значение `Result` по адресу `destination`.
    fn write_region_full(&mut self, destination: Memory, layout: EnumId) -> GenerationResult<()> {
        let error = self.variant_number(layout, "Error")?;
        let IrType::Enum(memory_error) = self.module.enums[layout.0].variants[error].payload[0]
        else {
            return Err("`MemoryError` is missing".to_string());
        };
        let region_full = self.variant_number(memory_error, "RegionFull")?;
        let offset = self.layout.enums[layout.0].variant_field_offsets[error][0] as i32;
        self.write_tag(destination, layout, error);
        self.write_tag(destination.offset(offset), memory_error, region_full);
        Ok(())
    }

    /// Выделение массива в регионе — сдвиг указателя прямо в коде (правило G). Смещение
    /// выравнивается под элемент; массив помещается целиком или не выделяется
    /// (`Error(RegionFull)`). `count_source` — число (`Repeat`) или массив (`CopyFrom`).
    fn allocate_array(
        &mut self,
        result: ValueId,
        region: ValueId,
        count_source: ValueId,
        fill: ArrayFill,
        element_type: &IrType,
        layout: EnumId,
    ) -> GenerationResult<()> {
        let element = self.type_layout(element_type);
        let alignment = element.alignment.max(1) as i32;
        let (data, count, index, source) = (
            self.scratch(0),
            self.scratch(1),
            self.scratch(2),
            self.scratch(3),
        );
        let (full, fill_loop, filled, done) = (
            self.assembler.new_label(),
            self.assembler.new_label(),
            self.assembler.new_label(),
            self.assembler.new_label(),
        );
        // Число элементов (и адрес исходных элементов).
        match fill {
            ArrayFill::Repeat(_) => self.load(Register::Rax, count_source)?,
            ArrayFill::CopyFrom(array) => {
                self.load(Register::Rsi, array)?;
                self.assembler
                    .load(Width::Quad, Register::Rax, Memory::at(Register::Rsi, 0));
                self.assembler.store(Width::Quad, source, Register::Rax);
                self.assembler
                    .load(Width::Quad, Register::Rax, Memory::at(Register::Rsi, 8));
            }
        }
        self.assembler.store(Width::Quad, count, Register::Rax);
        self.load(Register::Rdi, region)?;
        // Смещение, выровненное под элемент.
        self.assembler
            .load(Width::Quad, Register::Rsi, Memory::at(Register::Rdi, 8));
        self.assembler.arithmetic_immediate(
            ArithmeticOperation::Add,
            Width::Quad,
            Register::Rsi,
            alignment - 1,
        );
        self.assembler.arithmetic_immediate(
            ArithmeticOperation::And,
            Width::Quad,
            Register::Rsi,
            -alignment,
        );
        // Конец массива; переполнение при подсчёте тоже значит «не помещается».
        self.assembler
            .move_immediate(Register::Rcx, element.size as i64);
        self.assembler
            .unary(UnaryOperation::MultiplyUnsigned, Width::Quad, Register::Rcx);
        self.assembler.jump_if(Condition::Overflow, full);
        self.assembler.arithmetic(
            ArithmeticOperation::Add,
            Width::Quad,
            Register::Rax,
            Register::Rsi,
        );
        self.assembler.jump_if(Condition::Below, full);
        self.assembler.arithmetic_from(
            ArithmeticOperation::Compare,
            Width::Quad,
            Register::Rax,
            Memory::at(Register::Rdi, 16),
        );
        self.assembler.jump_if(Condition::Above, full);
        self.assembler
            .store(Width::Quad, Memory::at(Register::Rdi, 8), Register::Rax);
        self.assembler
            .load(Width::Quad, Register::Rax, Memory::at(Register::Rdi, 0));
        self.assembler.arithmetic(
            ArithmeticOperation::Add,
            Width::Quad,
            Register::Rax,
            Register::Rsi,
        );
        self.assembler.store(Width::Quad, data, Register::Rax);
        // Число (целое, дробное, `boolean`) повторяет одна команда `rep stos`: процессор
        // заполняет память сразу широкими записями.
        if let ArrayFill::Repeat(initial) = fill
            && let Some(width) = self.classes[initial.0].memory_width()
            && width.bytes() as u64 == element.size
        {
            self.write_to_memory(index, initial, element_type)?;
            self.assembler.load(Width::Quad, Register::Rdi, data);
            self.assembler.load(Width::Quad, Register::Rcx, count);
            self.assembler.load(Width::Quad, Register::Rax, index);
            self.assembler.emit_bytes(match width {
                Width::Byte => &[0xF3, 0xAA],
                Width::Word => &[0x66, 0xF3, 0xAB],
                Width::Double => &[0xF3, 0xAB],
                Width::Quad => &[0xF3, 0x48, 0xAB],
            });
            self.assembler.jump(filled);
        }
        // Заполнение: элемент за элементом.
        self.assembler.store_immediate(Width::Quad, index, 0);
        self.assembler.bind(fill_loop);
        self.assembler.load(Width::Quad, Register::Rax, index);
        self.assembler.arithmetic_from(
            ArithmeticOperation::Compare,
            Width::Quad,
            Register::Rax,
            count,
        );
        self.assembler.jump_if(Condition::AboveOrEqual, filled);
        self.multiply_by(Register::Rax, element.size);
        self.assembler.load(Width::Quad, Register::Rdi, data);
        self.assembler.arithmetic(
            ArithmeticOperation::Add,
            Width::Quad,
            Register::Rdi,
            Register::Rax,
        );
        match fill {
            ArrayFill::Repeat(initial) => {
                self.write_to_memory(Memory::at(Register::Rdi, 0), initial, element_type)?;
            }
            ArrayFill::CopyFrom(_) => {
                self.assembler.load(Width::Quad, Register::Rsi, source);
                self.assembler.arithmetic(
                    ArithmeticOperation::Add,
                    Width::Quad,
                    Register::Rsi,
                    Register::Rax,
                );
                self.copy_memory(
                    Memory::at(Register::Rdi, 0),
                    Memory::at(Register::Rsi, 0),
                    element.size,
                );
            }
        }
        self.assembler
            .arithmetic_immediate(ArithmeticOperation::Add, Width::Quad, index, 1);
        self.assembler.jump(fill_loop);
        // `Ok(ручка)`.
        self.assembler.bind(filled);
        let storage = self.storage(result)?;
        let ok = self.variant_number(layout, "Ok")?;
        let offset = self.layout.enums[layout.0].variant_field_offsets[ok][0] as i32;
        self.write_tag(storage, layout, ok);
        self.assembler.load(Width::Quad, Register::Rax, data);
        self.assembler
            .store(Width::Quad, storage.offset(offset), Register::Rax);
        self.assembler.load(Width::Quad, Register::Rax, count);
        self.assembler
            .store(Width::Quad, storage.offset(offset + 8), Register::Rax);
        self.assembler.jump(done);
        self.assembler.bind(full);
        self.write_region_full(storage, layout)?;
        self.assembler.bind(done);
        self.set_home_to_storage(result)
    }

    /// `frame.GrowArray(array, count, filler)`: продлить массив на месте, если он — последнее
    /// выделение региона (конец массива совпадает с отметкой «занято») и места хватает.
    /// Новые элементы — копии `filler`; иначе `Error(RegionFull)` — вызывающий сам выделяет
    /// новый блок и копирует. Ручка результата: те же данные, новое число элементов.
    #[allow(clippy::too_many_arguments)]
    fn grow_array(
        &mut self,
        result: ValueId,
        region: ValueId,
        array: ValueId,
        count: ValueId,
        initial: ValueId,
        element_type: &IrType,
        layout: EnumId,
    ) -> GenerationResult<()> {
        let element = self.type_layout(element_type);
        let (data, old_count, new_count, index) = (
            self.scratch(0),
            self.scratch(1),
            self.scratch(2),
            self.scratch(3),
        );
        let (full, fill_loop, filled, done) = (
            self.assembler.new_label(),
            self.assembler.new_label(),
            self.assembler.new_label(),
            self.assembler.new_label(),
        );
        // Ручка массива (адрес данных и число элементов) и новое число.
        self.load(Register::Rsi, array)?;
        self.assembler
            .load(Width::Quad, Register::Rax, Memory::at(Register::Rsi, 0));
        self.assembler.store(Width::Quad, data, Register::Rax);
        self.assembler
            .load(Width::Quad, Register::Rax, Memory::at(Register::Rsi, 8));
        self.assembler.store(Width::Quad, old_count, Register::Rax);
        self.load(Register::Rax, count)?;
        self.assembler.store(Width::Quad, new_count, Register::Rax);
        self.load(Register::Rdi, region)?;
        // Рост только вперёд.
        self.assembler.arithmetic_from(
            ArithmeticOperation::Compare,
            Width::Quad,
            Register::Rax,
            old_count,
        );
        self.assembler.jump_if(Condition::BelowOrEqual, full);
        // Конец старого массива == адрес памяти + занято (последнее выделение региона).
        self.assembler.load(Width::Quad, Register::Rax, old_count);
        self.assembler
            .move_immediate(Register::Rcx, element.size as i64);
        self.assembler
            .unary(UnaryOperation::MultiplyUnsigned, Width::Quad, Register::Rcx);
        self.assembler.jump_if(Condition::Overflow, full);
        self.assembler
            .arithmetic_from(ArithmeticOperation::Add, Width::Quad, Register::Rax, data);
        self.assembler.jump_if(Condition::Below, full);
        self.assembler
            .load(Width::Quad, Register::Rcx, Memory::at(Register::Rdi, 8));
        self.assembler.arithmetic_from(
            ArithmeticOperation::Add,
            Width::Quad,
            Register::Rcx,
            Memory::at(Register::Rdi, 0),
        );
        self.assembler.arithmetic(
            ArithmeticOperation::Compare,
            Width::Quad,
            Register::Rax,
            Register::Rcx,
        );
        self.assembler.jump_if(Condition::NotEqual, full);
        // Конец нового массива; переполнение при подсчёте тоже значит «не помещается».
        self.assembler.load(Width::Quad, Register::Rax, new_count);
        self.assembler
            .move_immediate(Register::Rcx, element.size as i64);
        self.assembler
            .unary(UnaryOperation::MultiplyUnsigned, Width::Quad, Register::Rcx);
        self.assembler.jump_if(Condition::Overflow, full);
        self.assembler
            .arithmetic_from(ArithmeticOperation::Add, Width::Quad, Register::Rax, data);
        self.assembler.jump_if(Condition::Below, full);
        // новый конец − адрес памяти <= ёмкость; продлить отметку «занято».
        self.assembler
            .move_register(Width::Quad, Register::Rcx, Register::Rax);
        self.assembler.arithmetic_from(
            ArithmeticOperation::Subtract,
            Width::Quad,
            Register::Rcx,
            Memory::at(Register::Rdi, 0),
        );
        self.assembler.arithmetic_from(
            ArithmeticOperation::Compare,
            Width::Quad,
            Register::Rcx,
            Memory::at(Register::Rdi, 16),
        );
        self.assembler.jump_if(Condition::Above, full);
        self.assembler
            .store(Width::Quad, Memory::at(Register::Rdi, 8), Register::Rcx);
        // Новые элементы заполняет одна команда `rep stos` (число, дробное, `boolean`).
        if let Some(width) = self.classes[initial.0].memory_width()
            && width.bytes() as u64 == element.size
        {
            self.write_to_memory(index, initial, element_type)?;
            self.assembler.load(Width::Quad, Register::Rax, old_count);
            self.assembler
                .move_immediate(Register::Rcx, element.size as i64);
            self.assembler
                .unary(UnaryOperation::MultiplyUnsigned, Width::Quad, Register::Rcx);
            self.assembler.arithmetic_from(
                ArithmeticOperation::Add,
                Width::Quad,
                Register::Rax,
                data,
            );
            self.assembler
                .move_register(Width::Quad, Register::Rdi, Register::Rax);
            self.assembler.load(Width::Quad, Register::Rcx, new_count);
            self.assembler.arithmetic_from(
                ArithmeticOperation::Subtract,
                Width::Quad,
                Register::Rcx,
                old_count,
            );
            self.assembler.load(Width::Quad, Register::Rax, index);
            self.assembler.emit_bytes(match width {
                Width::Byte => &[0xF3, 0xAA],
                Width::Word => &[0x66, 0xF3, 0xAB],
                Width::Double => &[0xF3, 0xAB],
                Width::Quad => &[0xF3, 0x48, 0xAB],
            });
            self.assembler.jump(filled);
        }
        // Заполнение элемент за элементом: со старого числа до нового.
        self.assembler.load(Width::Quad, Register::Rax, old_count);
        self.assembler.store(Width::Quad, index, Register::Rax);
        self.assembler.bind(fill_loop);
        self.assembler.load(Width::Quad, Register::Rax, index);
        self.assembler.arithmetic_from(
            ArithmeticOperation::Compare,
            Width::Quad,
            Register::Rax,
            new_count,
        );
        self.assembler.jump_if(Condition::AboveOrEqual, filled);
        self.multiply_by(Register::Rax, element.size);
        self.assembler.load(Width::Quad, Register::Rdi, data);
        self.assembler.arithmetic(
            ArithmeticOperation::Add,
            Width::Quad,
            Register::Rdi,
            Register::Rax,
        );
        self.write_to_memory(Memory::at(Register::Rdi, 0), initial, element_type)?;
        self.assembler
            .arithmetic_immediate(ArithmeticOperation::Add, Width::Quad, index, 1);
        self.assembler.jump(fill_loop);
        // `Ok(ручка)`: те же данные, новое число элементов.
        self.assembler.bind(filled);
        let storage = self.storage(result)?;
        let ok = self.variant_number(layout, "Ok")?;
        let offset = self.layout.enums[layout.0].variant_field_offsets[ok][0] as i32;
        self.write_tag(storage, layout, ok);
        self.assembler.load(Width::Quad, Register::Rax, data);
        self.assembler
            .store(Width::Quad, storage.offset(offset), Register::Rax);
        self.assembler.load(Width::Quad, Register::Rax, new_count);
        self.assembler
            .store(Width::Quad, storage.offset(offset + 8), Register::Rax);
        self.assembler.jump(done);
        self.assembler.bind(full);
        self.write_region_full(storage, layout)?;
        self.assembler.bind(done);
        self.set_home_to_storage(result)
    }

    /// Атомарное изменение: прежнее значение — результат.
    fn atomic_update(
        &mut self,
        result: ValueId,
        pointer: ValueId,
        operation: AtomicOperation,
        value: ValueId,
    ) -> GenerationResult<()> {
        let width = self.classes[result.0]
            .memory_width()
            .ok_or("an atomic update of a composite value")?;
        let integer = match self.classes[result.0] {
            ValueClass::Integer(integer) => integer,
            _ => intermediate_representation::IntegerType {
                bits: width.bytes() * 8,
                is_signed: false,
            },
        };
        let target = Memory::at(Register::Rdi, 0);
        self.load(Register::Rdi, pointer)?;
        match operation {
            AtomicOperation::WrappingAdd | AtomicOperation::WrappingSubtract => {
                self.load(Register::Rax, value)?;
                if operation == AtomicOperation::WrappingSubtract {
                    self.assembler
                        .unary(UnaryOperation::Negate, Width::Quad, Register::Rax);
                }
                self.assembler
                    .atomic_exchange_add(width, target, Register::Rax);
            }
            AtomicOperation::Exchange => {
                self.load(Register::Rax, value)?;
                self.assembler.exchange(width, target, Register::Rax);
            }
            AtomicOperation::Minimum | AtomicOperation::Maximum => {
                // Цикл `cmpxchg`: новое = меньшее (большее) из прежнего и `value`; если
                // за это время значение изменилось — заново с новым прежним.
                let retry = self.assembler.new_label();
                self.load(Register::Rcx, value)?;
                if integer.is_signed {
                    self.assembler.sign_extend(width, Register::Rax, target);
                } else {
                    self.assembler.zero_extend(width, Register::Rax, target);
                }
                self.assembler.bind(retry);
                self.normalize(Register::Rax, integer);
                self.assembler
                    .move_register(Width::Quad, Register::Rdx, Register::Rax);
                self.assembler.arithmetic(
                    ArithmeticOperation::Compare,
                    Width::Quad,
                    Register::Rdx,
                    Register::Rcx,
                );
                let take_value = match (operation, integer.is_signed) {
                    (AtomicOperation::Minimum, true) => Condition::Greater,
                    (AtomicOperation::Minimum, false) => Condition::Above,
                    (_, true) => Condition::Less,
                    (_, false) => Condition::Below,
                };
                self.assembler.conditional_move(
                    take_value,
                    Width::Quad,
                    Register::Rdx,
                    Register::Rcx,
                );
                self.assembler
                    .atomic_compare_exchange(width, target, Register::Rdx);
                self.assembler.jump_if(Condition::NotEqual, retry);
            }
        }
        self.normalize_class(Register::Rax, result);
        self.store(result, Register::Rax)
    }

    /// Данные постоянной таблицы `value` (одни на функцию).
    fn constant_array_data(&mut self, value: ValueId) -> GenerationResult<u32> {
        if let Some(data) = self.constant_arrays.get(&value) {
            return Ok(*data);
        }
        let definitions: HashMap<ValueId, &Operation> = self
            .function
            .blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .map(|instruction| (instruction.result, &instruction.operation))
            .collect();
        let data = self.write_constant_array(&definitions, value)?;
        Ok(data)
    }

    fn write_constant_array(
        &mut self,
        definitions: &HashMap<ValueId, &Operation>,
        value: ValueId,
    ) -> GenerationResult<u32> {
        if let Some(data) = self.constant_arrays.get(&value) {
            return Ok(*data);
        }
        let Some(Operation::ConstantArray { elements }) = definitions.get(&value).copied() else {
            return Err("a constant array element is not known at compile time".to_string());
        };
        let IrType::Array(element_type) = self.function.value_type(value).clone() else {
            return Err("a constant array that is not an array".to_string());
        };
        let element = self.type_layout(&element_type);
        let mut bytes = vec![0; (element.size as usize * elements.len()).max(1)];
        let mut addresses = Vec::new();
        for (index, element_value) in elements.iter().enumerate() {
            self.write_constant(
                definitions,
                &mut bytes,
                &mut addresses,
                index as u64 * element.size,
                *element_value,
                &element_type,
            )?;
        }
        self.program
            .data
            .push((bytes, element.alignment.clamp(1, 16) as u32));
        let data = self.program.data.len() as u32 - 1;
        for (offset, target) in addresses {
            self.program.data_addresses.push((data, offset, target));
        }
        self.constant_arrays.insert(value, data);
        Ok(data)
    }

    /// Байты одного постоянного значения; адреса других данных — в `addresses`.
    fn write_constant(
        &mut self,
        definitions: &HashMap<ValueId, &Operation>,
        bytes: &mut Vec<u8>,
        addresses: &mut Vec<(u32, u32)>,
        offset: u64,
        value: ValueId,
        value_type: &IrType,
    ) -> GenerationResult<()> {
        let not_known = || "a constant array element is not known at compile time".to_string();
        let operation = definitions.get(&value).copied().ok_or_else(not_known)?;
        let at = offset as usize;
        match (operation, value_type) {
            (Operation::Constant(Constant::Integer(number)), IrType::Integer(integer)) => {
                let width = (integer.bits / 8) as usize;
                bytes[at..at + width].copy_from_slice(&number.to_le_bytes()[..width]);
            }
            (Operation::Constant(Constant::Boolean(flag)), _) => bytes[at] = u8::from(*flag),
            (Operation::Constant(Constant::Float(number)), IrType::Float32) => {
                bytes[at..at + 4].copy_from_slice(&(*number as f32).to_le_bytes());
            }
            (Operation::Constant(Constant::Float(number)), _) => {
                bytes[at..at + 8].copy_from_slice(&number.to_le_bytes());
            }
            (Operation::Constant(Constant::Text(text)), _) => {
                let Symbol::Data(data) = self.program.text(text) else {
                    unreachable!("texts are data");
                };
                addresses.push((offset as u32, data));
                bytes[at + 8..at + 16].copy_from_slice(&(text.len() as u64).to_le_bytes());
            }
            (Operation::ConstantArray { elements }, _) => {
                let count = elements.len() as u64;
                let nested = self.write_constant_array(definitions, value)?;
                addresses.push((offset as u32, nested));
                bytes[at + 8..at + 16].copy_from_slice(&count.to_le_bytes());
            }
            (Operation::MakeStruct { fields, .. }, IrType::Struct(layout)) => {
                let field_types: Vec<IrType> = self.module.structs[layout.0]
                    .fields
                    .iter()
                    .map(|(_, field_type)| field_type.clone())
                    .collect();
                let offsets = self.layout.structs[layout.0].field_offsets.clone();
                for ((field, field_type), field_offset) in
                    fields.iter().zip(&field_types).zip(offsets)
                {
                    self.write_constant(
                        definitions,
                        bytes,
                        addresses,
                        offset + field_offset,
                        *field,
                        field_type,
                    )?;
                }
            }
            (
                Operation::MakeVariant {
                    variant, payload, ..
                },
                IrType::Enum(layout),
            ) => {
                let placement = self.layout.enums[layout.0].clone();
                let tag_size = placement.tag_size as usize;
                bytes[at..at + tag_size]
                    .copy_from_slice(&(*variant as u64).to_le_bytes()[..tag_size]);
                let field_types = self.module.enums[layout.0].variants[*variant]
                    .payload
                    .clone();
                for ((field, field_type), field_offset) in payload
                    .iter()
                    .zip(&field_types)
                    .zip(&placement.variant_field_offsets[*variant])
                {
                    self.write_constant(
                        definitions,
                        bytes,
                        addresses,
                        offset + field_offset,
                        *field,
                        field_type,
                    )?;
                }
            }
            (Operation::MakeVector { lanes }, IrType::Vector(_)) => {
                for (lane, lane_value) in lanes.iter().enumerate() {
                    self.write_constant(
                        definitions,
                        bytes,
                        addresses,
                        offset + 4 * lane as u64,
                        *lane_value,
                        &IrType::Float32,
                    )?;
                }
            }
            _ => return Err(not_known()),
        }
        Ok(())
    }
}

/// Ширина чтения и записи байтов массива (2, 4 или 8).
fn byte_width(width: u8) -> GenerationResult<Width> {
    match width {
        1 => Ok(Width::Byte),
        2 => Ok(Width::Word),
        4 => Ok(Width::Double),
        8 => Ok(Width::Quad),
        other => Err(format!("reading {other} bytes at once")),
    }
}
