//! Типы Flick так, как их видит компилятор.

use std::collections::HashMap;

use name_resolution::SymbolId;
use syntax_tree::PassingMode;

/// Тип значения.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Type {
    /// Примитив языка: `int32`, `boolean`, `vector3_float32`.
    Primitive(Primitive),
    /// Именованный тип: структура, перечисление, `distinct`-тип, блок регистров
    /// или библиотечный тип (`Array`, `Result`, `Text`). Аргументы типа — по порядку параметров.
    Named {
        symbol: SymbolId,
        arguments: Vec<Type>,
    },
    /// Параметр типа обобщённого объявления: `T` внутри `struct Box<T>`.
    Parameter(TypeParameter),
    /// Диапазон `first..last` для цикла `for`. Хранит тип границ.
    Range(Box<Type>),
    /// Прочитанное значение регистра устройства (`controller.controllerStatus.Read()`):
    /// его поля — битовые поля регистра (`status.ready`), всё число — `status.value`.
    RegisterValue { block: SymbolId, register: usize },
    /// Функция как значение: `realtime function boolean(int32, int32)`.
    Function(Box<FunctionType>),
    /// `dynamic Shape`: значение любого типа, который выполняет контракт (символ
    /// контракта). Методы вызываются через таблицу во время выполнения.
    Dynamic(SymbolId),
    /// Тип выражения, в котором уже найдена ошибка. Совместим с чем угодно,
    /// чтобы одна ошибка не порождала цепочку следующих.
    Error,
}

/// Тип функции-значения. Способ передачи `shared` хранится как `None` (это одно и то же).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FunctionType {
    pub effects: FunctionEffects,
    pub parameters: Vec<(Option<PassingMode>, Type)>,
    pub return_type: Type,
}

/// Эффекты, которые важны тому, кто вызывает функцию-значение.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct FunctionEffects {
    pub realtime: bool,
    pub may_block: bool,
    pub touches_hardware: bool,
    /// Обработчик прерывания: такие значения отдают ядру, вызывает их только процессор.
    pub interrupt_handler: bool,
}

impl FunctionEffects {
    /// Можно ли функцию с эффектами `self` положить в значение с эффектами `target`:
    /// обещание `realtime` нужно сдержать, а ожидание и железо должны быть видны.
    pub fn fits(self, target: FunctionEffects) -> bool {
        (!target.realtime || self.realtime)
            && (!self.may_block || target.may_block)
            && (!self.touches_hardware || target.touches_hardware)
            && self.interrupt_handler == target.interrupt_handler
    }

    pub fn words(self) -> String {
        let mut words = String::new();
        if self.realtime {
            words.push_str("realtime ");
        }
        if self.may_block {
            words.push_str("may_block ");
        }
        if self.touches_hardware {
            words.push_str("touches_hardware ");
        }
        if self.interrupt_handler {
            words.push_str("interrupt_handler ");
        }
        words
    }
}

/// `shared` и отсутствие пометки — один способ передачи.
pub fn normalized_passing(passing: Option<PassingMode>) -> Option<PassingMode> {
    match passing {
        Some(PassingMode::Shared) => None,
        other => other,
    }
}

/// Параметр типа: объявление-владелец и номер параметра в его списке `<...>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TypeParameter {
    pub owner: SymbolId,
    pub index: usize,
}

impl Type {
    pub(crate) fn void() -> Type {
        Type::Primitive(Primitive::Void)
    }

    pub(crate) fn boolean() -> Type {
        Type::Primitive(Primitive::Boolean)
    }

    pub(crate) fn index() -> Type {
        Type::Primitive(Primitive::Index)
    }

    pub(crate) fn is_error(&self) -> bool {
        *self == Type::Error
    }

    pub(crate) fn is_void(&self) -> bool {
        *self == Type::void()
    }

    /// Совпадают ли типы. `Error` совпадает с любым типом.
    pub(crate) fn is_compatible_with(&self, other: &Type) -> bool {
        match (self, other) {
            (Type::Error, _) | (_, Type::Error) => true,
            (
                Type::Named {
                    symbol: first_symbol,
                    arguments: first_arguments,
                },
                Type::Named {
                    symbol: second_symbol,
                    arguments: second_arguments,
                },
            ) => {
                first_symbol == second_symbol
                    && first_arguments.len() == second_arguments.len()
                    && first_arguments
                        .iter()
                        .zip(second_arguments)
                        .all(|(first, second)| first.is_compatible_with(second))
            }
            (Type::Range(first), Type::Range(second)) => first.is_compatible_with(second),
            (Type::Function(first), Type::Function(second)) => {
                first.effects == second.effects
                    && first.parameters.len() == second.parameters.len()
                    && first.parameters.iter().zip(&second.parameters).all(
                        |((first_passing, first_type), (second_passing, second_type))| {
                            first_passing == second_passing
                                && first_type.is_compatible_with(second_type)
                        },
                    )
                    && first.return_type.is_compatible_with(&second.return_type)
            }
            _ => self == other,
        }
    }

    /// Применяет `change` к каждому вложенному типу функции-значения.
    pub(crate) fn map_function(
        function: &FunctionType,
        mut change: impl FnMut(&Type) -> Type,
    ) -> Type {
        Type::Function(Box::new(FunctionType {
            effects: function.effects,
            parameters: function
                .parameters
                .iter()
                .map(|(passing, parameter)| (*passing, change(parameter)))
                .collect(),
            return_type: change(&function.return_type),
        }))
    }

    /// Заменяет параметры типа владельца `owner` на значения из `arguments`.
    pub(crate) fn substitute(&self, owner: SymbolId, arguments: &[Type]) -> Type {
        match self {
            Type::Parameter(parameter) if parameter.owner == owner => arguments
                .get(parameter.index)
                .cloned()
                .unwrap_or(Type::Error),
            Type::Named {
                symbol,
                arguments: own_arguments,
            } => Type::Named {
                symbol: *symbol,
                arguments: own_arguments
                    .iter()
                    .map(|argument| argument.substitute(owner, arguments))
                    .collect(),
            },
            Type::Range(bound) => Type::Range(Box::new(bound.substitute(owner, arguments))),
            Type::Function(function) => {
                Type::map_function(function, |inner| inner.substitute(owner, arguments))
            }
            _ => self.clone(),
        }
    }

    /// Заменяет параметры типа объявления `owner` на `arguments`: поле `T value` структуры
    /// `Box<T>` в `Box<int32>` получает тип `int32`.
    pub fn substitute_parameters(&self, owner: SymbolId, arguments: &[Type]) -> Type {
        self.substitute(owner, arguments)
    }

    /// Как `substitute`, но `None`, если какой-то нужный параметр ещё неизвестен.
    pub(crate) fn substitute_known(
        &self,
        owner: SymbolId,
        arguments: &[Option<Type>],
    ) -> Option<Type> {
        match self {
            Type::Parameter(parameter) if parameter.owner == owner => {
                arguments.get(parameter.index).cloned().flatten()
            }
            Type::Named {
                symbol,
                arguments: own_arguments,
            } => Some(Type::Named {
                symbol: *symbol,
                arguments: own_arguments
                    .iter()
                    .map(|argument| argument.substitute_known(owner, arguments))
                    .collect::<Option<Vec<Type>>>()?,
            }),
            Type::Range(bound) => Some(Type::Range(Box::new(
                bound.substitute_known(owner, arguments)?,
            ))),
            Type::Function(function) => {
                let mut missing = false;
                let result = Type::map_function(function, |inner| {
                    inner.substitute_known(owner, arguments).unwrap_or_else(|| {
                        missing = true;
                        Type::Error
                    })
                });
                (!missing).then_some(result)
            }
            _ => Some(self.clone()),
        }
    }

    /// Подбирает параметры типа владельца `owner` так, чтобы `self` совпал с `actual`.
    /// Например, `Option<T>` и `Option<int32>` дают `T = int32`. `false`, если совпасть нельзя.
    pub(crate) fn infer_parameters(
        &self,
        actual: &Type,
        owner: SymbolId,
        arguments: &mut [Option<Type>],
    ) -> bool {
        match (self, actual) {
            // Параметр связывается и с `Error`: иначе ошибка в аргументе дала бы вторую ошибку
            // «не удалось вывести тип».
            (Type::Parameter(parameter), _) if parameter.owner == owner => {
                match &arguments[parameter.index] {
                    Some(bound) => bound.is_compatible_with(actual),
                    None => {
                        arguments[parameter.index] = Some(actual.clone());
                        true
                    }
                }
            }
            (Type::Error, _) | (_, Type::Error) => true,
            (
                Type::Named {
                    symbol: expected_symbol,
                    arguments: expected_arguments,
                },
                Type::Named {
                    symbol: actual_symbol,
                    arguments: actual_arguments,
                },
            ) => {
                expected_symbol == actual_symbol
                    && expected_arguments.len() == actual_arguments.len()
                    && expected_arguments
                        .iter()
                        .zip(actual_arguments)
                        .all(|(expected, actual)| {
                            expected.infer_parameters(actual, owner, arguments)
                        })
            }
            (Type::Range(expected), Type::Range(actual)) => {
                expected.infer_parameters(actual, owner, arguments)
            }
            (Type::Function(expected), Type::Function(actual)) => {
                expected.effects == actual.effects
                    && expected.parameters.len() == actual.parameters.len()
                    && expected.parameters.iter().zip(&actual.parameters).all(
                        |((expected_passing, expected_type), (actual_passing, actual_type))| {
                            expected_passing == actual_passing
                                && expected_type.infer_parameters(actual_type, owner, arguments)
                        },
                    )
                    && expected
                        .return_type
                        .infer_parameters(&actual.return_type, owner, arguments)
            }
            _ => self == actual,
        }
    }
}

/// Параметры типа, которые выводятся при вызове, и уже найденные для них типы.
///
/// У вызова метода обобщённого типа параметры принадлежат двум объявлениям сразу:
/// типу (`T` в `extend Box<T>`) и самому методу, поэтому здесь хранится набор параметров,
/// а не один владелец.
#[derive(Debug, Clone, Default)]
pub(crate) struct Inference {
    pub(crate) parameters: Vec<TypeParameter>,
    pub(crate) values: HashMap<TypeParameter, Type>,
}

impl Inference {
    pub(crate) fn new(parameters: Vec<TypeParameter>) -> Self {
        Inference {
            parameters,
            values: HashMap::new(),
        }
    }

    fn is_inferred_here(&self, parameter: &TypeParameter) -> bool {
        self.parameters.contains(parameter)
    }

    /// Тип с подставленными значениями; `None`, если какой-то параметр ещё не известен.
    pub(crate) fn apply_known(&self, value_type: &Type) -> Option<Type> {
        match value_type {
            Type::Parameter(parameter) if self.is_inferred_here(parameter) => {
                self.values.get(parameter).cloned()
            }
            Type::Named { symbol, arguments } => Some(Type::Named {
                symbol: *symbol,
                arguments: arguments
                    .iter()
                    .map(|argument| self.apply_known(argument))
                    .collect::<Option<Vec<Type>>>()?,
            }),
            Type::Range(bound) => Some(Type::Range(Box::new(self.apply_known(bound)?))),
            Type::Function(function) => {
                let mut missing = false;
                let result = Type::map_function(function, |inner| {
                    self.apply_known(inner).unwrap_or_else(|| {
                        missing = true;
                        Type::Error
                    })
                });
                (!missing).then_some(result)
            }
            _ => Some(value_type.clone()),
        }
    }

    /// Тип с подставленными значениями; неизвестные параметры становятся `Error`.
    pub(crate) fn apply(&self, value_type: &Type) -> Type {
        match value_type {
            Type::Parameter(parameter) if self.is_inferred_here(parameter) => {
                self.values.get(parameter).cloned().unwrap_or(Type::Error)
            }
            Type::Named { symbol, arguments } => Type::Named {
                symbol: *symbol,
                arguments: arguments
                    .iter()
                    .map(|argument| self.apply(argument))
                    .collect(),
            },
            Type::Range(bound) => Type::Range(Box::new(self.apply(bound))),
            Type::Function(function) => Type::map_function(function, |inner| self.apply(inner)),
            _ => value_type.clone(),
        }
    }

    /// Подбирает параметры так, чтобы `pattern` совпал с `actual`. `false`, если совпасть нельзя.
    pub(crate) fn unify(&mut self, pattern: &Type, actual: &Type) -> bool {
        match (pattern, actual) {
            (Type::Parameter(parameter), _) if self.is_inferred_here(parameter) => {
                match self.values.get(parameter) {
                    Some(bound) => bound.is_compatible_with(actual),
                    None => {
                        self.values.insert(*parameter, actual.clone());
                        true
                    }
                }
            }
            (Type::Error, _) | (_, Type::Error) => true,
            (
                Type::Named {
                    symbol: pattern_symbol,
                    arguments: pattern_arguments,
                },
                Type::Named {
                    symbol: actual_symbol,
                    arguments: actual_arguments,
                },
            ) => {
                pattern_symbol == actual_symbol
                    && pattern_arguments.len() == actual_arguments.len()
                    && pattern_arguments
                        .iter()
                        .zip(actual_arguments)
                        .all(|(pattern, actual)| self.unify(pattern, actual))
            }
            (Type::Range(pattern), Type::Range(actual)) => self.unify(pattern, actual),
            // Эффекты сравнивает тот, кто кладёт функцию в значение.
            (Type::Function(pattern), Type::Function(actual)) => {
                pattern.parameters.len() == actual.parameters.len()
                    && pattern.parameters.iter().zip(&actual.parameters).all(
                        |((pattern_passing, pattern_type), (actual_passing, actual_type))| {
                            pattern_passing == actual_passing
                                && self.unify(pattern_type, actual_type)
                        },
                    )
                    && self.unify(&pattern.return_type, &actual.return_type)
            }
            _ => pattern == actual,
        }
    }

    /// Параметры, для которых тип так и не нашёлся.
    pub(crate) fn unknown_parameters(&self) -> Vec<TypeParameter> {
        self.parameters
            .iter()
            .filter(|parameter| !self.values.contains_key(parameter))
            .copied()
            .collect()
    }
}

/// Примитивные типы языка.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Primitive {
    Void,
    Boolean,
    Int8,
    Int16,
    Int32,
    Int64,
    UInt8,
    UInt16,
    UInt32,
    UInt64,
    Float32,
    Float64,
    /// Индекс и размер: беззнаковое целое по ширине процессора (64 бита на x86-64).
    Index,
    Vector2Float32,
    Vector3Float32,
    Vector4Float32,
}

const ALL_PRIMITIVES: [Primitive; 16] = [
    Primitive::Void,
    Primitive::Boolean,
    Primitive::Int8,
    Primitive::Int16,
    Primitive::Int32,
    Primitive::Int64,
    Primitive::UInt8,
    Primitive::UInt16,
    Primitive::UInt32,
    Primitive::UInt64,
    Primitive::Float32,
    Primitive::Float64,
    Primitive::Index,
    Primitive::Vector2Float32,
    Primitive::Vector3Float32,
    Primitive::Vector4Float32,
];

impl Primitive {
    pub fn name(self) -> &'static str {
        match self {
            Primitive::Void => "void",
            Primitive::Boolean => "boolean",
            Primitive::Int8 => "int8",
            Primitive::Int16 => "int16",
            Primitive::Int32 => "int32",
            Primitive::Int64 => "int64",
            Primitive::UInt8 => "uint8",
            Primitive::UInt16 => "uint16",
            Primitive::UInt32 => "uint32",
            Primitive::UInt64 => "uint64",
            Primitive::Float32 => "float32",
            Primitive::Float64 => "float64",
            Primitive::Index => "index",
            Primitive::Vector2Float32 => "vector2_float32",
            Primitive::Vector3Float32 => "vector3_float32",
            Primitive::Vector4Float32 => "vector4_float32",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Primitive> {
        ALL_PRIMITIVES
            .into_iter()
            .find(|primitive| primitive.name() == name)
    }

    /// Наименьшее и наибольшее значение целого типа.
    pub(crate) fn integer_range(self) -> Option<(i128, i128)> {
        match self {
            Primitive::Int8 => Some((i8::MIN.into(), i8::MAX.into())),
            Primitive::Int16 => Some((i16::MIN.into(), i16::MAX.into())),
            Primitive::Int32 => Some((i32::MIN.into(), i32::MAX.into())),
            Primitive::Int64 => Some((i64::MIN.into(), i64::MAX.into())),
            Primitive::UInt8 => Some((0, u8::MAX.into())),
            Primitive::UInt16 => Some((0, u16::MAX.into())),
            Primitive::UInt32 => Some((0, u32::MAX.into())),
            Primitive::UInt64 | Primitive::Index => Some((0, u64::MAX.into())),
            _ => None,
        }
    }

    /// Ширина в битах для целых типов (нужна для проверки битовых полей регистров).
    pub(crate) fn bit_width(self) -> Option<u32> {
        match self {
            Primitive::Int8 | Primitive::UInt8 => Some(8),
            Primitive::Int16 | Primitive::UInt16 => Some(16),
            Primitive::Int32 | Primitive::UInt32 => Some(32),
            Primitive::Int64 | Primitive::UInt64 | Primitive::Index => Some(64),
            _ => None,
        }
    }

    /// Наибольшее целое, которое дробный тип хранит без потери точности.
    pub(crate) fn largest_exact_integer(self) -> Option<u128> {
        match self {
            Primitive::Float32 => Some(1 << 24),
            Primitive::Float64 => Some(1 << 53),
            _ => None,
        }
    }

    /// Помещается ли каждое значение типа `self` в тип `target` без потерь.
    pub(crate) fn converts_losslessly_to(self, target: Primitive) -> bool {
        if self == target {
            return true;
        }
        match (self.integer_range(), target.integer_range()) {
            (Some((source_minimum, source_maximum)), Some((target_minimum, target_maximum))) => {
                target_minimum <= source_minimum && source_maximum <= target_maximum
            }
            (Some((source_minimum, source_maximum)), None) => {
                target.largest_exact_integer().is_some_and(|limit| {
                    source_minimum.unsigned_abs() <= limit && source_maximum.unsigned_abs() <= limit
                })
            }
            (None, _) => self == Primitive::Float32 && target == Primitive::Float64,
        }
    }

    pub(crate) fn is_integer(self) -> bool {
        self.integer_range().is_some()
    }

    pub(crate) fn is_unsigned_integer(self) -> bool {
        self.integer_range()
            .is_some_and(|(minimum, _)| minimum == 0)
    }

    pub(crate) fn is_float(self) -> bool {
        matches!(self, Primitive::Float32 | Primitive::Float64)
    }

    /// Компоненты вектора: `x`, `y`, `z`, `w`.
    pub fn vector_components(self) -> &'static [&'static str] {
        match self {
            Primitive::Vector2Float32 => &["x", "y"],
            Primitive::Vector3Float32 => &["x", "y", "z"],
            Primitive::Vector4Float32 => &["x", "y", "z", "w"],
            _ => &[],
        }
    }

    pub fn is_vector(self) -> bool {
        !self.vector_components().is_empty()
    }
}

/// Контракт параметра типа. Встроенные включают друг друга: `Number` умеет всё, что
/// `Comparable`, а `Comparable` — всё, что `Equatable`. Свой контракт (`contract Shape`)
/// выполняют типы, которые сказали об этом: `extend Circle fulfills Shape`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Contract {
    /// `==` и `!=`.
    Equatable,
    /// Ещё `<`, `<=`, `>`, `>=`.
    Comparable,
    /// Ещё `+`, `-`, `*`, `/`, `%`.
    Number,
    /// `==` и `Hash.Of(value)`: ключ хеш-таблицы. Отдельная ветвь: дробные — `Number`,
    /// но не `Hashable` (у `0.0` и `-0.0` разные биты при равенстве).
    Hashable,
    /// Контракт программы: его методы.
    User(name_resolution::SymbolId),
}

impl Contract {
    pub(crate) fn from_name(name: &str) -> Option<Contract> {
        match name {
            "Equatable" => Some(Contract::Equatable),
            "Comparable" => Some(Contract::Comparable),
            "Number" => Some(Contract::Number),
            "Hashable" => Some(Contract::Hashable),
            _ => None,
        }
    }

    /// Имя встроенного контракта; у своего контракта имя — имя его символа.
    pub fn builtin_name(self) -> Option<&'static str> {
        match self {
            Contract::Equatable => Some("Equatable"),
            Contract::Comparable => Some("Comparable"),
            Contract::Number => Some("Number"),
            Contract::Hashable => Some("Hashable"),
            Contract::User(_) => None,
        }
    }

    /// Какие типы подходят — для подсказки в сообщении.
    pub(crate) fn suitable_types(self) -> &'static str {
        match self {
            Contract::Equatable => {
                "numbers, `boolean`, `Text`, distinct types over them, and structs and enums made of such parts"
            }
            Contract::Comparable => "numbers, `Text` and distinct types over them",
            Contract::Number => "numbers and distinct types over numbers",
            Contract::User(_) => "types whose `extend` block says it fulfills it",
            Contract::Hashable => {
                "integers, `boolean`, `Text`, distinct types over them, and structs and enums made of such parts"
            }
        }
    }

    /// Включает ли этот контракт требования `other`.
    pub(crate) fn includes(self, other: Contract) -> bool {
        match (self, other) {
            (Contract::User(own), Contract::User(wanted)) => own == wanted,
            (Contract::Hashable, Contract::Hashable | Contract::Equatable) => true,
            (Contract::Hashable, _) | (_, Contract::Hashable) => false,
            (Contract::User(_), _) | (_, Contract::User(_)) => false,
            (own, wanted) => own >= wanted,
        }
    }
}
