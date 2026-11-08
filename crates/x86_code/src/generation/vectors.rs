//! Векторы `float32` (2–4 числа): ячейка — 16 байт, числа подряд, лишние места — нули.
//! Действия над всем вектором — одной командой AVX; особые правила (NaN у `Minimum`,
//! округления) — по одному месту, теми же командами, что у одного числа.

use intermediate_representation::{BinaryOperator, Comparison, MathFunction, Operation, ValueId};
use runtime_interface::PRINT_VECTOR_NAME;

use super::GenerationResult;
use super::function::{FunctionGenerator, RuntimeArgument};
use crate::encoding::{
    ArithmeticOperation, Condition, FloatKind, FloatOperation, Memory, Register, Rounding,
    VectorRegister, Width,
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
            Operation::MakeVector { lanes } => {
                let home = self.home(result)?;
                self.assembler.store_immediate(Width::Quad, home, 0);
                self.assembler
                    .store_immediate(Width::Quad, home.offset(8), 0);
                for (index, lane) in lanes.iter().enumerate() {
                    self.load(Register::Rax, *lane)?;
                    self.assembler.store(
                        Width::Double,
                        home.offset(4 * index as i32),
                        Register::Rax,
                    );
                }
            }
            Operation::VectorLane { vector, lane } => {
                let home = self.home(*vector)?;
                self.assembler.zero_extend(
                    Width::Double,
                    Register::Rax,
                    home.offset(4 * *lane as i32),
                );
                self.store(result, Register::Rax)?;
            }
            Operation::ReplaceVectorLane {
                vector,
                lane,
                value,
            } => {
                self.copy_vector(result, *vector)?;
                self.load(Register::Rax, *value)?;
                let home = self.home(result)?;
                self.assembler
                    .store(Width::Double, home.offset(4 * *lane as i32), Register::Rax);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Копия вектора в ячейку `result`.
    fn copy_vector(&mut self, result: ValueId, source: ValueId) -> GenerationResult<()> {
        let source = self.home(source)?;
        self.assembler.load_vector(XMM0, source);
        let home = self.home(result)?;
        self.assembler.store_vector(home, XMM0);
        Ok(())
    }

    /// `-v`: смена знакового бита каждого места.
    pub(super) fn vector_negate(
        &mut self,
        result: ValueId,
        operand: ValueId,
    ) -> GenerationResult<()> {
        self.copy_vector(result, operand)?;
        let home = self.home(result)?;
        for lane in 0..4 {
            self.assembler.arithmetic_immediate(
                ArithmeticOperation::Xor,
                Width::Double,
                home.offset(4 * lane),
                i32::MIN,
            );
        }
        Ok(())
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
        let left = self.home(left)?;
        self.assembler.load_vector(XMM0, left);
        let right = self.home(right)?;
        self.assembler
            .float_operation(operation, FloatKind::PackedSingle, XMM0, XMM0, right);
        let home = self.home(result)?;
        self.assembler.store_vector(home, XMM0);
        Ok(())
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
        let (left, right) = (self.home(left)?, self.home(right)?);
        self.assembler.move_immediate(Register::Rdx, 1);
        for lane in 0..i32::from(lanes) {
            self.assembler
                .load_float(FloatKind::Single, XMM0, left.offset(4 * lane));
            self.assembler
                .load_float(FloatKind::Single, XMM1, right.offset(4 * lane));
            self.assembler.compare_floats(FloatKind::Single, XMM0, XMM1);
            self.assembler
                .set_condition(Condition::Equal, Register::Rax);
            self.assembler
                .set_condition(Condition::NotParity, Register::Rcx);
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
        let source = self.home(first)?;
        let other = match second {
            Some(second) => Some(self.home(second)?),
            None => None,
        };
        let need_other = || other.ok_or_else(|| format!("`{}` needs two values", function.name()));
        if function == MathFunction::Dot {
            // Произведения, затем сумма по порядку мест: `((x·x′ + y·y′) + z·z′) + w·w′`.
            let other = need_other()?;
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
            return self.store_float(FloatKind::Single, result, XMM0);
        }
        let destination = self.home(result)?;
        match function {
            MathFunction::SquareRoot => {
                // У `vsqrtps` второй источник не используется (поле — `xmm0`, то есть 1111).
                self.assembler.float_operation(
                    FloatOperation::SquareRoot,
                    FloatKind::PackedSingle,
                    XMM0,
                    XMM0,
                    source,
                );
                self.assembler.store_vector(destination, XMM0);
            }
            MathFunction::Absolute => {
                self.copy_vector(result, first)?;
                for lane in 0..4 {
                    self.assembler.arithmetic_immediate(
                        ArithmeticOperation::And,
                        Width::Double,
                        destination.offset(4 * lane),
                        i32::MAX,
                    );
                }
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
            }
            MathFunction::Minimum | MathFunction::Maximum => {
                let other = need_other()?;
                for lane in 0..4 {
                    self.float_extreme(
                        function,
                        FloatKind::Single,
                        source.offset(4 * lane),
                        other.offset(4 * lane),
                        destination.offset(4 * lane),
                    );
                }
            }
            _ => return Err(format!("`{}` of vectors", function.name())),
        }
        Ok(())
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
        let if_false = self.home(if_false)?;
        self.assembler.load_vector(XMM0, if_false);
        let condition = self.home(condition)?;
        self.assembler.arithmetic_immediate(
            ArithmeticOperation::Compare,
            Width::Byte,
            condition,
            0,
        );
        self.assembler.jump_if(Condition::Equal, done);
        let if_true = self.home(if_true)?;
        self.assembler.load_vector(XMM0, if_true);
        self.assembler.bind(done);
        let home = self.home(result)?;
        self.assembler.store_vector(home, XMM0);
        Ok(())
    }

    /// Вектор в память: `vector2` — 8 байт, `vector3` и `vector4` — 16.
    pub(super) fn write_vector_to_memory(
        &mut self,
        destination: Memory,
        value: ValueId,
        lanes: u8,
    ) -> GenerationResult<()> {
        let home = self.home(value)?;
        self.assembler.load_vector(XMM0, home);
        if lanes == 2 {
            self.assembler
                .store_float(FloatKind::Double, destination, XMM0);
        } else {
            self.assembler.store_vector(destination, XMM0);
        }
        Ok(())
    }

    /// Вектор из памяти (у `vector2` старшие места — нули).
    pub(super) fn read_vector_from_memory(
        &mut self,
        result: ValueId,
        source: Memory,
        lanes: u8,
    ) -> GenerationResult<()> {
        if lanes == 2 {
            self.assembler.load_float(FloatKind::Double, XMM0, source);
        } else {
            self.assembler.load_vector(XMM0, source);
        }
        let home = self.home(result)?;
        self.assembler.store_vector(home, XMM0);
        Ok(())
    }

    /// `Console.Print` вектора: число мест (и знаков после запятой) и четыре числа как
    /// `float64`.
    pub(super) fn print_vector(
        &mut self,
        value: ValueId,
        lanes: u8,
        digits_code: i64,
    ) -> GenerationResult<()> {
        let home = self.home(value)?;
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
