//! Выполнение функций IR.

use std::fmt;
use std::rc::Rc;

use intermediate_representation::arithmetic::{
    self, ArithmeticFailure, Number, convert_number, round_float,
};
use intermediate_representation::{
    ArithmeticMode, BinaryOperator, BlockId, Comparison, Constant, ConversionMode, EnumId,
    Function, FunctionId, IntegerType, IrType, Module, Operation, Terminator, TrapCode,
    UnaryOperator, ValueId,
};

use crate::value::{Address, Value};

/// Остановка программы. В языке это определённое поведение, а не «что получится».
#[derive(Debug, Clone, PartialEq)]
pub enum Trap {
    Overflow {
        operation: &'static str,
    },
    DivisionByZero,
    ShiftTooLarge {
        amount: i128,
        bits: u32,
    },
    IndexOutOfBounds {
        index: i128,
        count: usize,
    },
    UnreachableReached {
        function: String,
    },
    UninitializedRead,
    TooManySteps,
    /// Цикл прошёл больше раз, чем обещал `maximum_iterations`.
    IterationLimitExceeded,
    TooDeepRecursion,
    /// Ошибка в самом IR (её не должен пропускать компилятор).
    MalformedProgram(String),
}

impl fmt::Display for Trap {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Trap::Overflow { operation } => write!(formatter, "integer overflow in `{operation}`"),
            Trap::DivisionByZero => write!(formatter, "division by zero"),
            Trap::ShiftTooLarge { amount, bits } => {
                write!(formatter, "shift by {amount} in a {bits}-bit number")
            }
            Trap::IndexOutOfBounds { index, count } => {
                write!(
                    formatter,
                    "index {index} is outside an array of {count} elements"
                )
            }
            Trap::UnreachableReached { function } => {
                write!(
                    formatter,
                    "reached code that should be unreachable in `{function}`"
                )
            }
            Trap::UninitializedRead => write!(formatter, "read of memory that was never written"),
            Trap::TooManySteps => write!(formatter, "the program ran for too many steps"),
            Trap::IterationLimitExceeded => {
                write!(
                    formatter,
                    "a loop ran more times than its `maximum_iterations`"
                )
            }
            Trap::TooDeepRecursion => write!(formatter, "calls are nested too deeply"),
            Trap::MalformedProgram(message) => write!(formatter, "malformed IR: {message}"),
        }
    }
}

/// Предел шагов и глубины вызовов, чтобы зациклившаяся программа не повесила проверку.
const STEP_LIMIT: u64 = 50_000_000;
const CALL_DEPTH_LIMIT: usize = 2_000;

pub struct Machine<'module> {
    module: &'module Module,
    memory: Vec<Value>,
    steps: u64,
    call_depth: usize,
}

impl<'module> Machine<'module> {
    pub fn new(module: &'module Module) -> Self {
        Machine {
            module,
            memory: Vec::new(),
            steps: 0,
            call_depth: 0,
        }
    }

    /// Кладёт значение в новую ячейку памяти и возвращает указатель на него.
    pub fn allocate(&mut self, value: Value) -> Value {
        self.memory.push(value);
        Value::Pointer(Address {
            cell: self.memory.len() - 1,
            path: Vec::new(),
        })
    }

    /// Создаёт массив в памяти и возвращает его ручку.
    pub fn allocate_array(&mut self, elements: Vec<Value>) -> Value {
        self.memory.push(Value::Elements(elements));
        Value::Array(Address {
            cell: self.memory.len() - 1,
            path: Vec::new(),
        })
    }

    /// Значение по указателю или все элементы по ручке массива.
    pub fn read(&self, pointer: &Value) -> Result<Value, Trap> {
        match pointer {
            Value::Pointer(address) | Value::Array(address) => self.at(address).cloned(),
            other => Err(Trap::MalformedProgram(format!("{other} is not an address"))),
        }
    }

    pub fn call_by_name(&mut self, name: &str, arguments: Vec<Value>) -> Result<Value, Trap> {
        let function = self
            .module
            .function_by_name(name)
            .ok_or_else(|| Trap::MalformedProgram(format!("there is no function `{name}`")))?;
        self.call(function, arguments)
    }

    pub fn call(&mut self, function_id: FunctionId, arguments: Vec<Value>) -> Result<Value, Trap> {
        let module = self.module;
        let function = module.functions.get(function_id.0).ok_or_else(|| {
            Trap::MalformedProgram(format!("function {} does not exist", function_id.0))
        })?;
        if arguments.len() != function.parameters.len() {
            return Err(Trap::MalformedProgram(format!(
                "`{}` takes {} arguments, got {}",
                function.name,
                function.parameters.len(),
                arguments.len()
            )));
        }
        // Значение `float32` извне (например, `0.1` из командной строки) округляется до
        // `float32`, как его увидел бы машинный код.
        let arguments: Vec<Value> = arguments
            .into_iter()
            .zip(&function.parameters)
            .map(|(argument, parameter)| match argument {
                Value::Float(value) => {
                    Value::Float(round_float(function.value_type(*parameter), value))
                }
                other => other,
            })
            .collect();
        self.call_depth += 1;
        if self.call_depth > CALL_DEPTH_LIMIT {
            self.call_depth -= 1;
            return Err(Trap::TooDeepRecursion);
        }
        let result = self.run(function, arguments);
        self.call_depth -= 1;
        result
    }

    fn run(&mut self, function: &'module Function, arguments: Vec<Value>) -> Result<Value, Trap> {
        let mut values: Vec<Option<Value>> = vec![None; function.value_types.len()];
        let mut block = BlockId(0);
        let mut block_arguments = arguments;
        loop {
            let current = &function.blocks[block.0];
            for (parameter, argument) in current.parameters.iter().zip(block_arguments.drain(..)) {
                values[parameter.0] = Some(argument);
            }
            for instruction in &current.instructions {
                self.steps += 1;
                if self.steps > STEP_LIMIT {
                    return Err(Trap::TooManySteps);
                }
                let result = self.execute(
                    function,
                    &values,
                    &instruction.operation,
                    instruction.result,
                )?;
                values[instruction.result.0] = Some(result);
            }
            match &current.terminator {
                Terminator::Jump { target, arguments } => {
                    block_arguments = arguments
                        .iter()
                        .map(|value| get(&values, *value))
                        .collect::<Result<Vec<Value>, Trap>>()?;
                    block = *target;
                }
                Terminator::Branch {
                    condition,
                    if_true,
                    if_false,
                } => {
                    block = match get(&values, *condition)? {
                        Value::Boolean(true) => *if_true,
                        Value::Boolean(false) => *if_false,
                        other => {
                            return Err(Trap::MalformedProgram(format!(
                                "branch on {other}, not a boolean"
                            )));
                        }
                    };
                    block_arguments = Vec::new();
                }
                Terminator::Return(value) => {
                    return match value {
                        Some(value) => get(&values, *value),
                        None => Ok(Value::Unit),
                    };
                }
                Terminator::Unreachable => {
                    return Err(Trap::UnreachableReached {
                        function: function.name.clone(),
                    });
                }
                Terminator::Trap(TrapCode::IterationLimitExceeded) => {
                    return Err(Trap::IterationLimitExceeded);
                }
            }
        }
    }

    // ----- Память -----

    fn at(&self, address: &Address) -> Result<&Value, Trap> {
        let mut current = self
            .memory
            .get(address.cell)
            .ok_or_else(|| Trap::MalformedProgram("address outside memory".to_string()))?;
        for &step in &address.path {
            current = match current {
                Value::Struct(fields) => fields.get(step),
                Value::Elements(elements) => elements.get(step),
                _ => None,
            }
            .ok_or_else(|| Trap::MalformedProgram("address path does not exist".to_string()))?;
        }
        Ok(current)
    }

    fn at_mut(&mut self, address: &Address) -> Result<&mut Value, Trap> {
        let mut current = self
            .memory
            .get_mut(address.cell)
            .ok_or_else(|| Trap::MalformedProgram("address outside memory".to_string()))?;
        for &step in &address.path {
            current = match current {
                Value::Struct(fields) => fields.get_mut(step),
                Value::Elements(elements) => elements.get_mut(step),
                _ => None,
            }
            .ok_or_else(|| Trap::MalformedProgram("address path does not exist".to_string()))?;
        }
        Ok(current)
    }

    // ----- Команды -----

    fn execute(
        &mut self,
        function: &Function,
        values: &[Option<Value>],
        operation: &Operation,
        result: ValueId,
    ) -> Result<Value, Trap> {
        let result_type = function.value_type(result);
        match operation {
            Operation::Constant(constant) => Ok(match constant {
                Constant::Unit => Value::Unit,
                Constant::Boolean(value) => Value::Boolean(*value),
                Constant::Integer(value) => Value::Integer(*value),
                Constant::Float(value) => Value::Float(round_float(result_type, *value)),
                Constant::Text(value) => Value::Text(Rc::from(value.as_str())),
            }),
            Operation::Unary { operator, operand } => {
                let operand_value = get(values, *operand)?;
                unary(*operator, operand_value, result_type)
            }
            Operation::Binary {
                operator,
                mode,
                left,
                right,
            } => {
                let operand_type = function.value_type(*left);
                let left_value = get(values, *left)?;
                let right_value = get(values, *right)?;
                self.binary(*operator, *mode, left_value, right_value, operand_type)
            }
            Operation::Compare {
                comparison,
                left,
                right,
            } => {
                let left_value = get(values, *left)?;
                let right_value = get(values, *right)?;
                compare(*comparison, &left_value, &right_value)
            }
            Operation::Convert { value, mode } => {
                let source_type = function.value_type(*value);
                let source = get(values, *value)?;
                self.convert(source, source_type, result_type, *mode)
            }
            Operation::MakeStruct { fields, .. } => Ok(Value::Struct(
                fields
                    .iter()
                    .map(|field| get(values, *field))
                    .collect::<Result<Vec<Value>, Trap>>()?,
            )),
            Operation::ExtractField { value, field } => match get(values, *value)? {
                Value::Struct(mut fields) if *field < fields.len() => {
                    Ok(fields.swap_remove(*field))
                }
                other => Err(Trap::MalformedProgram(format!(
                    "no field {field} in {other}"
                ))),
            },
            Operation::MakeVariant {
                variant, payload, ..
            } => Ok(Value::Variant {
                tag: *variant,
                payload: payload
                    .iter()
                    .map(|value| get(values, *value))
                    .collect::<Result<Vec<Value>, Trap>>()?,
            }),
            Operation::VariantTag { value } => match get(values, *value)? {
                Value::Variant { tag, .. } => Ok(Value::Integer(tag as i128)),
                other => Err(Trap::MalformedProgram(format!("{other} is not a variant"))),
            },
            Operation::ExtractVariantField {
                value,
                variant,
                field,
            } => match get(values, *value)? {
                Value::Variant { tag, mut payload }
                    if tag == *variant && *field < payload.len() =>
                {
                    Ok(payload.swap_remove(*field))
                }
                other => Err(Trap::MalformedProgram(format!(
                    "{other} is not variant {variant} with field {field}"
                ))),
            },
            Operation::StackSlot { .. } => Ok(self.allocate(Value::Uninitialized)),
            Operation::Load { pointer } => match get(values, *pointer)? {
                Value::Pointer(address) => {
                    let value = self.at(&address)?.clone();
                    if value == Value::Uninitialized {
                        return Err(Trap::UninitializedRead);
                    }
                    Ok(value)
                }
                other => Err(Trap::MalformedProgram(format!("load from {other}"))),
            },
            Operation::Store { pointer, value } => {
                let new_value = get(values, *value)?;
                match get(values, *pointer)? {
                    Value::Pointer(address) => {
                        *self.at_mut(&address)? = new_value;
                        Ok(Value::Unit)
                    }
                    other => Err(Trap::MalformedProgram(format!("store to {other}"))),
                }
            }
            Operation::FieldAddress { pointer, field } => match get(values, *pointer)? {
                Value::Pointer(address) => Ok(Value::Pointer(address.child(*field))),
                other => Err(Trap::MalformedProgram(format!("field address of {other}"))),
            },
            Operation::ArrayCount { array } => {
                let elements = self.array_elements(&get(values, *array)?)?;
                Ok(Value::Integer(elements.len() as i128))
            }
            Operation::ArrayElementAddress { array, index } => {
                let handle = get(values, *array)?;
                let Value::Integer(position) = get(values, *index)? else {
                    return Err(Trap::MalformedProgram(
                        "array index is not an integer".to_string(),
                    ));
                };
                let count = self.array_elements(&handle)?.len();
                if position < 0 || position >= count as i128 {
                    return Err(Trap::IndexOutOfBounds {
                        index: position,
                        count,
                    });
                }
                let Value::Array(address) = handle else {
                    return Err(Trap::MalformedProgram("not an array".to_string()));
                };
                Ok(Value::Pointer(address.child(position as usize)))
            }
            Operation::Call {
                function,
                arguments,
            } => {
                let arguments = arguments
                    .iter()
                    .map(|value| get(values, *value))
                    .collect::<Result<Vec<Value>, Trap>>()?;
                self.call(*function, arguments)
            }
        }
    }

    fn array_elements(&self, handle: &Value) -> Result<&Vec<Value>, Trap> {
        let Value::Array(address) = handle else {
            return Err(Trap::MalformedProgram(format!("{handle} is not an array")));
        };
        match self.at(address)? {
            Value::Elements(elements) => Ok(elements),
            other => Err(Trap::MalformedProgram(format!(
                "{other} is not array storage"
            ))),
        }
    }

    fn binary(
        &self,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        left: Value,
        right: Value,
        operand_type: &IrType,
    ) -> Result<Value, Trap> {
        match (left, right, operand_type) {
            (Value::Integer(left), Value::Integer(right), IrType::Integer(integer)) => {
                self.integer_binary(operator, mode, left, right, *integer)
            }
            (Value::Float(left), Value::Float(right), _) => {
                arithmetic::float_binary(operator, left, right, operand_type)
                    .map(Value::Float)
                    .ok_or_else(|| {
                        Trap::MalformedProgram("bitwise operation on floats".to_string())
                    })
            }
            (left, right, _) => Err(Trap::MalformedProgram(format!(
                "arithmetic on {left} and {right}"
            ))),
        }
    }

    fn integer_binary(
        &self,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        left: i128,
        right: i128,
        integer: IntegerType,
    ) -> Result<Value, Trap> {
        let result =
            arithmetic::integer_binary(operator, mode, left, right, integer).map_err(trap_from)?;
        match (mode, result) {
            (ArithmeticMode::Optional(layout), Some(value)) => {
                self.some(layout, Value::Integer(value))
            }
            (ArithmeticMode::Optional(layout), None) => self.none(layout),
            (_, Some(value)) => Ok(Value::Integer(value)),
            (_, None) => Err(Trap::MalformedProgram(
                "an operation without a result".to_string(),
            )),
        }
    }

    // ----- Option -----

    fn variant_index(&self, layout: EnumId, name: &str) -> Result<usize, Trap> {
        self.module
            .enums
            .get(layout.0)
            .and_then(|layout| {
                layout
                    .variants
                    .iter()
                    .position(|variant| variant.name == name)
            })
            .ok_or_else(|| Trap::MalformedProgram(format!("no variant `{name}`")))
    }

    fn some(&self, layout: EnumId, value: Value) -> Result<Value, Trap> {
        Ok(Value::Variant {
            tag: self.variant_index(layout, "Some")?,
            payload: vec![value],
        })
    }

    fn none(&self, layout: EnumId) -> Result<Value, Trap> {
        Ok(Value::Variant {
            tag: self.variant_index(layout, "None")?,
            payload: Vec::new(),
        })
    }

    // ----- Преобразования -----

    fn convert(
        &self,
        source: Value,
        source_type: &IrType,
        target_type: &IrType,
        mode: ConversionMode,
    ) -> Result<Value, Trap> {
        // Для `TryFrom` результат — `Option`, а нужный числовой тип — его значение `Some`.
        let numeric_target = match mode {
            ConversionMode::Exact => target_type.clone(),
            ConversionMode::Checked(layout) => {
                let some = self.variant_index(layout, "Some")?;
                self.module.enums[layout.0].variants[some].payload[0].clone()
            }
        };
        let number = match source {
            Value::Integer(value) => Number::Integer(value),
            Value::Float(value) => Number::Float(value),
            other => return Err(Trap::MalformedProgram(format!("cannot convert {other}"))),
        };
        let converted =
            convert_number(number, source_type, &numeric_target).map(|number| match number {
                Number::Integer(value) => Value::Integer(value),
                Number::Float(value) => Value::Float(value),
            });
        match mode {
            ConversionMode::Exact => converted.ok_or_else(|| {
                Trap::MalformedProgram("an exact conversion lost the value".to_string())
            }),
            ConversionMode::Checked(layout) => match converted {
                Some(value) => self.some(layout, value),
                None => self.none(layout),
            },
        }
    }
}

fn get(values: &[Option<Value>], value: ValueId) -> Result<Value, Trap> {
    values.get(value.0).cloned().flatten().ok_or_else(|| {
        Trap::MalformedProgram(format!("v{} is used before it is computed", value.0))
    })
}

fn unary(operator: UnaryOperator, operand: Value, result_type: &IrType) -> Result<Value, Trap> {
    match (operator, operand, result_type) {
        (
            UnaryOperator::Negate | UnaryOperator::BitwiseNot,
            Value::Integer(value),
            IrType::Integer(integer),
        ) => arithmetic::integer_unary(operator, value, *integer)
            .map(Value::Integer)
            .map_err(trap_from),
        (UnaryOperator::Negate, Value::Float(value), _) => Ok(Value::Float(-value)),
        (UnaryOperator::LogicalNot, Value::Boolean(value), _) => Ok(Value::Boolean(!value)),
        (_, operand, _) => Err(Trap::MalformedProgram(format!(
            "unary operation on {operand}"
        ))),
    }
}

fn trap_from(failure: ArithmeticFailure) -> Trap {
    match failure {
        ArithmeticFailure::Overflow { operation } => Trap::Overflow { operation },
        ArithmeticFailure::DivisionByZero => Trap::DivisionByZero,
        ArithmeticFailure::ShiftTooLarge { amount, bits } => Trap::ShiftTooLarge { amount, bits },
    }
}

fn compare(comparison: Comparison, left: &Value, right: &Value) -> Result<Value, Trap> {
    let result = match (left, right) {
        (Value::Integer(left), Value::Integer(right)) => {
            arithmetic::compare_ordered(comparison, left, right)
        }
        (Value::Float(left), Value::Float(right)) => {
            arithmetic::compare_ordered(comparison, left, right)
        }
        // Остальное (логические значения, текст, варианты) сравнивается только на равенство.
        _ => match comparison {
            Comparison::Equal => left == right,
            Comparison::NotEqual => left != right,
            _ => {
                return Err(Trap::MalformedProgram(format!(
                    "cannot order {left} and {right}"
                )));
            }
        },
    };
    Ok(Value::Boolean(result))
}
