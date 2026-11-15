//! Числа: константы, арифметика, сравнения, математика и преобразования.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, ConversionMode, EnumId, IntegerType,
    IrType, MathFunction, Operation, UnaryOperator, ValueId,
};
use runtime_interface::{FLOAT32_REMAINDER_NAME, FLOAT64_REMAINDER_NAME, RuntimeTrap};

use super::function::FunctionGenerator;
use super::{GenerationResult, ValueClass};
use crate::encoding::{
    ArithmeticOperation, Condition, FloatKind, FloatOperation, Location, Memory, Register,
    Rounding, Scale, ShiftOperation, UnaryOperation, VectorRegister, Width,
};

const XMM0: VectorRegister = VectorRegister(0);
const XMM1: VectorRegister = VectorRegister(1);
const XMM2: VectorRegister = VectorRegister(2);
const XMM3: VectorRegister = VectorRegister(3);

/// Вид команды для `float32` или `float64`.
fn float_kind(class: ValueClass) -> GenerationResult<FloatKind> {
    match class {
        ValueClass::Float32 => Ok(FloatKind::Single),
        ValueClass::Float64 => Ok(FloatKind::Double),
        other => Err(format!("{other:?} is not a float")),
    }
}

impl FunctionGenerator<'_> {
    pub(super) fn generate_constant(
        &mut self,
        result: ValueId,
        constant: &Constant,
    ) -> GenerationResult<()> {
        let bits: i64 = match (constant, self.classes[result.0]) {
            (Constant::Unit, _) | (_, ValueClass::Unit) => return Ok(()),
            (Constant::Text(text), _) => return self.generate_text_constant(result, text),
            (Constant::Boolean(value), _) => i64::from(*value),
            (Constant::Integer(value), ValueClass::Integer(integer)) => {
                // В ячейке — 64 бита, расширенные по типу; `u64` больше `i64::MAX` — те же биты.
                let wrapped = integer.wrap(*value);
                if integer.bits == 64 && !integer.is_signed {
                    wrapped as u64 as i64
                } else {
                    wrapped as i64
                }
            }
            (Constant::Float(value), ValueClass::Float32) => i64::from((*value as f32).to_bits()),
            (Constant::Float(value), ValueClass::Float64) => value.to_bits() as i64,
            (constant, class) => {
                return Err(format!("a constant {constant:?} of class {class:?}"));
            }
        };
        self.store_immediate_value(result, bits)
    }

    pub(super) fn generate_unary(
        &mut self,
        result: ValueId,
        operator: UnaryOperator,
        operand: ValueId,
    ) -> GenerationResult<()> {
        self.load(Register::Rax, operand)?;
        match (operator, self.classes[result.0]) {
            (UnaryOperator::Negate, ValueClass::Integer(integer)) => {
                if integer.is_signed {
                    self.assembler
                        .unary(UnaryOperation::Negate, Width::Quad, Register::Rax);
                    if integer.bits == 64 {
                        self.trap_if(Condition::Overflow, RuntimeTrap::Overflow);
                    } else {
                        self.check_fits(Register::Rax, integer);
                    }
                } else {
                    // `-x` без знака помещается, только если `x` — ноль.
                    self.assembler
                        .test(Width::Quad, Register::Rax, Register::Rax);
                    self.trap_if(Condition::NotEqual, RuntimeTrap::Overflow);
                }
            }
            // Смена знака дробного — смена его старшего бита.
            (UnaryOperator::Negate, ValueClass::Float32) => {
                self.assembler.arithmetic_immediate(
                    ArithmeticOperation::Xor,
                    Width::Double,
                    Register::Rax,
                    i32::MIN,
                );
            }
            (UnaryOperator::Negate, ValueClass::Float64) => {
                self.assembler.move_immediate(Register::Rcx, i64::MIN);
                self.assembler.arithmetic(
                    ArithmeticOperation::Xor,
                    Width::Quad,
                    Register::Rax,
                    Register::Rcx,
                );
            }
            (UnaryOperator::Negate, ValueClass::Vector(_)) => {
                return self.vector_negate(result, operand);
            }
            (UnaryOperator::BitwiseNot, ValueClass::Integer(integer)) => {
                self.assembler
                    .unary(UnaryOperation::Not, Width::Quad, Register::Rax);
                self.normalize(Register::Rax, integer);
            }
            (UnaryOperator::LogicalNot, ValueClass::Boolean) => {
                self.assembler.arithmetic_immediate(
                    ArithmeticOperation::Xor,
                    Width::Double,
                    Register::Rax,
                    1,
                );
            }
            (operator, class) => {
                return Err(format!(
                    "`{operator:?}` of class {class:?} is not supported yet"
                ));
            }
        }
        self.store(result, Register::Rax)
    }

    /// Остановка «переполнение», если 64-битное число в регистре не помещается в тип
    /// (не равно расширению своих младших битов). Портит `r11`.
    pub(super) fn check_fits(&mut self, register: Register, integer: IntegerType) {
        self.compare_with_extension(register, integer);
        self.trap_if(Condition::NotEqual, RuntimeTrap::Overflow);
    }

    /// Флаги: «равно» — число в регистре помещается в тип. Портит `r11`.
    /// Сравнивает регистр с его расширением из младших битов типа (копия — в `rcx`: там, где
    /// это зовут, `rcx` уже не нужен; рабочие `rsi`, `rdi`, `r11` могут держать значения).
    fn compare_with_extension(&mut self, register: Register, integer: IntegerType) {
        self.assembler
            .move_register(Width::Quad, Register::Rcx, register);
        self.normalize(Register::Rcx, integer);
        self.assembler.arithmetic(
            ArithmeticOperation::Compare,
            Width::Quad,
            Register::Rcx,
            register,
        );
    }

    pub(super) fn generate_binary(
        &mut self,
        result: ValueId,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<()> {
        // `k·x + y`, где произведение нужно только этому сложению, — одной `lea`.
        if operator == BinaryOperator::Add && mode == ArithmeticMode::Wrapping {
            for (product, other) in [(left, right), (right, left)] {
                if let Some((multiplicand, scale)) = self.scaled[product.0] {
                    return self.generate_scaled_add(result, multiplicand, scale, other);
                }
            }
        }
        let integer = match self.classes[left.0] {
            ValueClass::Integer(integer) => integer,
            // `boolean` в побитовых действиях — целое из одного бита: те же команды.
            ValueClass::Boolean
                if matches!(
                    operator,
                    BinaryOperator::BitwiseAnd
                        | BinaryOperator::BitwiseOr
                        | BinaryOperator::BitwiseXor
                ) =>
            {
                IntegerType::UINT8
            }
            ValueClass::Float32 | ValueClass::Float64 => {
                return self.generate_float_binary(result, operator, left, right);
            }
            ValueClass::Vector(_) => {
                return self.vector_binary(result, operator, left, right);
            }
            class => {
                return Err(format!(
                    "arithmetic on class {class:?} is not supported yet"
                ));
            }
        };
        // Результат в регистре правого (оно на этой команде кончается): у перестановочного
        // действия — поменять операнды, чтобы считать прямо в этом регистре.
        let (left, right) = match self.register_of(result) {
            Some(register)
                if super::allocation::is_commutative(operator)
                    && self.register_of(right) == Some(register)
                    && self.register_of(left) != Some(register) =>
            {
                (right, left)
            }
            _ => (left, right),
        };
        if self.generate_constant_shift(result, operator, integer, left, right)?
            || self.generate_address_arithmetic(result, operator, mode, integer, left, right)?
            || self.generate_direct_binary(result, operator, mode, integer, left, right)?
            || self.generate_division_by_power_of_two(result, operator, integer, left, right)?
        {
            return Ok(());
        }
        self.load(Register::Rax, left)?;
        self.load(Register::Rcx, right)?;
        match operator {
            BinaryOperator::Add | BinaryOperator::Subtract | BinaryOperator::Multiply => {
                return self.generate_overflowing(result, operator, mode, integer);
            }
            BinaryOperator::Divide | BinaryOperator::Remainder => {
                self.generate_division(operator, integer);
            }
            BinaryOperator::BitwiseAnd | BinaryOperator::BitwiseOr | BinaryOperator::BitwiseXor => {
                let operation = match operator {
                    BinaryOperator::BitwiseAnd => ArithmeticOperation::And,
                    BinaryOperator::BitwiseOr => ArithmeticOperation::Or,
                    _ => ArithmeticOperation::Xor,
                };
                self.assembler
                    .arithmetic(operation, Width::Quad, Register::Rax, Register::Rcx);
            }
            BinaryOperator::ShiftLeft | BinaryOperator::ShiftRight => {
                // Величина сдвига — любое целое; отрицательная как число без знака огромна.
                self.assembler.arithmetic_immediate(
                    ArithmeticOperation::Compare,
                    Width::Quad,
                    Register::Rcx,
                    integer.bits as i32,
                );
                self.trap_if(Condition::AboveOrEqual, RuntimeTrap::ShiftTooLarge);
                let shift = match (operator, integer.is_signed) {
                    (BinaryOperator::ShiftLeft, _) => ShiftOperation::ShiftLeft,
                    (_, true) => ShiftOperation::ShiftRightArithmetic,
                    (_, false) => ShiftOperation::ShiftRightLogical,
                };
                self.assembler.shift(shift, Width::Quad, Register::Rax);
                self.normalize(Register::Rax, integer);
            }
        }
        self.store(result, Register::Rax)
    }

    /// Сдвиг на константу меньше ширины типа: проверять нечего, `shl r, n` прямо в регистре
    /// результата.
    fn generate_constant_shift(
        &mut self,
        result: ValueId,
        operator: BinaryOperator,
        integer: IntegerType,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<bool> {
        if !matches!(
            operator,
            BinaryOperator::ShiftLeft | BinaryOperator::ShiftRight
        ) {
            return Ok(false);
        }
        let Some(amount) = self.constant_of(right) else {
            return Ok(false);
        };
        if amount < 0 || amount >= i64::from(integer.bits) {
            return Ok(false);
        }
        let target = self.register_of(result).unwrap_or(Register::Rax);
        self.load(target, left)?;
        if amount > 0 {
            let shift = match (operator, integer.is_signed) {
                (BinaryOperator::ShiftLeft, _) => ShiftOperation::ShiftLeft,
                (_, true) => ShiftOperation::ShiftRightArithmetic,
                (_, false) => ShiftOperation::ShiftRightLogical,
            };
            self.assembler
                .shift_immediate(shift, Width::Quad, target, amount as u8);
            // Сдвиг вправо расширенного числа остаётся расширенным; влево — нет.
            if operator == BinaryOperator::ShiftLeft {
                self.normalize(target, integer);
            }
        }
        self.store(result, target)?;
        Ok(true)
    }

    /// `scale·multiplicand + other` одной `lea` (`scaled_products`).
    fn generate_scaled_add(
        &mut self,
        result: ValueId,
        multiplicand: ValueId,
        scale: u8,
        other: ValueId,
    ) -> GenerationResult<()> {
        let target = self.register_of(result).unwrap_or(Register::Rax);
        let index = match self.register_of(multiplicand) {
            Some(register) => register,
            None => {
                self.load(Register::Rcx, multiplicand)?;
                Register::Rcx
            }
        };
        let address = match (self.constant_of(other), self.register_of(other)) {
            // Только `2·x + c` (так решил `scaled_products`).
            (Some(bits), _) => Memory::indexed(index, index, Scale::One, bits as i32),
            (None, Some(base)) => {
                let scale = match scale {
                    2 => Scale::Two,
                    4 => Scale::Four,
                    _ => Scale::Eight,
                };
                Memory::indexed(base, index, scale, 0)
            }
            (None, None) => {
                self.load(Register::Rax, other)?;
                let scale = match scale {
                    2 => Scale::Two,
                    4 => Scale::Four,
                    _ => Scale::Eight,
                };
                Memory::indexed(Register::Rax, index, scale, 0)
            }
        };
        self.assembler.load_address(target, address);
        self.store(result, target)
    }

    /// 64-битное сложение, вычитание константы и умножение на 2, 3, 5 или 9 без проверки
    /// переполнения (`wrapping` или доказано, что его не будет) — одной `lea` в регистр
    /// результата, когда левое значение в другом регистре: `lea r, [a + b]`, `lea r, [a + 5]`,
    /// `lea r, [a + a×4]` вместо `mov r, a` и действия. Флагов `lea` не меняет.
    fn generate_address_arithmetic(
        &mut self,
        result: ValueId,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        integer: IntegerType,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<bool> {
        if mode != ArithmeticMode::Wrapping || integer.bits != 64 {
            return Ok(false);
        }
        let Some(target) = self.register_of(result) else {
            return Ok(false);
        };
        // Сложение перестановочно: основой берётся то значение, что в регистре.
        let (left, right) = match (self.register_of(left), self.register_of(right)) {
            (None, Some(_)) if operator == BinaryOperator::Add => (right, left),
            _ => (left, right),
        };
        let Some(base) = self.register_of(left) else {
            return Ok(false);
        };
        if base == target {
            // `add r, b` прямо на месте — уже одна команда.
            return Ok(false);
        }
        let offset = |bits: i64| i32::try_from(bits).ok();
        let address = match (operator, self.constant_of(right), self.register_of(right)) {
            (BinaryOperator::Add, Some(bits), _) => {
                offset(bits).map(|displacement| Memory::at(base, displacement))
            }
            (BinaryOperator::Add, None, Some(index)) => {
                Some(Memory::indexed(base, index, Scale::One, 0))
            }
            (BinaryOperator::Subtract, Some(bits), _) => bits
                .checked_neg()
                .and_then(offset)
                .map(|displacement| Memory::at(base, displacement)),
            (BinaryOperator::Multiply, Some(factor), _) => {
                let scale = match factor {
                    2 => Some(Scale::One),
                    3 => Some(Scale::Two),
                    5 => Some(Scale::Four),
                    9 => Some(Scale::Eight),
                    _ => None,
                };
                scale.map(|scale| Memory::indexed(base, base, scale, 0))
            }
            _ => None,
        };
        let Some(address) = address else {
            return Ok(false);
        };
        self.assembler.load_address(target, address);
        Ok(true)
    }

    /// Частые действия — прямо над регистром результата: `mov r, левое; add r, правое`
    /// (правое — числом, регистром или ячейкой), проверка переполнения — флагом или
    /// расширением. Ответ — получилось ли (иначе — общий путь через `rax` и `rcx`).
    fn generate_direct_binary(
        &mut self,
        result: ValueId,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        integer: IntegerType,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<bool> {
        let is_wide = integer.bits == 64;
        let operation = match operator {
            BinaryOperator::Add => ArithmeticOperation::Add,
            BinaryOperator::Subtract => ArithmeticOperation::Subtract,
            BinaryOperator::BitwiseAnd => ArithmeticOperation::And,
            BinaryOperator::BitwiseOr => ArithmeticOperation::Or,
            BinaryOperator::BitwiseXor => ArithmeticOperation::Xor,
            // На степень двойки без проверки (любое) и с проверкой (без знака 64 бита) —
            // сдвиг; остальное — `imul` (младшие биты у всех одни), кроме проверки без знака
            // 64 бит — там `mul` (общий путь).
            BinaryOperator::Multiply
                if (mode == ArithmeticMode::Wrapping
                    || (mode == ArithmeticMode::Checked && !integer.is_signed && is_wide))
                    && self
                        .constant_of(right)
                        .is_some_and(|bits| bits > 0 && (bits as u64).is_power_of_two()) =>
            {
                let shift = self.constant_of(right).unwrap_or(1).trailing_zeros() as u8;
                let target = self.register_of(result).unwrap_or(Register::Rax);
                self.load(target, left)?;
                if shift > 0 {
                    if mode == ArithmeticMode::Checked {
                        // Старшие `shift` битов должны быть нулями.
                        self.assembler
                            .move_register(Width::Quad, Register::Rcx, target);
                        self.assembler.shift_immediate(
                            ShiftOperation::ShiftRightLogical,
                            Width::Quad,
                            Register::Rcx,
                            64 - shift,
                        );
                        self.trap_if(Condition::NotEqual, RuntimeTrap::Overflow);
                    }
                    self.assembler.shift_immediate(
                        ShiftOperation::ShiftLeft,
                        Width::Quad,
                        target,
                        shift,
                    );
                }
                if mode == ArithmeticMode::Wrapping {
                    self.normalize(target, integer);
                }
                self.store(result, target)?;
                return Ok(true);
            }
            BinaryOperator::Multiply
                if integer.is_signed || !is_wide || mode == ArithmeticMode::Wrapping =>
            {
                ArithmeticOperation::Compare
            }
            _ => return Ok(false),
        };
        let is_bitwise = matches!(
            operator,
            BinaryOperator::BitwiseAnd | BinaryOperator::BitwiseOr | BinaryOperator::BitwiseXor
        );
        if !is_bitwise && !matches!(mode, ArithmeticMode::Checked | ArithmeticMode::Wrapping) {
            return Ok(false);
        }
        // Считать прямо в регистре результата, если правое значение не в нём же.
        let target = match self.register_of(result) {
            Some(register) if self.register_of(right) != Some(register) => register,
            _ => Register::Rax,
        };
        self.load(target, left)?;
        if operator == BinaryOperator::Multiply {
            match (self.constant_of(right), self.register_of(right)) {
                (Some(bits), _) => {
                    self.assembler.move_immediate(Register::Rcx, bits);
                    self.assembler.multiply(Width::Quad, target, Register::Rcx);
                }
                (None, Some(register)) => self.assembler.multiply(Width::Quad, target, register),
                (None, None) => {
                    let home = self.home(right)?;
                    self.assembler.multiply(Width::Quad, target, home);
                }
            }
        } else if integer.bits == 32 && !is_bitwise {
            // 32 бита: действие той же ширины ставит флаги переполнения самого типа, а
            // запись в 32-битный регистр обнуляет старшую половину (число без знака уже
            // расширено; со знаком — `movsxd`).
            self.apply_operand_with_width(operation, Width::Double, target, right)?;
            let overflow = match (operator, integer.is_signed) {
                (_, true) => Condition::Overflow,
                (_, false) => Condition::Below,
            };
            if mode == ArithmeticMode::Checked {
                self.trap_if(overflow, RuntimeTrap::Overflow);
            }
            if integer.is_signed {
                self.assembler.sign_extend(Width::Double, target, target);
            }
            self.store(result, target)?;
            return Ok(true);
        } else {
            self.apply_operand(operation, target, right)?;
        }
        if !is_bitwise {
            match mode {
                ArithmeticMode::Wrapping => self.normalize(target, integer),
                _ if is_wide => {
                    let overflow = match (operator, integer.is_signed) {
                        (BinaryOperator::Add | BinaryOperator::Subtract, false) => Condition::Below,
                        _ => Condition::Overflow,
                    };
                    self.trap_if(overflow, RuntimeTrap::Overflow);
                }
                _ => self.check_fits(target, integer),
            }
        }
        self.store(result, target)?;
        Ok(true)
    }

    /// `/` и `%` на константу-степень двойки — сдвигом и маской вместо медленного `div`
    /// (у чисел со знаком — с поправкой, чтобы частное округлялось к нулю, как у `idiv`).
    fn generate_division_by_power_of_two(
        &mut self,
        result: ValueId,
        operator: BinaryOperator,
        integer: IntegerType,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<bool> {
        if !matches!(operator, BinaryOperator::Divide | BinaryOperator::Remainder) {
            return Ok(false);
        }
        let Some(divisor) = self.constant_of(right) else {
            return Ok(false);
        };
        // У беззнакового `u64` больше `i64::MAX` биты отрицательны — такие не берём.
        if divisor <= 0 || !(divisor as u64).is_power_of_two() {
            return Ok(false);
        }
        let shift = divisor.trailing_zeros() as u8;
        let target = self.register_of(result).unwrap_or(Register::Rax);
        self.load(target, left)?;
        let mask = |generator: &mut Self, register: Register| match i32::try_from(divisor - 1) {
            Ok(short) => generator.assembler.arithmetic_immediate(
                ArithmeticOperation::And,
                Width::Quad,
                register,
                short,
            ),
            Err(_) => {
                generator
                    .assembler
                    .move_immediate(Register::R11, divisor - 1);
                generator.assembler.arithmetic(
                    ArithmeticOperation::And,
                    Width::Quad,
                    register,
                    Register::R11,
                );
            }
        };
        if !integer.is_signed {
            if operator == BinaryOperator::Divide {
                if shift > 0 {
                    self.assembler.shift_immediate(
                        ShiftOperation::ShiftRightLogical,
                        Width::Quad,
                        target,
                        shift,
                    );
                }
            } else {
                mask(self, target);
            }
            self.store(result, target)?;
            return Ok(true);
        }
        if shift == 0 {
            // Деление на 1 — само число, остаток — ноль.
            if operator == BinaryOperator::Remainder {
                self.assembler.move_immediate(target, 0);
            }
            self.store(result, target)?;
            return Ok(true);
        }
        // Поправка: у отрицательного прибавить делитель − 1 (знак → маска младших битов).
        self.assembler
            .move_register(Width::Quad, Register::Rcx, target);
        self.assembler.shift_immediate(
            ShiftOperation::ShiftRightArithmetic,
            Width::Quad,
            Register::Rcx,
            63,
        );
        self.assembler.shift_immediate(
            ShiftOperation::ShiftRightLogical,
            Width::Quad,
            Register::Rcx,
            64 - shift,
        );
        self.assembler
            .arithmetic(ArithmeticOperation::Add, Width::Quad, Register::Rcx, target);
        if operator == BinaryOperator::Divide {
            self.assembler.shift_immediate(
                ShiftOperation::ShiftRightArithmetic,
                Width::Quad,
                Register::Rcx,
                shift,
            );
            self.assembler
                .move_register(Width::Quad, target, Register::Rcx);
        } else {
            // Остаток = число − (число + поправка) с обнулёнными младшими битами.
            self.assembler.move_immediate(Register::R11, -divisor);
            self.assembler.arithmetic(
                ArithmeticOperation::And,
                Width::Quad,
                Register::Rcx,
                Register::R11,
            );
            self.assembler.arithmetic(
                ArithmeticOperation::Subtract,
                Width::Quad,
                target,
                Register::Rcx,
            );
        }
        self.store(result, target)?;
        Ok(true)
    }

    /// `+ − ×` над `rax` и `rcx` по режиму; результат — в ячейку `result`.
    fn generate_overflowing(
        &mut self,
        result: ValueId,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        integer: IntegerType,
    ) -> GenerationResult<()> {
        let is_wide = integer.bits == 64;
        let unsigned_wide_multiply =
            operator == BinaryOperator::Multiply && is_wide && !integer.is_signed;
        // Насыщение 64-битного: границу выбирают по знакам операндов — до действия.
        if mode == ArithmeticMode::Saturating && is_wide {
            self.saturation_bound_wide(operator, integer);
        }
        match operator {
            BinaryOperator::Add => self.assembler.arithmetic(
                ArithmeticOperation::Add,
                Width::Quad,
                Register::Rax,
                Register::Rcx,
            ),
            BinaryOperator::Subtract => self.assembler.arithmetic(
                ArithmeticOperation::Subtract,
                Width::Quad,
                Register::Rax,
                Register::Rcx,
            ),
            _ if unsigned_wide_multiply => {
                // `mul`: OF — если старшая половина произведения не нулевая.
                self.assembler
                    .unary(UnaryOperation::MultiplyUnsigned, Width::Quad, Register::Rcx);
            }
            _ => self
                .assembler
                .multiply(Width::Quad, Register::Rax, Register::Rcx),
        }
        // Флаг переполнения 64-битного действия.
        let wide_overflow = match (operator, integer.is_signed) {
            (BinaryOperator::Add | BinaryOperator::Subtract, false) => Condition::Below,
            _ => Condition::Overflow,
        };
        match mode {
            ArithmeticMode::Wrapping => self.normalize(Register::Rax, integer),
            ArithmeticMode::Checked if is_wide => {
                self.trap_if(wide_overflow, RuntimeTrap::Overflow);
            }
            ArithmeticMode::Checked => self.check_fits(Register::Rax, integer),
            ArithmeticMode::Saturating if is_wide => {
                // Граница — в `rsi`; берётся, если было переполнение.
                self.assembler.conditional_move(
                    wide_overflow,
                    Width::Quad,
                    Register::Rax,
                    Register::Rsi,
                );
            }
            ArithmeticMode::Saturating => self.saturate_narrow(operator, integer),
            ArithmeticMode::Optional(layout) => {
                // `rdx` = 1, если поместилось.
                let fits = if is_wide {
                    wide_overflow.opposite()
                } else {
                    self.compare_with_extension(Register::Rax, integer);
                    Condition::Equal
                };
                self.assembler
                    .set_condition_to_register(fits, Register::Rdx);
                return self.write_option(result, layout, Register::Rdx, OptionPayload::Integer);
            }
        }
        self.store(result, Register::Rax)
    }

    /// Граница насыщения 64-битного действия — в `rsi` (по `rax` и `rcx` до действия).
    fn saturation_bound_wide(&mut self, operator: BinaryOperator, integer: IntegerType) {
        let assembler = &mut self.assembler;
        if !integer.is_signed {
            let bound = if operator == BinaryOperator::Subtract {
                0
            } else {
                -1
            };
            assembler.move_immediate(Register::Rsi, bound);
            return;
        }
        // Вверх: сложение с неотрицательным, вычитание отрицательного, произведение чисел
        // одного знака. `rsi = i64::MAX + (вниз ? 1 : 0)` — то есть MAX или MIN.
        match operator {
            BinaryOperator::Add => {
                assembler.move_register(Width::Quad, Register::Rsi, Register::Rcx);
            }
            BinaryOperator::Subtract => {
                assembler.move_register(Width::Quad, Register::Rsi, Register::Rcx);
                assembler.unary(UnaryOperation::Not, Width::Quad, Register::Rsi);
            }
            _ => {
                assembler.move_register(Width::Quad, Register::Rsi, Register::Rax);
                assembler.arithmetic(
                    ArithmeticOperation::Xor,
                    Width::Quad,
                    Register::Rsi,
                    Register::Rcx,
                );
            }
        }
        // Знаковый бит → 0 или 1.
        assembler.shift_immediate(
            ShiftOperation::ShiftRightLogical,
            Width::Quad,
            Register::Rsi,
            63,
        );
        assembler.move_immediate(Register::R11, i64::MAX);
        assembler.arithmetic(
            ArithmeticOperation::Add,
            Width::Quad,
            Register::Rsi,
            Register::R11,
        );
    }

    /// Насыщение узкого типа: 64-битный результат в `rax` точный (у `u32 × u32` — точный
    /// как число без знака), его зажимают в границы типа.
    fn saturate_narrow(&mut self, operator: BinaryOperator, integer: IntegerType) {
        let assembler = &mut self.assembler;
        if integer.is_signed {
            assembler.move_immediate(Register::R11, integer.maximum() as i64);
            assembler.arithmetic(
                ArithmeticOperation::Compare,
                Width::Quad,
                Register::Rax,
                Register::R11,
            );
            assembler.conditional_move(
                Condition::Greater,
                Width::Quad,
                Register::Rax,
                Register::R11,
            );
            assembler.move_immediate(Register::R11, integer.minimum() as i64);
            assembler.arithmetic(
                ArithmeticOperation::Compare,
                Width::Quad,
                Register::Rax,
                Register::R11,
            );
            assembler.conditional_move(Condition::Less, Width::Quad, Register::Rax, Register::R11);
        } else if operator == BinaryOperator::Subtract {
            // Ниже нуля — ноль.
            assembler.arithmetic(
                ArithmeticOperation::Xor,
                Width::Double,
                Register::R11,
                Register::R11,
            );
            assembler.test(Width::Quad, Register::Rax, Register::Rax);
            assembler.conditional_move(Condition::Sign, Width::Quad, Register::Rax, Register::R11);
        } else {
            assembler.move_immediate(Register::R11, integer.maximum() as i64);
            assembler.arithmetic(
                ArithmeticOperation::Compare,
                Width::Quad,
                Register::Rax,
                Register::R11,
            );
            assembler.conditional_move(Condition::Above, Width::Quad, Register::Rax, Register::R11);
        }
    }

    /// Деление `rax` на `rcx` (ответ — в `rax`). Типы до 32 бит делятся 32-битной командой:
    /// она в разы быстрее 64-битной (числа в регистрах уже расширены, и 32 младших бита
    /// — само число).
    fn generate_division(&mut self, operator: BinaryOperator, integer: IntegerType) {
        let width = if integer.bits <= 32 {
            Width::Double
        } else {
            Width::Quad
        };
        self.assembler.test(width, Register::Rcx, Register::Rcx);
        self.trap_if(Condition::Equal, RuntimeTrap::DivisionByZero);
        if !integer.is_signed {
            self.assembler.arithmetic(
                ArithmeticOperation::Xor,
                Width::Double,
                Register::Rdx,
                Register::Rdx,
            );
            // Запись 32-битного регистра обнуляет старшую половину: ответ уже расширен.
            self.assembler
                .unary(UnaryOperation::DivideUnsigned, width, Register::Rcx);
        } else if operator == BinaryOperator::Remainder {
            // `x % -1 == 0`; делитель 1 даёт тот же ответ без особого случая процессора
            // (`MIN % -1` — исключение).
            self.assembler.arithmetic_immediate(
                ArithmeticOperation::Compare,
                width,
                Register::Rcx,
                -1,
            );
            self.assembler.move_immediate(Register::Rdx, 1);
            self.assembler.conditional_move(
                Condition::Equal,
                Width::Quad,
                Register::Rcx,
                Register::Rdx,
            );
            self.assembler.sign_extend_accumulator(width);
            self.assembler
                .unary(UnaryOperation::DivideSigned, width, Register::Rcx);
            if width == Width::Double {
                self.assembler
                    .sign_extend(Width::Double, Register::Rdx, Register::Rdx);
            }
        } else {
            if integer.bits == 64 || integer.bits == 32 {
                // `MIN / -1` не помещается в тип (и процессор бы упал).
                let normal = self.assembler.new_label();
                self.assembler.arithmetic_immediate(
                    ArithmeticOperation::Compare,
                    width,
                    Register::Rcx,
                    -1,
                );
                self.assembler.jump_if(Condition::NotEqual, normal);
                let minimum = if integer.bits == 64 {
                    i64::MIN
                } else {
                    i64::from(i32::MIN)
                };
                self.assembler.move_immediate(Register::Rdx, minimum);
                self.assembler.arithmetic(
                    ArithmeticOperation::Compare,
                    Width::Quad,
                    Register::Rax,
                    Register::Rdx,
                );
                self.trap_if(Condition::Equal, RuntimeTrap::Overflow);
                self.assembler.bind(normal);
            }
            self.assembler.sign_extend_accumulator(width);
            self.assembler
                .unary(UnaryOperation::DivideSigned, width, Register::Rcx);
            if width == Width::Double {
                self.assembler
                    .sign_extend(Width::Double, Register::Rax, Register::Rax);
            }
            if integer.bits < 32 {
                // Наименьшее / −1 узкого типа не помещается в тип.
                self.check_fits(Register::Rax, integer);
            }
        }
        if operator == BinaryOperator::Remainder {
            self.assembler
                .move_register(Width::Quad, Register::Rax, Register::Rdx);
        }
    }

    /// `+ − × /` дробных — одной командой; `%` — функцией среды (как `fmod`).
    fn generate_float_binary(
        &mut self,
        result: ValueId,
        operator: BinaryOperator,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<()> {
        let kind = float_kind(self.classes[left.0])?;
        let operation = match operator {
            BinaryOperator::Add => FloatOperation::Add,
            BinaryOperator::Subtract => FloatOperation::Subtract,
            BinaryOperator::Multiply => FloatOperation::Multiply,
            BinaryOperator::Divide => FloatOperation::Divide,
            BinaryOperator::Remainder => {
                let name = if kind == FloatKind::Single {
                    FLOAT32_REMAINDER_NAME
                } else {
                    FLOAT64_REMAINDER_NAME
                };
                let arguments = [self.value_argument(left)?, self.value_argument(right)?];
                self.call_runtime(name, &arguments)?;
                return self.store_float(kind, result, XMM0);
            }
            other => return Err(format!("`{other:?}` of floats")),
        };
        // Три операнда AVX: прямо из регистров значений в регистр результата. У `+` и `×`
        // операнд из памяти — вторым (команда читает его сама, без загрузки).
        let (left, right) = if matches!(operation, FloatOperation::Add | FloatOperation::Multiply)
            && self.vector_register_of(left).is_none()
            && self.vector_register_of(right).is_some()
        {
            (right, left)
        } else {
            (left, right)
        };
        let destination = self.vector_register_of(result).unwrap_or(XMM0);
        let left = match self.vector_register_of(left) {
            Some(register) => register,
            None => {
                self.load_float(kind, XMM0, left)?;
                XMM0
            }
        };
        let right = self.float_operand(right)?;
        self.assembler
            .float_operation(operation, kind, destination, left, right);
        self.store_float(kind, result, destination)
    }

    pub(super) fn generate_compare(
        &mut self,
        result: ValueId,
        comparison: Comparison,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<()> {
        // Любое сравнение, кроме дробного, меняет флаги.
        if !matches!(
            self.classes[left.0],
            ValueClass::Float32 | ValueClass::Float64
        ) {
            self.float_flags = None;
        }
        let is_signed = match self.classes[left.0] {
            ValueClass::Integer(integer) => integer.is_signed,
            ValueClass::Boolean | ValueClass::Address => false,
            ValueClass::Float32 | ValueClass::Float64 => {
                return self.generate_float_compare(result, comparison, left, right);
            }
            ValueClass::Composite => {
                return self.generate_composite_compare(result, comparison, left, right);
            }
            ValueClass::Vector(lanes) => {
                return self.vector_compare(result, comparison, lanes, left, right);
            }
            class => {
                return Err(format!(
                    "comparison of class {class:?} is not supported yet"
                ));
            }
        };
        self.load(Register::Rax, left)?;
        self.compare_with_value(Register::Rax, right)?;
        self.set_compare_result(result, integer_condition(comparison, is_signed))
    }

    /// Результат сравнения по флагам: `boolean` в ячейку.
    pub(super) fn set_compare_result(
        &mut self,
        result: ValueId,
        condition: Condition,
    ) -> GenerationResult<()> {
        // Прямо в регистр результата, если он есть.
        let target = self.register_of(result).unwrap_or(Register::Rax);
        self.assembler.set_condition_to_register(condition, target);
        self.store(result, target)
    }

    /// `select` дробных без перехода и без пересылок через целые регистры: маска условия
    /// в `xmm0` (слитое сравнение — `vcmpss`, иначе `boolean` 0/1 → 0/−1), затем
    /// `vblendvps`.
    pub(super) fn select_floats(
        &mut self,
        result: ValueId,
        condition: ValueId,
        if_true: ValueId,
        if_false: ValueId,
    ) -> GenerationResult<()> {
        let kind = float_kind(self.classes[result.0])?;
        if self.fused[condition.0] {
            let Operation::Compare {
                comparison,
                left,
                right,
            } = self.fused_compare_of(condition)?
            else {
                return Err("a fused compare is missing".to_string());
            };
            let compared = float_kind(self.classes[left.0])?;
            // «Больше» — «меньше» с переставленными операндами; NaN: порядок и равенство —
            // «ложь», неравенство — «истина».
            let (first, second, predicate) = match comparison {
                Comparison::Equal => (left, right, 0),
                Comparison::Less => (left, right, 1),
                Comparison::LessOrEqual => (left, right, 2),
                Comparison::NotEqual => (left, right, 4),
                Comparison::Greater => (right, left, 1),
                Comparison::GreaterOrEqual => (right, left, 2),
            };
            let first = self.float_register_or(compared, first, XMM1)?;
            let second = self.float_register_or(compared, second, XMM2)?;
            self.assembler
                .compare_floats_to_mask(compared, XMM0, first, second, predicate);
        } else {
            self.load(Register::Rax, condition)?;
            self.assembler
                .unary(UnaryOperation::Negate, Width::Quad, Register::Rax);
            // Все 64 бита: у `vblendvpd` знак места — бит 63.
            self.assembler
                .move_to_vector(Width::Quad, XMM0, Register::Rax);
        }
        let chosen = self.float_register_or(kind, if_true, XMM1)?;
        let other = self.float_register_or(kind, if_false, XMM2)?;
        let target = self.vector_register_of(result).unwrap_or(XMM3);
        self.assembler
            .blend_floats(kind, target, other, chosen, XMM0);
        self.store_float(kind, result, target)
    }

    /// Флаги сравнения порядка дробных (`<`, `>`, `<=`, `>=`); ответ — условие «истина».
    /// «Меньше» — это «больше» с переставленными операндами: так NaN даёт «ложь».
    pub(super) fn compare_float_flags(
        &mut self,
        comparison: Comparison,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<Condition> {
        let kind = float_kind(self.classes[left.0])?;
        let (first, second) = match comparison {
            Comparison::Less | Comparison::LessOrEqual => (right, left),
            _ => (left, right),
        };
        self.compare_floats_once(kind, first, second)?;
        Ok(match comparison {
            Comparison::Less | Comparison::Greater => Condition::Above,
            _ => Condition::AboveOrEqual,
        })
    }

    /// `vucomis*` первого и второго; если флаги этой же пары уже стоят (прошлая команда —
    /// сравнение тех же чисел: `w > 0 || w == 0`), сравнение не повторяется.
    fn compare_floats_once(
        &mut self,
        kind: FloatKind,
        first: ValueId,
        second: ValueId,
    ) -> GenerationResult<()> {
        if self.float_flags == Some((first, second)) {
            return Ok(());
        }
        let first_register = self.float_register_or(kind, first, XMM0)?;
        // Второе — прямо из регистра, ячейки или таблицы констант.
        let second_operand = self.float_operand(second)?;
        self.assembler
            .compare_floats(kind, first_register, second_operand);
        self.float_flags = Some((first, second));
        Ok(())
    }

    /// Дробное в регистре SIMD: его собственный или `scratch` (туда оно грузится).
    pub(super) fn float_register_or(
        &mut self,
        kind: FloatKind,
        value: ValueId,
        scratch: VectorRegister,
    ) -> GenerationResult<VectorRegister> {
        if let Some(register) = self.vector_register_of(value) {
            return Ok(register);
        }
        self.load_float(kind, scratch, value)?;
        Ok(scratch)
    }

    /// Сравнение дробных: `vucomis*` ставит ZF, PF, CF; «не число» — PF и все флаги.
    /// «Меньше» — это «больше» с переставленными операндами: так NaN даёт «ложь».
    fn generate_float_compare(
        &mut self,
        result: ValueId,
        comparison: Comparison,
        left: ValueId,
        right: ValueId,
    ) -> GenerationResult<()> {
        match comparison {
            Comparison::Less
            | Comparison::Greater
            | Comparison::LessOrEqual
            | Comparison::GreaterOrEqual => {
                let condition = self.compare_float_flags(comparison, left, right)?;
                self.set_compare_result(result, condition)
            }
            Comparison::Equal | Comparison::NotEqual => {
                let kind = float_kind(self.classes[left.0])?;
                self.compare_floats_once(kind, left, right)?;
                // Равны: ZF и не PF. Не равны: не ZF или PF.
                let (zero, parity, combine) = if comparison == Comparison::Equal {
                    (
                        Condition::Equal,
                        Condition::NotParity,
                        ArithmeticOperation::And,
                    )
                } else {
                    (
                        Condition::NotEqual,
                        Condition::Parity,
                        ArithmeticOperation::Or,
                    )
                };
                self.assembler
                    .set_condition_to_register(zero, Register::Rax);
                self.assembler
                    .set_condition_to_register(parity, Register::Rcx);
                // Оба уже 0 или 1 во всём регистре (`set_condition_to_register`).
                self.assembler
                    .arithmetic(combine, Width::Double, Register::Rax, Register::Rcx);
                // `and`/`or` меняют флаги: следующее сравнение их не возьмёт.
                self.float_flags = None;
                self.store(result, Register::Rax)
            }
        }
    }

    pub(super) fn generate_math(
        &mut self,
        result: ValueId,
        function: MathFunction,
        arguments: &[ValueId],
    ) -> GenerationResult<()> {
        let first = *arguments
            .first()
            .ok_or_else(|| format!("`{}` without a value", function.name()))?;
        let second = arguments.get(1).copied();
        let other = || second.ok_or_else(|| format!("`{}` needs two values", function.name()));
        match self.classes[first.0] {
            ValueClass::Integer(integer) => {
                self.generate_integer_math(result, function, integer, first, second)
            }
            class @ (ValueClass::Float32 | ValueClass::Float64) => {
                let kind = float_kind(class)?;
                match function {
                    MathFunction::SquareRoot => {
                        // Первый источник — само число: старшие места берутся из него, и
                        // команда не ждёт прежнего значения регистра результата.
                        let source = self.float_register_or(kind, first, XMM0)?;
                        let target = self.vector_register_of(result).unwrap_or(XMM0);
                        self.assembler.float_operation(
                            FloatOperation::SquareRoot,
                            kind,
                            target,
                            source,
                            source,
                        );
                        self.store_float(kind, result, target)
                    }
                    MathFunction::Absolute => {
                        // Сбросить знаковый бит.
                        self.load(Register::Rax, first)?;
                        if kind == FloatKind::Single {
                            self.assembler.arithmetic_immediate(
                                ArithmeticOperation::And,
                                Width::Double,
                                Register::Rax,
                                i32::MAX,
                            );
                        } else {
                            self.assembler.move_immediate(Register::Rcx, i64::MAX);
                            self.assembler.arithmetic(
                                ArithmeticOperation::And,
                                Width::Quad,
                                Register::Rax,
                                Register::Rcx,
                            );
                        }
                        self.store(result, Register::Rax)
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
                        self.load_float(kind, XMM1, first)?;
                        self.assembler.round_float(kind, rounding, XMM0, XMM1);
                        self.store_float(kind, result, XMM0)
                    }
                    MathFunction::Minimum | MathFunction::Maximum => {
                        self.generate_float_extreme(result, function, kind, first, other()?)
                    }
                    _ => Err(format!("`{}` of a float", function.name())),
                }
            }
            ValueClass::Vector(lanes) => self.vector_math(result, function, lanes, first, second),
            class => Err(format!("`{}` of class {class:?}", function.name())),
        }
    }

    fn generate_integer_math(
        &mut self,
        result: ValueId,
        function: MathFunction,
        integer: IntegerType,
        first: ValueId,
        second: Option<ValueId>,
    ) -> GenerationResult<()> {
        let width = Width::of_bits(integer.bits).expect("checked in class_of");
        if let MathFunction::Minimum | MathFunction::Maximum = function {
            let second = second.ok_or_else(|| format!("`{}` needs two values", function.name()))?;
            // Прямо в регистре результата: `mov r, a; cmp r, b; cmova r, b` (`b` — из своего
            // регистра).
            let target = match self.register_of(result) {
                Some(register) if self.register_of(second) != Some(register) => register,
                _ => Register::Rax,
            };
            self.load(target, first)?;
            let source = match self.register_of(second) {
                Some(register) => register,
                None => {
                    self.load(Register::Rcx, second)?;
                    Register::Rcx
                }
            };
            self.assembler
                .arithmetic(ArithmeticOperation::Compare, Width::Quad, target, source);
            let take_second = match (function, integer.is_signed) {
                (MathFunction::Minimum, true) => Condition::Greater,
                (MathFunction::Minimum, false) => Condition::Above,
                (_, true) => Condition::Less,
                (_, false) => Condition::Below,
            };
            self.assembler
                .conditional_move(take_second, Width::Quad, target, source);
            return self.store(result, target);
        }
        // 64 бита: прямо из регистра (или ячейки) значения в регистр ответа.
        if width == Width::Quad
            && let MathFunction::CountOnes
            | MathFunction::LeadingZeros
            | MathFunction::TrailingZeros = function
        {
            let target = self.register_of(result).unwrap_or(Register::Rax);
            let source: Location = match self.register_of(first) {
                Some(register) => register.into(),
                None if self.constant_of(first).is_some() => {
                    self.load(target, first)?;
                    target.into()
                }
                None => self.home(first)?.into(),
            };
            match function {
                MathFunction::CountOnes => self.assembler.count_ones(Width::Quad, target, source),
                MathFunction::LeadingZeros => {
                    self.assembler
                        .count_leading_zeros(Width::Quad, target, source);
                }
                _ => self
                    .assembler
                    .count_trailing_zeros(Width::Quad, target, source),
            }
            return self.store(result, target);
        }
        self.load(Register::Rax, first)?;
        match function {
            MathFunction::CountOnes => {
                // Только биты типа: у отрицательного узкого старшие биты ячейки — единицы.
                if width != Width::Quad {
                    self.assembler
                        .zero_extend(width, Register::Rax, Register::Rax);
                }
                self.assembler
                    .count_ones(Width::Quad, Register::Rax, Register::Rax);
            }
            MathFunction::LeadingZeros => {
                if width == Width::Quad || width == Width::Double {
                    self.assembler
                        .count_leading_zeros(width, Register::Rax, Register::Rax);
                } else {
                    self.assembler
                        .zero_extend(width, Register::Rax, Register::Rax);
                    self.assembler
                        .count_leading_zeros(Width::Double, Register::Rax, Register::Rax);
                    self.assembler.arithmetic_immediate(
                        ArithmeticOperation::Subtract,
                        Width::Double,
                        Register::Rax,
                        32 - integer.bits as i32,
                    );
                }
            }
            MathFunction::TrailingZeros => {
                if width != Width::Quad {
                    // Бит за границей типа: у нуля ответ — ширина типа.
                    self.assembler
                        .move_immediate(Register::Rcx, 1i64 << integer.bits);
                    self.assembler.arithmetic(
                        ArithmeticOperation::Or,
                        Width::Quad,
                        Register::Rax,
                        Register::Rcx,
                    );
                }
                self.assembler
                    .count_trailing_zeros(Width::Quad, Register::Rax, Register::Rax);
            }
            _ => return Err(format!("`{}` of integers", function.name())),
        }
        self.store(result, Register::Rax)
    }

    /// Меньшее и большее дробных по правилам языка: если одно из чисел NaN — NaN;
    /// `-0.0` меньше `0.0`. `vminss` этого не делает, поэтому особые случаи — отдельно:
    /// равные числа (в том числе нули разных знаков) объединяются по битам (`or` даёт
    /// `-0.0` у меньшего, `and` — `0.0` у большего), NaN получается сложением.
    fn generate_float_extreme(
        &mut self,
        result: ValueId,
        function: MathFunction,
        kind: FloatKind,
        first: ValueId,
        second: ValueId,
    ) -> GenerationResult<()> {
        self.load_float(kind, XMM0, first)?;
        self.load_float(kind, XMM1, second)?;
        self.float_extreme_in_registers(function, kind);
        self.store_float(kind, result, XMM0)
    }

    /// То же над числами в памяти (одно место вектора — тоже).
    pub(super) fn float_extreme(
        &mut self,
        function: MathFunction,
        kind: FloatKind,
        first: Memory,
        second: Memory,
        destination: Memory,
    ) {
        self.assembler.load_float(kind, XMM0, first);
        self.assembler.load_float(kind, XMM1, second);
        self.float_extreme_in_registers(function, kind);
        self.assembler.store_float(kind, destination, XMM0);
    }

    /// Меньшее или большее `xmm0` и `xmm1` — в `xmm0`.
    fn float_extreme_in_registers(&mut self, function: MathFunction, kind: FloatKind) {
        let packed = if kind == FloatKind::Single {
            FloatKind::PackedSingle
        } else {
            FloatKind::PackedDouble
        };
        let (not_a_number, equal, done) = (
            self.assembler.new_label(),
            self.assembler.new_label(),
            self.assembler.new_label(),
        );
        self.assembler.compare_floats(kind, XMM0, XMM1);
        self.assembler.jump_if(Condition::Parity, not_a_number);
        self.assembler.jump_if(Condition::Equal, equal);
        let operation = if function == MathFunction::Minimum {
            FloatOperation::Minimum
        } else {
            FloatOperation::Maximum
        };
        self.assembler
            .float_operation(operation, kind, XMM0, XMM0, XMM1);
        self.assembler.jump(done);
        self.assembler.bind(equal);
        let bits = if function == MathFunction::Minimum {
            FloatOperation::Or
        } else {
            FloatOperation::And
        };
        self.assembler
            .float_operation(bits, packed, XMM0, XMM0, XMM1);
        self.assembler.jump(done);
        self.assembler.bind(not_a_number);
        self.assembler
            .float_operation(FloatOperation::Add, kind, XMM0, XMM0, XMM1);
        self.assembler.bind(done);
    }

    // ----- Преобразования (правила — `arithmetic::convert_number`) -----

    pub(super) fn generate_conversion(
        &mut self,
        result: ValueId,
        value: ValueId,
        mode: ConversionMode,
    ) -> GenerationResult<()> {
        let source = self.classes[value.0];
        if mode == ConversionMode::Bits {
            // Те же биты: `float32` ↔ 32-битное целое, `float64` ↔ 64-битное.
            self.load(Register::Rax, value)?;
            match self.classes[result.0] {
                ValueClass::Integer(integer) => self.normalize(Register::Rax, integer),
                ValueClass::Float32 => {
                    self.assembler
                        .zero_extend(Width::Double, Register::Rax, Register::Rax);
                }
                _ => {}
            }
            return self.store(result, Register::Rax);
        }
        // Целое в целое без проверки — прямо в регистр результата (точное значение уже
        // расширено как надо; заворачивающее — расширяется по новому типу).
        if matches!(mode, ConversionMode::Exact | ConversionMode::Wrapping)
            && matches!(source, ValueClass::Integer(_) | ValueClass::Boolean)
            && let ValueClass::Integer(to) = self.classes[result.0]
        {
            let target = self.register_of(result).unwrap_or(Register::Rax);
            self.load(target, value)?;
            if mode == ConversionMode::Wrapping {
                self.normalize(target, to);
            }
            return self.store(result, target);
        }
        let (target, option) = match mode {
            ConversionMode::Checked(layout) => {
                let some = self.variant_number(layout, "Some")?;
                let payload = self.module.enums[layout.0].variants[some].payload[0].clone();
                (super::class_of(&payload)?, Some(layout))
            }
            _ => (self.classes[result.0], None),
        };
        // Целое со знаком (узкое в регистре уже расширено) в дробное — одной командой из
        // регистра источника прямо в регистр результата. Регистр результата сначала
        // обнуляется: `vcvtsi2ss` дописывает его старшие биты и иначе ждал бы прежнего
        // значения.
        if option.is_none()
            && let ValueClass::Integer(from) = source
            && (from.bits < 64 || from.is_signed)
            && matches!(target, ValueClass::Float32 | ValueClass::Float64)
        {
            let kind = float_kind(target)?;
            let from_register = self.address_register(value, Register::Rax)?;
            let to_register = self.vector_register_of(result).unwrap_or(XMM0);
            self.assembler.zero_vector(to_register);
            self.assembler
                .integer_to_float(kind, Width::Quad, to_register, from_register);
            return self.store_float(kind, result, to_register);
        }
        // Значение — в `rax` (целое) или `xmm0` (дробное); `rdx` = 1, если помещается.
        let payload = match (source, target) {
            (ValueClass::Integer(_) | ValueClass::Boolean, ValueClass::Integer(to)) => {
                let from = match source {
                    ValueClass::Integer(from) => from,
                    _ => IntegerType::UINT8,
                };
                self.load(Register::Rax, value)?;
                if option.is_some() {
                    self.integer_fits(from, to);
                }
                self.normalize(Register::Rax, to);
                OptionPayload::Integer
            }
            (ValueClass::Integer(from), ValueClass::Float32 | ValueClass::Float64) => {
                let kind = float_kind(target)?;
                self.load(Register::Rax, value)?;
                self.integer_to_float(from, kind);
                if option.is_some() {
                    self.integer_to_float_fits(from, kind);
                }
                OptionPayload::Float(kind)
            }
            (ValueClass::Float32 | ValueClass::Float64, ValueClass::Integer(to)) => {
                let kind = float_kind(source)?;
                self.load_float(kind, XMM1, value)?;
                self.float_to_integer(kind, to, option.is_some());
                OptionPayload::Integer
            }
            (ValueClass::Float32, ValueClass::Float64) => {
                self.load_float(FloatKind::Single, XMM1, value)?;
                self.assembler.convert_float(FloatKind::Single, XMM0, XMM1);
                self.assembler.move_immediate(Register::Rdx, 1);
                OptionPayload::Float(FloatKind::Double)
            }
            (ValueClass::Float64, ValueClass::Float32) => {
                self.load_float(FloatKind::Double, XMM1, value)?;
                self.assembler.convert_float(FloatKind::Double, XMM0, XMM1);
                if option.is_some() {
                    self.narrowing_fits(value)?;
                }
                OptionPayload::Float(FloatKind::Single)
            }
            (from, to) if from == to => {
                self.load(Register::Rax, value)?;
                self.assembler.move_immediate(Register::Rdx, 1);
                match to {
                    ValueClass::Float32 | ValueClass::Float64 => {
                        let kind = float_kind(to)?;
                        self.assembler
                            .move_to_vector(Width::Quad, XMM0, Register::Rax);
                        OptionPayload::Float(kind)
                    }
                    _ => OptionPayload::Integer,
                }
            }
            (from, to) => {
                return Err(format!(
                    "a conversion {from:?} → {to:?} ({mode:?}) is not supported yet"
                ));
            }
        };
        match (option, payload) {
            (Some(layout), payload) => self.write_option(result, layout, Register::Rdx, payload),
            (None, OptionPayload::Integer) => self.store(result, Register::Rax),
            (None, OptionPayload::Float(kind)) => self.store_float(kind, result, XMM0),
        }
    }

    /// `rdx` = 1, если целое `rax` типа `from` помещается в `to` (сравнение в 64 битах).
    fn integer_fits(&mut self, from: IntegerType, to: IntegerType) {
        self.assembler.move_immediate(Register::Rdx, 1);
        self.assembler.arithmetic(
            ArithmeticOperation::Xor,
            Width::Double,
            Register::Rsi,
            Register::Rsi,
        );
        if from.minimum() < to.minimum() {
            // Нижняя граница нужна только у знакового источника; у цели она ≤ 0.
            self.assembler
                .move_immediate(Register::R11, to.minimum() as i64);
            self.assembler.arithmetic(
                ArithmeticOperation::Compare,
                Width::Quad,
                Register::Rax,
                Register::R11,
            );
            self.assembler.conditional_move(
                Condition::Less,
                Width::Quad,
                Register::Rdx,
                Register::Rsi,
            );
        }
        if from.maximum() > to.maximum() {
            self.assembler
                .move_immediate(Register::R11, to.maximum() as i64);
            self.assembler.arithmetic(
                ArithmeticOperation::Compare,
                Width::Quad,
                Register::Rax,
                Register::R11,
            );
            let above = if from.is_signed {
                Condition::Greater
            } else {
                Condition::Above
            };
            self.assembler
                .conditional_move(above, Width::Quad, Register::Rdx, Register::Rsi);
        }
    }

    /// Целое `rax` типа `from` → дробное в `xmm0` (ближайшее). Без знака 64 бита — через
    /// половину: процессор умеет только числа со знаком.
    fn integer_to_float(&mut self, from: IntegerType, kind: FloatKind) {
        self.assembler.zero_vector(XMM0);
        if from.bits < 64 || from.is_signed {
            // Узкие числа в ячейке расширены — как 64-битные со знаком они те же.
            self.assembler
                .integer_to_float(kind, Width::Quad, XMM0, Register::Rax);
            return;
        }
        let (large, done) = (self.assembler.new_label(), self.assembler.new_label());
        self.assembler
            .test(Width::Quad, Register::Rax, Register::Rax);
        self.assembler.jump_if(Condition::Sign, large);
        self.assembler
            .integer_to_float(kind, Width::Quad, XMM0, Register::Rax);
        self.assembler.jump(done);
        self.assembler.bind(large);
        // (x >> 1) | (x & 1), затем удвоить: младший бит сохраняет правильное округление.
        self.assembler
            .move_register(Width::Quad, Register::Rcx, Register::Rax);
        self.assembler.shift_immediate(
            ShiftOperation::ShiftRightLogical,
            Width::Quad,
            Register::Rcx,
            1,
        );
        self.assembler
            .move_register(Width::Quad, Register::R11, Register::Rax);
        self.assembler.arithmetic_immediate(
            ArithmeticOperation::And,
            Width::Quad,
            Register::R11,
            1,
        );
        self.assembler.arithmetic(
            ArithmeticOperation::Or,
            Width::Quad,
            Register::Rcx,
            Register::R11,
        );
        self.assembler
            .integer_to_float(kind, Width::Quad, XMM0, Register::Rcx);
        self.assembler
            .float_operation(FloatOperation::Add, kind, XMM0, XMM0, XMM0);
        self.assembler.bind(done);
    }

    /// `rdx` = 1, если дробное `xmm0` точно равно целому `rax`: обратное преобразование
    /// даёт то же число (и у 64-битных — результат меньше 2⁶³ или 2⁶⁴).
    fn integer_to_float_fits(&mut self, from: IntegerType, kind: FloatKind) {
        self.assembler.move_immediate(Register::Rdx, 1);
        self.assembler.arithmetic(
            ArithmeticOperation::Xor,
            Width::Double,
            Register::Rsi,
            Register::Rsi,
        );
        if from.bits == 64 {
            let limit = if from.is_signed { 63 } else { 64 };
            self.float_power_of_two(kind, limit, XMM2);
            // limit > результат, иначе — не помещается.
            self.assembler.compare_floats(kind, XMM2, XMM0);
            self.assembler.conditional_move(
                Condition::BelowOrEqual,
                Width::Quad,
                Register::Rdx,
                Register::Rsi,
            );
        }
        if from.bits == 64 && !from.is_signed {
            self.float_to_unsigned_wide(kind, XMM0, Register::Rcx);
        } else {
            self.assembler
                .float_to_integer(kind, Width::Quad, Register::Rcx, XMM0);
        }
        self.assembler.arithmetic(
            ArithmeticOperation::Compare,
            Width::Quad,
            Register::Rcx,
            Register::Rax,
        );
        self.assembler.conditional_move(
            Condition::NotEqual,
            Width::Quad,
            Register::Rdx,
            Register::Rsi,
        );
    }

    /// 2^power как дробное в регистр.
    fn float_power_of_two(&mut self, kind: FloatKind, power: i32, register: VectorRegister) {
        if kind == FloatKind::Single {
            let bits = 2f32.powi(power).to_bits();
            self.assembler
                .move_immediate(Register::R11, i64::from(bits));
            self.assembler
                .move_to_vector(Width::Double, register, Register::R11);
        } else {
            let bits = 2f64.powi(power).to_bits();
            self.assembler.move_immediate(Register::R11, bits as i64);
            self.assembler
                .move_to_vector(Width::Quad, register, Register::R11);
        }
    }

    /// Дробное `source` (неотрицательное, меньше 2⁶⁴) → `u64` в `destination`; от 2⁶³ —
    /// через вычитание 2⁶³ и старший бит. Портит `xmm3`, `r11`.
    fn float_to_unsigned_wide(
        &mut self,
        kind: FloatKind,
        source: VectorRegister,
        destination: Register,
    ) {
        let (large, done) = (self.assembler.new_label(), self.assembler.new_label());
        self.float_power_of_two(kind, 63, XMM3);
        self.assembler.compare_floats(kind, source, XMM3);
        self.assembler.jump_if(Condition::AboveOrEqual, large);
        self.assembler
            .float_to_integer(kind, Width::Quad, destination, source);
        self.assembler.jump(done);
        self.assembler.bind(large);
        self.assembler
            .float_operation(FloatOperation::Subtract, kind, XMM3, source, XMM3);
        self.assembler
            .float_to_integer(kind, Width::Quad, destination, XMM3);
        self.assembler.move_immediate(Register::R11, i64::MIN);
        self.assembler.arithmetic(
            ArithmeticOperation::Xor,
            Width::Quad,
            destination,
            Register::R11,
        );
        self.assembler.bind(done);
    }

    /// Дробное `xmm1` → целое `to` в `rax` с отбрасыванием дробной части; `rdx` = 1, если
    /// помещается: `минимум ≤ отброшенное < максимум + 1` (граница — степень двойки, она
    /// точна; сравнения с NaN ложны).
    fn float_to_integer(&mut self, kind: FloatKind, to: IntegerType, with_fits: bool) {
        self.assembler
            .round_float(kind, Rounding::TowardZero, XMM0, XMM1);
        if with_fits {
            self.float_fits(kind, to);
        }
        if to.bits == 64 && !to.is_signed {
            self.float_to_unsigned_wide(kind, XMM0, Register::Rax);
        } else {
            self.assembler
                .float_to_integer(kind, Width::Quad, Register::Rax, XMM0);
            self.normalize(Register::Rax, to);
        }
    }

    /// `rdx` = 1, если целая часть `xmm0` помещается в `to`.
    fn float_fits(&mut self, kind: FloatKind, to: IntegerType) {
        self.assembler.move_immediate(Register::Rdx, 1);
        self.assembler.arithmetic(
            ArithmeticOperation::Xor,
            Width::Double,
            Register::Rsi,
            Register::Rsi,
        );
        // Нижняя граница: 0 или −2^(bits−1).
        if to.is_signed {
            self.float_power_of_two(kind, to.bits as i32 - 1, XMM2);
            self.assembler.zero_vector(XMM3);
            self.assembler
                .float_operation(FloatOperation::Subtract, kind, XMM2, XMM3, XMM2);
        } else {
            self.assembler.zero_vector(XMM2);
        }
        self.assembler.compare_floats(kind, XMM0, XMM2);
        self.assembler.conditional_move(
            Condition::Below,
            Width::Quad,
            Register::Rdx,
            Register::Rsi,
        );
        // Верхняя граница: 2^(bits−1) или 2^bits.
        let limit = if to.is_signed {
            to.bits as i32 - 1
        } else {
            to.bits as i32
        };
        self.float_power_of_two(kind, limit, XMM2);
        self.assembler.compare_floats(kind, XMM2, XMM0);
        self.assembler.conditional_move(
            Condition::BelowOrEqual,
            Width::Quad,
            Register::Rdx,
            Register::Rsi,
        );
    }

    /// `rdx` = 1, если `float64 → float32` не потерял конечность: результат `xmm0` конечен
    /// или исходное число уже было бесконечным (или NaN).
    fn narrowing_fits(&mut self, value: ValueId) -> GenerationResult<()> {
        // |результат| < бесконечности: биты без знака меньше 0x7F800000.
        self.assembler
            .move_from_vector(Width::Double, Register::Rcx, XMM0);
        self.assembler.arithmetic_immediate(
            ArithmeticOperation::And,
            Width::Double,
            Register::Rcx,
            i32::MAX,
        );
        self.assembler.arithmetic_immediate(
            ArithmeticOperation::Compare,
            Width::Double,
            Register::Rcx,
            0x7F80_0000,
        );
        self.assembler
            .set_condition_to_register(Condition::Below, Register::Rdx);
        // Исходное не конечно: биты без знака не меньше 0x7FF0…0.
        self.load(Register::Rcx, value)?;
        self.assembler.move_immediate(Register::R11, i64::MAX);
        self.assembler.arithmetic(
            ArithmeticOperation::And,
            Width::Quad,
            Register::Rcx,
            Register::R11,
        );
        self.assembler
            .move_immediate(Register::R11, 0x7FF0_0000_0000_0000);
        self.assembler.arithmetic(
            ArithmeticOperation::Compare,
            Width::Quad,
            Register::Rcx,
            Register::R11,
        );
        self.assembler
            .set_condition_to_register(Condition::AboveOrEqual, Register::Rcx);
        self.assembler.arithmetic(
            ArithmeticOperation::Or,
            Width::Byte,
            Register::Rdx,
            Register::Rcx,
        );
        self.assembler
            .zero_extend(Width::Byte, Register::Rdx, Register::Rdx);
        Ok(())
    }

    /// Номер варианта по имени.
    pub(super) fn variant_number(&self, layout: EnumId, name: &str) -> GenerationResult<usize> {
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

    /// Тип значения `Some` у `Option` с этой раскладкой.
    pub(super) fn option_payload_type(&self, layout: EnumId) -> GenerationResult<IrType> {
        let some = self.variant_number(layout, "Some")?;
        Ok(self.module.enums[layout.0].variants[some].payload[0].clone())
    }
}

/// Где лежит значение `Some` для `write_option`.
#[derive(Debug, Clone, Copy)]
pub(super) enum OptionPayload {
    /// В `rax`.
    Integer,
    /// В `xmm0`.
    Float(FloatKind),
}

/// Условие сравнения целых.
pub(super) fn integer_condition(comparison: Comparison, is_signed: bool) -> Condition {
    match (comparison, is_signed) {
        (Comparison::Equal, _) => Condition::Equal,
        (Comparison::NotEqual, _) => Condition::NotEqual,
        (Comparison::Less, true) => Condition::Less,
        (Comparison::LessOrEqual, true) => Condition::LessOrEqual,
        (Comparison::Greater, true) => Condition::Greater,
        (Comparison::GreaterOrEqual, true) => Condition::GreaterOrEqual,
        (Comparison::Less, false) => Condition::Below,
        (Comparison::LessOrEqual, false) => Condition::BelowOrEqual,
        (Comparison::Greater, false) => Condition::Above,
        (Comparison::GreaterOrEqual, false) => Condition::AboveOrEqual,
    }
}
