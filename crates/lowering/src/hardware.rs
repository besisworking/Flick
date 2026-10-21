//! Память устройств (`DmaRegion`, правило F) в IR.
//!
//! Значение — структура `{ address, byteCount }`. Чтение и запись — обращения к памяти
//! устройства по значению (`device_read`, `device_write`: каждое — ровно одно обращение,
//! оптимизатор их не склеивает и не убирает) с проверкой границ перед обращением.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, EnumId, IntegerType, IrType, Operation,
    StructId, StructLayout, Terminator, TrapCode, ValueId,
};
use source_files::Span;
use syntax_tree::{Argument, Expression, ExpressionKind};
use type_checking::{Primitive, Type};

use crate::lowerer::{FunctionState, Lowerer, LoweringResult, unsupported};

impl Lowerer<'_> {
    /// Раскладка `DmaRegion`: адрес и число байтов.
    pub(crate) fn dma_layout(&mut self) -> StructId {
        if let Some(id) = self.dma_layout_id {
            return id;
        }
        let id = StructId(self.module.structs.len());
        let index = IrType::Integer(IntegerType::INDEX);
        self.module.structs.push(StructLayout {
            name: "DmaRegion".to_string(),
            fields: vec![
                ("address".to_string(), index.clone()),
                ("byteCount".to_string(), index),
            ],
        });
        self.dma_layout_id = Some(id);
        id
    }

    /// `DmaRegion.Allocate(n)`, `buffer.Read<T>(offset)`, `buffer.Write(offset, value)`,
    /// `buffer.DeviceAddress()`, `buffer.ByteCount()`, `buffer.Release()`.
    pub(crate) fn lower_dma_method(
        &mut self,
        state: &mut FunctionState,
        name: &str,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let index = IrType::Integer(IntegerType::INDEX);
        if name == "Allocate" {
            let [byte_count] = arguments else {
                return unsupported(expression.span, "`Allocate` without a size");
            };
            let IrType::Enum(result) = result_type else {
                return unsupported(expression.span, "`Allocate` without a `Result`");
            };
            let byte_count = self.lower_expression(state, &byte_count.value)?;
            return self.lower_dma_allocate(state, byte_count, result, expression);
        }
        let ExpressionKind::Member { object, .. } = &callee.kind else {
            return unsupported(callee.span, "device memory without a value");
        };
        let region = self.lower_expression(state, object)?;
        let address = self.append(
            state,
            Operation::ExtractField {
                value: region,
                field: 0,
            },
            index.clone(),
        );
        match name {
            "DeviceAddress" => Ok(address),
            "ByteCount" => Ok(self.append(
                state,
                Operation::ExtractField {
                    value: region,
                    field: 1,
                },
                index,
            )),
            "Release" => {
                self.append(state, Operation::DmaRelease { address }, IrType::Unit);
                Ok(self.constant(state, Constant::Unit, IrType::Unit))
            }
            "Read" | "Write" => {
                let ordered = crate::expressions::order_arguments(
                    arguments,
                    &[
                        type_checking::FieldInfo::new(Some("offset".to_string()), Type::Error),
                        type_checking::FieldInfo::new(Some("value".to_string()), Type::Error),
                    ],
                );
                let Some(offset) = ordered[0] else {
                    return unsupported(expression.span, "device memory without an offset");
                };
                let offset = self.lower_expression(state, &offset.value)?;
                let element_type = if name == "Read" {
                    result_type.clone()
                } else {
                    let Some(value) = ordered[1] else {
                        return unsupported(expression.span, "`Write` without a value");
                    };
                    self.expression_ir_type(state, &value.value)?
                };
                let IrType::Integer(integer) = element_type else {
                    return unsupported(expression.span, "device memory of a non-integer");
                };
                let size = u64::from(integer.bits / 8);
                self.check_device_bounds(state, region, offset, size, expression.span)?;
                let target = self.append(
                    state,
                    Operation::Binary {
                        operator: BinaryOperator::Add,
                        mode: ArithmeticMode::Wrapping,
                        left: address,
                        right: offset,
                    },
                    IrType::Integer(IntegerType::INDEX),
                );
                if name == "Read" {
                    return Ok(self.append(
                        state,
                        Operation::DeviceRead {
                            address: target,
                            offset: 0,
                        },
                        result_type,
                    ));
                }
                let Some(value) = ordered[1] else {
                    return unsupported(expression.span, "`Write` without a value");
                };
                let value = self.lower_expression(state, &value.value)?;
                self.append(
                    state,
                    Operation::DeviceWrite {
                        address: target,
                        offset: 0,
                        value,
                    },
                    IrType::Unit,
                );
                Ok(self.constant(state, Constant::Unit, IrType::Unit))
            }
            _ => unsupported(expression.span, format!("`DmaRegion.{name}`")),
        }
    }

    /// `offset + size > byteCount` — остановка до обращения: чужая память не трогается.
    fn check_device_bounds(
        &mut self,
        state: &mut FunctionState,
        region: ValueId,
        offset: ValueId,
        size: u64,
        _span: Span,
    ) -> LoweringResult<()> {
        let index = IrType::Integer(IntegerType::INDEX);
        let byte_count = self.append(
            state,
            Operation::ExtractField {
                value: region,
                field: 1,
            },
            index.clone(),
        );
        let size = self.constant(state, Constant::Integer(i128::from(size)), index.clone());
        let end = self.append(
            state,
            Operation::Binary {
                operator: BinaryOperator::Add,
                mode: ArithmeticMode::Checked,
                left: offset,
                right: size,
            },
            index,
        );
        let outside = self.append(
            state,
            Operation::Compare {
                comparison: Comparison::Greater,
                left: end,
                right: byte_count,
            },
            IrType::Boolean,
        );
        let trap = state.builder.create_block();
        let inside = state.builder.create_block();
        state.builder.terminate(Terminator::Branch {
            condition: outside,
            if_true: trap,
            if_false: inside,
        });
        state.builder.switch_to(trap);
        state
            .builder
            .terminate(Terminator::Trap(TrapCode::DeviceAccessOutOfBounds));
        state.builder.switch_to(inside);
        Ok(())
    }

    /// Адрес от системы → `Ok(DmaRegion{address, byteCount})` или `Error(RegionFull)`.
    fn lower_dma_allocate(
        &mut self,
        state: &mut FunctionState,
        byte_count: ValueId,
        result: EnumId,
        expression: &Expression,
    ) -> LoweringResult<ValueId> {
        let Type::Named {
            arguments: result_arguments,
            ..
        } = self.expression_type(state, expression)
        else {
            return unsupported(expression.span, "`Allocate` without a `Result`");
        };
        let (Some(memory_error), Some(result_symbol)) =
            (result_arguments.get(1).cloned(), self.result_symbol)
        else {
            return unsupported(expression.span, "`Allocate` without `MemoryError`");
        };
        let address_result = Type::Named {
            symbol: result_symbol,
            arguments: vec![Type::Primitive(Primitive::Index), memory_error],
        };
        let address_layout = self.enum_layout(&address_result, expression.span)?;
        let allocated = self.append(
            state,
            Operation::DmaAllocate {
                byte_count,
                result: address_layout,
            },
            IrType::Enum(address_layout),
        );
        let address_ok = self.result_variant(address_layout, "Ok");
        let address_error = self.result_variant(address_layout, "Error");
        let region_ok = self.result_variant(result, "Ok");
        let region_error = self.result_variant(result, "Error");
        let tag = self.append(
            state,
            Operation::VariantTag { value: allocated },
            IrType::Integer(IntegerType::TAG),
        );
        let ok_number = self.constant(
            state,
            Constant::Integer(address_ok as i128),
            IrType::Integer(IntegerType::TAG),
        );
        let is_ok = self.append(
            state,
            Operation::Compare {
                comparison: Comparison::Equal,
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
        state.builder.terminate(Terminator::Branch {
            condition: is_ok,
            if_true: ok_block,
            if_false: error_block,
        });

        state.builder.switch_to(ok_block);
        let address = self.append(
            state,
            Operation::ExtractVariantField {
                value: allocated,
                variant: address_ok,
                field: 0,
            },
            IrType::Integer(IntegerType::INDEX),
        );
        let layout = self.dma_layout();
        let region = self.append(
            state,
            Operation::MakeStruct {
                layout,
                fields: vec![address, byte_count],
            },
            IrType::Struct(layout),
        );
        let made = self.append(
            state,
            Operation::MakeVariant {
                layout: result,
                variant: region_ok,
                payload: vec![region],
            },
            IrType::Enum(result),
        );
        state.builder.jump(join, vec![made]);

        state.builder.switch_to(error_block);
        let error_type =
            self.module.enums[address_layout.0].variants[address_error].payload[0].clone();
        let reason = self.append(
            state,
            Operation::ExtractVariantField {
                value: allocated,
                variant: address_error,
                field: 0,
            },
            error_type,
        );
        let failed = self.append(
            state,
            Operation::MakeVariant {
                layout: result,
                variant: region_error,
                payload: vec![reason],
            },
            IrType::Enum(result),
        );
        state.builder.jump(join, vec![failed]);
        state.builder.switch_to(join);
        Ok(joined)
    }
}
