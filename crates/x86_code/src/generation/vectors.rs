//! Векторы `float32` (2–4 числа): в регистре SIMD или в 16-байтной ячейке, числа подряд,
//! лишние места — нули. Действия над всем вектором — одной командой AVX; особые правила
//! (NaN у `Minimum`, округления) — по одному числу в памяти: вектор из регистра на время
//! кладётся в свою запасную ячейку. Отдельные места вектора в регистре читаются и пишутся
//! прямо там (`vinsertps`).

use intermediate_representation::{BinaryOperator, Comparison, MathFunction, Operation, ValueId};
use runtime_interface::PRINT_VECTOR_NAME;

use super::GenerationResult;
use super::function::{FunctionGenerator, RuntimeArgument};
use crate::encoding::{
    ArithmeticOperation, Condition, FloatKind, FloatOperation, Memory, Register, Rounding,
    VectorLocation, VectorRegister, Width,
};

const XMM0: VectorRegister = VectorRegister(0);
const XMM1: VectorRegister = VectorRegister(1);

impl FunctionGenerator<'_> {
    pub(super) fn generate_vector_operation(
        &mut self,
        result: ValueId,
        operation: &Operation,
    ) -> GenerationResult<bool> {
        match operation {
            Operation::MakeVector { .. } if self.vector_constants.contains_key(&result) => {
                // Одни константы: одним чтением из таблицы функции.
                let (label, _) = self.vector_constants[&result];
                let register = self.vector_register_of(result).unwrap_or(XMM0);
                self.assembler.load_vector(register, Memory::label(label));
                self.store_vector_value(result, register)?;
            }
            Operation::MakeVector { lanes } => {
                // В регистре (свой или `xmm0`, потом — в ячейку одной записью: чтение 16
                // байтов после записей по 4 ждало бы их): первое число с нулями в остальных
                // местах, потом по месту (`vinsertps`).
                {
                    let register = self.vector_register_of(result).unwrap_or(XMM0);
                    for (index, lane) in lanes.iter().enumerate() {
                        let source = self.float32_register(*lane, XMM1)?;
                        let (base, zeroed) = if index == 0 {
                            (source, 0b1110)
                        } else {
                            (register, 0)
                        };
                        self.assembler.insert_float_lane(
                            register,
                            base,
                            source,
                            0,
                            index as u8,
                            zeroed,
                        );
                    }
                    if lanes.is_empty() {
                        self.assembler.zero_vector(register);
                    }
                    self.store_vector_value(result, register)?;
                }
            }
            Operation::VectorLane { vector, lane } => {
                let lane = *lane as u8;
                match (
                    self.vector_register_of(result),
                    self.vector_register_of(*vector),
                ) {
                    // Место — в младшее, остальные — нули (основа — сам вектор: команда не
                    // ждёт прежнего значения `target`).
                    (Some(target), Some(source)) => {
                        self.assembler
                            .insert_float_lane(target, source, source, lane, 0, 0b1110);
                    }
                    (Some(target), None) => {
                        let home = self.home(*vector)?;
                        self.assembler.load_float(
                            FloatKind::Single,
                            target,
                            home.offset(4 * i32::from(lane)),
                        );
                    }
                    (None, Some(source)) => {
                        self.assembler
                            .insert_float_lane(XMM0, source, source, lane, 0, 0b1110);
                        self.assembler
                            .move_from_vector(Width::Double, Register::Rax, XMM0);
                        self.store(result, Register::Rax)?;
                    }
                    (None, None) => {
                        let home = self.home(*vector)?;
                        self.assembler.zero_extend(
                            Width::Double,
                            Register::Rax,
                            home.offset(4 * i32::from(lane)),
                        );
                        self.store(result, Register::Rax)?;
                    }
                }
            }
            Operation::ReplaceVectorLane {
                vector,
                lane,
                value,
            } => {
                let register = self.vector_register_of(result).unwrap_or(XMM0);
                let base = match self.vector_register_of(*vector) {
                    Some(source) => source,
                    None => {
                        self.load_vector_value(XMM0, *vector)?;
                        XMM0
                    }
                };
                let source = self.float32_register(*value, XMM1)?;
                self.assembler
                    .insert_float_lane(register, base, source, 0, *lane as u8, 0);
                self.store_vector_value(result, register)?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    // ----- Где вектор -----

    /// Число `float32` в регистре SIMD: его собственный или `scratch` (туда оно грузится).
    fn float32_register(
        &mut self,
        value: ValueId,
        scratch: VectorRegister,
    ) -> GenerationResult<VectorRegister> {
        if let Some(register) = self.vector_register_of(value) {
            return Ok(register);
        }
        self.load(Register::Rax, value)?;
        self.assembler
            .move_to_vector(Width::Double, scratch, Register::Rax);
        Ok(scratch)
    }

    /// Вектор целиком — в регистр SIMD.
    pub(super) fn load_vector_value(
        &mut self,
        register: VectorRegister,
        value: ValueId,
    ) -> GenerationResult<()> {
        match self.vector_register_of(value) {
            Some(source) if source != register => self.assembler.move_vector(register, source),
            Some(_) => {}
            None => {
                let home = self.home(value)?;
                self.assembler.load_vector(register, home);
            }
        }
        Ok(())
    }

    /// Вектор целиком из регистра SIMD — в значение.
    pub(super) fn store_vector_value(
        &mut self,
        value: ValueId,
        register: VectorRegister,
    ) -> GenerationResult<()> {
        match self.vector_register_of(value) {
            Some(destination) if destination != register => {
                self.assembler.move_vector(destination, register);
            }
            Some(_) => {}
            None => {
                let home = self.home(value)?;
                self.assembler.store_vector(home, register);
            }
        }
        Ok(())
    }

    /// Вектор в памяти для чтения по местам: ячейка или, если вектор в регистре, — его
    /// запасная ячейка (туда он сначала кладётся).
    pub(super) fn vector_source(&mut self, value: ValueId) -> GenerationResult<Memory> {
        let spill = self.spill_slot(value)?;
        if let Some(register) = self.vector_register_of(value) {
            self.assembler.store_vector(spill, register);
        }
        Ok(spill)
    }

    /// Куда писать вектор по местам; потом — `commit_vector`.
    fn vector_destination(&self, value: ValueId) -> GenerationResult<Memory> {
        self.spill_slot(value)
    }

    /// Вектор, записанный по местам, — в его регистр (если он в регистре).
    fn commit_vector(&mut self, value: ValueId) -> GenerationResult<()> {
        if let Some(register) = self.vector_register_of(value) {
            let spill = self.spill_slot(value)?;
            self.assembler.load_vector(register, spill);
        }
        Ok(())
    }

    /// Вектор как операнд команды: регистр или ячейка.
    fn vector_operand(&self, value: ValueId) -> GenerationResult<VectorLocation> {
        Ok(match self.vector_register_of(value) {
            Some(register) => VectorLocation::Register(register),
            None => VectorLocation::Memory(self.home(value)?),
        })
    }

    // ----- Действия -----

    /// `-v`: смена знакового бита каждого места.
    pub(super) fn vector_negate(
        &mut self,
        result: ValueId,
        operand: ValueId,
    ) -> GenerationResult<()> {
        self.vector_by_bits(result, operand, ArithmeticOperation::Xor, i32::MIN)
    }

    /// Каждое место вектора `operand` с числом `mask` по битам (`xor` — смена знака, `and` —
    /// модуль).
    fn vector_by_bits(
        &mut self,
        result: ValueId,
        operand: ValueId,
        operation: ArithmeticOperation,
        mask: i32,
    ) -> GenerationResult<()> {
        self.load_vector_value(XMM0, operand)?;
        let home = self.vector_destination(result)?;
        self.assembler.store_vector(home, XMM0);
        for lane in 0..4 {
            self.assembler.arithmetic_immediate(
                operation,
                Width::Double,
                home.offset(4 * lane),
                mask,
            );
        }
        self.commit_vector(result)
    }

    /// `+ − × /` векторов — одной командой над всеми местами.
    pub(super) fn vector_binary(
        &mut self,
        result: ValueId,
        operator: BinaryOperator,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<()> {
        let operation = match operator {
            BinaryOperator::Add => FloatOperation::Add,
            BinaryOperator::Subtract => FloatOperation::Subtract,
            BinaryOperator::Multiply => FloatOperation::Multiply,
            BinaryOperator::Divide => FloatOperation::Divide,
            other => return Err(format!("`{other:?}` of vectors")),
        };
        // Три операнда AVX: прямо из регистров значений в регистр результата.
        let destination = self.vector_register_of(result).unwrap_or(XMM0);
        let left = match self.vector_register_of(left) {
            Some(register) => register,
            None => {
                self.load_vector_value(XMM0, left)?;
                XMM0
            }
        };
        let right = self.vector_operand(right)?;
        self.assembler.float_operation(
            operation,
            FloatKind::PackedSingle,
            destination,
            left,
            right,
        );
        self.store_vector_value(result, destination)
    }

    /// Векторы равны, когда равны все их числа (лишние места не смотрятся); `NaN` не равен
    /// ничему.
    pub(super) fn vector_compare(
        &mut self,
        result: ValueId,
        comparison: Comparison,
        lanes: u8,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<()> {
        if !matches!(comparison, Comparison::Equal | Comparison::NotEqual) {
            return Err("ordering vectors".to_string());
        }
        let left = self.vector_source(left)?;
        let right = self.vector_source(right)?;
        self.assembler.move_immediate(Register::Rdx, 1);
        for lane in 0..i32::from(lanes) {
            self.assembler
                .load_float(FloatKind::Single, XMM0, left.offset(4 * lane));
            self.assembler
                .load_float(FloatKind::Single, XMM1, right.offset(4 * lane));
            self.assembler.compare_floats(FloatKind::Single, XMM0, XMM1);
            self.assembler
                .set_condition_to_register(Condition::Equal, Register::Rax);
            self.assembler
                .set_condition_to_register(Condition::NotParity, Register::Rcx);
            self.assembler.arithmetic(
                ArithmeticOperation::And,
                Width::Byte,
                Register::Rdx,
                Register::Rax,
            );
            self.assembler.arithmetic(
                ArithmeticOperation::And,
                Width::Byte,
                Register::Rdx,
                Register::Rcx,
            );
        }
        if comparison == Comparison::NotEqual {
            self.assembler.arithmetic_immediate(
                ArithmeticOperation::Xor,
                Width::Byte,
                Register::Rdx,
                1,
            );
        }
        self.assembler
            .zero_extend(Width::Byte, Register::Rax, Register::Rdx);
        self.store(result, Register::Rax)
    }

    pub(super) fn vector_math(
        &mut self,
        result: ValueId,
        function: MathFunction,
        lanes: u8,
        first: ValueId,
        second: Option<ValueId>,
    ) -> GenerationResult<()> {
        let need_second =
            || second.ok_or_else(|| format!("`{}` needs two values", function.name()));
        match function {
            MathFunction::Dot => {
                // Произведения, затем сумма по порядку мест: `((x·x′ + y·y′) + z·z′) + w·w′`.
                let source = self.vector_source(first)?;
                let other = self.vector_source(need_second()?)?;
                self.assembler.load_float(FloatKind::Single, XMM0, source);
                self.assembler.float_operation(
                    FloatOperation::Multiply,
                    FloatKind::Single,
                    XMM0,
                    XMM0,
                    other,
                );
                for lane in 1..i32::from(lanes) {
                    self.assembler
                        .load_float(FloatKind::Single, XMM1, source.offset(4 * lane));
                    self.assembler.float_operation(
                        FloatOperation::Multiply,
                        FloatKind::Single,
                        XMM1,
                        XMM1,
                        other.offset(4 * lane),
                    );
                    self.assembler.float_operation(
                        FloatOperation::Add,
                        FloatKind::Single,
                        XMM0,
                        XMM0,
                        XMM1,
                    );
                }
                self.store_float(FloatKind::Single, result, XMM0)
            }
            MathFunction::SquareRoot => {
                // У `vsqrtps` второй источник не используется (поле — `xmm0`, то есть 1111).
                let operand = self.vector_operand(first)?;
                self.assembler.float_operation(
                    FloatOperation::SquareRoot,
                    FloatKind::PackedSingle,
                    XMM0,
                    XMM0,
                    operand,
                );
                self.store_vector_value(result, XMM0)
            }
            MathFunction::Absolute => {
                self.vector_by_bits(result, first, ArithmeticOperation::And, i32::MAX)
            }
            MathFunction::Floor
            | MathFunction::Ceiling
            | MathFunction::Round
            | MathFunction::Truncate => {
                let rounding = match function {
                    MathFunction::Floor => Rounding::Down,
                    MathFunction::Ceiling => Rounding::Up,
                    MathFunction::Round => Rounding::Nearest,
                    _ => Rounding::TowardZero,
                };
                let source = self.vector_source(first)?;
                let destination = self.vector_destination(result)?;
                for lane in 0..4 {
                    self.assembler
                        .load_float(FloatKind::Single, XMM1, source.offset(4 * lane));
                    self.assembler
                        .round_float(FloatKind::Single, rounding, XMM0, XMM1);
                    self.assembler.store_float(
                        FloatKind::Single,
                        destination.offset(4 * lane),
                        XMM0,
                    );
                }
                self.commit_vector(result)
            }
            MathFunction::Minimum | MathFunction::Maximum => {
                let source = self.vector_source(first)?;
                let other = self.vector_source(need_second()?)?;
                let destination = self.vector_destination(result)?;
                for lane in 0..4 {
                    self.float_extreme(
                        function,
                        FloatKind::Single,
                        source.offset(4 * lane),
                        other.offset(4 * lane),
                        destination.offset(4 * lane),
                    );
                }
                self.commit_vector(result)
            }
            _ => Err(format!("`{}` of vectors", function.name())),
        }
    }

    /// Выбор вектора по условию.
    pub(super) fn select_vector(
        &mut self,
        result: ValueId,
        condition: ValueId,
        if_true: ValueId,
        if_false: ValueId,
    ) -> GenerationResult<()> {
        let done = self.assembler.new_label();
        self.load_vector_value(XMM0, if_false)?;
        self.test_boolean(condition)?;
        self.assembler.jump_if(Condition::Equal, done);
        self.load_vector_value(XMM0, if_true)?;
        self.assembler.bind(done);
        self.store_vector_value(result, XMM0)
    }

    /// Вектор в память: `vector2` — 8 байт, `vector3` и `vector4` — 16.
    pub(super) fn write_vector_to_memory(
        &mut self,
        destination: Memory,
        value: ValueId,
        lanes: u8,
    ) -> GenerationResult<()> {
        let source = match self.vector_register_of(value) {
            Some(register) => register,
            None => {
                self.load_vector_value(XMM0, value)?;
                XMM0
            }
        };
        match lanes {
            2 => self
                .assembler
                .store_float(FloatKind::Double, destination, source),
            // `vector3` — 12 байт: хвост может быть следующим полем структуры (std430).
            3 => {
                self.assembler
                    .store_float(FloatKind::Double, destination, source);
                self.assembler
                    .extract_float_lane_to_memory(destination.offset(8), source, 2);
            }
            _ => self.assembler.store_vector(destination, source),
        }
        Ok(())
    }

    /// Вектор из памяти (у `vector2` и `vector3` старшие места — нули: у `vector3` за
    /// 12 байтами может лежать другое поле).
    pub(super) fn read_vector_from_memory(
        &mut self,
        result: ValueId,
        source: Memory,
        lanes: u8,
    ) -> GenerationResult<()> {
        let destination = self.vector_register_of(result).unwrap_or(XMM0);
        match lanes {
            2 => self
                .assembler
                .load_float(FloatKind::Double, destination, source),
            3 => {
                self.assembler
                    .load_float(FloatKind::Double, destination, source);
                self.assembler.insert_float_lane_from_memory(
                    destination,
                    destination,
                    source.offset(8),
                    2,
                    0,
                );
            }
            _ => self.assembler.load_vector(destination, source),
        }
        self.store_vector_value(result, destination)
    }

    /// `Console.Print` вектора: число мест (и знаков после запятой) и четыре числа как
    /// `float64`.
    pub(super) fn print_vector(
        &mut self,
        value: ValueId,
        lanes: u8,
        digits_code: i64,
    ) -> GenerationResult<()> {
        let home = self.vector_source(value)?;
        for lane in 0..4 {
            self.assembler
                .load_float(FloatKind::Single, XMM0, home.offset(4 * lane));
            self.assembler.convert_float(FloatKind::Single, XMM0, XMM0);
            let slot = self.scratch(lane);
            self.assembler.store_float(FloatKind::Double, slot, XMM0);
        }
        let mut arguments = vec![RuntimeArgument::Immediate(
            i64::from(lanes) | digits_code << 8,
        )];
        for lane in 0..4 {
            arguments.push(RuntimeArgument::Float64(self.scratch(lane)));
        }
        self.call_runtime(PRINT_VECTOR_NAME, &arguments)
    }
}
