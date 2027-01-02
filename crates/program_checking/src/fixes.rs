//! Готовые правки к сообщениям проверки: переименование по правилам стиля, недостающий
//! `import` (когда имя найдено однозначно), удаление неиспользуемого `import`.
//! Правки недостающих эффектов добавляет сама проверка эффектов — там известно объявление
//! вызывающей функции. Правки применяют `flick fix` и «быстрые исправления» редактора.
//!
//! Переименование задевает все места имени во всех файлах программы, поэтому правка
//! записывается, только когда найдены решительно все места: если хоть одно место имени
//! не разобрано (ошибки типов, шаблон без имени перечисления), правки нет — лучше
//! подсказка человеку, чем молча испорченная программа.

use diagnostics::{Diagnostic, Fix, TextEdit, codes};
use name_resolution::{Location, NamingStyle, Resolution, ResolvedProgram, SymbolId, SymbolKind};
use parser::ParsedFile;
use source_files::{FileId, SourceFile, Span};
use syntax_tree::{
    Block, ElseBranch, Expression, ExpressionKind, FunctionDeclaration, ItemKind, MatchArmBody,
    Statement, StatementKind,
};
use type_checking::TypedProgram;

/// Что нужно правкам: файлы программы и итоги проверки.
#[derive(Clone, Copy)]
struct Context<'a> {
    source_files: &'a [SourceFile],
    parsed: &'a [ParsedFile],
    program: &'a ResolvedProgram,
    typed: &'a TypedProgram,
    uses: &'a Uses,
}

/// Добавляет готовые правки к сообщениям, где исправление однозначно.
pub(crate) fn attach_fixes(
    source_files: &[SourceFile],
    parsed: &[ParsedFile],
    program: &ResolvedProgram,
    typed: &TypedProgram,
    diagnostics: &mut [Vec<Diagnostic>],
) {
    // При синтаксических ошибках дерево неполно: переименование или вставка `import`
    // могли бы задеть не все места. Правки самого разбора (`;`, запятая) уже на месте.
    if parsed
        .iter()
        .any(|file| diagnostics::has_errors(&file.diagnostics))
    {
        return;
    }
    let uses = collect_uses(parsed, typed);
    let context = Context {
        source_files,
        parsed,
        program,
        typed,
        uses: &uses,
    };
    for file_index in 0..diagnostics.len() {
        // Файлы библиотеки встроены в компилятор: править их нечем.
        if source_files[file_index].name().starts_with("<standard>/") {
            continue;
        }
        for position in 0..diagnostics[file_index].len() {
            let diagnostic = diagnostics[file_index][position].clone();
            let place = Location {
                file: FileId(file_index),
                span: diagnostic.span,
            };
            let fix = if diagnostic.code == codes::NAMING_STYLE {
                rename_fix(&context, diagnostics, place)
            } else if diagnostic.code == codes::UNKNOWN_NAME
                || diagnostic.code == codes::UNKNOWN_TYPE
            {
                import_fix(source_files, parsed, program, &diagnostic, place)
            } else if diagnostic.code == codes::UNUSED_IMPORT
                || diagnostic.code == codes::UNNECESSARY_IMPORT
            {
                remove_import_fix(source_files, parsed, place)
            } else {
                None
            };
            if let Some(fix) = fix {
                let entry = &mut diagnostics[file_index][position];
                if entry.help.is_none() {
                    entry.help = Some(fix.description.clone());
                }
                entry.fixes.push(fix);
            }
        }
    }
}

/// Недостающий `import`: имя найдено ровно в одном другом модуле и открыто там.
/// Строка добавляется после последнего `import` файла, а без них — после `module`.
fn import_fix(
    source_files: &[SourceFile],
    parsed: &[ParsedFile],
    program: &ResolvedProgram,
    diagnostic: &Diagnostic,
    place: Location,
) -> Option<Fix> {
    let name = source_files[place.file.0].slice(place.span);
    let wants_type = diagnostic.code == codes::UNKNOWN_TYPE;
    let own_module = module_of_file(program, place.file);
    let mut found: Option<String> = None;
    for module in &program.modules {
        if Some(module) == own_module {
            continue;
        }
        let Some(&symbol) = module.items.get(name) else {
            continue;
        };
        let declaration = program.symbol(symbol);
        if !declaration.is_public || declaration.kind.is_type() != wants_type {
            continue;
        }
        if found.is_some() {
            return None; // имя есть в нескольких модулях: какой подключать — решает человек
        }
        found = Some(module.path.clone());
    }
    let module_path = found?;
    let tree = &parsed[place.file.0].tree;
    let after = tree
        .items
        .iter()
        .filter(|item| matches!(item.kind, ItemKind::Import(_)))
        .map(|item| item.span.end)
        .max()
        .or_else(|| tree.module.as_ref().map(|module| module.span.end))?;
    let text = source_files[place.file.0].text();
    let (offset, prefix) = match text[after..].find('\n') {
        Some(newline) => (after + newline + 1, String::new()),
        None => (text.len(), "\n".to_string()),
    };
    let line = format!("{prefix}import {module_path}.{name}\n");
    Some(Fix::replace(
        format!("add `import {module_path}.{name}`"),
        Span::new(offset, offset),
        line,
    ))
}

/// Неиспользуемый `import`: убирается вся строка (другого текста на ней нет).
fn remove_import_fix(
    source_files: &[SourceFile],
    parsed: &[ParsedFile],
    place: Location,
) -> Option<Fix> {
    let tree = &parsed[place.file.0].tree;
    let item = tree.items.iter().find(|item| match &item.kind {
        ItemKind::Import(path) => path.span == place.span,
        _ => false,
    })?;
    let source_file = &source_files[place.file.0];
    let line = source_file.locate(item.span.start).line;
    let line_start = source_file.line_start_offset(line);
    let line_text = source_file.line_text(line);
    let line_end = line_start + line_text.len();
    if !source_file.text()[line_start..item.span.start]
        .trim()
        .is_empty()
        || !source_file.text()[item.span.end..line_end]
            .trim()
            .is_empty()
    {
        return None; // на строке есть что-то ещё: убирать всю строку нельзя
    }
    let mut end = line_end;
    for character in source_file.text()[line_end..].chars() {
        if character == '\r' || character == '\n' {
            end += character.len_utf8();
            if character == '\n' {
                break;
            }
        } else {
            break;
        }
    }
    Some(Fix::replace(
        "remove the unused import",
        Span::new(line_start, end),
        "",
    ))
}

/// Модуль, которому принадлежит файл.
fn module_of_file(program: &ResolvedProgram, file: FileId) -> Option<&name_resolution::Module> {
    program
        .modules
        .iter()
        .find(|module| module.files.contains(&file))
}

/// Переименование имени, нарушающего стиль: объявление и все его места во всех файлах.
fn rename_fix(context: &Context, diagnostics: &[Vec<Diagnostic>], place: Location) -> Option<Fix> {
    if let Some(Resolution::Declaration(symbol)) = context.program.resolutions.get(&place) {
        return symbol_rename_fix(context, diagnostics, place, *symbol);
    }
    field_rename_fix(context, place)
}

fn symbol_rename_fix(
    context: &Context,
    diagnostics: &[Vec<Diagnostic>],
    place: Location,
    symbol: SymbolId,
) -> Option<Fix> {
    let Context {
        source_files,
        parsed,
        program,
        typed,
        uses,
    } = *context;
    let declaration = program.symbol(symbol);
    let old = declaration.name.clone();
    let new = NamingStyle::for_symbol(declaration.kind)?.convert(&old)?;
    let text_at = |place: Location| source_files[place.file.0].slice(place.span);

    // Все места имени: объявление, упоминания, вызовы метода через точку, константа
    // в шаблоне `match`, именованные аргументы переименовываемого параметра.
    let mut places: Vec<Location> = program
        .resolutions
        .iter()
        .filter(|(_, resolution)| {
            matches!(resolution, Resolution::Declaration(found) | Resolution::Reference(found)
                if *found == symbol)
        })
        .map(|(place, _)| *place)
        .collect();
    for (spot, resolution) in &program.resolutions {
        if let Resolution::VariantOfMatchedValue { constant } = resolution
            && text_at(*spot) == old
        {
            if *constant != Some(symbol) {
                return None; // шаблон с тем же именем не связать с объявлением наверняка
            }
            places.push(*spot);
        }
    }
    for (spot, target) in &uses.members {
        if *target == Some(symbol) && text_at(*spot) == old {
            places.push(*spot);
        }
    }
    let is_parameter = matches!(declaration.kind, SymbolKind::Parameter);
    let owning_function = if is_parameter {
        Some(owning_function_symbol(parsed, program, place)?)
    } else {
        None
    };
    if let Some(function) = owning_function {
        for (spot, target) in &uses.named_arguments {
            if *target == Some(function) && text_at(*spot) == old {
                places.push(*spot);
            }
        }
    }

    // Полнота: каждое место с тем же текстом обязано быть разобранным. Неразобранное
    // место (ошибка типов, неизвестное имя) — правки нет.
    for (file, file_diagnostics) in diagnostics.iter().enumerate() {
        for diagnostic in file_diagnostics {
            if (diagnostic.code == codes::UNKNOWN_NAME || diagnostic.code == codes::UNKNOWN_TYPE)
                && source_files[file].slice(diagnostic.span) == old
            {
                return None;
            }
        }
    }
    for (spot, target) in &uses.members {
        if text_at(*spot) == old
            && !places.contains(spot)
            && target.is_none()
            && !typed.field_targets.contains_key(spot)
            && !program.resolutions.contains_key(spot)
        {
            return None;
        }
    }
    for spot in &uses.literal_fields {
        if text_at(*spot) == old && !typed.field_targets.contains_key(spot) {
            return None;
        }
    }
    if is_parameter {
        for (spot, target) in &uses.named_arguments {
            if text_at(*spot) == old && target.is_none() {
                return None;
            }
        }
    }
    if places
        .iter()
        .any(|spot| source_files[spot.file.0].name().starts_with("<standard>/"))
    {
        return None; // места в файлах библиотеки править нечем
    }
    if name_is_taken(parsed, program, place, symbol, &new) {
        return None;
    }
    places.sort();
    places.dedup();
    Some(rename_edits(source_files, place.file, &old, &new, &places))
}

/// Функция, метод или метод контракта, чей параметр объявлен в этом месте.
fn owning_function_symbol(
    parsed: &[ParsedFile],
    program: &ResolvedProgram,
    place: Location,
) -> Option<SymbolId> {
    let owns = |function: &FunctionDeclaration| {
        function
            .parameters
            .iter()
            .any(|parameter| parameter.name.span == place.span)
    };
    let mut found: Option<&FunctionDeclaration> = None;
    for item in &parsed[place.file.0].tree.items {
        match &item.kind {
            ItemKind::Function(function) if owns(function) => found = Some(function),
            ItemKind::Extend(declaration) => {
                for method in &declaration.methods {
                    if let ItemKind::Function(function) = &method.kind
                        && owns(function)
                    {
                        found = Some(function);
                    }
                }
            }
            ItemKind::Contract(declaration) => {
                for method in &declaration.methods {
                    if owns(method) {
                        found = Some(method);
                    }
                }
            }
            _ => {}
        }
    }
    let function = found?;
    match program.resolutions.get(&Location {
        file: place.file,
        span: function.name.span,
    })? {
        Resolution::Declaration(symbol) => Some(*symbol),
        _ => None,
    }
}

/// Правка переименования: замена каждого места имени; чужие файлы помечаются именем.
fn rename_edits(
    source_files: &[SourceFile],
    home: FileId,
    old: &str,
    new: &str,
    places: &[Location],
) -> Fix {
    let edits = places
        .iter()
        .map(|spot| TextEdit {
            span: spot.span,
            replacement: new.to_string(),
            file: (spot.file != home).then(|| source_files[spot.file.0].name().to_string()),
        })
        .collect();
    Fix::new(format!("rename `{old}` to `{new}`"), edits)
}

/// Новое имя уже занято: встроенное имя, объявление модуля, импорт или соседнее
/// объявление в той же области (для локального имени — тот же верхний пункт программы).
fn name_is_taken(
    parsed: &[ParsedFile],
    program: &ResolvedProgram,
    place: Location,
    symbol: SymbolId,
    new: &str,
) -> bool {
    if program
        .symbols
        .iter()
        .any(|declaration| declaration.location.is_none() && declaration.name == new)
    {
        return true;
    }
    let declaration = program.symbol(symbol);
    let module = declaration.module.or_else(|| {
        program
            .modules
            .iter()
            .position(|module| module.files.contains(&place.file))
            .map(name_resolution::ModuleId)
    });
    let Some(module) = module else {
        return false;
    };
    let module = &program.modules[module.0];
    if module.items.contains_key(new) {
        return true;
    }
    for file in &module.files {
        for item in &parsed[file.0].tree.items {
            if let ItemKind::Import(path) = &item.kind
                && path
                    .segments
                    .last()
                    .is_some_and(|segment| segment.text == new)
            {
                return true;
            }
        }
    }
    // Для локального имени достаточно соседних объявлений того же верхнего пункта;
    // для общего — всех объявлений модуля (скрытие имён запрещено).
    let scope = if declaration.module.is_some() {
        None
    } else {
        parsed[place.file.0]
            .tree
            .items
            .iter()
            .find(|item| item.span.start <= place.span.start && place.span.end <= item.span.end)
            .map(|item| item.span)
    };
    program.symbols.iter().enumerate().any(|(index, other)| {
        if SymbolId(index) == symbol || other.name != new {
            return false;
        }
        let Some(location) = other.location else {
            return false;
        };
        match scope {
            Some(span) => {
                location.file == place.file
                    && span.start <= location.span.start
                    && location.span.end <= span.end
            }
            None => module.files.contains(&location.file),
        }
    })
}

/// Переименование поля структуры: объявление, обращения через точку и литералы.
fn field_rename_fix(context: &Context, place: Location) -> Option<Fix> {
    let Context {
        source_files,
        parsed,
        program,
        typed,
        uses,
    } = *context;
    let tree = &parsed[place.file.0].tree;
    let (structure, field) = tree.items.iter().find_map(|item| {
        let ItemKind::Struct(structure) = &item.kind else {
            return None;
        };
        structure
            .fields
            .iter()
            .find(|field| field.name.span == place.span)
            .map(|field| (structure, field))
    })?;
    let Some(Resolution::Declaration(owner)) = program.resolutions.get(&Location {
        file: place.file,
        span: structure.name.span,
    }) else {
        return None;
    };
    let old = field.name.text.clone();
    let new = NamingStyle::CamelCase.convert(&old)?;
    if structure.fields.iter().any(|field| field.name.text == new) {
        return None;
    }
    let text_at = |place: Location| source_files[place.file.0].slice(place.span);
    let mut places = vec![place];
    for (spot, (found_owner, name)) in &typed.field_targets {
        if found_owner == owner && name == &old {
            places.push(*spot);
        }
    }
    // Полнота: каждое место с тем же текстом после точки или в литерале разобрано.
    for (spot, target) in &uses.members {
        if text_at(*spot) == old
            && !places.contains(spot)
            && target.is_none()
            && !typed.field_targets.contains_key(spot)
            && !program.resolutions.contains_key(spot)
        {
            return None;
        }
    }
    for spot in &uses.literal_fields {
        if text_at(*spot) == old && !typed.field_targets.contains_key(spot) {
            return None;
        }
    }
    if places
        .iter()
        .any(|spot| source_files[spot.file.0].name().starts_with("<standard>/"))
    {
        return None;
    }
    places.sort();
    places.dedup();
    Some(rename_edits(source_files, place.file, &old, &new, &places))
}

/// Места имён, которые связывает проверка типов (а не анализ имён): имена после точки,
/// поля литералов значений и именованные аргументы вызовов.
struct Uses {
    /// Имя после точки и цель вызова, если это имя вызывается (`particle.Weight()`).
    members: Vec<(Location, Option<SymbolId>)>,
    /// Имена полей в литералах значений (`Particle{mass: 1.0}`).
    literal_fields: Vec<Location>,
    /// Именованный аргумент и вызываемая функция, если она известна.
    named_arguments: Vec<(Location, Option<SymbolId>)>,
}

fn collect_uses(parsed: &[ParsedFile], typed: &TypedProgram) -> Uses {
    let mut uses = Uses {
        members: Vec::new(),
        literal_fields: Vec::new(),
        named_arguments: Vec::new(),
    };
    for (index, parsed_file) in parsed.iter().enumerate() {
        let mut walker = Walker {
            file: FileId(index),
            typed,
            uses: &mut uses,
        };
        for item in &parsed_file.tree.items {
            match &item.kind {
                ItemKind::Function(function) => walker.block(&function.body),
                ItemKind::Extend(declaration) => {
                    for method in &declaration.methods {
                        if let ItemKind::Function(function) = &method.kind {
                            walker.block(&function.body);
                        }
                    }
                }
                ItemKind::Constant(constant) => walker.expression(&constant.value),
                _ => {}
            }
        }
    }
    uses
}

struct Walker<'w> {
    file: FileId,
    typed: &'w TypedProgram,
    uses: &'w mut Uses,
}

impl Walker<'_> {
    fn place(&self, span: Span) -> Location {
        Location {
            file: self.file,
            span,
        }
    }

    fn block(&mut self, block: &Block) {
        for statement in &block.statements {
            self.statement(statement);
        }
    }

    fn statement(&mut self, statement: &Statement) {
        match &statement.kind {
            StatementKind::VariableDeclaration(variable) => self.expression(&variable.initializer),
            StatementKind::Assignment { target, value, .. } => {
                self.expression(target);
                self.expression(value);
            }
            StatementKind::Expression(expression) => self.expression(expression),
            StatementKind::If(if_statement) => {
                let mut current = Some(if_statement);
                while let Some(branch) = current {
                    self.expression(&branch.condition);
                    self.block(&branch.then_block);
                    current = match &branch.else_branch {
                        Some(ElseBranch::If(next)) => Some(next),
                        Some(ElseBranch::Block(block)) => {
                            self.block(block);
                            None
                        }
                        None => None,
                    };
                }
            }
            StatementKind::For(for_statement) => {
                self.expression(&for_statement.iterable);
                if let Some(maximum) = &for_statement.maximum_iterations {
                    self.expression(maximum);
                }
                self.block(&for_statement.body);
            }
            StatementKind::While(while_statement) => {
                self.expression(&while_statement.condition);
                if let Some(maximum) = &while_statement.maximum_iterations {
                    self.expression(maximum);
                }
                self.block(&while_statement.body);
            }
            StatementKind::Loop(body)
            | StatementKind::Hardware(body)
            | StatementKind::Parallel(body) => self.block(body),
            StatementKind::Region(region) => {
                self.expression(&region.capacity);
                if let Some(parent) = &region.parent {
                    self.expression(parent);
                }
                self.block(&region.body);
            }
            StatementKind::Return(Some(value)) => self.expression(value),
            StatementKind::Assembly(assembly) => {
                for operand in &assembly.operands {
                    if let Some(value) = &operand.value {
                        self.expression(value);
                    }
                }
            }
            StatementKind::Return(None) | StatementKind::Break | StatementKind::Continue => {}
        }
    }

    fn expression(&mut self, expression: &Expression) {
        match &expression.kind {
            ExpressionKind::Call {
                callee, arguments, ..
            } => {
                let target = self
                    .typed
                    .call_targets
                    .get(&self.place(expression.span))
                    .copied();
                if let ExpressionKind::Member { object, member } = &callee.kind {
                    self.uses.members.push((self.place(member.span), target));
                    self.expression(object);
                } else {
                    self.expression(callee);
                }
                for argument in arguments {
                    if let Some(name) = &argument.name {
                        self.uses
                            .named_arguments
                            .push((self.place(name.span), target));
                    }
                    self.expression(&argument.value);
                }
            }
            ExpressionKind::Member { object, member } => {
                self.uses.members.push((self.place(member.span), None));
                self.expression(object);
            }
            ExpressionKind::Index { object, index } => {
                self.expression(object);
                self.expression(index);
            }
            ExpressionKind::Unary { operand, .. } => self.expression(operand),
            ExpressionKind::Binary { left, right, .. } => {
                self.expression(left);
                self.expression(right);
            }
            ExpressionKind::Conditional {
                condition,
                when_true,
                when_false,
            } => {
                self.expression(condition);
                self.expression(when_true);
                self.expression(when_false);
            }
            ExpressionKind::Parenthesized(inner)
            | ExpressionKind::Try(inner)
            | ExpressionKind::Failure(inner) => self.expression(inner),
            ExpressionKind::Success(Some(inner)) => self.expression(inner),
            ExpressionKind::ValueLiteral { fields, .. } => {
                for field in fields {
                    if let Some(name) = &field.name {
                        self.uses.literal_fields.push(self.place(name.span));
                    }
                    self.expression(&field.value);
                }
            }
            ExpressionKind::ArrayLiteral(elements) => {
                for element in elements {
                    self.expression(element);
                }
            }
            ExpressionKind::TextTemplate(parts) => {
                for value in ExpressionKind::template_values(parts) {
                    self.expression(value);
                }
            }
            ExpressionKind::Match(match_expression) => {
                for scrutinee in &match_expression.scrutinees {
                    self.expression(scrutinee);
                }
                for arm in &match_expression.arms {
                    if let Some(guard) = &arm.guard {
                        self.expression(guard);
                    }
                    match &arm.body {
                        MatchArmBody::Expression(value) => self.expression(value),
                        MatchArmBody::Block(block) => self.block(block),
                    }
                }
            }
            ExpressionKind::Lambda { body, .. } => match body.as_ref() {
                syntax_tree::LambdaBody::Expression(value) => self.expression(value),
                syntax_tree::LambdaBody::Block(block) => self.block(block),
            },
            ExpressionKind::Success(None)
            | ExpressionKind::Name(_)
            | ExpressionKind::This
            | ExpressionKind::IntegerLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::StringLiteral(_)
            | ExpressionKind::BooleanLiteral(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_files(texts: &[(&str, &str)]) -> crate::CheckedProgram {
        let files: Vec<SourceFile> = texts
            .iter()
            .map(|(name, text)| SourceFile::new(*name, *text))
            .collect();
        crate::check_program(&files)
    }

    fn fixes_of(checked: &crate::CheckedProgram, code: diagnostics::Code) -> Vec<Fix> {
        checked
            .diagnostics
            .iter()
            .flatten()
            .filter(|diagnostic| diagnostic.code == code)
            .flat_map(|diagnostic| diagnostic.fixes.iter().cloned())
            .collect()
    }

    #[test]
    fn rename_is_not_offered_when_the_new_name_is_taken() {
        let program = "module game\n\nfunction int32 tick()\n{\n    return 1\n}\n\nfunction int32 Tick()\n{\n    return 2\n}\n";
        let checked = check_files(&[("main.flick", program)]);
        assert!(fixes_of(&checked, codes::NAMING_STYLE).is_empty());
    }

    #[test]
    fn field_rename_covers_the_declaration_uses_and_literals() {
        let program = "module game\n\nstruct Particle\n{\n    public float32 Mass\n}\n\nfunction float32 Weight(Particle particle)\n{\n    return particle.Mass\n}\n\nfunction Particle Make()\n{\n    return Particle{Mass: 1.0}\n}\n";
        let checked = check_files(&[("main.flick", program)]);
        let fixes = fixes_of(&checked, codes::NAMING_STYLE);
        assert_eq!(fixes.len(), 1, "{fixes:?}");
        assert_eq!(fixes[0].description, "rename `Mass` to `mass`");
        assert_eq!(fixes[0].edits.len(), 3, "{:?}", fixes[0].edits);
        assert!(
            fixes[0]
                .edits
                .iter()
                .all(|edit| edit.replacement == "mass" && edit.file.is_none())
        );
    }

    #[test]
    fn missing_import_is_added_after_the_last_import() {
        let math = "module game.math\n\npublic function int32 Triple(int32 value)\n{\n    return value * 3\n}\n\npublic function int32 Quadruple(int32 value)\n{\n    return value * 4\n}\n";
        let main = "module game\n\nimport game.math.Triple\n\nfunction int32 Main()\n{\n    return Triple(1) + Quadruple(2)\n}\n";
        let checked = check_files(&[("math.flick", math), ("main.flick", main)]);
        let fixes = fixes_of(&checked, codes::UNKNOWN_NAME);
        assert_eq!(fixes.len(), 1, "{fixes:?}");
        assert_eq!(fixes[0].edits.len(), 1);
        let edit = &fixes[0].edits[0];
        assert!(edit.span.is_empty());
        assert_eq!(edit.replacement, "import game.math.Quadruple\n");
        // Вставка — начало строки после `import game.math.Triple`.
        assert_eq!(
            main[..edit.span.start].lines().last(),
            Some("import game.math.Triple")
        );
    }
}
