//! Первый проход: модули, объявления верхнего уровня и `import`.
//!
//! После него известны все имена всех модулей, поэтому второй проход может ссылаться
//! на объявление, которое стоит ниже в файле или лежит в другом файле.

use diagnostics::codes;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use source_files::FileId;
use syntax_tree::{ExtendDeclaration, FunctionKind, Item, ItemKind, Name, Path};

use crate::Resolution;
use crate::builtins::REGISTERS_AT_METHOD;
use crate::naming::{NamingStyle, most_similar_name};
use crate::resolver::{Import, Resolver, join_segments, span_of};
use crate::symbols::{Module, ModuleId, Symbol, SymbolKind};

impl Resolver<'_> {
    pub(crate) fn collect_declarations(&mut self) {
        let files = self.files;

        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            if let Some(module_declaration) = &file.tree.module {
                let module = self.declare_module(&module_declaration.path);
                self.file_modules[index] = Some(module);
            }
        }

        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            let Some(module) = self.file_modules[index] else {
                continue;
            };
            for item in &file.tree.items {
                self.declare_item(item, module);
            }
        }

        // Методы: после всех типов, ведь `extend` может стоять выше объявления типа.
        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            let Some(module) = self.file_modules[index] else {
                continue;
            };
            for item in &file.tree.items {
                if let ItemKind::Extend(declaration) = &item.kind {
                    self.declare_methods(declaration, module);
                }
                if let ItemKind::Contract(declaration) = &item.kind {
                    self.declare_contract_methods(declaration, module, item.is_public);
                }
            }
        }

        // Импорты разбираются последними: они ссылаются на объявления любых модулей.
        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            if self.file_modules[index].is_none() {
                continue;
            }
            for item in &file.tree.items {
                if let ItemKind::Import(path) = &item.kind {
                    self.declare_import(path);
                }
            }
        }
    }

    /// Модуль может состоять из нескольких файлов с одинаковым `module`.
    fn declare_module(&mut self, path: &Path) -> ModuleId {
        let mut prefix = String::new();
        for (index, segment) in path.segments.iter().enumerate() {
            self.check_naming(segment, NamingStyle::ModuleSegment, "module name");
            if index > 0 {
                prefix.push('.');
            }
            prefix.push_str(&segment.text);
            self.module_path_prefixes.insert(prefix.clone());
            if self.is_standard_file(self.current_file) {
                self.standard_module_prefixes.insert(prefix.clone());
            }
            self.record(segment.span, Resolution::ModulePath(prefix.clone()));
        }

        let module = match self.module_by_path.get(&prefix) {
            Some(&module) => module,
            None => {
                self.modules.push(Module {
                    path: prefix.clone(),
                    items: BTreeMap::new(),
                    files: Vec::new(),
                });
                let module = ModuleId(self.modules.len() - 1);
                self.module_by_path.insert(prefix, module);
                module
            }
        };
        self.modules[module.0].files.push(self.current_file);
        module
    }

    fn declare_item(&mut self, item: &Item, module: ModuleId) {
        let (name, kind, what) = match &item.kind {
            ItemKind::Struct(declaration) => (&declaration.name, SymbolKind::Struct, "type name"),
            ItemKind::Enum(declaration) => (&declaration.name, SymbolKind::Enum, "type name"),
            ItemKind::TypeAlias(declaration) => {
                let kind = if declaration.is_distinct {
                    SymbolKind::DistinctType
                } else {
                    SymbolKind::TypeAlias
                };
                (&declaration.name, kind, "type name")
            }
            ItemKind::Constant(declaration) => {
                (&declaration.name, SymbolKind::Constant, "constant name")
            }
            ItemKind::Function(declaration) => match declaration.kind {
                FunctionKind::Function => {
                    (&declaration.name, SymbolKind::Function, "function name")
                }
                FunctionKind::Task => (&declaration.name, SymbolKind::Task, "task name"),
                FunctionKind::Test => (&declaration.name, SymbolKind::Test, "test name"),
                FunctionKind::Benchmark => {
                    (&declaration.name, SymbolKind::Benchmark, "benchmark name")
                }
            },
            ItemKind::Registers(declaration) => (
                &declaration.name,
                SymbolKind::Registers,
                "register block name",
            ),
            ItemKind::Contract(declaration) => {
                (&declaration.name, SymbolKind::Contract, "contract name")
            }
            ItemKind::Import(_) | ItemKind::HardwarePermissions(_) | ItemKind::Extend(_) => return,
        };

        self.check_naming(name, NamingStyle::PascalCase, what);
        let symbol = self.add_symbol(Symbol {
            name: name.text.clone(),
            kind,
            location: Some(self.location(name.span)),
            module: Some(module),
            is_public: item.is_public,
        });
        self.record(name.span, Resolution::Declaration(symbol));

        match self.modules[module.0].items.entry(name.text.clone()) {
            Entry::Vacant(entry) => {
                entry.insert(symbol);
            }
            Entry::Occupied(entry) => {
                let first = *entry.get();
                let help = self.describe_declaration_place(first);
                let message = format!(
                    "`{}` is declared twice in module `{}`",
                    name.text, self.modules[module.0].path
                );
                self.error(codes::DUPLICATE_DECLARATION, name.span, message, Some(help));
            }
        }

        // `NvmeControllerRegisters.At(address)`: регистры устройства по адресу, где они
        // отображены в память. Встроенный метод каждого блока регистров.
        if let ItemKind::Registers(_) = &item.kind {
            let at = self.add_symbol(Symbol {
                name: REGISTERS_AT_METHOD.to_string(),
                kind: SymbolKind::Method { owner: symbol },
                location: None,
                module: None,
                is_public: true,
            });
            self.methods
                .entry(symbol)
                .or_default()
                .insert(REGISTERS_AT_METHOD.to_string(), at);
        }

        if let ItemKind::Enum(declaration) = &item.kind {
            let mut variants = BTreeMap::new();
            for variant in &declaration.variants {
                self.check_naming(&variant.name, NamingStyle::PascalCase, "variant name");
                let variant_symbol = self.add_symbol(Symbol {
                    name: variant.name.text.clone(),
                    kind: SymbolKind::EnumVariant {
                        enumeration: symbol,
                    },
                    location: Some(self.location(variant.name.span)),
                    module: Some(module),
                    is_public: item.is_public,
                });
                self.record(variant.name.span, Resolution::Declaration(variant_symbol));
                match variants.entry(variant.name.text.clone()) {
                    Entry::Vacant(entry) => {
                        entry.insert(variant_symbol);
                    }
                    Entry::Occupied(entry) => {
                        let help = self.describe_declaration_place(*entry.get());
                        let message = format!(
                            "variant `{}` is declared twice in `{}`",
                            variant.name.text, name.text
                        );
                        self.error(
                            codes::DUPLICATE_DECLARATION,
                            variant.name.span,
                            message,
                            Some(help),
                        );
                    }
                }
            }
            self.enum_variants.insert(symbol, variants);
        }
    }

    /// Методы блока `extend`. Добавлять методы можно только типам своего модуля:
    /// так все методы типа лежат рядом с ним и не конфликтуют между библиотеками.
    fn declare_methods(&mut self, declaration: &ExtendDeclaration, module: ModuleId) {
        let type_name = &declaration.type_name;
        let Some(&owner) = self.modules[module.0].items.get(&type_name.text) else {
            let help =
                "methods can only be added to a type declared in the same module".to_string();
            self.error(
                codes::UNKNOWN_TYPE,
                type_name.span,
                format!("there is no type `{}` in this module", type_name.text),
                Some(help),
            );
            return;
        };
        self.record(type_name.span, Resolution::Reference(owner));
        let owner_kind = self.symbol(owner).kind;
        if !matches!(
            owner_kind,
            SymbolKind::Struct | SymbolKind::Enum | SymbolKind::DistinctType
        ) {
            self.error(codes::INVALID_EXTEND,
                type_name.span,
                format!(
                    "methods can only be added to a struct, an enum or a distinct type; `{}` is a {}",
                    type_name.text,
                    owner_kind.description()
                ),
                None,
            );
            return;
        }

        for method in &declaration.methods {
            let ItemKind::Function(function) = &method.kind else {
                continue;
            };
            let name = &function.name;
            self.check_naming(name, NamingStyle::PascalCase, "method name");
            let symbol = self.add_symbol(Symbol {
                name: name.text.clone(),
                kind: SymbolKind::Method { owner },
                location: Some(self.location(name.span)),
                module: Some(module),
                is_public: method.is_public,
            });
            self.record(name.span, Resolution::Declaration(symbol));

            if self
                .enum_variants
                .get(&owner)
                .is_some_and(|variants| variants.contains_key(&name.text))
            {
                self.error(
                    codes::DUPLICATE_DECLARATION,
                    name.span,
                    format!(
                        "`{}` is already a variant of `{}`",
                        name.text, type_name.text
                    ),
                    Some("a method and a variant of one enum need different names".to_string()),
                );
                continue;
            }
            let methods = self.methods.entry(owner).or_default();
            if let Some(&first) = methods.get(&name.text) {
                let help = self.describe_declaration_place(first);
                self.error(
                    codes::DUPLICATE_DECLARATION,
                    name.span,
                    format!(
                        "method `{}` is declared twice for `{}`",
                        name.text, type_name.text
                    ),
                    Some(help),
                );
                continue;
            }
            methods.insert(name.text.clone(), symbol);
        }
    }

    /// Методы контракта: символы-методы, владелец которых — сам контракт. Их видят
    /// вызовы на значениях параметра типа с этим контрактом (`shape.Area()` при `<Shape T>`).
    fn declare_contract_methods(
        &mut self,
        declaration: &syntax_tree::ContractDeclaration,
        module: ModuleId,
        is_public: bool,
    ) {
        let Some(&owner) = self.modules[module.0].items.get(&declaration.name.text) else {
            return;
        };
        if self.symbol(owner).kind != SymbolKind::Contract {
            return;
        }
        for function in &declaration.methods {
            let name = &function.name;
            self.check_naming(name, NamingStyle::PascalCase, "method name");
            let symbol = self.add_symbol(Symbol {
                name: name.text.clone(),
                kind: SymbolKind::Method { owner },
                location: Some(self.location(name.span)),
                module: Some(module),
                is_public,
            });
            self.record(name.span, Resolution::Declaration(symbol));
            let methods = self.methods.entry(owner).or_default();
            if methods.contains_key(&name.text) {
                self.error(
                    codes::DUPLICATE_DECLARATION,
                    name.span,
                    format!(
                        "method `{}` is declared twice in contract `{}`",
                        name.text, declaration.name.text
                    ),
                    None,
                );
                continue;
            }
            methods.insert(name.text.clone(), symbol);
        }
    }

    /// `import engine.collections.Array`: подключает одно открытое объявление другого модуля.
    fn declare_import(&mut self, path: &Path) {
        let segments: Vec<&Name> = path.segments.iter().collect();
        let (item_name, module_segments) = segments
            .split_last()
            .expect("путь в import не бывает пустым");
        if module_segments.is_empty() {
            self.error(
                codes::INVALID_IMPORT,
                path.span,
                format!("`import {}` does not name a module", item_name.text),
                Some(
                    "an import names a declaration of a module: `import engine.collections.Array`"
                        .to_string(),
                ),
            );
            return;
        }

        let module_path = join_segments(module_segments);
        // `import standard.processor`: весь модуль не подключается — только одно объявление.
        let whole_path = join_segments(&segments);
        if self.module_by_path.contains_key(&whole_path) {
            self.error(codes::INVALID_IMPORT,
                path.span,
                format!("`{whole_path}` is a module; `import` brings in one declaration of it"),
                Some(format!(
                    "write `import {whole_path}.Name` for each name you need, or use the full path `{whole_path}.Name`"
                )),
            );
            return;
        }
        let Some(&module) = self.module_by_path.get(&module_path) else {
            let help = most_similar_name(
                &module_path,
                self.modules.iter().map(|module| module.path.as_str()),
            )
            .map(|similar| format!("did you mean `{similar}`?"));
            self.error(
                codes::UNKNOWN_MODULE,
                span_of(module_segments),
                format!("unknown module `{module_path}`"),
                help,
            );
            return;
        };

        let mut prefix = String::new();
        for (index, segment) in module_segments.iter().enumerate() {
            if index > 0 {
                prefix.push('.');
            }
            prefix.push_str(&segment.text);
            self.record(segment.span, Resolution::ModulePath(prefix.clone()));
        }

        let Some(&item) = self.modules[module.0].items.get(&item_name.text) else {
            let help = most_similar_name(
                &item_name.text,
                self.modules[module.0]
                    .items
                    .iter()
                    .filter(|(_, symbol)| self.symbols[symbol.0].is_public)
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
            return;
        };
        self.record(item_name.span, Resolution::Reference(item));

        let current_module = self
            .current_module()
            .expect("импорт разбирается только в файле с модулем");
        if module == current_module {
            self.warning(
                codes::UNNECESSARY_IMPORT,
                path.span,
                format!(
                    "unnecessary import: `{}` is declared in this module",
                    item_name.text
                ),
                Some("remove the import".to_string()),
            );
            return;
        }
        self.check_visibility(item, item_name.span);

        if let Some(&own) = self.modules[current_module.0].items.get(&item_name.text) {
            let help = self.describe_declaration_place(own);
            self.error(
                codes::DUPLICATE_DECLARATION,
                item_name.span,
                format!("`{}` is already declared in this module", item_name.text),
                Some(format!(
                    "{help}; use the full path `{}` instead of importing",
                    path.to_dotted_string()
                )),
            );
            return;
        }

        if let Some(existing) = self.imports[self.current_file.0].get(&item_name.text) {
            let message = if existing.symbol == item {
                format!("`{}` is imported twice", item_name.text)
            } else {
                format!(
                    "`{}` is already imported from `{}`",
                    item_name.text, existing.path
                )
            };
            self.error(
                codes::INVALID_IMPORT,
                item_name.span,
                message,
                Some(format!(
                    "use the full path `{}` instead of importing",
                    path.to_dotted_string()
                )),
            );
            return;
        }
        self.imports[self.current_file.0].insert(
            item_name.text.clone(),
            Import {
                symbol: item,
                path: path.to_dotted_string(),
                span: path.span,
                is_used: false,
            },
        );
    }
}
