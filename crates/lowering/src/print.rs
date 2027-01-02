//! Печать любого значения: составные значения раскладываются в последовательность простых
//! `Print` при переводе (тип известен статически) — без рефлексии и новых команд исполнителей.
//! Вид — литерал Flick: структура `Имя{поле: значение, …}`, перечисление `Имя.Вариант(…)`,
//! массив `[a, b, c]`; вложенный текст показывается в кавычках.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, IntegerType, IrType, Operation,
    Terminator, ValueId,
};

use crate::lowerer::{FunctionState, Local, Lowerer, LoweringResult};

/// Имя типа для показа: короткое, без модуля и параметров типа (`show.Point` → `Point`,
/// `Option<int32>` → `Option`) — вид литерала Flick.
fn display_name(name: &str) -> &str {
    let name = name.rsplit('.').next().unwrap_or(name);
    match name.find('<') {
        Some(at) => &name[..at],
        None => name,
    }
}

impl Lowerer<'_> {
    /// `Console.Print(value)` / `Console.PrintLine(value)`: печатает значение видом литерала
    /// Flick. `newline` — перевод строки после всего значения; `fraction_digits` — цифры
    /// после точки для дробных на верхнем уровне.
    pub(crate) fn lower_print_value(
        &mut self,
        state: &mut FunctionState,
        value: ValueId,
        fraction_digits: Option<u8>,
        newline: bool,
    ) -> LoweringResult<()> {
        let value_type = state.builder.value_type(value).clone();
        self.print_part(state, value, &value_type, fraction_digits, false)?;
        if newline {
            self.append(
                state,
                Operation::Print {
                    value: None,
                    fraction_digits: None,
                    newline: true,
                },
                IrType::Unit,
            );
        }
        Ok(())
    }

    /// Часть значения: простые — одной командой `Print`, составные — разбор по типу.
    /// `quoted` — вложенный текст показывается в кавычках (как литерал).
    fn print_part(
        &mut self,
        state: &mut FunctionState,
        value: ValueId,
        value_type: &IrType,
        fraction_digits: Option<u8>,
        quoted: bool,
    ) -> LoweringResult<()> {
        match value_type {
            IrType::Struct(layout) => {
                let layout = self.module.structs[layout.0].clone();
                self.print_text(state, &format!("{}{{", display_name(&layout.name)))?;
                for (index, (name, field_type)) in layout.fields.iter().enumerate() {
                    if index > 0 {
                        self.print_text(state, ", ")?;
                    }
                    self.print_text(state, &format!("{name}: "))?;
                    let field = self.append(
                        state,
                        Operation::ExtractField {
                            value,
                            field: index,
                        },
                        field_type.clone(),
                    );
                    self.print_part(state, field, field_type, None, true)?;
                }
                self.print_text(state, "}")
            }
            IrType::Enum(layout) => {
                let layout = self.module.enums[layout.0].clone();
                let tag = self.append(
                    state,
                    Operation::VariantTag { value },
                    IrType::Integer(IntegerType::TAG),
                );
                let mut chain = self.chain_start(None);
                for (index, variant) in layout.variants.iter().enumerate() {
                    // Последний вариант — без проверки: полнота известна по типу.
                    let matches = if index + 1 == layout.variants.len() {
                        self.constant(state, Constant::Boolean(true), IrType::Boolean)
                    } else {
                        let expected = self.constant(
                            state,
                            Constant::Integer(index as i128),
                            IrType::Integer(IntegerType::TAG),
                        );
                        self.append(
                            state,
                            Operation::Compare {
                                comparison: Comparison::Equal,
                                left: tag,
                                right: expected,
                            },
                            IrType::Boolean,
                        )
                    };
                    self.chain_case(state, &mut chain, matches);
                    self.print_text(
                        state,
                        &format!("{}.{}", display_name(&layout.name), variant.name),
                    )?;
                    if !variant.payload.is_empty() {
                        self.print_text(state, "(")?;
                        for (field, field_type) in variant.payload.iter().enumerate() {
                            if field > 0 {
                                self.print_text(state, ", ")?;
                            }
                            let part = self.append(
                                state,
                                Operation::ExtractVariantField {
                                    value,
                                    variant: index,
                                    field,
                                },
                                field_type.clone(),
                            );
                            self.print_part(state, part, field_type, None, true)?;
                        }
                        self.print_text(state, ")")?;
                    }
                    self.chain_case_end(state, &chain, None);
                }
                state.builder.terminate(Terminator::Unreachable);
                self.chain_finish(state, chain, None);
                Ok(())
            }
            IrType::Array(element) => {
                self.print_text(state, "[")?;
                let count = self.append(
                    state,
                    Operation::ArrayCount { array: value },
                    IrType::Integer(IntegerType::INDEX),
                );
                let zero = self.constant(
                    state,
                    Constant::Integer(0),
                    IrType::Integer(IntegerType::INDEX),
                );
                let Local::Pointer(counter) = self.store_in_new_slot(state, zero) else {
                    unreachable!("store_in_new_slot всегда даёт указатель");
                };
                let (header, step, exit) = self.begin_loop(state);
                let index = self.append(
                    state,
                    Operation::Load { pointer: counter },
                    IrType::Integer(IntegerType::INDEX),
                );
                let more = self.append(
                    state,
                    Operation::Compare {
                        comparison: Comparison::Less,
                        left: index,
                        right: count,
                    },
                    IrType::Boolean,
                );
                let body = state.builder.create_block();
                state.builder.branch(more, body, exit, body);
                state.builder.switch_to(body);
                // Запятая между элементами (перед первым — нет).
                let not_first = self.append(
                    state,
                    Operation::Compare {
                        comparison: Comparison::Greater,
                        left: index,
                        right: zero,
                    },
                    IrType::Boolean,
                );
                let separator = state.builder.create_block();
                let after_separator = state.builder.create_block();
                state
                    .builder
                    .branch(not_first, separator, after_separator, after_separator);
                state.builder.switch_to(separator);
                self.print_text(state, ", ")?;
                state.builder.jump(after_separator, Vec::new());
                state.builder.switch_to(after_separator);
                let address = self.append(
                    state,
                    Operation::ArrayElementAddress {
                        array: value,
                        index,
                    },
                    IrType::pointer_to(element.as_ref().clone()),
                );
                let item = self.append(
                    state,
                    Operation::Load { pointer: address },
                    element.as_ref().clone(),
                );
                self.print_part(state, item, element, None, true)?;
                let one = self.constant(
                    state,
                    Constant::Integer(1),
                    IrType::Integer(IntegerType::INDEX),
                );
                let next = self.append(
                    state,
                    Operation::Binary {
                        operator: BinaryOperator::Add,
                        mode: ArithmeticMode::Wrapping,
                        left: index,
                        right: one,
                    },
                    IrType::Integer(IntegerType::INDEX),
                );
                self.append(
                    state,
                    Operation::Store {
                        pointer: counter,
                        value: next,
                    },
                    IrType::Unit,
                );
                self.end_loop(state, header, step, exit);
                self.print_text(state, "]")
            }
            IrType::Text if quoted => {
                self.print_text(state, "\"")?;
                self.append(
                    state,
                    Operation::Print {
                        value: Some(value),
                        fraction_digits: None,
                        newline: false,
                    },
                    IrType::Unit,
                );
                self.print_text(state, "\"")
            }
            _ => {
                self.append(
                    state,
                    Operation::Print {
                        value: Some(value),
                        fraction_digits,
                        newline: false,
                    },
                    IrType::Unit,
                );
                Ok(())
            }
        }
    }

    /// Кусок литерала: постоянный текст одной командой `Print`.
    fn print_text(&mut self, state: &mut FunctionState, text: &str) -> LoweringResult<()> {
        let value = self.constant(state, Constant::Text(text.to_string()), IrType::Text);
        self.append(
            state,
            Operation::Print {
                value: Some(value),
                fraction_digits: None,
                newline: false,
            },
            IrType::Unit,
        );
        Ok(())
    }
}
