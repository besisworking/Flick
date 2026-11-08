//! Обращения к среде выполнения с особым протоколом: тексты в регионе, файлы, экран,
//! звук, сеть, видеокарта, память устройств, порты и `parallel`.

use intermediate_representation::{
    AudioRequest, EnumId, FileChange, IrType, NetworkRequest, Operation, ParallelCall,
    ScreenRequest, ValueId,
};
use runtime_interface::{
    AUDIO_CLOSE_NAME, AUDIO_FRAMES_WANTED_NAME, AUDIO_IS_OPEN_NAME, AUDIO_OPEN_NAME,
    AUDIO_WRITE_NAME, DMA_ALLOCATE_NAME, DMA_RELEASE_NAME, FILE_CHANGE_NAME, FILE_EXISTS_NAME,
    FILE_READ_NAME, FILE_WRITE_NAME, GAMEPAD_AXIS_NAME, GAMEPAD_QUERY_NAME, GAMEPAD_VIBRATE_NAME,
    GPU_DRAW_NAME, GPU_HOST_ACCESS_NAME, GPU_RUN_NAME, NETWORK_RESOLVE_NAME,
    NETWORK_RESOLVED_ADDRESS_NAME, NETWORK_TCP_NAME, NETWORK_UDP_CLOSE_NAME, NETWORK_UDP_OPEN_NAME,
    NETWORK_UDP_PORT_NAME, NETWORK_UDP_RECEIVE_NAME, NETWORK_UDP_SEND_NAME,
    NETWORK_UDP_SENDER_NAME, PORT_READ_NAME, PORT_WRITE_NAME, RUN_PARALLEL_NAME, SCREEN_CLOSE_NAME,
    SCREEN_MOUSE_NAME, SCREEN_OPEN_NAME, SCREEN_QUERY_NAME, SCREEN_SHOW_NAME,
    SCREEN_TYPED_TEXT_NAME, TEXT_CONCATENATE_NAME, TEXT_FORMAT_NAME, TEXT_FROM_BYTES_NAME,
    TEXT_PARSE_NAME, TEXT_TEMPORARY_MARK_NAME, TEXT_TEMPORARY_RELEASE_NAME,
};

use super::function::{FunctionGenerator, RuntimeArgument};
use super::values::tag_width;
use super::{GenerationResult, ValueClass};
use crate::encoding::{
    ArithmeticOperation, Condition, FloatKind, Memory, Register, VectorRegister, Width,
};

/// Что вернула функция среды.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Returned {
    /// Байт в `al` (старшие биты не определены).
    Byte,
    /// 64 бита в `rax`.
    Quad,
    /// `float32` в `xmm0`.
    Float32,
}

/// Значение варианта `Ok`.
#[derive(Debug, Clone, Copy)]
enum OkPayload {
    Nothing,
    /// 8 байт из памяти.
    Word(Memory),
    /// 16 байт (ручка текста или массива) из памяти.
    Handle(Memory),
}

impl FunctionGenerator<'_> {
    pub(super) fn generate_service_operation(
        &mut self,
        result: ValueId,
        operation: &Operation,
    ) -> GenerationResult<bool> {
        let output = self.operation_area();
        match operation {
            Operation::TextConcatenate {
                region,
                first,
                second,
                result: layout,
            } => {
                self.text_parts_to_scratch(&[*first, *second])?;
                let arguments = [
                    self.word_argument(*region)?,
                    RuntimeArgument::Word(self.scratch(0)),
                    RuntimeArgument::Word(self.scratch(1)),
                    RuntimeArgument::Word(self.scratch(2)),
                    RuntimeArgument::Word(self.scratch(3)),
                    RuntimeArgument::Address(output),
                ];
                self.call_runtime(TEXT_CONCATENATE_NAME, &arguments)?;
                self.status_result(
                    result,
                    *layout,
                    OkPayload::Handle(output),
                    &[],
                    "RegionFull",
                )?;
            }
            Operation::TextFromBytes {
                region,
                bytes,
                result: layout,
            } => {
                self.text_parts_to_scratch(&[*bytes])?;
                let arguments = [
                    self.word_argument(*region)?,
                    RuntimeArgument::Word(self.scratch(0)),
                    RuntimeArgument::Word(self.scratch(1)),
                    RuntimeArgument::Address(output),
                ];
                self.call_runtime(TEXT_FROM_BYTES_NAME, &arguments)?;
                self.status_result(
                    result,
                    *layout,
                    OkPayload::Handle(output),
                    &[(2, "InvalidUtf8")],
                    "RegionFull",
                )?;
            }
            Operation::TextFormat {
                region,
                values,
                fraction_digits,
                result: layout,
            } => {
                let region = self.word_argument(*region)?;
                self.text_format(region, values, fraction_digits, output)?;
                self.status_result(
                    result,
                    *layout,
                    OkPayload::Handle(output),
                    &[],
                    "RegionFull",
                )?;
            }
            Operation::TextTemporaryMark => {
                self.call_runtime(TEXT_TEMPORARY_MARK_NAME, &[])?;
                self.store(result, Register::Rax)?;
            }
            Operation::TextTemporary {
                values,
                fraction_digits,
            } => {
                // Без региона (0): среда кладёт текст во временную память.
                let storage = self.storage(result)?;
                self.text_format(
                    RuntimeArgument::Immediate(0),
                    values,
                    fraction_digits,
                    storage,
                )?;
                self.set_home_to_storage(result)?;
            }
            Operation::TextTemporaryRelease { mark } => {
                let argument = self.word_argument(*mark)?;
                self.call_runtime(TEXT_TEMPORARY_RELEASE_NAME, &[argument])?;
            }
            Operation::TextParse {
                text,
                result: layout,
            } => {
                self.text_parse(result, *text, *layout)?;
            }
            Operation::FileRead {
                region,
                path,
                contents,
                result: layout,
            } => {
                self.text_parts_to_scratch(&[*path])?;
                let arguments = [
                    self.word_argument(*region)?,
                    RuntimeArgument::Word(self.scratch(0)),
                    RuntimeArgument::Word(self.scratch(1)),
                    RuntimeArgument::Immediate(i64::from(contents.number())),
                    RuntimeArgument::Address(output),
                ];
                self.call_runtime(FILE_READ_NAME, &arguments)?;
                self.file_result(result, *layout, OkPayload::Handle(output))?;
            }
            Operation::FileWrite {
                path,
                data,
                result: layout,
            } => {
                self.text_parts_to_scratch(&[*path, *data])?;
                let arguments =
                    [0, 1, 2, 3].map(|number| RuntimeArgument::Word(self.scratch(number)));
                self.call_runtime(FILE_WRITE_NAME, &arguments)?;
                self.file_result(result, *layout, OkPayload::Nothing)?;
            }
            Operation::FileExists { path, folder } => {
                self.text_parts_to_scratch(&[*path])?;
                let arguments = [
                    RuntimeArgument::Word(self.scratch(0)),
                    RuntimeArgument::Word(self.scratch(1)),
                    RuntimeArgument::Immediate(i64::from(*folder)),
                ];
                self.call_runtime(FILE_EXISTS_NAME, &arguments)?;
                self.store_runtime_result(result, Returned::Byte)?;
            }
            Operation::FileChange {
                change,
                path,
                other,
                result: layout,
            } => {
                let other = other.unwrap_or(*path);
                self.text_parts_to_scratch(&[*path, other])?;
                let arguments = [
                    RuntimeArgument::Immediate(i64::from(change_number(*change))),
                    RuntimeArgument::Word(self.scratch(0)),
                    RuntimeArgument::Word(self.scratch(1)),
                    RuntimeArgument::Word(self.scratch(2)),
                    RuntimeArgument::Word(self.scratch(3)),
                ];
                self.call_runtime(FILE_CHANGE_NAME, &arguments)?;
                self.file_result(result, *layout, OkPayload::Nothing)?;
            }
            Operation::Screen {
                request,
                arguments,
                result: layout,
            } => self.screen(result, *request, arguments, *layout)?,
            Operation::Audio {
                request,
                arguments,
                result: layout,
            } => self.audio(result, *request, arguments, *layout)?,
            Operation::Network { request, arguments } => {
                self.network(result, *request, arguments)?;
            }
            Operation::GpuRun {
                kernel,
                counts,
                arguments,
            } => {
                let table = self.argument_table(arguments)?;
                let mut call_arguments = vec![RuntimeArgument::Immediate(kernel.0 as i64)];
                for count in counts {
                    call_arguments.push(self.word_argument(*count)?);
                }
                call_arguments.push(RuntimeArgument::Address(table));
                self.call_runtime(GPU_RUN_NAME, &call_arguments)?;
                self.store_runtime_result(result, Returned::Byte)?;
            }
            Operation::GpuDraw {
                vertex,
                fragment,
                has_depth,
                float_target,
                indexed,
                arguments,
            } => {
                let table = self.argument_table(arguments)?;
                // Настройки одним байтом: бит 0 — буфер глубины, бит 1 — дробная цель, бит 2 —
                // вершины по номерам.
                let settings = i64::from(*has_depth)
                    | (i64::from(*float_target) << 1)
                    | (i64::from(*indexed) << 2);
                let call_arguments = [
                    RuntimeArgument::Immediate(vertex.0 as i64),
                    RuntimeArgument::Immediate(fragment.0 as i64),
                    RuntimeArgument::Immediate(settings),
                    RuntimeArgument::Address(table),
                ];
                self.call_runtime(GPU_DRAW_NAME, &call_arguments)?;
                self.store_runtime_result(result, Returned::Byte)?;
            }
            Operation::GpuHostAccess { texels, mode } => {
                let IrType::Array(element_type) = self.function.value_type(*texels).clone() else {
                    return Err("`gpu_host_access` of a value that is not an array".to_string());
                };
                let size = self.type_layout(&element_type).size;
                self.text_parts_to_scratch(&[*texels])?;
                let count = self.scratch(1);
                self.assembler.load(Width::Quad, Register::Rax, count);
                self.assembler.move_immediate(Register::Rcx, size as i64);
                self.assembler
                    .multiply(Width::Quad, Register::Rax, Register::Rcx);
                self.assembler.store(Width::Quad, count, Register::Rax);
                let arguments = [
                    RuntimeArgument::Word(self.scratch(0)),
                    RuntimeArgument::Word(count),
                    RuntimeArgument::Immediate(i64::from(mode.number())),
                ];
                self.call_runtime(GPU_HOST_ACCESS_NAME, &arguments)?;
                self.store_runtime_result(result, Returned::Byte)?;
            }
            Operation::DmaAllocate {
                byte_count,
                result: layout,
            } => {
                let argument = self.word_argument(*byte_count)?;
                self.call_runtime(DMA_ALLOCATE_NAME, &[argument])?;
                // Адрес 0 — система не дала памяти.
                self.assembler.store(Width::Quad, output, Register::Rax);
                self.assembler
                    .test(Width::Quad, Register::Rax, Register::Rax);
                self.assembler
                    .set_condition_to_register(Condition::NotEqual, Register::Rax);
                self.assembler
                    .zero_extend(Width::Byte, Register::Rax, Register::Rax);
                self.status_result(result, *layout, OkPayload::Word(output), &[], "RegionFull")?;
            }
            Operation::DmaRelease { address } => {
                let argument = self.word_argument(*address)?;
                self.call_runtime(DMA_RELEASE_NAME, &[argument])?;
            }
            Operation::PortRead { port } => {
                let argument = self.word_argument(*port)?;
                self.call_runtime(PORT_READ_NAME, &[argument])?;
                self.store_runtime_result(result, Returned::Quad)?;
            }
            Operation::PortWrite { port, value } => {
                // Значение — без знака, до 64 бит.
                self.load(Register::Rax, *value)?;
                if let ValueClass::Integer(integer) = self.classes[value.0]
                    && let Some(width) = Width::of_bits(integer.bits)
                    && width != Width::Quad
                {
                    self.assembler
                        .zero_extend(width, Register::Rax, Register::Rax);
                }
                let scratch = self.scratch(0);
                self.assembler.store(Width::Quad, scratch, Register::Rax);
                let arguments = [self.word_argument(*port)?, RuntimeArgument::Word(scratch)];
                self.call_runtime(PORT_WRITE_NAME, &arguments)?;
            }
            Operation::Parallel { calls } => self.parallel(calls)?,
            Operation::GroupTile { .. } | Operation::GroupShare { .. } => {
                return Err("group memory exists only on the GPU".to_string());
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Адрес и число байтов каждого текста или массива — в рабочие ячейки по порядку.
    fn text_parts_to_scratch(&mut self, values: &[ValueId]) -> GenerationResult<()> {
        for (number, value) in values.iter().enumerate() {
            self.load(Register::Rsi, *value)?;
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
        Ok(())
    }

    /// Результат функции среды — в ячейку по классу значения.
    pub(super) fn store_runtime_result(
        &mut self,
        result: ValueId,
        returned: Returned,
    ) -> GenerationResult<()> {
        let class = self.classes[result.0];
        match returned {
            Returned::Float32 => {
                return self.store_float(FloatKind::Single, result, VectorRegister(0));
            }
            Returned::Byte => {
                if matches!(class, ValueClass::Integer(integer) if integer.is_signed) {
                    self.assembler
                        .sign_extend(Width::Byte, Register::Rax, Register::Rax);
                } else {
                    self.assembler
                        .zero_extend(Width::Byte, Register::Rax, Register::Rax);
                }
            }
            Returned::Quad => {}
        }
        match class {
            ValueClass::Unit => Ok(()),
            ValueClass::Integer(integer) => {
                self.normalize(Register::Rax, integer);
                self.store(result, Register::Rax)
            }
            ValueClass::Boolean => {
                self.assembler
                    .zero_extend(Width::Byte, Register::Rax, Register::Rax);
                self.store(result, Register::Rax)
            }
            _ => self.store(result, Register::Rax),
        }
    }

    /// `Result` по состоянию в `al`: 1 — `Ok(значение)`; коды из `errors` — свои варианты
    /// ошибки (данные `Error` — перечисление без данных); остальные — `default_error`.
    fn status_result(
        &mut self,
        result: ValueId,
        layout: EnumId,
        payload: OkPayload,
        errors: &[(i64, &str)],
        default_error: &str,
    ) -> GenerationResult<()> {
        let ok = self.variant_number(layout, "Ok")?;
        let error = self.variant_number(layout, "Error")?;
        let IrType::Enum(error_layout) = self.module.enums[layout.0].variants[error].payload[0]
        else {
            return Err("the error of a `Result` is not an enum".to_string());
        };
        let placement = self.layout.enums[layout.0].clone();
        let storage = self.storage(result)?;
        let tag = tag_width(placement.tag_size);
        let error_tag = tag_width(self.layout.enums[error_layout.0].tag_size);
        let error_offset = placement.variant_field_offsets[error][0] as i32;
        let done = self.assembler.new_label();
        self.assembler
            .zero_extend(Width::Byte, Register::Rax, Register::Rax);
        let ok_label = self.assembler.new_label();
        self.assembler.arithmetic_immediate(
            ArithmeticOperation::Compare,
            Width::Double,
            Register::Rax,
            1,
        );
        self.assembler.jump_if(Condition::Equal, ok_label);
        let mut cases = Vec::new();
        for (code, name) in errors {
            let label = self.assembler.new_label();
            self.assembler.arithmetic_immediate(
                ArithmeticOperation::Compare,
                Width::Double,
                Register::Rax,
                *code as i32,
            );
            self.assembler.jump_if(Condition::Equal, label);
            cases.push((label, self.variant_number(error_layout, name)?));
        }
        let default = self.variant_number(error_layout, default_error)?;
        // Ошибка по умолчанию, затем — названные.
        let write_error = |generator: &mut Self, variant: usize| {
            generator
                .assembler
                .store_immediate(tag, storage, error as i32);
            generator.assembler.store_immediate(
                error_tag,
                storage.offset(error_offset),
                variant as i32,
            );
            generator.assembler.jump(done);
        };
        write_error(self, default);
        for (label, variant) in cases {
            self.assembler.bind(label);
            write_error(self, variant);
        }
        self.assembler.bind(ok_label);
        self.assembler.store_immediate(tag, storage, ok as i32);
        let ok_offset = placement.variant_field_offsets[ok].first().copied();
        match (payload, ok_offset) {
            (OkPayload::Nothing, _) | (_, None) => {}
            (OkPayload::Word(source), Some(offset)) => {
                self.assembler.load(Width::Quad, Register::Rax, source);
                self.assembler
                    .store(Width::Quad, storage.offset(offset as i32), Register::Rax);
            }
            (OkPayload::Handle(source), Some(offset)) => {
                self.copy_memory(storage.offset(offset as i32), source, 16);
            }
        }
        self.assembler.bind(done);
        self.set_home_to_storage(result)
    }

    /// `Result<…, FileError>`: 1 — `Ok`, 0 — `RegionFull`, 2 — `InvalidUtf8`, 3 — `NotFound`,
    /// 4 — `AccessDenied`, иначе — `Failed`.
    fn file_result(
        &mut self,
        result: ValueId,
        layout: EnumId,
        payload: OkPayload,
    ) -> GenerationResult<()> {
        self.status_result(
            result,
            layout,
            payload,
            &[
                (0, "RegionFull"),
                (2, "InvalidUtf8"),
                (3, "NotFound"),
                (4, "AccessDenied"),
            ],
            "Failed",
        )
    }

    /// `Result<unit, ScreenError>` (и `AudioError`): 1 — `Ok`, 0 — `Unavailable`,
    /// 2 — `AlreadyOpen`, 3 — `NotOpen`, иначе — `Failed`.
    fn service_result(&mut self, result: ValueId, layout: EnumId) -> GenerationResult<()> {
        self.status_result(
            result,
            layout,
            OkPayload::Nothing,
            &[(0, "Unavailable"), (2, "AlreadyOpen"), (3, "NotOpen")],
            "Failed",
        )
    }

    /// `frame.TextOf(…)` и временные тексты: каждое значение и его вид — отдельный вызов
    /// функции среды; она копит части и кладёт текст на последнем. Ответ последнего
    /// вызова (успех) — в `al`, ручка текста — в `output`.
    fn text_format(
        &mut self,
        region: RuntimeArgument,
        values: &[ValueId],
        fraction_digits: &[Option<u8>],
        output: Memory,
    ) -> GenerationResult<()> {
        if values.is_empty() {
            return Err("a text without values".to_string());
        }
        let numbers = self.operation_area().offset(16);
        for (position, value) in values.iter().enumerate() {
            let is_last = position + 1 == values.len();
            let digits = fraction_digits.get(position).copied().flatten();
            let digits_code = digits.map_or(0, |digits| i64::from(digits) + 1);
            // Дробные — в рабочих ячейках 0–3 (нули, если их нет); целое и добавка — после
            // ручки результата.
            for lane in 0..4 {
                let slot = self.scratch(lane);
                self.assembler.store_immediate(Width::Quad, slot, 0);
            }
            self.assembler.store_immediate(Width::Quad, numbers, 0);
            self.assembler
                .store_immediate(Width::Quad, numbers.offset(8), 0);
            let kind = match self.function.value_type(*value).clone() {
                IrType::Integer(integer) => {
                    self.load(Register::Rax, *value)?;
                    self.assembler.store(Width::Quad, numbers, Register::Rax);
                    if integer.is_signed { 0 } else { 1 }
                }
                IrType::Float32 => {
                    self.load_float(FloatKind::Single, VectorRegister(0), *value)?;
                    self.assembler.convert_float(
                        FloatKind::Single,
                        VectorRegister(0),
                        VectorRegister(0),
                    );
                    let slot = self.scratch(0);
                    self.assembler
                        .store_float(FloatKind::Double, slot, VectorRegister(0));
                    self.assembler.store_immediate(
                        Width::Quad,
                        numbers.offset(8),
                        digits_code as i32,
                    );
                    2
                }
                IrType::Float64 => {
                    self.load(Register::Rax, *value)?;
                    let slot = self.scratch(0);
                    self.assembler.store(Width::Quad, slot, Register::Rax);
                    self.assembler.store_immediate(
                        Width::Quad,
                        numbers.offset(8),
                        digits_code as i32,
                    );
                    3
                }
                IrType::Boolean => {
                    self.load(Register::Rax, *value)?;
                    self.assembler.store(Width::Quad, numbers, Register::Rax);
                    4
                }
                IrType::Text => {
                    self.load(Register::Rsi, *value)?;
                    self.assembler
                        .load(Width::Quad, Register::Rax, Memory::at(Register::Rsi, 0));
                    self.assembler.store(Width::Quad, numbers, Register::Rax);
                    self.assembler
                        .load(Width::Quad, Register::Rax, Memory::at(Register::Rsi, 8));
                    self.assembler
                        .store(Width::Quad, numbers.offset(8), Register::Rax);
                    5
                }
                IrType::Vector(lanes) => {
                    let home = self.vector_source(*value)?;
                    for lane in 0..4 {
                        self.promote_to_scratch(home.offset(4 * lane), lane);
                    }
                    let extra = i64::from(lanes) | digits_code << 8;
                    self.assembler
                        .store_immediate(Width::Quad, numbers.offset(8), extra as i32);
                    6
                }
                other => return Err(format!("showing `{other:?}` as text")),
            };
            let arguments = [
                region,
                RuntimeArgument::Immediate(kind),
                RuntimeArgument::Word(numbers.offset(8)),
                RuntimeArgument::Word(numbers),
                RuntimeArgument::Float64(self.scratch(0)),
                RuntimeArgument::Float64(self.scratch(1)),
                RuntimeArgument::Float64(self.scratch(2)),
                RuntimeArgument::Float64(self.scratch(3)),
                RuntimeArgument::Address(output),
                RuntimeArgument::Immediate(i64::from(is_last)),
            ];
            self.call_runtime(TEXT_FORMAT_NAME, &arguments)?;
        }
        Ok(())
    }

    /// `float32` из памяти как `float64` — в рабочую ячейку.
    fn promote_to_scratch(&mut self, source: Memory, slot: i32) {
        self.assembler
            .load_float(FloatKind::Single, VectorRegister(0), source);
        self.assembler
            .convert_float(FloatKind::Single, VectorRegister(0), VectorRegister(0));
        let slot = self.scratch(slot);
        self.assembler
            .store_float(FloatKind::Double, slot, VectorRegister(0));
    }

    /// `int32.Parse(text)`: среда пишет число в одну из двух ячеек; `Option` по успеху.
    fn text_parse(
        &mut self,
        result: ValueId,
        text: ValueId,
        layout: EnumId,
    ) -> GenerationResult<()> {
        let number_type = self.option_payload_type(layout)?;
        let (kind, bits) = match &number_type {
            IrType::Integer(integer) => (if integer.is_signed { 0 } else { 1 }, integer.bits),
            IrType::Float32 => (2, 32),
            IrType::Float64 => (3, 64),
            other => return Err(format!("parsing `{other:?}`")),
        };
        let area = self.operation_area();
        self.text_parts_to_scratch(&[text])?;
        let arguments = [
            RuntimeArgument::Word(self.scratch(0)),
            RuntimeArgument::Word(self.scratch(1)),
            RuntimeArgument::Immediate(kind),
            RuntimeArgument::Immediate(i64::from(bits)),
            RuntimeArgument::Address(area),
            RuntimeArgument::Address(area.offset(8)),
        ];
        self.call_runtime(TEXT_PARSE_NAME, &arguments)?;
        self.assembler
            .zero_extend(Width::Byte, Register::Rdx, Register::Rax);
        let payload = match &number_type {
            IrType::Integer(integer) => {
                self.assembler.load(Width::Quad, Register::Rax, area);
                self.normalize(Register::Rax, *integer);
                super::numbers::OptionPayload::Integer
            }
            IrType::Float32 => {
                self.assembler
                    .load_float(FloatKind::Double, VectorRegister(0), area.offset(8));
                self.assembler.convert_float(
                    FloatKind::Double,
                    VectorRegister(0),
                    VectorRegister(0),
                );
                super::numbers::OptionPayload::Float(FloatKind::Single)
            }
            _ => {
                self.assembler
                    .load_float(FloatKind::Double, VectorRegister(0), area.offset(8));
                super::numbers::OptionPayload::Float(FloatKind::Double)
            }
        };
        self.write_option(result, layout, Register::Rdx, payload)
    }

    fn screen(
        &mut self,
        result: ValueId,
        request: ScreenRequest,
        arguments: &[ValueId],
        layout: Option<EnumId>,
    ) -> GenerationResult<()> {
        let word = |generator: &Self, value: ValueId| -> GenerationResult<RuntimeArgument> {
            generator.word_argument(value)
        };
        match request {
            ScreenRequest::Open => {
                let [width, height, title] = arguments else {
                    return Err("`screen open` takes three values".to_string());
                };
                self.text_parts_to_scratch(&[*title])?;
                let call_arguments = [
                    word(self, *width)?,
                    word(self, *height)?,
                    RuntimeArgument::Word(self.scratch(0)),
                    RuntimeArgument::Word(self.scratch(1)),
                ];
                self.call_runtime(SCREEN_OPEN_NAME, &call_arguments)?;
                let layout = layout.ok_or("`screen open` gives a `Result`")?;
                self.service_result(result, layout)
            }
            ScreenRequest::Show => {
                let [texels, width, height, srgb] = arguments else {
                    return Err("`screen show` takes four values".to_string());
                };
                self.text_parts_to_scratch(&[*texels])?;
                let call_arguments = [
                    RuntimeArgument::Word(self.scratch(0)),
                    RuntimeArgument::Word(self.scratch(1)),
                    word(self, *width)?,
                    word(self, *height)?,
                    word(self, *srgb)?,
                ];
                self.call_runtime(SCREEN_SHOW_NAME, &call_arguments)?;
                let layout = layout.ok_or("`screen show` gives a `Result`")?;
                self.service_result(result, layout)
            }
            ScreenRequest::IsOpen
            | ScreenRequest::IsInBackground
            | ScreenRequest::IsKeyDown
            | ScreenRequest::WasKeyPressed => {
                let question = match request {
                    ScreenRequest::IsOpen => 0,
                    ScreenRequest::IsKeyDown => 1,
                    ScreenRequest::WasKeyPressed => 2,
                    _ => 3,
                };
                let key = match arguments {
                    [key] => word(self, *key)?,
                    _ => RuntimeArgument::Immediate(0),
                };
                self.call_runtime(
                    SCREEN_QUERY_NAME,
                    &[RuntimeArgument::Immediate(question), key],
                )?;
                self.store_runtime_result(result, Returned::Byte)
            }
            ScreenRequest::MouseX
            | ScreenRequest::MouseY
            | ScreenRequest::MouseWheel
            | ScreenRequest::MouseMovementX
            | ScreenRequest::MouseMovementY => {
                let question = match request {
                    ScreenRequest::MouseX => 0,
                    ScreenRequest::MouseY => 1,
                    ScreenRequest::MouseWheel => 2,
                    ScreenRequest::MouseMovementX => 3,
                    _ => 4,
                };
                self.call_runtime(SCREEN_MOUSE_NAME, &[RuntimeArgument::Immediate(question)])?;
                self.store_runtime_result(result, Returned::Float32)
            }
            ScreenRequest::GamepadConnected
            | ScreenRequest::GamepadButtonDown
            | ScreenRequest::GamepadButtonPressed => {
                let question = match request {
                    ScreenRequest::GamepadConnected => 0,
                    ScreenRequest::GamepadButtonDown => 1,
                    _ => 2,
                };
                let (player, button) = match arguments {
                    [player] => (word(self, *player)?, RuntimeArgument::Immediate(0)),
                    [player, button] => (word(self, *player)?, word(self, *button)?),
                    _ => return Err("`screen gamepad` with wrong values".to_string()),
                };
                self.call_runtime(
                    GAMEPAD_QUERY_NAME,
                    &[RuntimeArgument::Immediate(question), player, button],
                )?;
                self.store_runtime_result(result, Returned::Byte)
            }
            ScreenRequest::GamepadAxis => {
                let [player, axis] = arguments else {
                    return Err("`screen gamepad_axis` takes two values".to_string());
                };
                let call_arguments = [word(self, *player)?, word(self, *axis)?];
                self.call_runtime(GAMEPAD_AXIS_NAME, &call_arguments)?;
                self.store_runtime_result(result, Returned::Float32)
            }
            ScreenRequest::GamepadVibrate => {
                let [player, low, high] = arguments else {
                    return Err("`screen gamepad_vibrate` takes three values".to_string());
                };
                let call_arguments = [
                    word(self, *player)?,
                    self.value_argument(*low)?,
                    self.value_argument(*high)?,
                ];
                self.call_runtime(GAMEPAD_VIBRATE_NAME, &call_arguments)
            }
            ScreenRequest::TypedText => {
                let storage = self.storage(result)?;
                self.call_runtime(SCREEN_TYPED_TEXT_NAME, &[RuntimeArgument::Address(storage)])?;
                self.set_home_to_storage(result)
            }
            ScreenRequest::CaptureMouse => {
                let [captured] = arguments else {
                    return Err("`screen capture_mouse` takes one value".to_string());
                };
                let call_arguments = [RuntimeArgument::Immediate(4), word(self, *captured)?];
                self.call_runtime(SCREEN_QUERY_NAME, &call_arguments)
            }
            ScreenRequest::Close => self.call_runtime(SCREEN_CLOSE_NAME, &[]),
        }
    }

    fn audio(
        &mut self,
        result: ValueId,
        request: AudioRequest,
        arguments: &[ValueId],
        layout: Option<EnumId>,
    ) -> GenerationResult<()> {
        match (request, arguments) {
            (AudioRequest::Open, [rate]) => {
                let argument = self.word_argument(*rate)?;
                self.call_runtime(AUDIO_OPEN_NAME, &[argument])?;
                let layout = layout.ok_or("`audio open` gives a `Result`")?;
                self.service_result(result, layout)
            }
            (AudioRequest::FramesWanted, []) => {
                self.call_runtime(AUDIO_FRAMES_WANTED_NAME, &[])?;
                self.store_runtime_result(result, Returned::Quad)
            }
            (AudioRequest::Write, [samples]) => {
                self.text_parts_to_scratch(&[*samples])?;
                let call_arguments = [
                    RuntimeArgument::Word(self.scratch(0)),
                    RuntimeArgument::Word(self.scratch(1)),
                ];
                self.call_runtime(AUDIO_WRITE_NAME, &call_arguments)?;
                self.store_runtime_result(result, Returned::Quad)
            }
            (AudioRequest::IsOpen, []) => {
                self.call_runtime(AUDIO_IS_OPEN_NAME, &[])?;
                self.store_runtime_result(result, Returned::Byte)
            }
            (AudioRequest::Close, []) => self.call_runtime(AUDIO_CLOSE_NAME, &[]),
            _ => Err(format!("`audio {}` with wrong values", request.name())),
        }
    }

    fn network(
        &mut self,
        result: ValueId,
        request: NetworkRequest,
        arguments: &[ValueId],
    ) -> GenerationResult<()> {
        if let Some(number) = request.tcp_number() {
            return self.tcp(result, request, number, arguments);
        }
        let word = |generator: &Self, value: ValueId| -> GenerationResult<RuntimeArgument> {
            generator.word_argument(value)
        };
        let (name, call_arguments) = match (request, arguments) {
            (NetworkRequest::UdpOpen, [port]) => (NETWORK_UDP_OPEN_NAME, vec![word(self, *port)?]),
            (NetworkRequest::UdpPort, [socket]) => {
                (NETWORK_UDP_PORT_NAME, vec![word(self, *socket)?])
            }
            (NetworkRequest::UdpSend, [socket, high, low, port, bytes]) => {
                self.text_parts_to_scratch(&[*bytes])?;
                (
                    NETWORK_UDP_SEND_NAME,
                    vec![
                        word(self, *socket)?,
                        word(self, *high)?,
                        word(self, *low)?,
                        word(self, *port)?,
                        RuntimeArgument::Word(self.scratch(0)),
                        RuntimeArgument::Word(self.scratch(1)),
                    ],
                )
            }
            (NetworkRequest::UdpReceive, [socket, buffer]) => {
                self.text_parts_to_scratch(&[*buffer])?;
                (
                    NETWORK_UDP_RECEIVE_NAME,
                    vec![
                        word(self, *socket)?,
                        RuntimeArgument::Word(self.scratch(0)),
                        RuntimeArgument::Word(self.scratch(1)),
                    ],
                )
            }
            (NetworkRequest::UdpSender, [part]) => {
                (NETWORK_UDP_SENDER_NAME, vec![word(self, *part)?])
            }
            (NetworkRequest::UdpClose, [socket]) => {
                let argument = word(self, *socket)?;
                return self.call_runtime(NETWORK_UDP_CLOSE_NAME, &[argument]);
            }
            (NetworkRequest::Resolve, [name]) => {
                self.text_parts_to_scratch(&[*name])?;
                (
                    NETWORK_RESOLVE_NAME,
                    vec![
                        RuntimeArgument::Word(self.scratch(0)),
                        RuntimeArgument::Word(self.scratch(1)),
                    ],
                )
            }
            (NetworkRequest::ResolvedAddress, [number, part]) => (
                NETWORK_RESOLVED_ADDRESS_NAME,
                vec![word(self, *number)?, word(self, *part)?],
            ),
            _ => return Err(format!("`network {}` with wrong values", request.name())),
        };
        self.call_runtime(name, &call_arguments)?;
        self.store_runtime_result(result, Returned::Quad)
    }

    /// TCP: одна функция среды — номер запроса, сокет (кроме `TcpListen` и `TcpConnect`),
    /// до трёх чисел (без знака, до 64 бит), массив байтов — адресом и длиной.
    fn tcp(
        &mut self,
        result: ValueId,
        request: NetworkRequest,
        number: u32,
        arguments: &[ValueId],
    ) -> GenerationResult<()> {
        let area = self.operation_area();
        // Числа — в область операции по порядку (без знака), байты — в рабочие ячейки 0–1.
        let mut numbers = Vec::new();
        for number in 0..2 {
            let slot = self.scratch(number);
            self.assembler.store_immediate(Width::Quad, slot, 0);
        }
        for argument in arguments {
            if matches!(self.function.value_type(*argument), IrType::Array(_)) {
                self.text_parts_to_scratch(&[*argument])?;
                continue;
            }
            self.load(Register::Rax, *argument)?;
            match self.classes[argument.0] {
                ValueClass::Integer(integer) if integer.bits < 64 => {
                    let width = Width::of_bits(integer.bits).expect("checked in class_of");
                    self.assembler
                        .zero_extend(width, Register::Rax, Register::Rax);
                }
                _ => {}
            }
            let slot = area.offset(8 * numbers.len() as i32);
            self.assembler.store(Width::Quad, slot, Register::Rax);
            numbers.push(RuntimeArgument::Word(slot));
        }
        let (handle, rest) = match request {
            NetworkRequest::TcpListen | NetworkRequest::TcpConnect => {
                (RuntimeArgument::Immediate(0), &numbers[..])
            }
            _ => match numbers.split_first() {
                Some((handle, rest)) => (*handle, rest),
                None => return Err(format!("`network {}` without a socket", request.name())),
            },
        };
        let value = |position: usize| {
            rest.get(position)
                .copied()
                .unwrap_or(RuntimeArgument::Immediate(0))
        };
        let call_arguments = [
            RuntimeArgument::Immediate(i64::from(number)),
            handle,
            value(0),
            value(1),
            value(2),
            RuntimeArgument::Word(self.scratch(0)),
            RuntimeArgument::Word(self.scratch(1)),
        ];
        self.call_runtime(NETWORK_TCP_NAME, &call_arguments)?;
        if request == NetworkRequest::TcpClose {
            return Ok(());
        }
        self.store_runtime_result(result, Returned::Quad)
    }

    /// Таблица адресов аргументов ядра или рисования (в области операции): составное и
    /// указатель — само значение (адрес), остальное — адрес его ячейки (младшие байты ячейки —
    /// это и есть значение своего типа).
    fn argument_table(&mut self, arguments: &[ValueId]) -> GenerationResult<Memory> {
        let table = self.operation_area();
        for (position, argument) in arguments.iter().enumerate() {
            let home = self.home(*argument)?;
            let is_address = self.classes[argument.0] == ValueClass::Composite
                || matches!(self.function.value_type(*argument), IrType::Pointer(_));
            if is_address {
                self.assembler.load(Width::Quad, Register::Rax, home);
            } else {
                self.assembler.load_address(Register::Rax, home);
            }
            self.assembler.store(
                Width::Quad,
                table.offset(8 * position as i32),
                Register::Rax,
            );
        }
        Ok(table)
    }

    /// `parallel`: для каждой задачи — переходник (по соглашению системы) и буфер её
    /// аргументов (по 16 байт: значение ячейки или вектор целиком); среда запускает задачи
    /// и ждёт все.
    fn parallel(&mut self, calls: &[ParallelCall]) -> GenerationResult<()> {
        let entries = self.operation_area();
        let mut buffer = entries.offset(16 * calls.len() as i32);
        for (index, call) in calls.iter().enumerate() {
            let thunk = self.program.task_thunk(call.function);
            let entry = entries.offset(16 * index as i32);
            self.assembler
                .load_address(Register::Rax, Memory::symbol(thunk, 0));
            self.assembler.store(Width::Quad, entry, Register::Rax);
            self.assembler.load_address(Register::Rax, buffer);
            self.assembler
                .store(Width::Quad, entry.offset(8), Register::Rax);
            for argument in &call.arguments {
                match self.classes[argument.0] {
                    ValueClass::Unit => continue,
                    ValueClass::Vector(_) => {
                        self.load_vector_value(VectorRegister(0), *argument)?;
                        self.assembler.store_vector(buffer, VectorRegister(0));
                    }
                    _ => {
                        self.load(Register::Rax, *argument)?;
                        self.assembler.store(Width::Quad, buffer, Register::Rax);
                    }
                }
                buffer = buffer.offset(16);
            }
        }
        let arguments = [
            RuntimeArgument::Address(entries),
            RuntimeArgument::Immediate(calls.len() as i64),
        ];
        self.call_runtime(RUN_PARALLEL_NAME, &arguments)
    }
}

/// Номер изменения файла для среды.
fn change_number(change: FileChange) -> i8 {
    change.number()
}
