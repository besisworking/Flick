//! Перевод обращений к регистрам устройств (`hardware-access-v1.md`).
//!
//! - `controller.status.Read()` — одно `device_read` шириной регистра;
//! - `controller.doorbell.WriteValue(tail)` — одно `device_write`;
//! - `controller.config.Write(enable: true, size: 6)` — число собирается из полей
//!   (остальные биты — нули) и записывается одним `device_write`;
//! - `controller.config.Modify(enable: true)` — `device_read`, замена битов полей,
//!   `device_write`;
//! - поле прочитанного значения (`status.ready`) — сдвиг и маска.
//!
//! Число для поля `bits a..b`, которое в поле не помещается, останавливает программу
//! (`trap BitFieldOverflow`): иначе запись незаметно испортила бы соседние поля.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, IrType, Operation, Terminator, TrapCode,
    ValueId,
};
use name_resolution::SymbolId;
use syntax_tree::{Argument, Expression, ExpressionKind, Name};
use type_checking::{BitFieldInfo, RegisterInfo, RegisterOperation, Type, WHOLE_REGISTER_FIELD};

use crate::lowerer::{FunctionState, Lowerer, LoweringResult, unsupported};

impl Lowerer<'_> {
    /// Блок регистров, если `value_type` — `DeviceRegisters<R>`.
    fn device_registers_block(&self, value_type: &Type) -> Option<SymbolId> {
        match value_type {
            Type::Named { symbol, arguments } if Some(*symbol) == self.device_registers_symbol => {
                match arguments.first()? {
                    Type::Named { symbol, .. } => Some(*symbol),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn register_info(&self, block: SymbolId, register: usize) -> Option<RegisterInfo> {
        self.typed.registers.get(&block)?.get(register).cloned()
    }

    /// Переводит вызов, если это обращение к регистру; иначе `None`.
    pub(crate) fn lower_register_call(
        &mut self,
        state: &mut FunctionState,
        callee: &Expression,
        arguments: &[Argument],
    ) -> LoweringResult<Option<ValueId>> {
        let ExpressionKind::Member {
            object,
            member: method,
        } = &callee.kind
        else {
            return Ok(None);
        };
        let ExpressionKind::Member {
            object: registers,
            member: register_name,
        } = &object.kind
        else {
            return Ok(None);
        };
        let registers_type = self.expression_type(state, registers);
        let Some(block) = self.device_registers_block(&registers_type) else {
            return Ok(None);
        };
        let Some(index) = self
            .typed
            .registers
            .get(&block)
            .and_then(|list| list.iter().position(|info| info.name == register_name.text))
        else {
            return unsupported(register_name.span, "an unknown register");
        };
        let Some(register) = self.register_info(block, index) else {
            return unsupported(register_name.span, "an unknown register");
        };
        let Some(operation) = RegisterOperation::from_name(&method.text) else {
            return unsupported(method.span, "an unknown register operation");
        };
        let register_type = self.lower_type(&Type::Primitive(register.value_type), callee.span)?;

        let address = self.lower_expression(state, registers)?;
        let offset = register.offset;
        let read = |lowerer: &mut Self, state: &mut FunctionState| {
            lowerer.append(
                state,
                Operation::DeviceRead { address, offset },
                register_type.clone(),
            )
        };
        let value = match operation {
            RegisterOperation::Read => read(self, state),
            RegisterOperation::WriteValue => {
                let Some(argument) = arguments.first() else {
                    return unsupported(callee.span, "`WriteValue` without a value");
                };
                let value = self.lower_expression(state, &argument.value)?;
                self.append(
                    state,
                    Operation::DeviceWrite {
                        address,
                        offset,
                        value,
                    },
                    IrType::Unit,
                )
            }
            RegisterOperation::Write | RegisterOperation::Modify => {
                // Значения полей вычисляются в порядке записи, до обращения к регистру.
                let mut fields: Vec<(BitFieldInfo, ValueId)> = Vec::new();
                for argument in arguments {
                    let Some(name) = &argument.name else {
                        return unsupported(argument.value.span, "a bit field without a name");
                    };
                    let Some(field) = register
                        .fields
                        .iter()
                        .find(|field| field.name == name.text)
                        .cloned()
                    else {
                        return unsupported(name.span, "an unknown bit field");
                    };
                    let value = self.lower_expression(state, &argument.value)?;
                    fields.push((field, value));
                }
                // Все проверки и преобразования — до обращения к регистру: чтение у
                // некоторых устройств само что-то меняет, и остановка после него была бы
                // уже не «без последствий».
                let mut numbers: Vec<(BitFieldInfo, ValueId)> = Vec::new();
                for (field, value) in &fields {
                    let number = if field.is_flag {
                        self.boolean_to_integer(state, *value, &register_type)
                    } else {
                        self.require_fits(state, *value, field, &register_type);
                        *value
                    };
                    numbers.push((field.clone(), number));
                }
                let mut combined = if operation == RegisterOperation::Modify {
                    // Биты изменяемых полей очищаются, остальные остаются как были.
                    let old = read(self, state);
                    let all_bits = (1u128 << register_bits(&register_type)) - 1;
                    let changed = fields
                        .iter()
                        .fold(0u128, |mask, (field, _)| mask | field_mask(field));
                    let kept = self.constant(
                        state,
                        Constant::Integer((all_bits & !changed) as i128),
                        register_type.clone(),
                    );
                    self.binary(state, BinaryOperator::BitwiseAnd, old, kept)
                } else {
                    self.constant(state, Constant::Integer(0), register_type.clone())
                };
                for (field, number) in numbers {
                    let shift = self.constant(
                        state,
                        Constant::Integer(i128::from(field.first)),
                        register_type.clone(),
                    );
                    let placed = self.binary(state, BinaryOperator::ShiftLeft, number, shift);
                    combined = self.binary(state, BinaryOperator::BitwiseOr, combined, placed);
                }
                self.append(
                    state,
                    Operation::DeviceWrite {
                        address,
                        offset,
                        value: combined,
                    },
                    IrType::Unit,
                )
            }
        };
        Ok(Some(value))
    }

    /// `status.ready` — бит; `config.size` — биты поля; `status.value` — всё число.
    pub(crate) fn lower_register_value_field(
        &mut self,
        state: &mut FunctionState,
        block: SymbolId,
        register: usize,
        value: ValueId,
        member: &Name,
    ) -> LoweringResult<ValueId> {
        if member.text == WHOLE_REGISTER_FIELD {
            return Ok(value);
        }
        let Some(info) = self.register_info(block, register) else {
            return unsupported(member.span, "a value of an unknown register");
        };
        let Some(field) = info.fields.iter().find(|field| field.name == member.text) else {
            return unsupported(member.span, "an unknown bit field");
        };
        let register_type = state.builder.value_type(value).clone();
        let shift = self.constant(
            state,
            Constant::Integer(i128::from(field.first)),
            register_type.clone(),
        );
        let shifted = self.binary(state, BinaryOperator::ShiftRight, value, shift);
        let mask = self.constant(
            state,
            Constant::Integer(((1u128 << field.width()) - 1) as i128),
            register_type.clone(),
        );
        let bits = self.binary(state, BinaryOperator::BitwiseAnd, shifted, mask);
        if !field.is_flag {
            return Ok(bits);
        }
        let zero = self.constant(state, Constant::Integer(0), register_type);
        Ok(self.append(
            state,
            Operation::Compare {
                comparison: Comparison::NotEqual,
                left: bits,
                right: zero,
            },
            IrType::Boolean,
        ))
    }

    fn binary(
        &mut self,
        state: &mut FunctionState,
        operator: BinaryOperator,
        left: ValueId,
        right: ValueId,
    ) -> ValueId {
        let value_type = state.builder.value_type(left).clone();
        self.append(
            state,
            Operation::Binary {
                operator,
                mode: ArithmeticMode::Checked,
                left,
                right,
            },
            value_type,
        )
    }

    /// `true` → 1, `false` → 0.
    fn boolean_to_integer(
        &mut self,
        state: &mut FunctionState,
        condition: ValueId,
        integer_type: &IrType,
    ) -> ValueId {
        let one_block = state.builder.create_block();
        let zero_block = state.builder.create_block();
        let join = state.builder.create_block();
        let result = state
            .builder
            .add_block_parameter(join, integer_type.clone());
        state.builder.terminate(Terminator::Branch {
            condition,
            if_true: one_block,
            if_false: zero_block,
        });
        state.builder.switch_to(one_block);
        let one = self.constant(state, Constant::Integer(1), integer_type.clone());
        state.builder.jump(join, vec![one]);
        state.builder.switch_to(zero_block);
        let zero = self.constant(state, Constant::Integer(0), integer_type.clone());
        state.builder.jump(join, vec![zero]);
        state.builder.switch_to(join);
        result
    }

    /// Останавливает программу, если число не помещается в поле.
    fn require_fits(
        &mut self,
        state: &mut FunctionState,
        value: ValueId,
        field: &BitFieldInfo,
        register_type: &IrType,
    ) {
        if field.width() >= register_bits(register_type) {
            return;
        }
        let largest = self.constant(
            state,
            Constant::Integer(((1u128 << field.width()) - 1) as i128),
            register_type.clone(),
        );
        let is_too_large = self.append(
            state,
            Operation::Compare {
                comparison: Comparison::Greater,
                left: value,
                right: largest,
            },
            IrType::Boolean,
        );
        let trap_block = state.builder.create_block();
        let continue_block = state.builder.create_block();
        state.builder.terminate(Terminator::Branch {
            condition: is_too_large,
            if_true: trap_block,
            if_false: continue_block,
        });
        state.builder.switch_to(trap_block);
        state
            .builder
            .terminate(Terminator::Trap(TrapCode::BitFieldOverflow));
        state.builder.switch_to(continue_block);
    }
}

fn register_bits(register_type: &IrType) -> u32 {
    match register_type {
        IrType::Integer(integer) => integer.bits,
        _ => 64,
    }
}

/// Биты поля внутри регистра.
fn field_mask(field: &BitFieldInfo) -> u128 {
    ((1u128 << field.width()) - 1) << field.first
}

impl Lowerer<'_> {
    /// `Processor.WaitUntil(condition, timeoutMicroseconds: n)` — ожидание с дедлайном:
    ///
    /// ```text
    /// deadline = счётчик + n · частота / 1 000 000   (сначала вычисляется n)
    /// loop:  если condition — Ok()
    ///        если счётчик ≥ deadline — Error(TimedOut)
    ///        pause; снова loop
    /// ```
    ///
    /// Условие вычисляется заново на каждом шаге (обычно это чтение регистра устройства).
    /// Ожидание всегда кончается: либо условием, либо дедлайном (`hardware-access-v1.md`).
    pub(crate) fn lower_wait_until(
        &mut self,
        state: &mut FunctionState,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let parameters = [
            type_checking::FieldInfo::new(Some("condition".to_string()), Type::Error),
            type_checking::FieldInfo::new(Some("timeoutMicroseconds".to_string()), Type::Error),
        ];
        let ordered = crate::expressions::order_arguments(arguments, &parameters);
        let (Some(Some(condition)), Some(Some(timeout))) = (ordered.first(), ordered.get(1)) else {
            return unsupported(expression.span, "`WaitUntil` with missing values");
        };
        let IrType::Enum(layout) = result_type else {
            return unsupported(expression.span, "`WaitUntil` without a `Result`");
        };
        let ok_variant = self.result_variant(layout, "Ok");
        let error_variant = self.result_variant(layout, "Error");
        let Some(IrType::Enum(wait_error)) = self.module.enums[layout.0].variants[error_variant]
            .payload
            .first()
            .cloned()
        else {
            return unsupported(expression.span, "`WaitUntil` without a `WaitError`");
        };
        let counter_type = IrType::Integer(intermediate_representation::IntegerType::INDEX);

        let timeout = self.lower_expression(state, &timeout.value)?;
        let start = self.append(state, Operation::ReadTimestampCounter, counter_type.clone());
        let frequency = self.append(
            state,
            Operation::TimestampCounterFrequency,
            counter_type.clone(),
        );
        let scaled = self.append(
            state,
            Operation::Binary {
                operator: BinaryOperator::Multiply,
                mode: ArithmeticMode::Saturating,
                left: timeout,
                right: frequency,
            },
            counter_type.clone(),
        );
        let million = self.constant(state, Constant::Integer(1_000_000), counter_type.clone());
        let ticks = self.binary(state, BinaryOperator::Divide, scaled, million);
        let deadline = self.append(
            state,
            Operation::Binary {
                operator: BinaryOperator::Add,
                mode: ArithmeticMode::Saturating,
                left: start,
                right: ticks,
            },
            counter_type.clone(),
        );

        let loop_block = state.builder.create_block();
        let check_block = state.builder.create_block();
        let wait_block = state.builder.create_block();
        let ready_block = state.builder.create_block();
        let timed_out_block = state.builder.create_block();
        let join = state.builder.create_block();
        let result = state.builder.add_block_parameter(join, result_type.clone());
        state.builder.jump(loop_block, Vec::new());

        state.builder.switch_to(loop_block);
        let is_ready = self.lower_expression(state, &condition.value)?;
        state.builder.terminate(Terminator::Branch {
            condition: is_ready,
            if_true: ready_block,
            if_false: check_block,
        });

        state.builder.switch_to(check_block);
        let now = self.append(state, Operation::ReadTimestampCounter, counter_type);
        let is_late = self.append(
            state,
            Operation::Compare {
                comparison: Comparison::GreaterOrEqual,
                left: now,
                right: deadline,
            },
            IrType::Boolean,
        );
        state.builder.terminate(Terminator::Branch {
            condition: is_late,
            if_true: timed_out_block,
            if_false: wait_block,
        });

        state.builder.switch_to(wait_block);
        self.append(state, Operation::PauseProcessor, IrType::Unit);
        state.builder.jump(loop_block, Vec::new());

        state.builder.switch_to(ready_block);
        let ok = self.append(
            state,
            Operation::MakeVariant {
                layout,
                variant: ok_variant,
                payload: Vec::new(),
            },
            result_type.clone(),
        );
        state.builder.jump(join, vec![ok]);

        state.builder.switch_to(timed_out_block);
        let timed_out = self.append(
            state,
            Operation::MakeVariant {
                layout: wait_error,
                variant: 0,
                payload: Vec::new(),
            },
            IrType::Enum(wait_error),
        );
        let error = self.append(
            state,
            Operation::MakeVariant {
                layout,
                variant: error_variant,
                payload: vec![timed_out],
            },
            result_type,
        );
        state.builder.jump(join, vec![error]);

        state.builder.switch_to(join);
        Ok(result)
    }
}
