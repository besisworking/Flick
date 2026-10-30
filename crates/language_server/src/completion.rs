//! Подсказки при наборе: после `.` — поля и методы значения (или варианты и функции типа),
//! иначе — имена, видимые в этом месте, и слова языка.
//!
//! Недописанный текст обычно не разбирается, поэтому подсказки берутся из последней
//! проверки, когда файл разбирался без ошибок; место курсора переносится туда по строке и
//! знаку.

use std::collections::BTreeMap;

use name_resolution::{Resolution, SymbolId, SymbolKind};
use source_files::FileId;
use syntax_tree::ItemKind;
use type_checking::{Primitive, Type};

use crate::Analysis;
use crate::json::Json;

/// Вид подсказки (номера `CompletionItemKind` протокола).
#[derive(Clone, Copy)]
enum Kind {
    Method = 2,
    Function = 3,
    Field = 5,
    Variable = 6,
    Interface = 8,
    Enum = 13,
    Keyword = 14,
    EnumMember = 20,
    Constant = 21,
    Struct = 22,
}

/// Слова языка, которые пишут в начале команд и объявлений.
const KEYWORDS: [&str; 30] = [
    "let",
    "var",
    "mutable",
    "if",
    "else",
    "for",
    "in",
    "while",
    "loop",
    "match",
    "return",
    "break",
    "continue",
    "try",
    "function",
    "task",
    "struct",
    "enum",
    "extend",
    "contract",
    "constant",
    "public",
    "shared",
    "exclusive",
    "owned",
    "region",
    "parallel",
    "realtime",
    "true",
    "false",
];

/// Слово языка (`if`, `let`, `function`...): так нельзя назвать переменную.
pub(crate) fn is_keyword(word: &str) -> bool {
    KEYWORDS.contains(&word)
        || matches!(
            word,
            "module"
                | "import"
                | "type"
                | "distinct"
                | "registers"
                | "void"
                | "this"
                | "ok"
                | "error"
                | "hardware"
                | "fulfills"
                | "dynamic"
                | "maximum_iterations"
                | "may_block"
                | "touches_hardware"
                | "compile_time"
                | "interrupt_handler"
        )
}

/// Подсказки: `before` — текст до курсора, `offset` — место курсора в разобранном тексте.
pub(crate) fn items(analysis: &Analysis, file: FileId, before: &str, offset: usize) -> Vec<Json> {
    let prefix_length = before
        .chars()
        .rev()
        .take_while(|character| character.is_alphanumeric() || *character == '_')
        .map(char::len_utf8)
        .sum::<usize>();
    let rest = &before[..before.len() - prefix_length];
    let mut found: BTreeMap<String, (Kind, String)> = BTreeMap::new();
    if let Some(receiver) = rest.strip_suffix('.') {
        let chain = access_chain(receiver);
        if !chain.is_empty() {
            members(analysis, file, &chain, offset, &mut found);
        }
    } else {
        names_in_scope(analysis, file, offset, &mut found);
    }
    found
        .into_iter()
        .map(|(label, (kind, detail))| {
            let mut fields = vec![
                ("label", Json::text(label)),
                ("kind", Json::number(kind as usize)),
            ];
            if !detail.is_empty() {
                fields.push(("detail", Json::text(detail)));
            }
            Json::object(fields)
        })
        .collect()
}

/// Шаг цепочки перед точкой: имя, вызов `(...)` или номер `[...]`.
#[derive(Debug, PartialEq)]
enum Step {
    Name(String),
    Call,
    Index,
}

/// `particles[i].Weight().` перед точкой → `particles`, `[…]`, `.Weight`, `(…)`. Пустая
/// цепочка — если в начале не имя (например, литерал или скобки).
fn access_chain(text: &str) -> Vec<Step> {
    let mut chain = Vec::new();
    let mut rest = text.trim_end();
    loop {
        // Скобки в конце: вызов или номер (с вложенными скобками внутри).
        if let Some(last) = rest.chars().last().filter(|last| matches!(last, ')' | ']')) {
            let mut depth = 0usize;
            let mut open = None;
            for (index, character) in rest.char_indices().rev() {
                match character {
                    ')' | ']' | '}' => depth += 1,
                    '(' | '[' | '{' => {
                        depth -= 1;
                        if depth == 0 {
                            open = Some(index);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(open) = open else {
                return Vec::new();
            };
            chain.push(if last == ')' { Step::Call } else { Step::Index });
            rest = rest[..open].trim_end();
            continue;
        }
        let length = rest
            .chars()
            .rev()
            .take_while(|character| character.is_alphanumeric() || *character == '_')
            .map(char::len_utf8)
            .sum::<usize>();
        if length == 0 {
            return Vec::new();
        }
        chain.push(Step::Name(rest[rest.len() - length..].to_string()));
        rest = &rest[..rest.len() - length];
        match rest.strip_suffix('.') {
            Some(shorter) => rest = shorter.trim_end(),
            None => break,
        }
    }
    chain.reverse();
    chain
}

/// Что называет имя в этом месте: значение какого-то типа или сам тип.
enum Target {
    Value(Type),
    Type(SymbolId),
}

fn members(
    analysis: &Analysis,
    file: FileId,
    chain: &[Step],
    offset: usize,
    found: &mut BTreeMap<String, (Kind, String)>,
) {
    let program = &analysis.checked.program;
    let typed = &analysis.checked.typed;
    let Some(target) = resolve_chain(analysis, file, chain, offset) else {
        return;
    };
    match target {
        Target::Value(value_type) => {
            let describe = |field_type: &Type| typed.describe_type(program, field_type);
            match &value_type {
                Type::Named { .. } if columns_element(analysis, &value_type).is_some() => {
                    found.insert("count".to_string(), (Kind::Field, "index".to_string()));
                    let element =
                        columns_element(analysis, &value_type).unwrap_or(value_type.clone());
                    if let Type::Named { symbol, .. } = &element {
                        for field in typed.struct_fields.get(symbol).into_iter().flatten() {
                            let column = field.name.as_ref().and_then(|name| {
                                Some((name, field_type(analysis, &value_type, name)?))
                            });
                            if let Some((name, column)) = column {
                                found.insert(name.clone(), (Kind::Field, describe(&column)));
                            }
                        }
                    }
                }
                Type::Named { symbol, arguments } => {
                    for field in typed.struct_fields.get(symbol).into_iter().flatten() {
                        if let Some(name) = &field.name {
                            let field_type =
                                field.field_type.substitute_parameters(*symbol, arguments);
                            found.insert(name.clone(), (Kind::Field, describe(&field_type)));
                        }
                    }
                    add_methods(analysis, *symbol, true, found);
                }
                Type::Primitive(primitive) => {
                    for component in primitive.vector_components() {
                        found.insert(
                            (*component).to_string(),
                            (Kind::Field, "float32".to_string()),
                        );
                    }
                    if let Some(owner) = builtin_symbol(analysis, primitive.name()) {
                        add_methods(analysis, owner, true, found);
                    }
                }
                _ => {}
            }
        }
        Target::Type(symbol) => {
            for variant in typed.enum_variants.get(&symbol).into_iter().flatten() {
                found.insert(variant.name.clone(), (Kind::EnumMember, String::new()));
            }
            add_methods(analysis, symbol, false, found);
        }
    }
}

/// Методы типа: с `this` (у значения) или без (у типа). У встроенных методов подписи нет —
/// они показываются в обоих случаях.
fn add_methods(
    analysis: &Analysis,
    owner: SymbolId,
    on_value: bool,
    found: &mut BTreeMap<String, (Kind, String)>,
) {
    let program = &analysis.checked.program;
    let typed = &analysis.checked.typed;
    for (name, method) in program.methods.get(&owner).into_iter().flatten() {
        match typed.functions.get(method) {
            Some(signature) if signature.receiver.is_some() == on_value => {
                let returns = typed.describe_type(program, &signature.return_type);
                found.insert(name.clone(), (Kind::Method, returns));
            }
            Some(_) => {}
            // Встроенный метод (`int32.From`, `vector.Length`): подписи заранее нет.
            None => {
                found.insert(name.clone(), (Kind::Method, String::new()));
            }
        }
    }
}

/// Имя в этом месте: ближайшее объявление или упоминание до курсора, иначе объявление
/// верхнего уровня с таким именем, иначе встроенное.
fn resolve_symbol(
    analysis: &Analysis,
    file: FileId,
    name: &str,
    offset: usize,
) -> Option<SymbolId> {
    let program = &analysis.checked.program;
    let text = analysis.source_files[file.0].text();
    program
        .resolutions
        .iter()
        .filter(|(location, _)| {
            location.file == file
                && location.span.start <= offset
                && text.get(location.span.start..location.span.end) == Some(name)
        })
        .filter_map(|(location, resolution)| match resolution {
            Resolution::Declaration(symbol) | Resolution::Reference(symbol) => {
                Some((location.span.start, *symbol))
            }
            _ => None,
        })
        .max_by_key(|(start, _)| *start)
        .map(|(_, symbol)| symbol)
        .or_else(|| {
            program
                .symbols
                .iter()
                .position(|symbol| {
                    symbol.name == name
                        && symbol.module.is_some()
                        && matches!(
                            symbol.kind,
                            SymbolKind::Function
                                | SymbolKind::Task
                                | SymbolKind::Struct
                                | SymbolKind::Enum
                                | SymbolKind::Constant
                        )
                })
                .map(SymbolId)
        })
        .or_else(|| builtin_symbol(analysis, name))
}

/// Первое имя цепочки: значение или тип.
fn resolve_first(analysis: &Analysis, file: FileId, name: &str, offset: usize) -> Option<Target> {
    let program = &analysis.checked.program;
    let typed = &analysis.checked.typed;
    let symbol = resolve_symbol(analysis, file, name, offset)?;
    match program.symbol(symbol).kind {
        SymbolKind::Struct
        | SymbolKind::Enum
        | SymbolKind::BuiltinType
        | SymbolKind::DistinctType
        | SymbolKind::TypeAlias => Some(Target::Type(symbol)),
        SymbolKind::Constant => typed
            .constant_types
            .get(&symbol)
            .cloned()
            .map(Target::Value),
        _ => typed.local_types.get(&symbol).cloned().map(Target::Value),
    }
}

/// Что получается в конце цепочки: поля, вызовы функций и методов, номера массивов.
fn resolve_chain(
    analysis: &Analysis,
    file: FileId,
    chain: &[Step],
    offset: usize,
) -> Option<Target> {
    let typed = &analysis.checked.typed;
    let Some(Step::Name(first)) = chain.first() else {
        return None;
    };
    let mut rest = &chain[1..];
    let mut target = if rest.first() == Some(&Step::Call) {
        // `MakeParticle().`: что возвращает функция.
        rest = &rest[1..];
        let function = resolve_symbol(analysis, file, first, offset)?;
        Target::Value(typed.functions.get(&function)?.return_type.clone())
    } else {
        resolve_first(analysis, file, first, offset)?
    };
    while let Some(step) = rest.first() {
        rest = &rest[1..];
        target = match (step, target) {
            (Step::Name(name), target) if rest.first() == Some(&Step::Call) => {
                rest = &rest[1..];
                Target::Value(method_result(analysis, &target, name)?)
            }
            (Step::Name(name), Target::Value(value_type)) => {
                Target::Value(field_type(analysis, &value_type, name)?)
            }
            (Step::Index, Target::Value(value_type)) => {
                Target::Value(element_type(analysis, &value_type)?)
            }
            (Step::Call, Target::Value(Type::Function(function))) => {
                Target::Value(function.return_type.clone())
            }
            _ => return None,
        };
    }
    Some(target)
}

/// Тип, у которого ищутся методы: сам тип, тип значения или встроенный тип примитива.
fn method_owner(analysis: &Analysis, target: &Target) -> Option<SymbolId> {
    match target {
        Target::Type(symbol) => Some(*symbol),
        Target::Value(Type::Named { symbol, .. }) => Some(*symbol),
        Target::Value(Type::Primitive(primitive)) => builtin_symbol(analysis, primitive.name()),
        Target::Value(_) => None,
    }
}

/// Что возвращает метод `name` (у обобщённого типа — с его аргументами).
fn method_result(analysis: &Analysis, target: &Target, name: &str) -> Option<Type> {
    let owner = method_owner(analysis, target)?;
    let method = analysis.checked.program.methods.get(&owner)?.get(name)?;
    let returns = &analysis.checked.typed.functions.get(method)?.return_type;
    Some(match target {
        Target::Value(Type::Named { symbol, arguments }) => {
            returns.substitute_parameters(*symbol, arguments)
        }
        _ => returns.clone(),
    })
}

/// Тип элемента массива (`values[i]`): у `Array<T>`, `GpuArray<T>` и `Columns<T>` — `T`.
fn element_type(analysis: &Analysis, value_type: &Type) -> Option<Type> {
    let Type::Named { symbol, arguments } = value_type else {
        return None;
    };
    let name = &analysis.checked.program.symbol(*symbol).name;
    (matches!(name.as_str(), "Array" | "GpuArray" | "Columns") && arguments.len() == 1)
        .then(|| arguments[0].clone())
}

/// Тип элемента `Columns<T>` — `T`; у других типов — ничего.
fn columns_element(analysis: &Analysis, value_type: &Type) -> Option<Type> {
    let Type::Named { symbol, arguments } = value_type else {
        return None;
    };
    (analysis.checked.program.symbol(*symbol).name == "Columns" && arguments.len() == 1)
        .then(|| arguments[0].clone())
}

/// Тип поля (или числа вектора) значения. У `Columns<T>`: `count` — `index`, поле `T` —
/// весь его столбец, `Array` из значений поля.
fn field_type(analysis: &Analysis, value_type: &Type, name: &str) -> Option<Type> {
    if let Some(element) = columns_element(analysis, value_type) {
        if name == "count" {
            return Some(Type::Primitive(Primitive::Index));
        }
        let column = field_type(analysis, &element, name)?;
        return Some(Type::Named {
            symbol: builtin_symbol(analysis, "Array")?,
            arguments: vec![column],
        });
    }
    match value_type {
        Type::Named { symbol, arguments } => analysis
            .checked
            .typed
            .struct_fields
            .get(symbol)?
            .iter()
            .find(|field| field.name.as_deref() == Some(name))
            .map(|field| field.field_type.substitute_parameters(*symbol, arguments)),
        Type::Primitive(primitive) if primitive.vector_components().contains(&name) => {
            Some(Type::Primitive(Primitive::Float32))
        }
        _ => None,
    }
}

/// Встроенное имя (`float32`, `Array`, `Gpu`).
fn builtin_symbol(analysis: &Analysis, name: &str) -> Option<SymbolId> {
    analysis
        .checked
        .program
        .symbols
        .iter()
        .position(|symbol| symbol.location.is_none() && symbol.name == name)
        .map(SymbolId)
}

/// Имена в этом месте: локальные имена функции до курсора, объявления модуля и уже
/// упомянутые в файле, встроенные типы, слова языка.
fn names_in_scope(
    analysis: &Analysis,
    file: FileId,
    offset: usize,
    found: &mut BTreeMap<String, (Kind, String)>,
) {
    let program = &analysis.checked.program;
    let typed = &analysis.checked.typed;
    // Функция или метод, внутри которого курсор.
    let tree = &analysis.checked.parsed[file.0].tree;
    let mut function_start = None;
    let mut has_this = false;
    for item in &tree.items {
        let candidates: Vec<&syntax_tree::Item> = match &item.kind {
            ItemKind::Extend(declaration) => declaration.methods.iter().collect(),
            _ => vec![item],
        };
        for candidate in candidates {
            if let ItemKind::Function(function) = &candidate.kind
                && candidate.span.start <= offset
                && offset <= candidate.span.end
            {
                function_start = Some(candidate.span.start);
                has_this = function.receiver.is_some();
            }
        }
    }
    if let Some(start) = function_start {
        for (location, resolution) in &program.resolutions {
            let Resolution::Declaration(symbol) = resolution else {
                continue;
            };
            if location.file != file || location.span.start < start || location.span.start > offset
            {
                continue;
            }
            let declared = program.symbol(*symbol);
            if matches!(
                declared.kind,
                SymbolKind::Variable { .. }
                    | SymbolKind::Parameter
                    | SymbolKind::LoopVariable
                    | SymbolKind::PatternBinding
                    | SymbolKind::Region
            ) {
                let detail = typed
                    .local_types
                    .get(symbol)
                    .map(|local_type| typed.describe_type(program, local_type))
                    .unwrap_or_default();
                found.insert(declared.name.clone(), (Kind::Variable, detail));
            }
        }
    }
    if has_this {
        found.insert("this".to_string(), (Kind::Keyword, String::new()));
    }
    // Модуль файла и имена, которые файл уже упоминает (в том числе из других модулей).
    let file_module = program.symbols.iter().find_map(|symbol| {
        symbol
            .location
            .filter(|location| location.file == file)
            .and(symbol.module)
    });
    let mentioned: std::collections::HashSet<SymbolId> = program
        .resolutions
        .iter()
        .filter(|(location, _)| location.file == file)
        .filter_map(|(_, resolution)| match resolution {
            Resolution::Reference(symbol) => Some(*symbol),
            _ => None,
        })
        .collect();
    for (index, symbol) in program.symbols.iter().enumerate() {
        let kind = match symbol.kind {
            SymbolKind::Function | SymbolKind::Task => Kind::Function,
            SymbolKind::Struct | SymbolKind::DistinctType | SymbolKind::TypeAlias => Kind::Struct,
            SymbolKind::Enum => Kind::Enum,
            SymbolKind::Constant => Kind::Constant,
            SymbolKind::Contract => Kind::Interface,
            SymbolKind::BuiltinType => Kind::Struct,
            _ => continue,
        };
        let visible = symbol.location.is_none()
            || (file_module.is_some() && symbol.module == file_module)
            || mentioned.contains(&SymbolId(index));
        if visible {
            found
                .entry(symbol.name.clone())
                .or_insert((kind, String::new()));
        }
    }
    for keyword in KEYWORDS {
        found
            .entry(keyword.to_string())
            .or_insert((Kind::Keyword, String::new()));
    }
}

/// Подпись вызова, внутри скобок которого курсор: `before` — текст до курсора.
pub(crate) fn signature_help(
    analysis: &Analysis,
    file: FileId,
    before: &str,
    offset: usize,
) -> Option<Json> {
    // Открытая скобка вызова и номер аргумента (запятые на её уровне).
    let mut depth = 0usize;
    let mut commas = 0usize;
    let mut open = None;
    for (index, character) in before.char_indices().rev() {
        match character {
            ')' | ']' | '}' => depth += 1,
            '(' if depth == 0 => {
                open = Some(index);
                break;
            }
            '[' | '{' if depth == 0 => return None,
            '(' | '[' | '{' => depth -= 1,
            ',' if depth == 0 => commas += 1,
            '\n' if depth == 0 && !before[..index].trim_end().ends_with([',', '(']) => {
                // Перевод строки вне скобок — конец команды.
                return None;
            }
            _ => {}
        }
    }
    let chain = access_chain(&before[..open?]);
    let callee = callee_of(analysis, file, &chain, offset)?;
    let program = &analysis.checked.program;
    let typed = &analysis.checked.typed;
    let signature = typed.functions.get(&callee)?;
    let name = &program.symbol(callee).name;
    let returns = typed.describe_type(program, &signature.return_type);
    let mut label = format!("function {returns} {name}(");
    let mut parameters = Vec::new();
    let mut first = true;
    if signature.receiver.is_some() && chain.len() == 1 {
        label.push_str("this");
        first = false;
    }
    for parameter in &signature.parameters {
        if !first {
            label.push_str(", ");
        }
        first = false;
        let start = label.encode_utf16().count();
        label.push_str(&typed.describe_type(program, &parameter.field_type));
        if let Some(parameter_name) = &parameter.name {
            label.push(' ');
            label.push_str(parameter_name);
        }
        let end = label.encode_utf16().count();
        parameters.push(Json::object(vec![(
            "label",
            Json::Array(vec![Json::number(start), Json::number(end)]),
        )]));
    }
    label.push(')');
    Some(Json::object(vec![
        (
            "signatures",
            Json::Array(vec![Json::object(vec![
                ("label", Json::text(label)),
                ("parameters", Json::Array(parameters)),
            ])]),
        ),
        ("activeSignature", Json::number(0)),
        ("activeParameter", Json::number(commas)),
    ]))
}

/// Функция или метод, который называет цепочка имён перед скобкой.
fn callee_of(analysis: &Analysis, file: FileId, chain: &[Step], offset: usize) -> Option<SymbolId> {
    let (Step::Name(last), receiver) = chain.split_last()? else {
        return None;
    };
    if receiver.is_empty() {
        let symbol = resolve_symbol(analysis, file, last, offset)?;
        return matches!(
            analysis.checked.program.symbol(symbol).kind,
            SymbolKind::Function | SymbolKind::Task | SymbolKind::Method { .. }
        )
        .then_some(symbol);
    }
    let target = resolve_chain(analysis, file, receiver, offset)?;
    let owner = method_owner(analysis, &target)?;
    analysis
        .checked
        .program
        .methods
        .get(&owner)?
        .get(last.as_str())
        .copied()
}
