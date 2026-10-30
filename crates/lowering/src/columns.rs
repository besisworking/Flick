//! `Columns<T>`: массив структур, хранимый по столбцам (`types-v1.md`, раздел 17).
//!
//! В IR это структура «число элементов + по массиву на каждое поле `T`». Элемент
//! `particles[i]` собирается из столбцов, запись `particles[i] = p` раскладывается по ним,
//! а `particles[i].position` читает и пишет только свой столбец — ради этого всё и
//! затевается: цикл по одному полю идёт по плотному массиву.

use std::collections::HashMap;

use intermediate_representation::{
    Comparison, Constant, IntegerType, IrType, Operation, StructId, StructLayout, ValueId,
};
use name_resolution::SymbolId;
use source_files::Span;
use syntax_tree::{Argument, Expression, ExpressionKind};
use type_checking::Type;

use crate::expressions::order_arguments;
use crate::lowerer::{FunctionState, Lowerer, LoweringResult, unsupported};

const INDEX: IrType = IrType::Integer(IntegerType::INDEX);

/// Раскладки `Columns<T>` по раскладке элемента.
pub(crate) type ColumnsLayouts = HashMap<StructId, StructId>;

impl Lowerer<'_> {
    /// Раскладка `Columns<T>` для структуры `element`: `count`, затем столбец каждого поля.
    pub(crate) fn columns_layout(&mut self, element: StructId) -> StructId {
        if let Some(&layout) = self.columns_layouts.get(&element) {
            return layout;
        }
        let element_layout = &self.module.structs[element.0];
        let mut fields = vec![("count".to_string(), INDEX)];
        for (name, field_type) in &element_layout.fields {
            fields.push((name.clone(), IrType::Array(Box::new(field_type.clone()))));
        }
        let name = format!("Columns<{}>", element_layout.name);
        let layout = StructId(self.module.structs.len());
        self.module.structs.push(StructLayout { name, fields });
        self.columns_layouts.insert(element, layout);
        layout
    }

    /// Тип элемента, если это `Columns<T>`.
    pub(crate) fn columns_element_type(&self, value_type: &Type) -> Option<Type> {
        match value_type {
            Type::Named { symbol, arguments }
                if Some(*symbol) == self.columns_symbol && arguments.len() == 1 =>
            {
                Some(arguments[0].clone())
            }
            _ => None,
        }
    }

    /// `particles[i]`, где `particles` — `Columns<T>`: столбцы и номер (`None` — это другое).
    pub(crate) fn columns_element_access(
        &mut self,
        state: &mut FunctionState,
        expression: &Expression,
    ) -> LoweringResult<Option<(ValueId, ValueId)>> {
        let ExpressionKind::Index { object, index } = &expression.kind else {
            return Ok(None);
        };
        let object_type = self.expression_type(state, object);
        if self.columns_element_type(&object_type).is_none() {
            return Ok(None);
        }
        let columns = self.lower_expression(state, object)?;
        let index = self.lower_expression(state, index)?;
        Ok(Some((columns, index)))
    }

    /// Адрес поля `field` элемента `index` — место в его столбце.
    pub(crate) fn column_address(
        &mut self,
        state: &mut FunctionState,
        columns: ValueId,
        field: usize,
        index: ValueId,
    ) -> ValueId {
        let IrType::Struct(layout) = state.builder.value_type(columns).clone() else {
            unreachable!("столбцы — структура");
        };
        let column_type = self.module.structs[layout.0].fields[field + 1].1.clone();
        let IrType::Array(element) = column_type.clone() else {
            unreachable!("столбец — массив");
        };
        let column = self.append(
            state,
            Operation::ExtractField {
                value: columns,
                field: field + 1,
            },
            column_type,
        );
        self.append(
            state,
            Operation::ArrayElementAddress {
                array: column,
                index,
            },
            IrType::pointer_to(*element),
        )
    }

    /// Элемент `index`, собранный из всех столбцов.
    pub(crate) fn gather_columns_element(
        &mut self,
        state: &mut FunctionState,
        columns: ValueId,
        index: ValueId,
        element: StructId,
    ) -> ValueId {
        let field_types: Vec<IrType> = self.module.structs[element.0]
            .fields
            .iter()
            .map(|(_, field_type)| field_type.clone())
            .collect();
        let mut values = Vec::new();
        for (field, field_type) in field_types.into_iter().enumerate() {
            let pointer = self.column_address(state, columns, field, index);
            values.push(self.append(state, Operation::Load { pointer }, field_type));
        }
        self.append(
            state,
            Operation::MakeStruct {
                layout: element,
                fields: values,
            },
            IrType::Struct(element),
        )
    }

    /// `particles[i] = value`: каждое поле — в свой столбец.
    pub(crate) fn scatter_columns_element(
        &mut self,
        state: &mut FunctionState,
        columns: ValueId,
        index: ValueId,
        value: ValueId,
    ) {
        let IrType::Struct(element) = state.builder.value_type(value).clone() else {
            unreachable!("элемент столбцов — структура");
        };
        let field_types: Vec<IrType> = self.module.structs[element.0]
            .fields
            .iter()
            .map(|(_, field_type)| field_type.clone())
            .collect();
        for (field, field_type) in field_types.into_iter().enumerate() {
            let part = self.append(state, Operation::ExtractField { value, field }, field_type);
            let pointer = self.column_address(state, columns, field, index);
            self.append(
                state,
                Operation::Store {
                    pointer,
                    value: part,
                },
                IrType::Unit,
            );
        }
    }

    /// `frame.NewColumns(count, initial)`: по массиву на поле, каждый залит своим полем
    /// `initial`. Нет места хотя бы для одного — `Error` первого отказа.
    pub(crate) fn lower_new_columns(
        &mut self,
        state: &mut FunctionState,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let span = expression.span;
        let ExpressionKind::Member { object, .. } = &callee.kind else {
            return unsupported(callee.span, "`NewColumns` without a region");
        };
        let IrType::Enum(result) = result_type else {
            return unsupported(span, "`NewColumns` without a `Result`");
        };
        let parameters = [
            type_checking::FieldInfo::new(Some("count".to_string()), Type::Error),
            type_checking::FieldInfo::new(Some("initial".to_string()), Type::Error),
        ];
        let ordered = order_arguments(arguments, &parameters);
        let [Some(count), Some(initial_argument)] = ordered.as_slice() else {
            return unsupported(span, "`NewColumns` with missing values");
        };
        let region = self.lower_expression(state, object)?;
        let count = self.lower_expression(state, &count.value)?;
        let initial_type = self.expression_type(state, &initial_argument.value);
        let initial = self.lower_expression(state, &initial_argument.value)?;
        let IrType::Struct(element) = state.builder.value_type(initial).clone() else {
            return unsupported(span, "`Columns` of a value that is not a struct");
        };
        let layout = self.columns_layout(element);
        let field_types = self.columns_field_types(&initial_type, span)?;
        let ok_variant = self.result_variant(result, "Ok");
        let error_variant = self.result_variant(result, "Error");
        // Вложенные ветвления: «есть место — следующий столбец, нет — `Error`»; у каждого
        // своя точка слияния, их итоги передаются наружу по очереди.
        let mut merges: Vec<(intermediate_representation::BlockId, ValueId)> = Vec::new();
        let mut columns = vec![count];
        for (field, field_type) in field_types.iter().enumerate() {
            let lowered = self.lower_type(field_type, span)?;
            let part = self.append(
                state,
                Operation::ExtractField {
                    value: initial,
                    field,
                },
                lowered.clone(),
            );
            let allocation_type = Type::Named {
                symbol: self.result_symbol.unwrap_or(SymbolId(0)),
                arguments: vec![
                    Type::Named {
                        symbol: self.array_symbol.unwrap_or(SymbolId(0)),
                        arguments: vec![field_type.clone()],
                    },
                    Type::Named {
                        symbol: self.memory_error_symbol.unwrap_or(SymbolId(0)),
                        arguments: Vec::new(),
                    },
                ],
            };
            let allocation_layout = self.enum_layout(&allocation_type, span)?;
            let allocated = self.append(
                state,
                Operation::RegionAllocateArray {
                    region,
                    count,
                    initial: part,
                    result: allocation_layout,
                },
                IrType::Enum(allocation_layout),
            );
            let allocation_ok = self.result_variant(allocation_layout, "Ok");
            let allocation_error = self.result_variant(allocation_layout, "Error");
            let tag = self.append(
                state,
                Operation::VariantTag { value: allocated },
                IrType::Integer(IntegerType::TAG),
            );
            let error_tag = self.constant(
                state,
                Constant::Integer(allocation_error as i128),
                IrType::Integer(IntegerType::TAG),
            );
            let failed = self.append(
                state,
                Operation::Compare {
                    comparison: Comparison::Equal,
                    left: tag,
                    right: error_tag,
                },
                IrType::Boolean,
            );
            let refuse = state.builder.create_block();
            let next = state.builder.create_block();
            let merge = state.builder.create_block();
            let merged = state
                .builder
                .add_block_parameter(merge, IrType::Enum(result));
            merges.push((merge, merged));
            state.builder.branch(failed, refuse, next, merge);
            state.builder.switch_to(refuse);
            let error_type = self.module.enums[allocation_layout.0].variants[allocation_error]
                .payload[0]
                .clone();
            let error = self.append(
                state,
                Operation::ExtractVariantField {
                    value: allocated,
                    variant: allocation_error,
                    field: 0,
                },
                error_type,
            );
            let refused = self.append(
                state,
                Operation::MakeVariant {
                    layout: result,
                    variant: error_variant,
                    payload: vec![error],
                },
                IrType::Enum(result),
            );
            state.builder.jump(merge, vec![refused]);
            state.builder.switch_to(next);
            columns.push(self.append(
                state,
                Operation::ExtractVariantField {
                    value: allocated,
                    variant: allocation_ok,
                    field: 0,
                },
                IrType::Array(Box::new(lowered)),
            ));
        }
        let value = self.append(
            state,
            Operation::MakeStruct {
                layout,
                fields: columns,
            },
            IrType::Struct(layout),
        );
        let made = self.append(
            state,
            Operation::MakeVariant {
                layout: result,
                variant: ok_variant,
                payload: vec![value],
            },
            IrType::Enum(result),
        );
        let mut outcome = made;
        for (merge, merged) in merges.into_iter().rev() {
            state.builder.jump(merge, vec![outcome]);
            state.builder.switch_to(merge);
            outcome = merged;
        }
        Ok(outcome)
    }

    /// Типы полей структуры `element` (с подставленными аргументами типа).
    fn columns_field_types(&self, element: &Type, span: Span) -> LoweringResult<Vec<Type>> {
        let Type::Named { symbol, arguments } = element else {
            return unsupported(span, "`Columns` of a value that is not a struct");
        };
        let Some(fields) = self.typed.struct_fields.get(symbol) else {
            return unsupported(span, "`Columns` of a value that is not a struct");
        };
        Ok(fields
            .iter()
            .map(|field| field.field_type.substitute_parameters(*symbol, arguments))
            .collect())
    }
}
