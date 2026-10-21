//! Проверка типов Flick, шаг 1: типы объявлений, выражений и команд.
//!
//! Каждое выражение получает тип, и компилятор проверяет, что типы сходятся.
//! Неявных преобразований нет: `int32 + int64` — ошибка. Числовые литералы подстраиваются
//! под ожидаемый тип (`uint8 x = 5`), а без ожидания становятся `int32` и `float32`.
//! Тип переменной определяется в строке объявления и дальше не меняется.
//!
//! Кроме типов здесь проверяются методы (`extend`, `this`), явные преобразования чисел,
//! изменяемость, полнота `match`, `return` на всех путях и контракты параметров типа
//! (`<Comparable T>`).

mod calls;
mod checker;
mod declarations;
mod expressions;
mod flow;
mod literals;
mod ownership;
mod places;
mod registers;
mod render;
mod statements;
#[cfg(test)]
mod tests;
mod types;

use std::collections::{BTreeMap, HashMap};

use diagnostics::Diagnostic;
use name_resolution::{Location, ProgramFile, ResolvedProgram, SymbolId};

pub use checker::{FieldInfo, Signature, VariantInfo};
pub use registers::{BitFieldInfo, RegisterInfo, RegisterOperation, WHOLE_REGISTER_FIELD};
pub use render::render_types;
pub use types::{Contract, FunctionEffects, FunctionType, Primitive, Type, TypeParameter};

/// Результат проверки типов.
#[derive(Debug)]
pub struct TypedProgram {
    /// Тип каждого выражения программы.
    pub expression_types: BTreeMap<Location, Type>,
    /// Какую функцию или метод вызывает каждый вызов (место — всё выражение вызова).
    /// Нужно следующим этапам: проверке эффектов и построению IR.
    pub call_targets: BTreeMap<Location, SymbolId>,
    /// Значения параметров типа в каждом вызове обобщённой функции, метода или варианта:
    /// `Max(1.5, 2.5)` → `T = float32`. Нужны для разворачивания обобщений в IR.
    pub call_type_arguments: BTreeMap<Location, Vec<(TypeParameter, Type)>>,
    /// Имена параметров типа — для показа типов людям.
    pub type_parameter_names: HashMap<TypeParameter, String>,
    /// Поля структур в порядке объявления.
    pub struct_fields: HashMap<SymbolId, Vec<FieldInfo>>,
    /// Варианты перечислений (включая встроенный `Option`) в порядке объявления.
    pub enum_variants: HashMap<SymbolId, Vec<VariantInfo>>,
    /// Сигнатуры функций, задач и методов из `extend`.
    pub functions: HashMap<SymbolId, Signature>,
    /// Основа каждого `distinct`-типа.
    pub distinct_bases: HashMap<SymbolId, Type>,
    pub constant_types: HashMap<SymbolId, Type>,
    /// Типы локальных имён: параметров, переменных, `this`, переменных циклов и шаблонов.
    pub local_types: HashMap<SymbolId, Type>,
    /// Символ параметра типа (`T`) → его владелец и номер.
    pub type_parameters: HashMap<SymbolId, TypeParameter>,
    /// Регистры каждого блока `registers` (по символу блока).
    pub registers: HashMap<SymbolId, Vec<RegisterInfo>>,
    /// Метод своего контракта → методы типов, которые выполняют контракт. Нужно проверке
    /// эффектов и памяти: вызов через контракт может прийти в любой из них.
    pub contract_implementations: HashMap<SymbolId, Vec<SymbolId>>,
    /// Циклы `for` по курсору: место перебираемого выражения → его метод `Next`.
    pub cursor_methods: BTreeMap<Location, SymbolId>,
    /// Сообщения для каждого файла: `diagnostics[file.0]`.
    pub diagnostics: Vec<Vec<Diagnostic>>,
}

impl TypedProgram {
    /// Название типа для человека: `Array<Projectile>`.
    pub fn describe_type(&self, program: &ResolvedProgram, value_type: &Type) -> String {
        checker::describe_type(program, &self.type_parameter_names, value_type)
    }
}

/// Проверяет типы во всей программе. Ожидает результат анализа имён тех же файлов.
pub fn check_types(files: &[ProgramFile], program: &ResolvedProgram) -> TypedProgram {
    let mut checker = checker::Checker::new(files, program);
    checker.collect_declarations();
    checker.check_bodies();
    checker.check_ownership();
    checker.finish()
}
