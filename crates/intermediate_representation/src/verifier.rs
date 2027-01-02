//! Проверка IR: ловит ошибки перевода раньше, чем они превратятся в неверный машинный код.
//!
//! Проверяется:
//! - каждое значение определено ровно один раз, и определение «видно» в месте использования
//!   (оно раньше в том же блоке или в блоке, через который проходит любой путь сюда —
//!   доминирует);
//! - типы операндов каждой команды и перехода;
//! - номера полей, вариантов, функций и блоков существуют.

use std::collections::HashSet;

use crate::{
    ArithmeticMode, BinaryOperator, BlockId, Constant, ConversionMode, Function, IrType,
    MathFunction, Module, Operation, Terminator, UnaryOperator, ValueId, render_type,
};

/// Ошибка в IR: функция и описание.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationError {
    pub function: String,
    pub message: String,
}

impl std::fmt::Display for VerificationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "in `{}`: {}", self.function, self.message)
    }
}

/// Проверяет весь модуль. Пустой список — IR корректен.
pub fn verify_module(module: &Module) -> Vec<VerificationError> {
    let everything: Vec<usize> = (0..module.functions.len()).collect();
    verify_functions(module, &everything)
}

/// Проверяет названные функции модуля (например, только нужные программе).
pub fn verify_functions(module: &Module, indices: &[usize]) -> Vec<VerificationError> {
    // Функции проверяются независимо — на всех ядрах, кусками подряд (ошибки — по порядку
    // функций).
    let count = indices.len();
    let thread_count = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(count.div_ceil(64).max(1));
    if thread_count <= 1 {
        return indices
            .iter()
            .flat_map(|index| verify_function(module, *index))
            .collect();
    }
    let chunk = count.div_ceil(thread_count);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..thread_count)
            .map(|part| {
                scope.spawn(move || {
                    indices[part * chunk..((part + 1) * chunk).min(count)]
                        .iter()
                        .flat_map(|index| verify_function(module, *index))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    })
}

/// Проверяет одну функцию модуля (номер `index`): после её изменения не нужно проверять
/// весь модуль заново.
pub fn verify_function(module: &Module, index: usize) -> Vec<VerificationError> {
    let function = &module.functions[index];
    let mut verifier = FunctionVerifier {
        module,
        function,
        errors: Vec::new(),
    };
    verifier.verify();
    verifier
        .errors
        .into_iter()
        .map(|message| VerificationError {
            function: function.name.clone(),
            message,
        })
        .collect()
}

/// Где определено значение: блок и позиция (`None` — параметр блока).
#[derive(Debug, Clone, Copy)]
struct Definition {
    block: usize,
    position: Option<usize>,
}

struct FunctionVerifier<'a> {
    module: &'a Module,
    function: &'a Function,
    errors: Vec<String>,
}

impl FunctionVerifier<'_> {
    fn error(&mut self, message: String) {
        self.errors.push(message);
    }

    fn type_name(&self, value_type: &IrType) -> String {
        render_type(self.module, value_type)
    }

    fn verify(&mut self) {
        let function = self.function;
        if function.blocks.is_empty() {
            self.error("the function has no blocks".to_string());
            return;
        }
        if function.parameters != function.blocks[0].parameters {
            self.error("the parameters of the function differ from those of block0".to_string());
        }
        let Some(definitions) = self.collect_definitions() else {
            return;
        };
        let reachable = self.reachable_blocks();
        let dominators = self.dominators(&reachable);

        for (block_index, block) in function.blocks.iter().enumerate() {
            let is_reachable = reachable.contains(&block_index);
            let check_use = |verifier: &mut Self, value: ValueId, position: usize| {
                if !is_reachable {
                    return;
                }
                let Some(definition) = definitions[value.0] else {
                    verifier.error(format!("v{} is used but never defined", value.0));
                    return;
                };
                let is_visible = if definition.block == block_index {
                    definition
                        .position
                        .is_none_or(|defined_at| defined_at < position)
                } else {
                    dominators[block_index].contains(&definition.block)
                };
                if !is_visible {
                    verifier.error(format!(
                        "v{} is used in block{block_index} where its definition is not visible",
                        value.0
                    ));
                }
            };
            for (position, instruction) in block.instructions.iter().enumerate() {
                for operand in instruction.operation.operands() {
                    check_use(self, operand, position);
                }
                self.verify_operation(instruction.result, &instruction.operation);
            }
            let end = block.instructions.len();
            for operand in block.terminator.operands() {
                check_use(self, operand, end);
            }
            self.verify_terminator(block_index, &block.terminator);
        }
    }

    /// Каждое значение определено ровно один раз и имеет тип.
    fn collect_definitions(&mut self) -> Option<Vec<Option<Definition>>> {
        let function = self.function;
        let mut definitions: Vec<Option<Definition>> = vec![None; function.value_types.len()];
        let mut is_valid = true;
        let mut define =
            |verifier: &mut Self, value: ValueId, definition: Definition| match definitions
                .get_mut(value.0)
            {
                None => {
                    verifier.error(format!("v{} has no type", value.0));
                    is_valid = false;
                }
                Some(Some(_)) => {
                    verifier.error(format!("v{} is defined more than once", value.0));
                    is_valid = false;
                }
                Some(slot) => *slot = Some(definition),
            };
        for (block_index, block) in function.blocks.iter().enumerate() {
            for parameter in &block.parameters {
                define(
                    self,
                    *parameter,
                    Definition {
                        block: block_index,
                        position: None,
                    },
                );
            }
            for (position, instruction) in block.instructions.iter().enumerate() {
                define(
                    self,
                    instruction.result,
                    Definition {
                        block: block_index,
                        position: Some(position),
                    },
                );
            }
        }
        let operand_count = function
            .blocks
            .iter()
            .flat_map(|block| {
                block
                    .instructions
                    .iter()
                    .flat_map(|instruction| instruction.operation.operands())
                    .chain(block.terminator.operands())
            })
            .filter(|operand| operand.0 >= function.value_types.len())
            .count();
        if operand_count > 0 {
            self.error(format!(
                "{operand_count} operand(s) refer to values that do not exist"
            ));
            is_valid = false;
        }
        is_valid.then_some(definitions)
    }

    fn successors(&self, block: usize) -> Vec<usize> {
        match &self.function.blocks[block].terminator {
            Terminator::Jump { target, .. } => vec![target.0],
            Terminator::Branch {
                if_true, if_false, ..
            } => vec![if_true.0, if_false.0],
            Terminator::Return(_) | Terminator::Unreachable | Terminator::Trap(_) => Vec::new(),
        }
        .into_iter()
        .filter(|target| *target < self.function.blocks.len())
        .collect()
    }

    fn reachable_blocks(&self) -> HashSet<usize> {
        let mut reachable = HashSet::from([0]);
        let mut pending = vec![0];
        while let Some(block) = pending.pop() {
            for successor in self.successors(block) {
                if reachable.insert(successor) {
                    pending.push(successor);
                }
            }
        }
        reachable
    }

    /// Для каждого достижимого блока — блоки, через которые проходит любой путь к нему
    /// от входа (включая сам блок). Простой итеративный алгоритм: функции небольшие.
    fn dominators(&self, reachable: &HashSet<usize>) -> Vec<HashSet<usize>> {
        let block_count = self.function.blocks.len();
        let mut predecessors: Vec<Vec<usize>> = vec![Vec::new(); block_count];
        for &block in reachable {
            for successor in self.successors(block) {
                predecessors[successor].push(block);
            }
        }
        let everything: HashSet<usize> = reachable.clone();
        let mut dominators: Vec<HashSet<usize>> = (0..block_count)
            .map(|block| {
                if block == 0 {
                    HashSet::from([0])
                } else {
                    everything.clone()
                }
            })
            .collect();
        let mut order: Vec<usize> = reachable
            .iter()
            .copied()
            .filter(|block| *block != 0)
            .collect();
        order.sort_unstable();
        let mut is_changed = true;
        while is_changed {
            is_changed = false;
            for &block in &order {
                let mut common: Option<HashSet<usize>> = None;
                for predecessor in &predecessors[block] {
                    common = Some(match common {
                        None => dominators[*predecessor].clone(),
                        Some(current) => current
                            .intersection(&dominators[*predecessor])
                            .copied()
                            .collect(),
                    });
                }
                let mut updated = common.unwrap_or_default();
                updated.insert(block);
                if updated != dominators[block] {
                    dominators[block] = updated;
                    is_changed = true;
                }
            }
        }
        dominators
    }

    fn value_type(&self, value: ValueId) -> &IrType {
        &self.function.value_types[value.0]
    }

    fn expect_type(&mut self, value: ValueId, expected: &IrType, role: &str) {
        let actual = self.value_type(value).clone();
        if &actual != expected {
            self.error(format!(
                "{role} v{} has type `{}`, expected `{}`",
                value.0,
                self.type_name(&actual),
                self.type_name(expected)
            ));
        }
    }

    fn option_payload(&mut self, layout: crate::EnumId) -> Option<IrType> {
        let Some(enumeration) = self.module.enums.get(layout.0) else {
            self.error(format!("enum layout {} does not exist", layout.0));
            return None;
        };
        let some = enumeration
            .variants
            .iter()
            .find(|variant| variant.name == "Some" && variant.payload.len() == 1);
        if some.is_none() {
            self.error(format!("`{}` is not an `Option`", enumeration.name));
        }
        some.map(|variant| variant.payload[0].clone())
    }

    fn verify_operation(&mut self, result: ValueId, operation: &Operation) {
        let result_type = self.value_type(result).clone();
        match operation {
            Operation::Constant(constant) => {
                let is_valid = match (constant, &result_type) {
                    (Constant::Unit, IrType::Unit)
                    | (Constant::Boolean(_), IrType::Boolean)
                    | (Constant::Float(_), IrType::Float32 | IrType::Float64)
                    | (Constant::Text(_), IrType::Text) => true,
                    (Constant::Integer(value), IrType::Integer(integer)) => {
                        integer.contains(*value)
                    }
                    _ => false,
                };
                if !is_valid {
                    self.error(format!(
                        "the constant {constant:?} does not fit `{}`",
                        self.type_name(&result_type)
                    ));
                }
            }
            Operation::RegionMark { region } => {
                self.expect_type(*region, &IrType::Region, "the region");
                self.expect_result(&result_type, &IrType::Integer(crate::IntegerType::INDEX));
            }
            Operation::RegionRewind { region, mark } => {
                self.expect_type(*region, &IrType::Region, "the region");
                self.expect_type(
                    *mark,
                    &IrType::Integer(crate::IntegerType::INDEX),
                    "the mark",
                );
                self.expect_result(&result_type, &IrType::Unit);
            }
            Operation::ReadBytes {
                array,
                index,
                width,
                ..
            }
            | Operation::WriteBytes {
                array,
                index,
                width,
                ..
            } => {
                self.expect_type(
                    *array,
                    &IrType::Array(Box::new(IrType::integer(8, false))),
                    "the bytes",
                );
                self.expect_type(
                    *index,
                    &IrType::Integer(crate::IntegerType::INDEX),
                    "the number",
                );
                if !matches!(width, 2 | 4 | 8) {
                    self.error(format!("bytes are read by 2, 4 or 8, not by {width}"));
                }
                let number = IrType::integer(u32::from(*width) * 8, false);
                if let Operation::WriteBytes { value, .. } = operation {
                    self.expect_type(*value, &number, "the value");
                    self.expect_result(&result_type, &IrType::Unit);
                } else {
                    self.expect_result(&result_type, &number);
                }
            }
            Operation::Select {
                condition,
                if_true,
                if_false,
            } => {
                self.expect_type(*condition, &IrType::Boolean, "the condition");
                self.expect_type(*if_true, &result_type, "the first choice");
                self.expect_type(*if_false, &result_type, "the second choice");
                if !matches!(
                    result_type,
                    IrType::Integer(_) | IrType::Boolean | IrType::Float32 | IrType::Float64
                ) {
                    self.error(format!(
                        "`select` chooses only numbers, not `{result_type:?}`"
                    ));
                }
            }
            Operation::Unary { operator, operand } => {
                self.expect_type(*operand, &result_type, "the operand");
                let is_valid = match operator {
                    UnaryOperator::Negate => matches!(
                        result_type,
                        IrType::Integer(_) | IrType::Float32 | IrType::Float64 | IrType::Vector(_)
                    ),
                    UnaryOperator::BitwiseNot => matches!(result_type, IrType::Integer(_)),
                    UnaryOperator::LogicalNot => result_type == IrType::Boolean,
                };
                if !is_valid {
                    self.error(format!(
                        "{operator:?} does not apply to `{}`",
                        self.type_name(&result_type)
                    ));
                }
            }
            Operation::Binary {
                operator,
                mode,
                left,
                right,
            } => {
                let operand_type = self.value_type(*left).clone();
                let is_shift = matches!(
                    operator,
                    BinaryOperator::ShiftLeft | BinaryOperator::ShiftRight
                );
                if is_shift {
                    if !matches!(self.value_type(*right), IrType::Integer(_)) {
                        self.error(format!("the shift amount v{} is not an integer", right.0));
                    }
                } else {
                    self.expect_type(*right, &operand_type, "the right operand");
                }
                match mode {
                    ArithmeticMode::Checked => {
                        self.expect_type(*left, &result_type, "the left operand");
                    }
                    ArithmeticMode::Wrapping | ArithmeticMode::Saturating => {
                        self.expect_type(*left, &result_type, "the left operand");
                        if !matches!(operand_type, IrType::Integer(_)) {
                            self.error(format!("{mode:?} arithmetic needs integers"));
                        }
                    }
                    ArithmeticMode::Optional(layout) => {
                        if let Some(payload) = self.option_payload(*layout) {
                            self.expect_type(*left, &payload, "the left operand");
                        }
                        if result_type != IrType::Enum(*layout) {
                            self.error(
                                "an optional operation must produce its `Option`".to_string(),
                            );
                        }
                    }
                }
                let is_numeric = matches!(
                    operand_type,
                    IrType::Integer(_) | IrType::Float32 | IrType::Float64
                );
                let needs_integer = matches!(
                    operator,
                    BinaryOperator::BitwiseAnd
                        | BinaryOperator::BitwiseOr
                        | BinaryOperator::BitwiseXor
                        | BinaryOperator::ShiftLeft
                        | BinaryOperator::ShiftRight
                );
                // Векторы: только `+ - * /` по каждому числу, без особых режимов.
                let is_vector_arithmetic = matches!(operand_type, IrType::Vector(_))
                    && *mode == ArithmeticMode::Checked
                    && matches!(
                        operator,
                        BinaryOperator::Add
                            | BinaryOperator::Subtract
                            | BinaryOperator::Multiply
                            | BinaryOperator::Divide
                    );
                if !(is_numeric || is_vector_arithmetic)
                    || (needs_integer && !matches!(operand_type, IrType::Integer(_)))
                {
                    self.error(format!(
                        "{operator:?} does not apply to `{}`",
                        self.type_name(&operand_type)
                    ));
                }
            }
            Operation::Compare { left, right, .. } => {
                let left_type = self.value_type(*left).clone();
                self.expect_type(*right, &left_type, "the right operand");
                if result_type != IrType::Boolean {
                    self.error("a comparison must produce `bool`".to_string());
                }
            }
            Operation::Convert { value, mode } => {
                if *mode == ConversionMode::Bits {
                    let width = |value_type: &IrType| match value_type {
                        IrType::Float32 => Some((32, true)),
                        IrType::Float64 => Some((64, true)),
                        IrType::Integer(integer) if !integer.is_signed => {
                            Some((integer.bits, false))
                        }
                        _ => None,
                    };
                    let source = width(self.value_type(*value));
                    let target = width(&result_type);
                    let is_pair = matches!((source, target),
                        (Some((source_bits, source_float)), Some((target_bits, target_float)))
                            if source_bits == target_bits && source_float != target_float);
                    if !is_pair {
                        self.error(
                            "`bits_convert` goes between a float and an unsigned integer of its width"
                                .to_string(),
                        );
                    }
                    return;
                }
                let target = match mode {
                    ConversionMode::Exact
                    | ConversionMode::Wrapping
                    | ConversionMode::Nearest
                    | ConversionMode::Bits => Some(result_type.clone()),
                    ConversionMode::Checked(layout) => {
                        if result_type != IrType::Enum(*layout) {
                            self.error(
                                "a checked conversion must produce its `Option`".to_string(),
                            );
                        }
                        self.option_payload(*layout)
                    }
                };
                let is_number = |value_type: &IrType| {
                    matches!(
                        value_type,
                        IrType::Integer(_) | IrType::Float32 | IrType::Float64
                    )
                };
                if !is_number(self.value_type(*value))
                    || target.is_some_and(|target| !is_number(&target))
                {
                    self.error(format!(
                        "v{} cannot be converted between these types",
                        value.0
                    ));
                }
            }
            Operation::MakeStruct { layout, fields } => {
                let Some(structure) = self.module.structs.get(layout.0) else {
                    self.error(format!("struct layout {} does not exist", layout.0));
                    return;
                };
                if fields.len() != structure.fields.len() {
                    self.error(format!(
                        "`{}` has {} field(s), got {}",
                        structure.name,
                        structure.fields.len(),
                        fields.len()
                    ));
                }
                for (value, (_, field_type)) in fields.iter().zip(&structure.fields) {
                    self.expect_type(*value, field_type, "the field");
                }
                self.expect_result(&result_type, &IrType::Struct(*layout));
            }
            Operation::ExtractField { value, field } => {
                if let Some(field_type) = self.struct_field(self.value_type(*value).clone(), *field)
                {
                    self.expect_result(&result_type, &field_type);
                }
            }
            Operation::FieldAddress { pointer, field } => {
                let Some(pointee) = self.value_type(*pointer).pointee().cloned() else {
                    self.error(format!("v{} is not a pointer", pointer.0));
                    return;
                };
                if let Some(field_type) = self.struct_field(pointee, *field) {
                    self.expect_result(&result_type, &IrType::pointer_to(field_type));
                }
            }
            Operation::MakeVariant {
                layout,
                variant,
                payload,
            } => {
                if let Some(expected) = self.variant_payload(*layout, *variant) {
                    if payload.len() != expected.len() {
                        self.error(format!(
                            "variant {variant} takes {} value(s), got {}",
                            expected.len(),
                            payload.len()
                        ));
                    }
                    for (value, value_type) in payload.iter().zip(&expected) {
                        self.expect_type(*value, value_type, "the variant value");
                    }
                }
                self.expect_result(&result_type, &IrType::Enum(*layout));
            }
            Operation::VariantTag { value } => {
                if !matches!(self.value_type(*value), IrType::Enum(_)) {
                    self.error(format!("v{} is not an enum", value.0));
                }
                self.expect_result(&result_type, &IrType::Integer(crate::IntegerType::TAG));
            }
            Operation::ExtractVariantField {
                value,
                variant,
                field,
            } => {
                let IrType::Enum(layout) = self.value_type(*value).clone() else {
                    self.error(format!("v{} is not an enum", value.0));
                    return;
                };
                if let Some(payload) = self.variant_payload(layout, *variant) {
                    match payload.get(*field) {
                        Some(field_type) => self.expect_result(&result_type, field_type),
                        None => self.error(format!("variant {variant} has no value {field}")),
                    }
                }
            }
            Operation::StackSlot { slot_type } => {
                self.expect_result(&result_type, &IrType::pointer_to(slot_type.clone()));
            }
            Operation::Load { pointer } => match self.value_type(*pointer).pointee().cloned() {
                Some(pointee) => self.expect_result(&result_type, &pointee),
                None => self.error(format!("v{} is not a pointer", pointer.0)),
            },
            Operation::Store { pointer, value } => {
                match self.value_type(*pointer).pointee().cloned() {
                    Some(pointee) => self.expect_type(*value, &pointee, "the stored value"),
                    None => self.error(format!("v{} is not a pointer", pointer.0)),
                }
                self.expect_result(&result_type, &IrType::Unit);
            }
            Operation::GroupTile { .. } => {
                if !matches!(result_type, IrType::Array(_)) {
                    self.error("a group tile that is not an array".to_string());
                }
            }
            Operation::GroupShare { .. } => self.expect_result(&result_type, &IrType::Unit),
            Operation::ArrayCount { array } => {
                if !matches!(self.value_type(*array), IrType::Array(_)) {
                    self.error(format!("v{} is not an array", array.0));
                }
                self.expect_result(&result_type, &IrType::Integer(crate::IntegerType::INDEX));
            }
            Operation::ArrayElementAddress { array, index }
            | Operation::ArrayElementAddressInside { array, index } => {
                self.expect_type(
                    *index,
                    &IrType::Integer(crate::IntegerType::INDEX),
                    "the index",
                );
                match self.value_type(*array).clone() {
                    IrType::Array(element) => {
                        self.expect_result(&result_type, &IrType::Pointer(element))
                    }
                    _ => self.error(format!("v{} is not an array", array.0)),
                }
            }
            Operation::ArraySlice { array, start, end } => {
                for bound in [start, end] {
                    self.expect_type(
                        *bound,
                        &IrType::Integer(crate::IntegerType::INDEX),
                        "the slice bound",
                    );
                }
                let array_type = self.value_type(*array).clone();
                if !matches!(array_type, IrType::Array(_)) {
                    self.error(format!("v{} is not an array", array.0));
                }
                self.expect_result(&result_type, &array_type);
            }
            Operation::ConstantArray { elements } => match &result_type {
                IrType::Array(element) => {
                    for value in elements {
                        self.expect_type(*value, element, "the element");
                    }
                }
                _ => self.error("`constant_array` must give an array".to_string()),
            },
            Operation::RegionCopyArray {
                region,
                array,
                result,
            } => {
                self.expect_type(*region, &IrType::Region, "the region");
                self.expect_result(&result_type, &IrType::Enum(*result));
                let ok_payload = self.module.enums.get(result.0).and_then(|layout| {
                    layout
                        .variants
                        .iter()
                        .find(|variant| variant.name == "Ok")
                        .and_then(|variant| variant.payload.first().cloned())
                });
                if ok_payload.as_ref() != Some(self.function.value_type(*array)) {
                    self.error(
                        "`region_copy_array` must give `Result<Array<T>, MemoryError>` for its array"
                            .to_string(),
                    );
                }
            }
            Operation::RegionGrowArray {
                region,
                array,
                count,
                initial,
                result,
            } => {
                self.expect_type(*region, &IrType::Region, "the region");
                self.expect_type(
                    *count,
                    &IrType::Integer(crate::IntegerType::INDEX),
                    "the count",
                );
                self.expect_result(&result_type, &IrType::Enum(*result));
                let array_type = self.function.value_type(*array).clone();
                if let IrType::Array(element) = &array_type {
                    self.expect_type(*initial, element, "the filler");
                } else {
                    self.error(format!("v{} is not an array", array.0));
                }
                let ok_payload = self.module.enums.get(result.0).and_then(|layout| {
                    layout
                        .variants
                        .iter()
                        .find(|variant| variant.name == "Ok")
                        .and_then(|variant| variant.payload.first().cloned())
                });
                if ok_payload.as_ref() != Some(&array_type) {
                    self.error(
                        "`region_grow_array` must give `Result<Array<T>, MemoryError>` for its array"
                            .to_string(),
                    );
                }
            }
            Operation::AtomicLoad { pointer, .. } => match self.value_type(*pointer).pointee() {
                Some(cell) => {
                    let cell = cell.clone();
                    self.expect_result(&result_type, &cell);
                }
                None => self.error(format!("v{} is not an atomic cell", pointer.0)),
            },
            Operation::AtomicStore { pointer, value, .. }
            | Operation::AtomicUpdate { pointer, value, .. } => {
                match self.value_type(*pointer).pointee().cloned() {
                    Some(cell) => {
                        self.expect_type(*value, &cell, "the value");
                        if matches!(operation, Operation::AtomicUpdate { .. }) {
                            self.expect_result(&result_type, &cell);
                        } else {
                            self.expect_result(&result_type, &IrType::Unit);
                        }
                    }
                    None => self.error(format!("v{} is not an atomic cell", pointer.0)),
                }
            }
            Operation::AtomicCompareExchange {
                pointer,
                expected,
                desired,
            } => match self.value_type(*pointer).pointee().cloned() {
                Some(cell) => {
                    self.expect_type(*expected, &cell, "the expected value");
                    self.expect_type(*desired, &cell, "the desired value");
                    self.expect_result(&result_type, &cell);
                }
                None => self.error(format!("v{} is not an atomic cell", pointer.0)),
            },
            Operation::RegionCreate { capacity, .. } => {
                self.expect_type(
                    *capacity,
                    &IrType::Integer(crate::IntegerType::INDEX),
                    "the capacity",
                );
                self.expect_result(&result_type, &IrType::Region);
            }
            Operation::RegionRelease { region } => {
                self.expect_type(*region, &IrType::Region, "the region");
                self.expect_result(&result_type, &IrType::Unit);
            }
            Operation::DmaAllocate { byte_count, result } => {
                self.expect_type(
                    *byte_count,
                    &IrType::Integer(crate::IntegerType::INDEX),
                    "the byte count",
                );
                self.expect_result(&result_type, &IrType::Enum(*result));
            }
            Operation::FileRead {
                region,
                path,
                result,
                ..
            } => {
                self.expect_type(*region, &IrType::Region, "the region");
                self.expect_type(*path, &IrType::Text, "the path");
                self.expect_result(&result_type, &IrType::Enum(*result));
            }
            Operation::FileWrite { path, data, result } => {
                self.expect_type(*path, &IrType::Text, "the path");
                if !matches!(self.value_type(*data), IrType::Text)
                    && *self.value_type(*data)
                        != IrType::Array(Box::new(IrType::Integer(crate::IntegerType::UINT8)))
                {
                    self.error("a file takes bytes or a text".to_string());
                }
                self.expect_result(&result_type, &IrType::Enum(*result));
            }
            Operation::FileExists { path, .. } => {
                self.expect_type(*path, &IrType::Text, "the path");
                self.expect_result(&result_type, &IrType::Boolean);
            }
            Operation::FileChange {
                change,
                path,
                other,
                result,
            } => {
                self.expect_type(*path, &IrType::Text, "the path");
                match (change, other) {
                    (crate::FileChange::Rename, Some(other)) => {
                        self.expect_type(*other, &IrType::Text, "the new path");
                    }
                    (crate::FileChange::Rename, None) => {
                        self.error("`file_rename` without a new path".to_string());
                    }
                    (_, Some(_)) => self.error(format!("`file_{}` takes one path", change.name())),
                    (_, None) => {}
                }
                self.expect_result(&result_type, &IrType::Enum(*result));
            }
            Operation::Audio {
                request,
                arguments,
                result,
            } => {
                use crate::AudioRequest;
                let (expected, returned) = match (request, result) {
                    (AudioRequest::Open, Some(result)) => {
                        (vec![IrType::integer(32, false)], IrType::Enum(*result))
                    }
                    (AudioRequest::Open, None) => {
                        self.error("`audio open` gives a `Result`".to_string());
                        return;
                    }
                    (AudioRequest::FramesWanted, _) => {
                        (Vec::new(), IrType::Integer(crate::IntegerType::INDEX))
                    }
                    (AudioRequest::Write, _) => (
                        vec![IrType::Array(Box::new(IrType::Float32))],
                        IrType::Integer(crate::IntegerType::INDEX),
                    ),
                    (AudioRequest::IsOpen, _) => (Vec::new(), IrType::Boolean),
                    (AudioRequest::Close, _) => (Vec::new(), IrType::Unit),
                };
                if arguments.len() != expected.len() {
                    self.error(format!(
                        "`audio {}` takes {} values",
                        request.name(),
                        expected.len()
                    ));
                    return;
                }
                for (argument, wanted) in arguments.iter().zip(&expected) {
                    self.expect_type(*argument, wanted, "the audio value");
                }
                self.expect_result(&result_type, &returned);
            }
            Operation::Network { request, arguments } => {
                use crate::NetworkRequest;
                let uint32 = IrType::integer(32, false);
                let uint64 = IrType::integer(64, false);
                let bytes = IrType::Array(Box::new(IrType::integer(8, false)));
                let (expected, returned) = match request {
                    NetworkRequest::UdpOpen => (vec![uint32], IrType::integer(64, true)),
                    NetworkRequest::UdpPort => (vec![uint64], IrType::integer(64, true)),
                    NetworkRequest::UdpSend => (
                        vec![uint64.clone(), uint64.clone(), uint64, uint32, bytes],
                        IrType::integer(64, true),
                    ),
                    NetworkRequest::UdpReceive => (vec![uint64, bytes], IrType::integer(64, true)),
                    NetworkRequest::UdpSender => (vec![uint32], uint64),
                    NetworkRequest::UdpClose => (vec![uint64], IrType::Unit),
                    NetworkRequest::Resolve => (vec![IrType::Text], IrType::integer(64, true)),
                    NetworkRequest::ResolvedAddress => (vec![uint32.clone(), uint32], uint64),
                    NetworkRequest::TcpListen => (vec![uint32], IrType::integer(64, true)),
                    NetworkRequest::TcpAccept
                    | NetworkRequest::TcpState
                    | NetworkRequest::TcpPort => (vec![uint64], IrType::integer(64, true)),
                    NetworkRequest::TcpConnect => (
                        vec![uint64.clone(), uint64, uint32],
                        IrType::integer(64, true),
                    ),
                    NetworkRequest::TcpSend | NetworkRequest::TcpReceive => {
                        (vec![uint64, bytes], IrType::integer(64, true))
                    }
                    NetworkRequest::TcpPeer => (vec![uint64.clone(), uint32], uint64),
                    NetworkRequest::TcpClose => (vec![uint64], IrType::Unit),
                };
                if arguments.len() != expected.len() {
                    self.error(format!(
                        "`network {}` takes {} values",
                        request.name(),
                        expected.len()
                    ));
                    return;
                }
                for (argument, wanted) in arguments.iter().zip(&expected) {
                    self.expect_type(*argument, wanted, "the network value");
                }
                self.expect_result(&result_type, &returned);
            }
            Operation::Screen {
                request,
                arguments,
                result,
            } => {
                use crate::ScreenRequest;
                let uint32 = IrType::integer(32, false);
                let expected: Vec<IrType> = match request {
                    ScreenRequest::Open => vec![uint32.clone(), uint32, IrType::Text],
                    ScreenRequest::Show => vec![
                        IrType::Array(Box::new(uint32.clone())),
                        uint32.clone(),
                        uint32,
                        IrType::Boolean,
                    ],
                    ScreenRequest::IsKeyDown | ScreenRequest::WasKeyPressed => {
                        vec![IrType::Integer(crate::IntegerType::TAG)]
                    }
                    ScreenRequest::CaptureMouse => vec![IrType::Boolean],
                    ScreenRequest::GamepadConnected => vec![IrType::integer(32, false)],
                    ScreenRequest::GamepadButtonDown | ScreenRequest::GamepadButtonPressed => vec![
                        IrType::integer(32, false),
                        IrType::Integer(crate::IntegerType::TAG),
                    ],
                    ScreenRequest::GamepadAxis => {
                        vec![IrType::integer(32, false), IrType::integer(32, false)]
                    }
                    ScreenRequest::GamepadVibrate => {
                        vec![IrType::integer(32, false), IrType::Float32, IrType::Float32]
                    }
                    _ => Vec::new(),
                };
                if arguments.len() != expected.len() {
                    self.error(format!(
                        "`screen {}` takes {} values",
                        request.name(),
                        expected.len()
                    ));
                    return;
                }
                for (argument, wanted) in arguments.iter().zip(&expected) {
                    self.expect_type(*argument, wanted, "the screen value");
                }
                let returned = match (request, result) {
                    (ScreenRequest::Open | ScreenRequest::Show, Some(result)) => {
                        IrType::Enum(*result)
                    }
                    (ScreenRequest::Open | ScreenRequest::Show, None) => {
                        self.error("`screen` open and show give a `Result`".to_string());
                        return;
                    }
                    (
                        ScreenRequest::IsOpen
                        | ScreenRequest::IsInBackground
                        | ScreenRequest::IsKeyDown
                        | ScreenRequest::WasKeyPressed
                        | ScreenRequest::GamepadConnected
                        | ScreenRequest::GamepadButtonDown
                        | ScreenRequest::GamepadButtonPressed,
                        _,
                    ) => IrType::Boolean,
                    (
                        ScreenRequest::MouseX
                        | ScreenRequest::MouseY
                        | ScreenRequest::MouseWheel
                        | ScreenRequest::MouseMovementX
                        | ScreenRequest::MouseMovementY
                        | ScreenRequest::GamepadAxis,
                        _,
                    ) => IrType::Float32,
                    (ScreenRequest::TypedText, _) => IrType::Text,
                    (
                        ScreenRequest::Close
                        | ScreenRequest::CaptureMouse
                        | ScreenRequest::GamepadVibrate,
                        _,
                    ) => IrType::Unit,
                };
                self.expect_result(&result_type, &returned);
            }
            Operation::ClockRead { reading } => {
                let expected = match reading {
                    crate::ClockReading::Monotonic => crate::IntegerType::INDEX,
                    crate::ClockReading::Unix => crate::IntegerType {
                        bits: 64,
                        is_signed: true,
                    },
                    crate::ClockReading::LocalOffset => crate::IntegerType {
                        bits: 32,
                        is_signed: true,
                    },
                };
                self.expect_result(&result_type, &IrType::Integer(expected));
            }
            Operation::GpuDraw {
                vertex,
                fragment,
                has_depth,
                indexed,
                arguments,
                ..
            } => {
                let shaders = [vertex, fragment].map(|shader| self.module.functions.get(shader.0));
                let [Some(vertex), Some(fragment)] = shaders else {
                    self.error("`gpu_draw` of a shader that does not exist".to_string());
                    return;
                };
                // У пиксельного шейдера в конце — два скрытых параметра (скорости изменения
                // входа): их даёт само рисование.
                let expected = 2
                    + usize::from(*has_depth)
                    + usize::from(*indexed)
                    + vertex.parameters.len().saturating_sub(1)
                    + fragment.parameters.len().saturating_sub(3);
                if arguments.len() != expected {
                    self.error(format!(
                        "`gpu_draw` takes {expected} argument(s), got {}",
                        arguments.len()
                    ));
                }
                self.expect_result(&result_type, &IrType::Boolean);
            }
            Operation::GpuRun {
                kernel,
                counts,
                arguments,
            } => {
                let Some(callee) = self.module.functions.get(kernel.0) else {
                    self.error(format!("kernel {} does not exist", kernel.0));
                    return;
                };
                if counts.len() != 3 {
                    self.error("`gpu_run` takes three thread counts".to_string());
                }
                for count in counts {
                    self.expect_type(*count, &IrType::integer(32, false), "the thread count");
                }
                // Аргументы — параметры ядра после `GpuThread`.
                let parameter_types: Vec<IrType> = callee
                    .parameters
                    .iter()
                    .skip(1)
                    .map(|parameter| callee.value_type(*parameter).clone())
                    .collect();
                if parameter_types.len() != arguments.len() {
                    self.error(format!(
                        "kernel `{}` takes {} argument(s), got {}",
                        callee.name,
                        parameter_types.len(),
                        arguments.len()
                    ));
                }
                for (argument, parameter_type) in arguments.iter().zip(&parameter_types) {
                    self.expect_type(*argument, parameter_type, "the argument");
                }
                self.expect_result(&result_type, &IrType::Boolean);
            }
            Operation::GpuHostAccess { texels, .. } => {
                if !matches!(self.value_type(*texels), IrType::Array(_)) {
                    self.error(format!(
                        "`gpu_host_access` of v{}, which is not an array",
                        texels.0
                    ));
                }
                self.expect_result(&result_type, &IrType::Boolean);
            }
            Operation::ClockSleep { microseconds } => {
                self.expect_type(
                    *microseconds,
                    &IrType::Integer(crate::IntegerType::INDEX),
                    "the time",
                );
                self.expect_result(&result_type, &IrType::Unit);
            }
            Operation::PortRead { port } => {
                self.expect_type(*port, &IrType::integer(16, false), "the port");
                if !matches!(result_type, IrType::Integer(integer) if !integer.is_signed && integer.bits <= 32)
                {
                    self.error("a port gives `u8`, `u16` or `u32`".to_string());
                }
            }
            Operation::PortWrite { port, value } => {
                self.expect_type(*port, &IrType::integer(16, false), "the port");
                if !matches!(self.value_type(*value), IrType::Integer(integer) if !integer.is_signed && integer.bits <= 32)
                {
                    self.error("a port takes `u8`, `u16` or `u32`".to_string());
                }
                self.expect_result(&result_type, &IrType::Unit);
            }
            Operation::DmaRelease { address } => {
                self.expect_type(
                    *address,
                    &IrType::Integer(crate::IntegerType::INDEX),
                    "the address",
                );
                self.expect_result(&result_type, &IrType::Unit);
            }
            Operation::RegionPartition {
                region,
                capacity,
                result,
            } => {
                self.expect_type(*region, &IrType::Region, "the region");
                self.expect_type(
                    *capacity,
                    &IrType::Integer(crate::IntegerType::INDEX),
                    "the capacity",
                );
                self.expect_result(&result_type, &IrType::Enum(*result));
            }
            Operation::RegionAllocateArray {
                region,
                count,
                initial,
                result,
            } => {
                self.expect_type(*region, &IrType::Region, "the region");
                self.expect_type(
                    *count,
                    &IrType::Integer(crate::IntegerType::INDEX),
                    "the count",
                );
                self.expect_result(&result_type, &IrType::Enum(*result));
                // `Result<Array<T>, MemoryError>`: в варианте `Ok` — массив элементов типа `initial`.
                let element = self.function.value_type(*initial).clone();
                let ok_payload = self.module.enums.get(result.0).and_then(|layout| {
                    layout
                        .variants
                        .iter()
                        .find(|variant| variant.name == "Ok")
                        .and_then(|variant| variant.payload.first().cloned())
                });
                if ok_payload != Some(IrType::Array(Box::new(element))) {
                    self.error("`region_allocate_array` must give `Result<Array<T>, MemoryError>` for its initial value".to_string());
                }
            }
            Operation::Math {
                function,
                arguments,
            } => {
                if arguments.len() != function.argument_count() {
                    self.error(format!(
                        "`{}` takes {} value(s), got {}",
                        function.name(),
                        function.argument_count(),
                        arguments.len()
                    ));
                    return;
                }
                let operand_type = self.value_type(arguments[0]).clone();
                for argument in &arguments[1..] {
                    self.expect_type(*argument, &operand_type, "the argument");
                }
                if *function == MathFunction::Dot {
                    if !matches!(operand_type, IrType::Vector(_)) {
                        self.error("`dot` needs vectors".to_string());
                    }
                    self.expect_result(&result_type, &IrType::Float32);
                } else if function.is_bit_counting() {
                    if !matches!(operand_type, IrType::Integer(_)) {
                        self.error(format!(
                            "`{}` needs an integer, found `{}`",
                            function.name(),
                            self.type_name(&operand_type)
                        ));
                    }
                    self.expect_result(&result_type, &operand_type);
                } else {
                    // У целых — только меньшее и большее из двух.
                    let integer_allowed =
                        matches!(function, MathFunction::Minimum | MathFunction::Maximum)
                            && matches!(operand_type, IrType::Integer(_));
                    if !integer_allowed
                        && !matches!(
                            operand_type,
                            IrType::Float32 | IrType::Float64 | IrType::Vector(_)
                        )
                    {
                        self.error(format!(
                            "`{}` needs floats or vectors, found `{}`",
                            function.name(),
                            self.type_name(&operand_type)
                        ));
                    }
                    self.expect_result(&result_type, &operand_type);
                }
            }
            Operation::DeviceRead { address, .. } => {
                self.expect_type(
                    *address,
                    &IrType::Integer(crate::IntegerType::INDEX),
                    "the device address",
                );
                if !matches!(result_type, IrType::Integer(integer) if !integer.is_signed) {
                    self.error("a device register is an unsigned integer".to_string());
                }
            }
            Operation::DeviceWrite { address, value, .. } => {
                self.expect_type(
                    *address,
                    &IrType::Integer(crate::IntegerType::INDEX),
                    "the device address",
                );
                if !matches!(self.value_type(*value), IrType::Integer(integer) if !integer.is_signed)
                {
                    self.error("a device register is an unsigned integer".to_string());
                }
                self.expect_result(&result_type, &IrType::Unit);
            }
            Operation::ReadTimestampCounter
            | Operation::TimestampCounterFrequency
            | Operation::ProcessorFeatures => {
                self.expect_result(&result_type, &IrType::Integer(crate::IntegerType::INDEX));
            }
            Operation::PauseProcessor | Operation::MemoryBarrier => {
                self.expect_result(&result_type, &IrType::Unit)
            }
            Operation::Assembly {
                inputs, outputs, ..
            } => {
                for (_, value) in inputs {
                    if !matches!(self.value_type(*value), IrType::Integer(_)) {
                        self.error(format!("assembly input v{} is not an integer", value.0));
                    }
                }
                for (_, place) in outputs {
                    if !matches!(self.value_type(*place), IrType::Pointer(target) if matches!(**target, IrType::Integer(_)))
                    {
                        self.error(format!(
                            "assembly output v{} is not a pointer to an integer",
                            place.0
                        ));
                    }
                }
                self.expect_result(&result_type, &IrType::Unit);
            }
            Operation::KeepValue { value } => {
                if !matches!(
                    self.value_type(*value),
                    IrType::Boolean | IrType::Integer(_) | IrType::Float32 | IrType::Float64
                ) {
                    self.error(format!("v{} cannot be kept: not a number", value.0));
                }
                self.expect_result(&result_type, &IrType::Unit);
            }
            Operation::MakeVector { lanes } => {
                let is_valid_shape = matches!(result_type, IrType::Vector(count)
                    if (2..=4).contains(&count) && usize::from(count) == lanes.len());
                if !is_valid_shape {
                    self.error(format!(
                        "a vector of {} number(s) cannot be `{}`",
                        lanes.len(),
                        self.type_name(&result_type)
                    ));
                }
                for lane in lanes {
                    self.expect_type(*lane, &IrType::Float32, "a vector number");
                }
            }
            Operation::VectorLane { vector, lane } => {
                match self.value_type(*vector) {
                    IrType::Vector(count) if *lane < usize::from(*count) => {}
                    _ => self.error(format!("v{} has no number {lane}", vector.0)),
                }
                self.expect_result(&result_type, &IrType::Float32);
            }
            Operation::ReplaceVectorLane {
                vector,
                lane,
                value,
            } => {
                let vector_type = self.value_type(*vector).clone();
                match vector_type {
                    IrType::Vector(count) if *lane < usize::from(count) => {}
                    _ => self.error(format!("v{} has no number {lane}", vector.0)),
                }
                self.expect_type(*value, &IrType::Float32, "the new number");
                self.expect_result(&result_type, &vector_type);
            }
            Operation::TextByteCount { text } | Operation::TextHash { text } => {
                self.expect_type(*text, &IrType::Text, "the text");
                self.expect_result(&result_type, &IrType::Integer(crate::IntegerType::INDEX));
            }
            Operation::TextPart { text, start, end } => {
                self.expect_type(*text, &IrType::Text, "the text");
                let index = IrType::Integer(crate::IntegerType::INDEX);
                self.expect_type(*start, &index, "the start");
                self.expect_type(*end, &index, "the end");
                self.expect_result(&result_type, &IrType::Text);
            }
            Operation::TextBytes { text } => {
                self.expect_type(*text, &IrType::Text, "the text");
                self.expect_result(
                    &result_type,
                    &IrType::Array(Box::new(IrType::Integer(crate::IntegerType::UINT8))),
                );
            }
            Operation::TextFromBytes {
                region,
                bytes,
                result,
            } => {
                self.expect_type(*region, &IrType::Region, "the region");
                self.expect_type(
                    *bytes,
                    &IrType::Array(Box::new(IrType::Integer(crate::IntegerType::UINT8))),
                    "the bytes",
                );
                self.expect_result(&result_type, &IrType::Enum(*result));
            }
            Operation::TextConcatenate {
                region,
                first,
                second,
                result,
            } => {
                self.expect_type(*region, &IrType::Region, "the region");
                self.expect_type(*first, &IrType::Text, "the first text");
                self.expect_type(*second, &IrType::Text, "the second text");
                self.expect_result(&result_type, &IrType::Enum(*result));
            }
            Operation::TextTemporaryMark => {
                self.expect_result(&result_type, &IrType::Integer(crate::IntegerType::INDEX));
            }
            Operation::TextTemporary {
                values,
                fraction_digits,
            } => {
                if fraction_digits.len() != values.len() || values.is_empty() {
                    self.error("`text_temporary` needs digits for each of its values".to_string());
                }
                self.expect_result(&result_type, &IrType::Text);
            }
            Operation::TextTemporaryRelease { mark } => {
                self.expect_type(
                    *mark,
                    &IrType::Integer(crate::IntegerType::INDEX),
                    "the mark",
                );
                self.expect_result(&result_type, &IrType::Unit);
            }
            Operation::TextFormat {
                region,
                values,
                fraction_digits,
                result,
            } => {
                self.expect_type(*region, &IrType::Region, "the region");
                if fraction_digits.len() != values.len() || values.is_empty() {
                    self.error("`text_format` needs digits for each of its values".to_string());
                }
                for value in values {
                    if !matches!(
                        self.value_type(*value),
                        IrType::Boolean
                            | IrType::Integer(_)
                            | IrType::Float32
                            | IrType::Float64
                            | IrType::Text
                            | IrType::Vector(_)
                    ) {
                        self.error(format!("v{} cannot be shown as text", value.0));
                    }
                }
                self.expect_result(&result_type, &IrType::Enum(*result));
            }
            Operation::TextParse { text, result } => {
                self.expect_type(*text, &IrType::Text, "the text");
                let is_number = matches!(
                    self.option_payload(*result),
                    Some(IrType::Integer(_) | IrType::Float32 | IrType::Float64)
                );
                if !is_number {
                    self.error("`text_parse` must give `Option` of a number".to_string());
                }
                self.expect_result(&result_type, &IrType::Enum(*result));
            }
            Operation::Print { value, newline, .. } => {
                match value {
                    Some(value) => {
                        let printable = matches!(
                            self.value_type(*value),
                            IrType::Boolean
                                | IrType::Integer(_)
                                | IrType::Float32
                                | IrType::Float64
                                | IrType::Text
                                | IrType::Vector(_)
                                | IrType::Array(_)
                        );
                        if !printable {
                            self.error(format!("v{} cannot be printed", value.0));
                        }
                    }
                    None if !newline => self.error("`print` without a value".to_string()),
                    None => {}
                }
                self.expect_result(&result_type, &IrType::Unit);
            }
            Operation::Trace { label, value } => {
                if *self.value_type(*label) != IrType::Text {
                    self.error(format!("the label of v{} must be a text", label.0));
                }
                if let Some(value) = value
                    && matches!(
                        self.value_type(*value),
                        IrType::Function(_) | IrType::Region
                    )
                {
                    self.error(format!("v{} has no literal form to show", value.0));
                }
                self.expect_result(&result_type, &IrType::Unit);
            }
            Operation::Parallel { calls } => {
                for call in calls {
                    let Some(callee) = self.module.functions.get(call.function.0) else {
                        self.error(format!("function {} does not exist", call.function.0));
                        continue;
                    };
                    let parameter_types: Vec<IrType> = callee
                        .parameters
                        .iter()
                        .map(|parameter| callee.value_type(*parameter).clone())
                        .collect();
                    let name = callee.name.clone();
                    if callee.return_type != IrType::Unit {
                        self.error(format!("the task `{name}` in `parallel` returns a value"));
                    }
                    if parameter_types.len() != call.arguments.len() {
                        self.error(format!("`{name}` gets a wrong number of arguments"));
                        continue;
                    }
                    for (argument, parameter_type) in call.arguments.iter().zip(&parameter_types) {
                        self.expect_type(*argument, parameter_type, "the argument");
                    }
                }
                self.expect_result(&result_type, &IrType::Unit);
            }
            Operation::Call {
                function,
                arguments,
            } => {
                let Some(callee) = self.module.functions.get(function.0) else {
                    self.error(format!("function {} does not exist", function.0));
                    return;
                };
                let parameter_types: Vec<IrType> = callee
                    .parameters
                    .iter()
                    .map(|parameter| callee.value_type(*parameter).clone())
                    .collect();
                if parameter_types.len() != arguments.len() {
                    self.error(format!(
                        "`{}` takes {} argument(s), got {}",
                        callee.name,
                        parameter_types.len(),
                        arguments.len()
                    ));
                }
                for (argument, parameter_type) in arguments.iter().zip(&parameter_types) {
                    self.expect_type(*argument, parameter_type, "the argument");
                }
                let return_type = callee.return_type.clone();
                self.expect_result(&result_type, &return_type);
            }
            Operation::FunctionAddress { function } | Operation::InterruptEntry { function } => {
                let Some(callee) = self.module.functions.get(function.0) else {
                    self.error(format!("function {} does not exist", function.0));
                    return;
                };
                let expected = IrType::Function(Box::new(crate::FunctionPointerType {
                    parameters: callee
                        .parameters
                        .iter()
                        .map(|parameter| callee.value_type(*parameter).clone())
                        .collect(),
                    return_type: callee.return_type.clone(),
                }));
                self.expect_result(&result_type, &expected);
            }
            Operation::InterruptEntryAddress { entry } => {
                if !matches!(self.value_type(*entry), IrType::Function(_)) {
                    self.error(format!("v{} is not an interrupt entry", entry.0));
                }
                self.expect_result(&result_type, &IrType::Integer(crate::IntegerType::INDEX));
            }
            Operation::PointerCast { pointer } => {
                if !matches!(self.value_type(*pointer), IrType::Pointer(_))
                    || !matches!(result_type, IrType::Pointer(_))
                {
                    self.error("`pointer_cast` turns a pointer into a pointer".to_string());
                }
            }
            Operation::CallIndirect { callee, arguments } => {
                let IrType::Function(signature) = self.value_type(*callee).clone() else {
                    self.error(format!("v{} is not a function", callee.0));
                    return;
                };
                if signature.parameters.len() != arguments.len() {
                    self.error(format!(
                        "v{} takes {} argument(s), got {}",
                        callee.0,
                        signature.parameters.len(),
                        arguments.len()
                    ));
                }
                for (argument, parameter_type) in arguments.iter().zip(&signature.parameters) {
                    self.expect_type(*argument, parameter_type, "the argument");
                }
                self.expect_result(&result_type, &signature.return_type);
            }
        }
    }

    fn expect_result(&mut self, actual: &IrType, expected: &IrType) {
        if actual != expected {
            self.error(format!(
                "the result has type `{}`, expected `{}`",
                self.type_name(actual),
                self.type_name(expected)
            ));
        }
    }

    fn struct_field(&mut self, value_type: IrType, field: usize) -> Option<IrType> {
        let IrType::Struct(layout) = value_type else {
            self.error(format!("`{}` is not a struct", self.type_name(&value_type)));
            return None;
        };
        let field_type = self.module.structs[layout.0]
            .fields
            .get(field)
            .map(|(_, field_type)| field_type.clone());
        if field_type.is_none() {
            self.error(format!(
                "`{}` has no field {field}",
                self.module.structs[layout.0].name
            ));
        }
        field_type
    }

    fn variant_payload(&mut self, layout: crate::EnumId, variant: usize) -> Option<Vec<IrType>> {
        let Some(enumeration) = self.module.enums.get(layout.0) else {
            self.error(format!("enum layout {} does not exist", layout.0));
            return None;
        };
        let payload = enumeration
            .variants
            .get(variant)
            .map(|info| info.payload.clone());
        if payload.is_none() {
            self.error(format!("`{}` has no variant {variant}", enumeration.name));
        }
        payload
    }

    fn verify_terminator(&mut self, block: usize, terminator: &Terminator) {
        match terminator {
            Terminator::Jump { target, arguments } => {
                let Some(target_block) = self.function.blocks.get(target.0) else {
                    self.error(format!("block{block} jumps to a missing block{}", target.0));
                    return;
                };
                if target.0 == 0 {
                    self.error(format!("block{block} jumps to the entry block"));
                }
                let parameter_types: Vec<IrType> = target_block
                    .parameters
                    .iter()
                    .map(|parameter| self.value_type(*parameter).clone())
                    .collect();
                if parameter_types.len() != arguments.len() {
                    self.error(format!(
                        "block{block} passes {} value(s) to block{}, which takes {}",
                        arguments.len(),
                        target.0,
                        parameter_types.len()
                    ));
                }
                for (argument, parameter_type) in arguments.iter().zip(&parameter_types) {
                    self.expect_type(*argument, parameter_type, "the jump argument");
                }
            }
            Terminator::Branch {
                condition,
                if_true,
                if_false,
            } => {
                self.expect_type(*condition, &IrType::Boolean, "the condition");
                for target in [if_true, if_false] {
                    let target: BlockId = *target;
                    match self.function.blocks.get(target.0) {
                        None => self.error(format!(
                            "block{block} branches to a missing block{}",
                            target.0
                        )),
                        Some(target_block) if !target_block.parameters.is_empty() => {
                            self.error(format!(
                                "block{block} branches to block{}, which takes values",
                                target.0
                            ))
                        }
                        Some(_) if target.0 == 0 => {
                            self.error(format!("block{block} branches to the entry block"));
                        }
                        Some(_) => {}
                    }
                }
            }
            Terminator::Return(value) => {
                let return_type = self.function.return_type.clone();
                match value {
                    Some(value) => self.expect_type(*value, &return_type, "the returned value"),
                    None if return_type != IrType::Unit => {
                        self.error(format!(
                            "block{block} returns nothing from a function with a result"
                        ));
                    }
                    None => {}
                }
            }
            Terminator::Unreachable | Terminator::Trap(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FunctionBuilder, IntegerType};

    fn module_with(function: Function) -> Module {
        Module {
            functions: vec![function],
            structs: Vec::new(),
            enums: Vec::new(),
            source_files: Vec::new(),
        }
    }

    fn messages(module: &Module) -> Vec<String> {
        verify_module(module)
            .into_iter()
            .map(|error| error.message)
            .collect()
    }

    #[test]
    fn a_correct_function_passes() {
        let int32 = IrType::integer(32, true);
        let mut builder = FunctionBuilder::new(
            "Add".to_string(),
            vec![int32.clone(), int32.clone()],
            int32.clone(),
        );
        let parameters = builder.parameters().to_vec();
        let sum = builder.append(
            Operation::Binary {
                operator: BinaryOperator::Add,
                mode: ArithmeticMode::Checked,
                left: parameters[0],
                right: parameters[1],
            },
            int32,
        );
        builder.terminate(Terminator::Return(Some(sum)));
        assert_eq!(
            messages(&module_with(builder.finish())),
            Vec::<String>::new()
        );
    }

    #[test]
    fn mismatched_types_are_reported() {
        let int32 = IrType::integer(32, true);
        let mut builder =
            FunctionBuilder::new("Bad".to_string(), vec![int32.clone()], IrType::Boolean);
        let parameter = builder.parameters()[0];
        let wide = builder.append(
            Operation::Constant(Constant::Integer(1)),
            IrType::Integer(IntegerType::INDEX),
        );
        let sum = builder.append(
            Operation::Binary {
                operator: BinaryOperator::Add,
                mode: ArithmeticMode::Checked,
                left: parameter,
                right: wide,
            },
            int32,
        );
        builder.terminate(Terminator::Return(Some(sum)));
        assert_eq!(
            messages(&module_with(builder.finish())),
            vec![
                "the right operand v1 has type `u64`, expected `i32`".to_string(),
                "the returned value v2 has type `i32`, expected `bool`".to_string(),
            ]
        );
    }

    #[test]
    fn values_must_be_visible_where_they_are_used() {
        let int32 = IrType::integer(32, true);
        let mut builder =
            FunctionBuilder::new("Bad".to_string(), vec![IrType::Boolean], int32.clone());
        let condition = builder.parameters()[0];
        let then_block = builder.create_block();
        let else_block = builder.create_block();
        builder.terminate(Terminator::Branch {
            condition,
            if_true: then_block,
            if_false: else_block,
        });
        builder.switch_to(then_block);
        let one = builder.append(Operation::Constant(Constant::Integer(1)), int32);
        builder.terminate(Terminator::Return(Some(one)));
        builder.switch_to(else_block);
        // `one` определено в другой ветке: здесь его нет.
        builder.terminate(Terminator::Return(Some(one)));
        assert_eq!(
            messages(&module_with(builder.finish())),
            vec!["v1 is used in block2 where its definition is not visible".to_string()]
        );
    }
}
