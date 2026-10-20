//! Символы — объявленные имена — и модули.

use std::collections::BTreeMap;

use source_files::FileId;

use crate::Location;

/// Номер символа в `ResolvedProgram::symbols`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SymbolId(pub usize);

/// Номер модуля в `ResolvedProgram::modules`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModuleId(pub usize);

/// Объявленное имя: что это, где объявлено и кому видно.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    /// `None` у встроенных имён (`int32`, `Array`): у них нет места в исходном тексте.
    pub location: Option<Location>,
    /// Модуль, которому принадлежит объявление верхнего уровня. У локальных и встроенных имён — `None`.
    pub module: Option<ModuleId>,
    pub is_public: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKind {
    /// Встроенный тип: `int32`, `boolean`, `Array`, `Result`.
    BuiltinType,
    Struct,
    Enum,
    EnumVariant {
        enumeration: SymbolId,
    },
    /// Метод из блока `extend` (или встроенный, как `int64.From`). `owner` — тип, которому он принадлежит.
    Method {
        owner: SymbolId,
    },
    TypeAlias,
    DistinctType,
    Registers,
    Constant,
    Function,
    Task,
    /// `test Name { ... }`: только для `flick test`.
    Test,
    /// `benchmark Name { ... }`: только для `flick benchmark`.
    Benchmark,
    /// `T` в `struct Box<T>`.
    TypeParameter,
    Parameter,
    Variable {
        is_mutable: bool,
    },
    LoopVariable,
    /// Новая переменная в шаблоне `match`: `keyCode` в `KeyPressed(keyCode)`.
    PatternBinding,
    /// `this` внутри метода.
    Receiver,
    /// Регион памяти из команды `region frame capacity ...`: живёт до конца её блока.
    Region,
    /// Контракт — требование к параметру типа: `Comparable` в `<Comparable T>`.
    Contract,
}

impl SymbolKind {
    /// Описание для сообщений об ошибках и отладочного вывода.
    pub fn description(self) -> &'static str {
        match self {
            SymbolKind::BuiltinType => "built-in type",
            SymbolKind::Struct => "struct",
            SymbolKind::Enum => "enum",
            SymbolKind::EnumVariant { .. } => "enum variant",
            SymbolKind::Method { .. } => "method",
            SymbolKind::TypeAlias => "type alias",
            SymbolKind::DistinctType => "distinct type",
            SymbolKind::Registers => "register block",
            SymbolKind::Constant => "constant",
            SymbolKind::Function => "function",
            SymbolKind::Task => "task",
            SymbolKind::Test => "test",
            SymbolKind::Benchmark => "benchmark",
            SymbolKind::TypeParameter => "type parameter",
            SymbolKind::Parameter => "parameter",
            SymbolKind::Variable { .. } => "variable",
            SymbolKind::LoopVariable => "loop variable",
            SymbolKind::PatternBinding => "pattern variable",
            SymbolKind::Receiver => "receiver",
            SymbolKind::Region => "region",
            SymbolKind::Contract => "contract",
        }
    }

    /// Можно ли написать это имя там, где ожидается тип.
    pub fn is_type(self) -> bool {
        matches!(
            self,
            SymbolKind::BuiltinType
                | SymbolKind::Struct
                | SymbolKind::Enum
                | SymbolKind::TypeAlias
                | SymbolKind::DistinctType
                | SymbolKind::Registers
                | SymbolKind::TypeParameter
        )
    }

    /// Локальное имя функции: живёт в области видимости блока, а не модуля.
    pub fn is_local(self) -> bool {
        matches!(
            self,
            SymbolKind::TypeParameter
                | SymbolKind::Parameter
                | SymbolKind::Variable { .. }
                | SymbolKind::LoopVariable
                | SymbolKind::PatternBinding
                | SymbolKind::Receiver
                | SymbolKind::Region
        )
    }
}

/// Модуль: все объявления верхнего уровня из файлов с одинаковым `module`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Module {
    /// Путь через точки: `game.input`.
    pub path: String,
    /// Объявления модуля по именам (включая закрытые).
    pub items: BTreeMap<String, SymbolId>,
    pub files: Vec<FileId>,
}
