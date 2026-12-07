//! Анализ имён Flick: связывает каждое упоминание имени с его объявлением.
//!
//! Работает в два прохода по всем файлам программы сразу:
//! 1. **Сбор** (`collect.rs`): модули, объявления верхнего уровня и `import` каждого файла.
//!    Поэтому порядок объявлений не важен и предварительные объявления не нужны.
//! 2. **Разрешение** (`resolve.rs`): обход сигнатур и тел с областями видимости.
//!    Имя ищется от ближайшей области наружу: блок, функция, модуль, импорты, встроенные имена.
//!
//! Попутно проверяются правила, для которых нужны только имена: стиль именования,
//! запрет скрытия одного имени другим, повторные объявления, закрытость (`public`),
//! `break` и `continue` вне цикла, неиспользуемые переменные и импорты.
//!
//! Что зависит от типов, остаётся проверке типов: поля и методы после точки (`state.buttons`),
//! имена полей в литералах значений, именованные аргументы и варианты в шаблонах `match`
//! без имени перечисления (`KeyPressed(code)`).

mod builtins;
mod collect;
pub mod naming;
mod render;
mod resolve;
mod resolver;
mod symbols;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};

use diagnostics::Diagnostic;
use source_files::{FileId, SourceFile, Span};
use syntax_tree::SyntaxTree;

pub use naming::NamingStyle;
pub use render::render_resolutions;
pub use symbols::{Module, ModuleId, Symbol, SymbolId, SymbolKind};

/// Один файл программы: текст и дерево, построенное парсером.
#[derive(Clone, Copy)]
pub struct ProgramFile<'a> {
    pub source_file: &'a SourceFile,
    pub tree: &'a SyntaxTree,
}

/// Место в программе: файл и диапазон в нём.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Location {
    pub file: FileId,
    pub span: Span,
}

/// Что означает имя, стоящее в данном месте программы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// Здесь имя объявляется: `let count`, `function void Tick`, `KeyPressed(keyCode)`.
    Declaration(SymbolId),
    /// Здесь упоминается ранее объявленное имя.
    Reference(SymbolId),
    /// Часть пути к модулю: `engine` и `math` в `engine.math.Vector3`. Хранит путь до этой части.
    ModulePath(String),
    /// Вариант без имени перечисления в шаблоне `match` (`KeyPressed(code)`, `WindowLostFocus`).
    /// Какое это перечисление, станет ясно из типа разбираемого значения при проверке типов.
    /// `constant` — видимая константа с тем же именем: если разбирается не перечисление,
    /// шаблон сравнивает значение с ней (`MaximumSpeed => ...`).
    VariantOfMatchedValue { constant: Option<SymbolId> },
}

/// Результат анализа имён всей программы.
#[derive(Debug)]
pub struct ResolvedProgram {
    /// Все объявленные имена; `SymbolId` — номер в этом списке.
    pub symbols: Vec<Symbol>,
    /// Модули программы; `ModuleId` — номер в этом списке.
    pub modules: Vec<Module>,
    /// Смысл каждого имени в программе, кроме тех, что зависят от типов (см. описание модуля).
    pub resolutions: BTreeMap<Location, Resolution>,
    /// Методы каждого типа по именам (из блоков `extend` и встроенные, как `int64.From`).
    pub methods: HashMap<SymbolId, BTreeMap<String, SymbolId>>,
    /// Сообщения для каждого файла: `diagnostics[file.0]`, упорядочены по положению в файле.
    pub diagnostics: Vec<Vec<Diagnostic>>,
}

impl ResolvedProgram {
    pub fn symbol(&self, symbol_id: SymbolId) -> &Symbol {
        &self.symbols[symbol_id.0]
    }

    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|file_diagnostics| diagnostics::has_errors(file_diagnostics))
    }
}

/// Анализирует имена во всех файлах программы. Файлы обрабатываются вместе,
/// потому что модуль может состоять из нескольких файлов, а файлы ссылаются друг на друга.
pub fn resolve_names(files: &[ProgramFile]) -> ResolvedProgram {
    let mut resolver = resolver::Resolver::new(files);
    resolver.collect_declarations();
    resolver.resolve_bodies();
    resolver.finish()
}
