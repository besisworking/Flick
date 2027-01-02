//! Состояние анализа имён и общие части обоих проходов: сообщения, области видимости,
//! поиск имён и разбор путей вида `engine.math.Vector3`.

use std::collections::{BTreeMap, HashMap, HashSet};

use diagnostics::{Code, Diagnostic, codes};
use source_files::{FileId, Span};

/// Начало имени файлов стандартной библиотеки (`standard_library::FILES`).
pub(crate) const STANDARD_FILE_PREFIX: &str = "<standard>/";
use syntax_tree::Name;

use crate::builtins::{
    ARRAY_METHODS, ATOMIC_METHODS, AUDIO_ERROR_TYPE, AUDIO_ERROR_VARIANTS, AUDIO_OUTPUT_METHODS,
    BENCHMARK_METHODS, CLOCK_METHODS, CONSOLE_METHODS, CONTRACTS, CONVERSION_METHODS, DMA_METHODS,
    FILE_ERROR_TYPE, FILE_ERROR_VARIANTS, FILE_METHODS, FLOAT_METHODS, FLOAT_TYPES,
    GAMEPAD_BUTTON_TYPE, GAMEPAD_BUTTON_VARIANTS, GAMEPAD_METHODS, GPU_ARRAY_METHODS,
    GPU_ATOMIC_ARRAY_METHODS, GPU_DEPTH_BUFFER_METHODS, GPU_ERROR_TYPE, GPU_ERROR_VARIANTS,
    GPU_FLOAT_TEXTURE_METHODS, GPU_METHODS, GPU_TEXTURE_METHODS, GPU_THREAD_METHODS,
    GROUP_VALUES_METHODS, HASH_METHODS, INTEGER_METHODS, INTEGER_TYPES, KEY_TYPE, KEY_VARIANTS,
    LIBRARY_TYPES, MEMORY_ERROR_TYPE, MEMORY_ERROR_VARIANTS, NETWORK_METHODS, NUMERIC_TYPES,
    OPTION_METHODS, OPTION_TYPE, OPTION_VARIANTS, PORT_METHODS, PRIMITIVE_TYPES, PROCESSOR_METHODS,
    REGION_METHODS, RESULT_METHODS, SCREEN_ERROR_TYPE, SCREEN_ERROR_VARIANTS, SCREEN_METHODS,
    TEST_METHODS, TEXT_ERROR_TYPE, TEXT_ERROR_VARIANTS, TEXT_METHODS, TRACE_METHODS,
    VECTOR_METHODS, VECTOR_TYPES, WAIT_ERROR_TYPE, WAIT_ERROR_VARIANTS,
};
use crate::naming::{NamingStyle, most_similar_name};
use crate::symbols::{Module, ModuleId, Symbol, SymbolId, SymbolKind};
use crate::{Location, ProgramFile, Resolution, ResolvedProgram};

/// Где стоит путь: там, где ожидается значение (`count + 1`), или там, где ожидается тип.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathPosition {
    Value,
    Type,
}

/// Имя, подключённое через `import` в одном файле.
pub(crate) struct Import {
    pub(crate) symbol: SymbolId,
    /// Полный путь как написан: `engine.collections.Array`.
    pub(crate) path: String,
    pub(crate) span: Span,
    pub(crate) is_used: bool,
}

/// Область видимости внутри функции или объявления: блок, ветка `match`, список параметров.
#[derive(Default)]
struct Scope {
    entries: Vec<LocalEntry>,
}

struct LocalEntry {
    symbol: SymbolId,
    is_used: bool,
    warn_if_unused: bool,
}

pub(crate) struct Resolver<'a> {
    pub(crate) files: &'a [ProgramFile<'a>],
    pub(crate) symbols: Vec<Symbol>,
    pub(crate) modules: Vec<Module>,
    pub(crate) module_by_path: HashMap<String, ModuleId>,
    /// Пути всех модулей и все их начала: для модуля `game.input` здесь `game` и `game.input`.
    pub(crate) module_path_prefixes: HashSet<String>,
    /// Начала путей модулей стандартной библиотеки: только их видят её файлы (о модулях
    /// программы библиотека не знает, и их имена не мешают её локальным именам).
    pub(crate) standard_module_prefixes: HashSet<String>,
    /// Модуль каждого файла. `None`, если в файле нет объявления `module` (ошибку уже показал парсер).
    pub(crate) file_modules: Vec<Option<ModuleId>>,
    /// Импорты каждого файла по коротким именам.
    pub(crate) imports: Vec<BTreeMap<String, Import>>,
    builtins: BTreeMap<String, SymbolId>,
    /// Варианты каждого перечисления по именам.
    pub(crate) enum_variants: HashMap<SymbolId, BTreeMap<String, SymbolId>>,
    /// Методы каждого типа по именам: из блоков `extend` и встроенные.
    pub(crate) methods: HashMap<SymbolId, BTreeMap<String, SymbolId>>,
    resolutions: BTreeMap<Location, Resolution>,
    diagnostics: Vec<Vec<Diagnostic>>,
    /// Файл, который сейчас обрабатывается.
    pub(crate) current_file: FileId,
    scopes: Vec<Scope>,
    /// Глубина вложенности циклов в текущей функции: для проверки `break` и `continue`.
    pub(crate) loop_depth: usize,
}

impl<'a> Resolver<'a> {
    pub(crate) fn new(files: &'a [ProgramFile<'a>]) -> Self {
        let mut resolver = Resolver {
            files,
            symbols: Vec::new(),
            modules: Vec::new(),
            module_by_path: HashMap::new(),
            module_path_prefixes: HashSet::new(),
            standard_module_prefixes: HashSet::new(),
            file_modules: vec![None; files.len()],
            imports: files.iter().map(|_| BTreeMap::new()).collect(),
            builtins: BTreeMap::new(),
            enum_variants: HashMap::new(),
            methods: HashMap::new(),
            resolutions: BTreeMap::new(),
            diagnostics: files.iter().map(|_| Vec::new()).collect(),
            current_file: FileId(0),
            scopes: Vec::new(),
            loop_depth: 0,
        };
        resolver.declare_builtins();
        resolver
    }

    fn declare_builtins(&mut self) {
        for name in PRIMITIVE_TYPES.iter().chain(LIBRARY_TYPES.iter()) {
            let symbol = self.add_builtin(name, SymbolKind::BuiltinType);
            self.builtins.insert(name.to_string(), symbol);
        }

        for name in CONTRACTS {
            let symbol = self.add_builtin(name, SymbolKind::Contract);
            self.builtins.insert(name.to_string(), symbol);
        }

        let option = self.add_builtin(OPTION_TYPE, SymbolKind::Enum);
        self.builtins.insert(OPTION_TYPE.to_string(), option);
        let mut variants = BTreeMap::new();
        for variant_name in OPTION_VARIANTS {
            let variant = self.add_builtin(
                variant_name,
                SymbolKind::EnumVariant {
                    enumeration: option,
                },
            );
            variants.insert(variant_name.to_string(), variant);
        }
        self.enum_variants.insert(option, variants);

        // Варианты `Result` для шаблонов `match`: `Ok(value)` и `Error(reason)`. В выражениях
        // результат по-прежнему создаётся словами `ok(...)` и `error(...)`.
        let result = self.builtins["Result"];
        let mut variants = BTreeMap::new();
        for variant_name in ["Ok", "Error"] {
            let variant = self.add_builtin(
                variant_name,
                SymbolKind::EnumVariant {
                    enumeration: result,
                },
            );
            variants.insert(variant_name.to_string(), variant);
        }
        self.enum_variants.insert(result, variants);

        // `MemoryError`: почему не удалось выделить память в регионе (правило B).
        // `WaitError`: ожидание `Processor.WaitUntil` кончилось по дедлайну.
        // `TextError`: текст из байтов не получился (места нет или байты — не UTF-8).
        // `ScreenError`: экран не открылся; `Key`: клавиши и кнопки мыши для `Screen`.
        let error_enums: [(&str, &[&str]); 9] = [
            (GAMEPAD_BUTTON_TYPE, GAMEPAD_BUTTON_VARIANTS.as_slice()),
            (AUDIO_ERROR_TYPE, AUDIO_ERROR_VARIANTS.as_slice()),
            (SCREEN_ERROR_TYPE, SCREEN_ERROR_VARIANTS.as_slice()),
            (KEY_TYPE, KEY_VARIANTS.as_slice()),
            (GPU_ERROR_TYPE, GPU_ERROR_VARIANTS.as_slice()),
            (MEMORY_ERROR_TYPE, MEMORY_ERROR_VARIANTS.as_slice()),
            (WAIT_ERROR_TYPE, WAIT_ERROR_VARIANTS.as_slice()),
            (TEXT_ERROR_TYPE, TEXT_ERROR_VARIANTS.as_slice()),
            (FILE_ERROR_TYPE, FILE_ERROR_VARIANTS.as_slice()),
        ];
        for (type_name, variant_names) in error_enums {
            let enumeration = self.add_builtin(type_name, SymbolKind::Enum);
            self.builtins.insert(type_name.to_string(), enumeration);
            let mut variants = BTreeMap::new();
            for variant_name in variant_names {
                let variant =
                    self.add_builtin(variant_name, SymbolKind::EnumVariant { enumeration });
                variants.insert((*variant_name).to_string(), variant);
            }
            self.enum_variants.insert(enumeration, variants);
        }

        let method_groups = [
            (NUMERIC_TYPES.as_slice(), CONVERSION_METHODS.as_slice()),
            (INTEGER_TYPES.as_slice(), INTEGER_METHODS.as_slice()),
            (FLOAT_TYPES.as_slice(), FLOAT_METHODS.as_slice()),
            (VECTOR_TYPES.as_slice(), VECTOR_METHODS.as_slice()),
            (["Region"].as_slice(), REGION_METHODS.as_slice()),
            (["Processor"].as_slice(), PROCESSOR_METHODS.as_slice()),
            (["Console"].as_slice(), CONSOLE_METHODS.as_slice()),
            (["Test"].as_slice(), TEST_METHODS.as_slice()),
            (["Trace"].as_slice(), TRACE_METHODS.as_slice()),
            (["Atomic"].as_slice(), ATOMIC_METHODS.as_slice()),
            (["Hash"].as_slice(), HASH_METHODS.as_slice()),
            (["Text"].as_slice(), TEXT_METHODS.as_slice()),
            (["Option"].as_slice(), OPTION_METHODS.as_slice()),
            (["Array"].as_slice(), ARRAY_METHODS.as_slice()),
            (["Result"].as_slice(), RESULT_METHODS.as_slice()),
            (["Benchmark"].as_slice(), BENCHMARK_METHODS.as_slice()),
            (["RegionDma"].as_slice(), DMA_METHODS.as_slice()),
            (["Port"].as_slice(), PORT_METHODS.as_slice()),
            (["File"].as_slice(), FILE_METHODS.as_slice()),
            (["Clock"].as_slice(), CLOCK_METHODS.as_slice()),
            (["Screen"].as_slice(), SCREEN_METHODS.as_slice()),
            (["Gamepad"].as_slice(), GAMEPAD_METHODS.as_slice()),
            (["AudioOutput"].as_slice(), AUDIO_OUTPUT_METHODS.as_slice()),
            (["Network"].as_slice(), NETWORK_METHODS.as_slice()),
            (["Gpu"].as_slice(), GPU_METHODS.as_slice()),
            (["GpuArray"].as_slice(), GPU_ARRAY_METHODS.as_slice()),
            (["GpuTexture"].as_slice(), GPU_TEXTURE_METHODS.as_slice()),
            (
                ["GpuTextureFloat"].as_slice(),
                GPU_FLOAT_TEXTURE_METHODS.as_slice(),
            ),
            (
                ["GpuDepthBuffer"].as_slice(),
                GPU_DEPTH_BUFFER_METHODS.as_slice(),
            ),
            (
                ["GpuArrayAtomic"].as_slice(),
                GPU_ATOMIC_ARRAY_METHODS.as_slice(),
            ),
            (["GpuThread"].as_slice(), GPU_THREAD_METHODS.as_slice()),
            (["GroupValues"].as_slice(), GROUP_VALUES_METHODS.as_slice()),
        ];
        for (type_names, method_names) in method_groups {
            for type_name in type_names {
                let owner = self.builtins[*type_name];
                for method_name in method_names {
                    let method = self.add_builtin(method_name, SymbolKind::Method { owner });
                    self.methods
                        .entry(owner)
                        .or_default()
                        .insert(method_name.to_string(), method);
                }
            }
        }
    }

    fn add_builtin(&mut self, name: &str, kind: SymbolKind) -> SymbolId {
        self.add_symbol(Symbol {
            name: name.to_string(),
            kind,
            location: None,
            module: None,
            is_public: true,
        })
    }

    pub(crate) fn finish(mut self) -> ResolvedProgram {
        for file_diagnostics in &mut self.diagnostics {
            // Сортировка устойчивая: сообщения с одной позицией остаются в порядке появления.
            file_diagnostics.sort_by_key(|diagnostic| diagnostic.span.start);
        }
        ResolvedProgram {
            symbols: self.symbols,
            modules: self.modules,
            resolutions: self.resolutions,
            methods: self.methods,
            diagnostics: self.diagnostics,
        }
    }

    // ----- Символы, места и сообщения -----

    pub(crate) fn add_symbol(&mut self, symbol: Symbol) -> SymbolId {
        self.symbols.push(symbol);
        SymbolId(self.symbols.len() - 1)
    }

    pub(crate) fn symbol(&self, symbol: SymbolId) -> &Symbol {
        &self.symbols[symbol.0]
    }

    pub(crate) fn kind_of(&self, symbol: SymbolId) -> SymbolKind {
        self.symbols[symbol.0].kind
    }

    pub(crate) fn location(&self, span: Span) -> Location {
        Location {
            file: self.current_file,
            span,
        }
    }

    pub(crate) fn current_module(&self) -> Option<ModuleId> {
        self.file_modules[self.current_file.0]
    }

    pub(crate) fn record(&mut self, span: Span, resolution: Resolution) {
        let location = self.location(span);
        self.resolutions.insert(location, resolution);
    }

    pub(crate) fn error(&mut self, code: Code, span: Span, message: String, help: Option<String>) {
        let mut diagnostic = Diagnostic::error(code, message, span);
        if let Some(help) = help {
            diagnostic = diagnostic.with_help(help);
        }
        self.diagnostics[self.current_file.0].push(diagnostic);
    }

    pub(crate) fn warning(
        &mut self,
        code: Code,
        span: Span,
        message: String,
        help: Option<String>,
    ) {
        let mut diagnostic = Diagnostic::warning(code, message, span);
        if let Some(help) = help {
            diagnostic = diagnostic.with_help(help);
        }
        self.diagnostics[self.current_file.0].push(diagnostic);
    }

    /// Файл стандартной библиотеки (`<standard>/…`).
    pub(crate) fn is_standard_file(&self, file: FileId) -> bool {
        self.files[file.0]
            .source_file
            .name()
            .starts_with(STANDARD_FILE_PREFIX)
    }

    /// Начало пути модуля, который видит текущий файл: файлы библиотеки — только модули
    /// библиотеки, файлы программы — все.
    pub(crate) fn is_module_prefix_seen_here(&self, prefix: &str) -> bool {
        if self.is_standard_file(self.current_file) {
            self.standard_module_prefixes.contains(prefix)
        } else {
            self.module_path_prefixes.contains(prefix)
        }
    }

    /// `game/input.flick:12:5` — место для текста сообщения.
    pub(crate) fn describe_location(&self, location: Location) -> String {
        let source_file = self.files[location.file.0].source_file;
        let position = source_file.locate(location.span.start);
        format!(
            "{}:{}:{}",
            source_file.name(),
            position.line,
            position.column
        )
    }

    pub(crate) fn describe_declaration_place(&self, symbol: SymbolId) -> String {
        match self.symbol(symbol).location {
            Some(location) => format!(
                "the first declaration is at {}",
                self.describe_location(location)
            ),
            None => "it is a built-in name".to_string(),
        }
    }

    /// Ошибка, если имя нарушает правила именования. `what` — что именуется: «type name».
    pub(crate) fn check_naming(&mut self, name: &Name, style: NamingStyle, what: &str) {
        if style.is_followed_by(&name.text) {
            return;
        }
        let help = style
            .convert(&name.text)
            .map(|converted| format!("rename it to `{converted}`"));
        self.error(
            codes::NAMING_STYLE,
            name.span,
            format!("{what} `{}` must be in {}", name.text, style.description()),
            help,
        );
    }

    // ----- Области видимости -----

    pub(crate) fn push_scope(&mut self) {
        self.scopes.push(Scope::default());
    }

    /// Закрывает область и предупреждает о переменных, которые в ней так и не понадобились.
    pub(crate) fn pop_scope(&mut self) {
        let scope = self
            .scopes
            .pop()
            .expect("область видимости должна быть открыта");
        for entry in scope.entries {
            if !entry.warn_if_unused || entry.is_used {
                continue;
            }
            let symbol = &self.symbols[entry.symbol.0];
            let Some(location) = symbol.location else {
                continue;
            };
            let message = format!(
                "{} `{}` is never used",
                symbol.kind.description(),
                symbol.name
            );
            let help = match symbol.kind {
                SymbolKind::PatternBinding => "write `_` instead to ignore this value",
                SymbolKind::Parameter => "remove the parameter or use it",
                _ => "remove it or use it",
            };
            self.warning(
                codes::UNUSED_NAME,
                location.span,
                message,
                Some(help.to_string()),
            );
        }
    }

    /// Объявляет локальное имя в текущей области.
    /// Одно локальное имя не может скрывать другое: так в функции у каждого имени один смысл.
    pub(crate) fn declare_local(
        &mut self,
        name: &Name,
        kind: SymbolKind,
        warn_if_unused: bool,
    ) -> SymbolId {
        let (style, what) = match kind {
            SymbolKind::TypeParameter => (NamingStyle::PascalCase, "type parameter name"),
            SymbolKind::Parameter => (NamingStyle::CamelCase, "parameter name"),
            SymbolKind::LoopVariable => (NamingStyle::CamelCase, "loop variable name"),
            SymbolKind::Region => (NamingStyle::CamelCase, "region name"),
            SymbolKind::PatternBinding => (NamingStyle::CamelCase, "pattern variable name"),
            _ => (NamingStyle::CamelCase, "variable name"),
        };
        self.check_naming(name, style, what);

        if let Some(existing) = self.find_local(&name.text) {
            // Дальше имя будет означать новое объявление; старое не должно попасть в «не используется».
            self.mark_local_used(existing);
            let message = if kind == SymbolKind::TypeParameter
                && self.kind_of(existing) == SymbolKind::TypeParameter
            {
                format!("type parameter `{}` is declared twice", name.text)
            } else {
                format!("`{}` is already declared", name.text)
            };
            let help = format!(
                "{}; Flick does not let one name hide another, so choose a different name",
                self.describe_declaration_place(existing)
            );
            self.error(codes::DUPLICATE_DECLARATION, name.span, message, Some(help));
        } else if self.is_module_prefix_seen_here(&name.text) {
            self.error(
                codes::DUPLICATE_DECLARATION,
                name.span,
                format!("`{}` is already the name of a module", name.text),
                Some(format!(
                    "choose a different name, so that `{}.…` always means the module",
                    name.text
                )),
            );
        }

        let symbol = self.add_symbol(Symbol {
            name: name.text.clone(),
            kind,
            location: Some(self.location(name.span)),
            module: None,
            is_public: false,
        });
        self.record(name.span, Resolution::Declaration(symbol));
        self.scopes
            .last_mut()
            .expect("локальное имя объявляется внутри области видимости")
            .entries
            .push(LocalEntry {
                symbol,
                is_used: false,
                warn_if_unused,
            });
        symbol
    }

    fn mark_local_used(&mut self, symbol: SymbolId) {
        for scope in &mut self.scopes {
            for entry in &mut scope.entries {
                if entry.symbol == symbol {
                    entry.is_used = true;
                }
            }
        }
    }

    /// Контракт параметра типа: `Comparable` в `<Comparable T>`.
    pub(crate) fn resolve_contract(&mut self, name: &Name) {
        let Some(symbol) = self.lookup_root(&name.text, PathPosition::Type) else {
            let help = most_similar_name(&name.text, CONTRACTS)
                .map(|similar| format!("did you mean `{similar}`?"))
                .unwrap_or_else(|| format!("the built-in contracts are {}", CONTRACTS.join(", ")));
            self.error(
                codes::UNKNOWN_CONTRACT,
                name.span,
                format!("unknown contract `{}`", name.text),
                Some(help),
            );
            return;
        };
        self.record(name.span, Resolution::Reference(symbol));
        if self.kind_of(symbol) != SymbolKind::Contract {
            let description = self.kind_of(symbol).description();
            self.error(
                codes::WRONG_KIND_OF_NAME,
                name.span,
                format!("`{}` is a {description}, not a contract", name.text),
                Some(format!(
                    "the built-in contracts are {}",
                    CONTRACTS.join(", ")
                )),
            );
        }
    }

    /// `this` в выражении: ссылка на `this` метода, в котором стоит выражение.
    pub(crate) fn resolve_this(&mut self, span: Span) {
        let receiver = self.use_local("this", PathPosition::Value);
        match receiver {
            Some(receiver) if self.kind_of(receiver) == SymbolKind::Receiver => {
                self.record(span, Resolution::Reference(receiver));
            }
            _ => self.error(
                codes::MISPLACED_THIS,
                span,
                "`this` can only be used in a method that takes `this`".to_string(),
                Some(
                    "add `this` as the first parameter: `function float32 Length(shared this)`"
                        .to_string(),
                ),
            ),
        }
    }

    fn find_local(&self, name: &str) -> Option<SymbolId> {
        self.scopes
            .iter()
            .rev()
            .flat_map(|scope| scope.entries.iter().rev())
            .map(|entry| entry.symbol)
            .find(|symbol| self.symbols[symbol.0].name == name)
    }

    /// Ищет локальное имя подходящего вида и отмечает его как использованное.
    fn use_local(&mut self, name: &str, position: PathPosition) -> Option<SymbolId> {
        let symbols = &self.symbols;
        let entry = self
            .scopes
            .iter_mut()
            .rev()
            .flat_map(|scope| scope.entries.iter_mut().rev())
            .find(|entry| {
                let symbol = &symbols[entry.symbol.0];
                symbol.name == name
                    && (position == PathPosition::Value || symbol.kind == SymbolKind::TypeParameter)
            })?;
        entry.is_used = true;
        Some(entry.symbol)
    }

    // ----- Поиск имён -----

    /// Константа с таким именем, видимая здесь (в модуле или через импорт). Импорт
    /// отмечается использованным: имя в шаблоне может оказаться именно этой константой.
    pub(crate) fn find_constant(&mut self, name: &str) -> Option<SymbolId> {
        let is_constant =
            |symbols: &[Symbol], symbol: SymbolId| symbols[symbol.0].kind == SymbolKind::Constant;
        if let Some(module) = self.current_module()
            && let Some(&symbol) = self.modules[module.0].items.get(name)
        {
            return is_constant(&self.symbols, symbol).then_some(symbol);
        }
        let import = self.imports[self.current_file.0].get_mut(name)?;
        if !is_constant(&self.symbols, import.symbol) {
            return None;
        }
        import.is_used = true;
        Some(import.symbol)
    }

    /// Первое имя пути: сначала локальные имена, затем модуль, импорты и встроенные имена.
    fn lookup_root(&mut self, name: &str, position: PathPosition) -> Option<SymbolId> {
        if let Some(symbol) = self.use_local(name, position) {
            return Some(symbol);
        }
        if let Some(module) = self.current_module()
            && let Some(&symbol) = self.modules[module.0].items.get(name)
        {
            return Some(symbol);
        }
        if let Some(import) = self.imports[self.current_file.0].get_mut(name) {
            import.is_used = true;
            return Some(import.symbol);
        }
        self.builtins.get(name).copied()
    }

    /// Разбирает путь из имён через точку: `count`, `InputEvent.MouseMoved`,
    /// `engine.math.Vector3`. Возвращает символ, который назван началом пути, и сколько частей
    /// пути он занял. Остальные части — поля и методы, их найдёт проверка типов.
    /// `None` означает, что об ошибке уже сообщено.
    pub(crate) fn resolve_path(
        &mut self,
        segments: &[&Name],
        position: PathPosition,
    ) -> Option<(SymbolId, usize)> {
        let root = segments[0];
        let (mut symbol, mut consumed) =
            if let Some(symbol) = self.lookup_root(&root.text, position) {
                self.record(root.span, Resolution::Reference(symbol));
                (symbol, 1)
            } else if self.module_path_prefixes.contains(&root.text) {
                self.resolve_path_through_modules(segments, position)?
            } else {
                self.report_unknown_name(root, position);
                return None;
            };

        // `InputEvent.MouseMoved`: после имени перечисления идёт имя варианта,
        // `Vector3.Zero`: после имени типа — имя метода.
        if consumed < segments.len() && self.kind_of(symbol).is_type() {
            let member_name = segments[consumed];
            let variant = self
                .enum_variants
                .get(&symbol)
                .and_then(|variants| variants.get(&member_name.text))
                .copied();
            let method = self
                .methods
                .get(&symbol)
                .and_then(|methods| methods.get(&member_name.text))
                .copied();
            match variant.or(method) {
                Some(member) => {
                    self.record(member_name.span, Resolution::Reference(member));
                    if method.is_some() {
                        self.check_visibility(member, member_name.span);
                    }
                    symbol = member;
                    consumed += 1;
                }
                None if self.kind_of(symbol) != SymbolKind::Enum => {}
                None => {
                    let variant_name = member_name;
                    let help = self.enum_variants.get(&symbol).and_then(|variants| {
                        most_similar_name(&variant_name.text, variants.keys().map(String::as_str))
                            .map(|similar| format!("did you mean `{similar}`?"))
                    });
                    let message = format!(
                        "enum `{}` has no variant `{}`",
                        self.symbol(symbol).name,
                        variant_name.text
                    );
                    self.error(codes::UNKNOWN_VARIANT, variant_name.span, message, help);
                    return None;
                }
            }
        }
        Some((symbol, consumed))
    }

    /// `engine.math.Vector3`: ищет самый длинный путь модуля в начале и объявление в нём.
    fn resolve_path_through_modules(
        &mut self,
        segments: &[&Name],
        position: PathPosition,
    ) -> Option<(SymbolId, usize)> {
        let mut prefix = String::new();
        let mut prefixes = Vec::new();
        let mut longest_module: Option<(usize, ModuleId)> = None;
        for (index, segment) in segments.iter().enumerate() {
            if index > 0 {
                prefix.push('.');
            }
            prefix.push_str(&segment.text);
            if !self.module_path_prefixes.contains(&prefix) {
                break;
            }
            prefixes.push(prefix.clone());
            if let Some(&module) = self.module_by_path.get(&prefix) {
                longest_module = Some((index, module));
            }
        }

        let Some((module_index, module)) = longest_module else {
            // Например, есть модуль `game.input`, а написано `game.Foo`.
            let written = join_segments(&segments[..(prefixes.len() + 1).min(segments.len())]);
            let known: Vec<&str> = self
                .modules
                .iter()
                .map(|module| module.path.as_str())
                .filter(|path| path.starts_with(&format!("{}.", prefixes[0])))
                .take(5)
                .collect();
            self.error(
                codes::UNKNOWN_MODULE,
                span_of(segments),
                format!("unknown module `{written}`"),
                Some(format!("known modules here: {}", known.join(", "))),
            );
            return None;
        };

        for (segment, path) in segments.iter().zip(&prefixes).take(module_index + 1) {
            self.record(segment.span, Resolution::ModulePath(path.clone()));
        }

        let module_path = self.modules[module.0].path.clone();
        let Some(item_name) = segments.get(module_index + 1) else {
            let what = match position {
                PathPosition::Value => "a value",
                PathPosition::Type => "a type",
            };
            self.error(
                codes::WRONG_KIND_OF_NAME,
                span_of(segments),
                format!("`{module_path}` is a module, not {what}"),
                None,
            );
            return None;
        };

        let Some(&item) = self.modules[module.0].items.get(&item_name.text) else {
            let is_same_module = Some(module) == self.current_module();
            let help = most_similar_name(
                &item_name.text,
                self.modules[module.0]
                    .items
                    .iter()
                    .filter(|(_, symbol)| is_same_module || self.symbols[symbol.0].is_public)
                    .map(|(name, _)| name.as_str()),
            )
            .map(|similar| format!("did you mean `{similar}`?"));
            self.error(
                codes::UNKNOWN_MODULE_MEMBER,
                item_name.span,
                format!(
                    "module `{module_path}` has no declaration `{}`",
                    item_name.text
                ),
                help,
            );
            return None;
        };

        self.record(item_name.span, Resolution::Reference(item));
        self.check_visibility(item, item_name.span);
        Some((item, module_index + 2))
    }

    /// Ошибка, если объявление закрыто (без `public`) и находится в другом модуле.
    pub(crate) fn check_visibility(&mut self, item: SymbolId, span: Span) {
        let symbol = self.symbol(item);
        if symbol.is_public || symbol.module == self.current_module() {
            return;
        }
        let module_path = symbol
            .module
            .map_or(String::new(), |module| self.modules[module.0].path.clone());
        let message = format!("`{}` is not public", symbol.name);
        let help = format!("add `public` to its declaration in module `{module_path}`");
        self.error(codes::NOT_PUBLIC, span, message, Some(help));
    }

    fn report_unknown_name(&mut self, name: &Name, position: PathPosition) {
        let (code, message) = match position {
            PathPosition::Value => (codes::UNKNOWN_NAME, format!("unknown name `{}`", name.text)),
            PathPosition::Type => (codes::UNKNOWN_TYPE, format!("unknown type `{}`", name.text)),
        };
        let help = match position {
            PathPosition::Value => self.variant_hint(&name.text),
            PathPosition::Type => None,
        }
        .or_else(|| self.similar_name_hint(&name.text, position));
        self.error(code, name.span, message, help);
    }

    /// `MouseMoved` без имени перечисления: подсказка, как написать полностью.
    fn variant_hint(&self, name: &str) -> Option<String> {
        let mut enumerations: Vec<SymbolId> = self
            .enum_variants
            .iter()
            .filter(|(_, variants)| variants.contains_key(name))
            .map(|(enumeration, _)| *enumeration)
            .collect();
        // Сначала перечисления своего модуля, затем остальные; внутри — по порядку объявления.
        let current_module = self.current_module();
        enumerations.sort_by_key(|enumeration| {
            (
                self.symbol(*enumeration).module != current_module,
                *enumeration,
            )
        });
        let enumeration = self.symbol(*enumerations.first()?);
        Some(format!(
            "`{name}` is a variant of `{}`; outside of `match` patterns write `{}.{name}`",
            enumeration.name, enumeration.name
        ))
    }

    fn similar_name_hint(&self, name: &str, position: PathPosition) -> Option<String> {
        let is_suitable = |symbol: SymbolId| match position {
            PathPosition::Value => self.kind_of(symbol) != SymbolKind::Contract,
            PathPosition::Type => self.kind_of(symbol).is_type(),
        };
        let mut candidates: Vec<&str> = Vec::new();
        for scope in &self.scopes {
            for entry in &scope.entries {
                if is_suitable(entry.symbol) {
                    candidates.push(&self.symbols[entry.symbol.0].name);
                }
            }
        }
        if let Some(module) = self.current_module() {
            for (item_name, symbol) in &self.modules[module.0].items {
                if is_suitable(*symbol) {
                    candidates.push(item_name);
                }
            }
        }
        for (import_name, import) in &self.imports[self.current_file.0] {
            if is_suitable(import.symbol) {
                candidates.push(import_name);
            }
        }
        for (builtin_name, symbol) in &self.builtins {
            if is_suitable(*symbol) {
                candidates.push(builtin_name);
            }
        }
        most_similar_name(name, candidates).map(|similar| format!("did you mean `{similar}`?"))
    }
}

pub(crate) fn join_segments(segments: &[&Name]) -> String {
    let texts: Vec<&str> = segments
        .iter()
        .map(|segment| segment.text.as_str())
        .collect();
    texts.join(".")
}

pub(crate) fn span_of(segments: &[&Name]) -> Span {
    let first = segments.first().expect("путь не бывает пустым").span;
    let last = segments.last().expect("путь не бывает пустым").span;
    first.join(last)
}
