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
mod group_sharing;
mod literals;
mod ownership;
mod places;
mod registers;
mod render;
mod statements;
#[cfg(test)]
mod tests;
mod types;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use diagnostics::Diagnostic;
use name_resolution::{Location, ProgramFile, ResolvedProgram, SymbolId};
use source_files::FileId;

pub use checker::{FieldInfo, Signature, VariantInfo};
pub use group_sharing::GroupPlan;
pub use registers::{BitFieldInfo, RegisterInfo, RegisterOperation, WHOLE_REGISTER_FIELD};
pub use render::render_types;
pub use types::{Contract, FunctionEffects, FunctionType, Primitive, Type, TypeParameter};

pub use calls::{DrawKind, byte_method};

/// Захваченная переменная лямбды: читаемая передаётся значением, изменяемая телом —
/// указателем (`exclusive`), чтобы изменение дошло до вызывающего.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapturedVariable {
    pub symbol: SymbolId,
    pub is_mutated: bool,
}

/// Результат проверки типов.
#[derive(Debug)]
pub struct TypedProgram {
    /// Встроенный `Array`: массив ресурсов освобождает свои элементы.
    pub array_symbol: Option<SymbolId>,
    /// `resource contract`: их значения `dynamic` — ресурсы, освобождение — через ручку.
    pub resource_contracts: HashSet<SymbolId>,
    /// Тип каждого выражения программы.
    pub expression_types: BTreeMap<Location, Type>,
    /// Какую функцию или метод вызывает каждый вызов (место — всё выражение вызова).
    /// Нужно следующим этапам: проверке эффектов и построению IR.
    pub call_targets: BTreeMap<Location, SymbolId>,
    /// Какое поле какой структуры называет имя поля (место имени): `particle.mass`,
    /// `Particle{mass: 1.0}`. Нужно редактору (упоминания, переименование).
    pub field_targets: BTreeMap<Location, (SymbolId, String)>,
    /// Значения параметров типа в каждом вызове обобщённой функции, метода или варианта:
    /// `Max(1.5, 2.5)` → `T = float32`. Нужны для разворачивания обобщений в IR.
    pub call_type_arguments: BTreeMap<Location, Vec<(TypeParameter, Type)>>,
    /// `try`, который сам оборачивает пришедшую ошибку в единственный вариант ошибки
    /// функции: место `try` → номер варианта.
    pub try_wrappings: BTreeMap<Location, usize>,
    /// `frame.NewArray<T>(count)` без заполнителя: массив заполняется нулями типа `T`.
    pub zero_filled_arrays: BTreeSet<Location>,
    /// Неявное расширение без потерь: место выражения → целевой примитив.
    pub widening_conversions: BTreeMap<Location, Primitive>,
    /// Лямбда (место) → захваченные переменные (свободные имена тела, не параметры);
    /// изменяемая телом передаётся указателем, читаемая — значением.
    pub lambda_captures: BTreeMap<Location, Vec<CapturedVariable>>,
    /// Имена параметров типа — для показа типов людям.
    pub type_parameter_names: HashMap<TypeParameter, String>,
    /// Поля структур в порядке объявления.
    pub struct_fields: HashMap<SymbolId, Vec<FieldInfo>>,
    /// Значения полей по умолчанию: (структура, поле) → файл и выражение-константа.
    pub field_defaults: HashMap<(SymbolId, String), (FileId, syntax_tree::Expression)>,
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
    /// Где компилятор сам освобождает ресурсы (методы `cleanup`).
    pub cleanups: Cleanups,
    /// Ядра видеокарты (`kernel(64) function ...`) и размеры их групп потоков.
    pub kernels: HashMap<SymbolId, Vec<u32>>,
    /// `Gpu.Run(ядро, ...)`: место вызова → ядро.
    pub gpu_runs: BTreeMap<Location, SymbolId>,
    /// Рисование `Gpu.Draw(Place, Shade, ...)`: вершинный и пиксельный шейдеры.
    pub gpu_draws: BTreeMap<Location, (SymbolId, SymbolId)>,
    /// Ядра, которые делят значения с группой (`thread.ShareWithGroup`), и их планы.
    pub group_plans: HashMap<SymbolId, GroupPlan>,
    /// Шейдеры видеокарты (`vertex function`, `fragment function`).
    pub shaders: HashMap<SymbolId, syntax_tree::ShaderStage>,
    /// Тексты со значениями, переданные в параметр `Text` (`builder.Append($"…{x}…")`): они
    /// живут только во время вызова — во временной памяти, без региона.
    pub temporary_texts: BTreeSet<Location>,
    /// Сообщения для каждого файла: `diagnostics[file.0]`.
    pub diagnostics: Vec<Vec<Diagnostic>>,
}

/// Освобождение ресурсов, которое добавляет компилятор (модель памяти: владеемое значение
/// освобождается, когда кончается его владелец). Места — для построения IR; списки
/// владельцев — в порядке освобождения (сначала объявленные последними).
#[derive(Debug, Default, Clone)]
pub struct Cleanups {
    /// Метод `cleanup` каждого типа-ресурса (у `RegionDma` — встроенный `Release`).
    pub methods: HashMap<SymbolId, SymbolId>,
    /// Обычный конец блока (место блока): владельцы, объявленные в нём (у тела функции —
    /// и параметры `owned`).
    pub at_block_end: BTreeMap<Location, Vec<SymbolId>>,
    /// Выход из блоков: `return`, `break`, `continue` (место команды) и путь ошибки `try`
    /// (место выражения `try`).
    pub at_exit: BTreeMap<Location, Vec<SymbolId>>,
    /// Конец ветки `match` (место тела ветки): переменные её шаблона.
    pub at_arm_end: BTreeMap<Location, Vec<SymbolId>>,
    /// Выражения, значение которых выбрасывается: оно освобождается сразу.
    pub discarded: BTreeSet<Location>,
    /// Присваивания (место команды): старое значение места освобождается перед записью.
    pub overwritten: BTreeSet<Location>,
    /// `match`, который забирает значение (место выражения): части под `_` освобождаются
    /// в начале ветки.
    pub consuming_matches: BTreeSet<Location>,
    /// Методы `cleanup`, которые может вызвать каждое освобождение, — для проверки
    /// эффектов (место — как в списках выше).
    pub calls: BTreeMap<Location, Vec<SymbolId>>,
    /// Где объявлены владельцы ресурсов с освобождением. Такой владелец нужен, даже если
    /// имя больше не упомянуто (он держит ресурс до конца блока), поэтому предупреждение
    /// «никогда не используется» для него не выводится.
    pub owner_declarations: BTreeSet<Location>,
}

impl TypedProgram {
    /// Нужно ли значение этого типа освобождать: ресурс с методом `cleanup` или ресурс,
    /// который держит такой (в поле, в данных варианта, в `Option` и `Result`).
    pub fn needs_cleanup(&self, value_type: &Type) -> bool {
        cleanup_needed(
            &TypeTables {
                cleanup_methods: &self.cleanups.methods,
                distinct_bases: &self.distinct_bases,
                struct_fields: &self.struct_fields,
                enum_variants: &self.enum_variants,
                array_symbol: self.array_symbol,
                resource_contracts: &self.resource_contracts,
            },
            value_type,
            0,
        )
    }
}

/// Таблицы типов, по которым видно, что держит значение.
pub(crate) struct TypeTables<'a> {
    pub(crate) cleanup_methods: &'a HashMap<SymbolId, SymbolId>,
    pub(crate) distinct_bases: &'a HashMap<SymbolId, Type>,
    pub(crate) struct_fields: &'a HashMap<SymbolId, Vec<FieldInfo>>,
    pub(crate) enum_variants: &'a HashMap<SymbolId, Vec<VariantInfo>>,
    pub(crate) array_symbol: Option<SymbolId>,
    pub(crate) resource_contracts: &'a HashSet<SymbolId>,
}

pub(crate) fn cleanup_needed(tables: &TypeTables, value_type: &Type, depth: usize) -> bool {
    // Бесконечных типов нет (это проверено), глубина — только страховка.
    if depth > 64 {
        return false;
    }
    // `dynamic` ресурсного контракта освобождается через свою ручку (метод `cleanup`
    // настоящего типа, если он есть).
    if let Type::Dynamic(contract) = value_type {
        return tables.resource_contracts.contains(contract);
    }
    let Type::Named { symbol, arguments } = value_type else {
        return false;
    };
    if tables.cleanup_methods.contains_key(symbol) {
        return true;
    }
    if let Some(base) = tables.distinct_bases.get(symbol) {
        return cleanup_needed(tables, base, depth + 1);
    }
    // Массив ресурсов: при освобождении — каждый его элемент.
    if Some(*symbol) == tables.array_symbol {
        return arguments
            .first()
            .is_some_and(|element| cleanup_needed(tables, element, depth + 1));
    }
    let parts: Vec<&Type> = match (
        tables.struct_fields.get(symbol),
        tables.enum_variants.get(symbol),
    ) {
        (Some(fields), _) => fields.iter().map(|field| &field.field_type).collect(),
        (None, Some(variants)) => variants
            .iter()
            .flat_map(|variant| variant.payload.iter().map(|field| &field.field_type))
            .collect(),
        (None, None) => return false,
    };
    parts.into_iter().any(|part| {
        cleanup_needed(
            tables,
            &part.substitute_parameters(*symbol, arguments),
            depth + 1,
        )
    })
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
