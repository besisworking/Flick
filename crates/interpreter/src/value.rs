//! Значения во время выполнения.

use std::fmt;
use std::rc::Rc;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Unit,
    Boolean(bool),
    /// Целое любого типа; диапазон задаёт тип в IR.
    Integer(i128),
    Float(f64),
    Text(Rc<str>),
    /// Вектор SIMD: числа `float32` (хранятся как `f64`, уже округлённые).
    Vector(Vec<f64>),
    Struct(Vec<Value>),
    Variant {
        tag: usize,
        payload: Vec<Value>,
    },
    /// Адрес значения в памяти машины.
    Pointer(Address),
    /// Ручка массива: адрес, где лежат элементы (`Elements`), и какие из них видны — срез
    /// `start..start + count`.
    Array {
        storage: Address,
        start: usize,
        count: usize,
    },
    /// Элементы массива в памяти.
    Elements(Vec<Value>),
    /// Память, в которую ещё ничего не записали.
    Uninitialized,
    /// Функция как значение.
    Function(intermediate_representation::FunctionId),
}

/// Адрес: ячейка памяти и путь внутри неё (номера полей и элементов).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub cell: usize,
    pub path: Vec<usize>,
}

impl Address {
    pub fn child(&self, index: usize) -> Address {
        let mut path = self.path.clone();
        path.push(index);
        Address {
            cell: self.cell,
            path,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Unit => write!(formatter, "()"),
            Value::Boolean(value) => write!(formatter, "{value}"),
            Value::Integer(value) => write!(formatter, "{value}"),
            Value::Float(value) => write!(formatter, "{value}"),
            Value::Text(value) => write!(formatter, "{value:?}"),
            Value::Vector(lanes) => {
                let lanes: Vec<String> = lanes.iter().map(f64::to_string).collect();
                write!(formatter, "<{}>", lanes.join(", "))
            }
            Value::Struct(fields) => {
                let fields: Vec<String> = fields.iter().map(Value::to_string).collect();
                write!(formatter, "{{{}}}", fields.join(", "))
            }
            Value::Variant { tag, payload } => {
                let payload: Vec<String> = payload.iter().map(Value::to_string).collect();
                write!(formatter, "#{tag}({})", payload.join(", "))
            }
            Value::Pointer(address) => {
                write!(formatter, "@{}{:?}", address.cell, address.path)
            }
            Value::Array {
                storage,
                start,
                count,
            } => write!(
                formatter,
                "@{}{:?}[{start}..{}]",
                storage.cell,
                storage.path,
                start + count
            ),
            Value::Elements(elements) => {
                let elements: Vec<String> = elements.iter().map(Value::to_string).collect();
                write!(formatter, "[{}]", elements.join(", "))
            }
            Value::Uninitialized => write!(formatter, "?"),
            Value::Function(function) => write!(formatter, "function {}", function.0),
        }
    }
}
