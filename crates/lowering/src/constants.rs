//! Вычисление констант при компиляции.
//!
//! Каждая константа переведена в функцию IR без параметров (`game.Bonus.constant`). Здесь
//! эти функции выполняет интерпретатор — эталон смысла языка, поэтому значение то же,
//! что получилось бы при выполнении. Затем каждый вызов функции константы во всех
//! функциях заменяется командами, которые собирают готовое значение: числа — `constant`,
//! структуры — `make`, варианты — `variant`, таблицы — `constant_array` (данные программы).
//!
//! Константы вызывают только функции `compile_time` (это проверяет проверка эффектов),
//! поэтому выполнение не трогает ни железо, ни файлы. Переполнение, выход за границы и
//! слишком долгий счёт — ошибка компиляции с указанием константы.

use std::collections::HashMap;

use crate::LoweredProgram;
use diagnostics::{Diagnostic, codes};
use intermediate_representation::{
    Constant, Function, FunctionId, Instruction, IrType, Operation, ValueId,
};
use interpreter::{Machine, Value};

/// Значение константы, уже прочитанное из памяти интерпретатора.
#[derive(Debug, Clone)]
enum ConstantValue {
    Unit,
    Boolean(bool),
    Integer(i128),
    Float(f64),
    Text(String),
    Vector(Vec<f64>),
    Struct(Vec<ConstantValue>),
    Variant {
        tag: usize,
        payload: Vec<ConstantValue>,
    },
    Array(Vec<ConstantValue>),
}

pub(crate) fn evaluate_constants(lowered: &mut LoweredProgram) {
    let mut values: HashMap<FunctionId, ConstantValue> = HashMap::new();
    for constant in &lowered.constants {
        let mut machine = Machine::new(&lowered.module);
        let outcome = machine
            .call(constant.function, Vec::new())
            .map_err(|trap| trap.to_string())
            .and_then(|value| read_value(&machine, &value));
        match outcome {
            Ok(value) => {
                values.insert(constant.function, value);
            }
            Err(reason) => {
                lowered.diagnostics[constant.file.0].push(
                    Diagnostic::error(
                        codes::CONSTANT_EVALUATION,
                        format!(
                            "constant `{}` cannot be computed at compile time: {reason}",
                            constant.name
                        ),
                        constant.span,
                    )
                    .with_help(
                        "the compiler runs the constant's expression; fix the value or the `compile_time` function it calls"
                            .to_string(),
                    ),
                );
            }
        }
    }
    let module = &mut lowered.module;
    let structs = module.structs.clone();
    let enums = module.enums.clone();
    let shapes = Shapes {
        structs: &structs,
        enums: &enums,
    };
    for function in &mut module.functions {
        replace_constant_calls(function, &values, &shapes);
    }
}

fn read_value(machine: &Machine, value: &Value) -> Result<ConstantValue, String> {
    Ok(match value {
        Value::Unit => ConstantValue::Unit,
        Value::Boolean(flag) => ConstantValue::Boolean(*flag),
        Value::Integer(number) => ConstantValue::Integer(*number),
        Value::Float(number) => ConstantValue::Float(*number),
        Value::Text(text) => ConstantValue::Text(text.to_string()),
        Value::Vector(lanes) => ConstantValue::Vector(lanes.clone()),
        Value::Struct(fields) => ConstantValue::Struct(
            fields
                .iter()
                .map(|field| read_value(machine, field))
                .collect::<Result<_, _>>()?,
        ),
        Value::Variant { tag, payload } => ConstantValue::Variant {
            tag: *tag,
            payload: payload
                .iter()
                .map(|field| read_value(machine, field))
                .collect::<Result<_, _>>()?,
        },
        Value::Array { .. } => match machine.read(value).map_err(|trap| trap.to_string())? {
            Value::Elements(elements) => ConstantValue::Array(
                elements
                    .iter()
                    .map(|element| read_value(machine, element))
                    .collect::<Result<_, _>>()?,
            ),
            _ => return Err("an array without elements".to_string()),
        },
        other => return Err(format!("a constant cannot hold {other}")),
    })
}

/// Раскладки типов модуля: чтобы собрать значение, нужны типы полей.
struct Shapes<'a> {
    structs: &'a [intermediate_representation::StructLayout],
    enums: &'a [intermediate_representation::EnumLayout],
}

/// Вызовы функций констант → команды, собирающие значение.
fn replace_constant_calls(
    function: &mut Function,
    values: &HashMap<FunctionId, ConstantValue>,
    shapes: &Shapes,
) {
    let mut replacements: HashMap<ValueId, ValueId> = HashMap::new();
    for block_index in 0..function.blocks.len() {
        let has_constant_call = function.blocks[block_index]
            .instructions
            .iter()
            .any(|instruction| constant_call(&instruction.operation, values).is_some());
        if !has_constant_call {
            continue;
        }
        let instructions = std::mem::take(&mut function.blocks[block_index].instructions);
        let mut rewritten = Vec::with_capacity(instructions.len());
        for instruction in instructions {
            let Some(value) = constant_call(&instruction.operation, values) else {
                rewritten.push(instruction);
                continue;
            };
            let value_type = function.value_types[instruction.result.0].clone();
            let built = build(function, &mut rewritten, value, &value_type, shapes);
            replacements.insert(instruction.result, built);
        }
        function.blocks[block_index].instructions = rewritten;
    }
    function.replace_uses(&replacements);
}

fn constant_call<'a>(
    operation: &Operation,
    values: &'a HashMap<FunctionId, ConstantValue>,
) -> Option<&'a ConstantValue> {
    match operation {
        Operation::Call {
            function,
            arguments,
        } if arguments.is_empty() => values.get(function),
        _ => None,
    }
}

fn push(
    function: &mut Function,
    out: &mut Vec<Instruction>,
    operation: Operation,
    value_type: IrType,
) -> ValueId {
    function.value_types.push(value_type);
    let result = ValueId(function.value_types.len() - 1);
    out.push(Instruction {
        result,
        operation,
        position: None,
    });
    result
}

fn build(
    function: &mut Function,
    out: &mut Vec<Instruction>,
    value: &ConstantValue,
    value_type: &IrType,
    shapes: &Shapes,
) -> ValueId {
    let constant = |constant: Constant| Operation::Constant(constant);
    match (value, value_type) {
        (ConstantValue::Struct(fields), IrType::Struct(layout)) => {
            let field_types: Vec<IrType> = shapes.structs[layout.0]
                .fields
                .iter()
                .map(|(_, field_type)| field_type.clone())
                .collect();
            let parts: Vec<ValueId> = fields
                .iter()
                .zip(&field_types)
                .map(|(field, field_type)| build(function, out, field, field_type, shapes))
                .collect();
            push(
                function,
                out,
                Operation::MakeStruct {
                    layout: *layout,
                    fields: parts,
                },
                value_type.clone(),
            )
        }
        (ConstantValue::Variant { tag, payload }, IrType::Enum(layout)) => {
            let payload_types = shapes.enums[layout.0].variants[*tag].payload.clone();
            let parts: Vec<ValueId> = payload
                .iter()
                .zip(&payload_types)
                .map(|(field, field_type)| build(function, out, field, field_type, shapes))
                .collect();
            push(
                function,
                out,
                Operation::MakeVariant {
                    layout: *layout,
                    variant: *tag,
                    payload: parts,
                },
                value_type.clone(),
            )
        }
        (ConstantValue::Array(elements), IrType::Array(element_type)) => {
            let parts: Vec<ValueId> = elements
                .iter()
                .map(|element| build(function, out, element, element_type, shapes))
                .collect();
            push(
                function,
                out,
                Operation::ConstantArray { elements: parts },
                value_type.clone(),
            )
        }
        (ConstantValue::Vector(lanes), IrType::Vector(_)) => {
            let parts: Vec<ValueId> = lanes
                .iter()
                .map(|lane| {
                    push(
                        function,
                        out,
                        constant(Constant::Float(*lane)),
                        IrType::Float32,
                    )
                })
                .collect();
            push(
                function,
                out,
                Operation::MakeVector { lanes: parts },
                value_type.clone(),
            )
        }
        (ConstantValue::Boolean(flag), _) => push(
            function,
            out,
            constant(Constant::Boolean(*flag)),
            value_type.clone(),
        ),
        (ConstantValue::Integer(number), _) => push(
            function,
            out,
            constant(Constant::Integer(*number)),
            value_type.clone(),
        ),
        (ConstantValue::Float(number), _) => push(
            function,
            out,
            constant(Constant::Float(*number)),
            value_type.clone(),
        ),
        (ConstantValue::Text(text), _) => push(
            function,
            out,
            constant(Constant::Text(text.clone())),
            value_type.clone(),
        ),
        _ => push(function, out, constant(Constant::Unit), IrType::Unit),
    }
}
