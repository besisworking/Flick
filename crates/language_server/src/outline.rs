//! Оглавление файла (`textDocument/documentSymbol`) и подсказки типов в тексте
//! (`textDocument/inlayHint`).

use name_resolution::SymbolKind;
use source_files::FileId;

use crate::{Analysis, Json, range_of};

/// Объявления файла: типы, функции, методы, варианты, константы, проверки. У метода —
/// тип, которому он принадлежит, у варианта — его перечисление (`containerName`).
pub(crate) fn document_symbols(analysis: &Analysis, file: FileId, uri: &str) -> Json {
    let program = &analysis.checked.program;
    let text = analysis.source_files[file.0].text();
    let mut found: Vec<(usize, Json)> = Vec::new();
    for symbol in &program.symbols {
        let Some(location) = symbol.location else {
            continue;
        };
        if location.file != file {
            continue;
        }
        // Номера видов — из протокола LSP.
        let (kind, container) = match symbol.kind {
            SymbolKind::Struct => (23, None),
            SymbolKind::Enum => (10, None),
            SymbolKind::EnumVariant { enumeration } => (22, Some(enumeration)),
            SymbolKind::Method { owner } => (6, Some(owner)),
            SymbolKind::TypeAlias | SymbolKind::DistinctType => (26, None),
            SymbolKind::Registers => (5, None),
            SymbolKind::Constant => (14, None),
            SymbolKind::Function | SymbolKind::Task | SymbolKind::Test | SymbolKind::Benchmark => {
                (12, None)
            }
            SymbolKind::Contract => (11, None),
            _ => continue,
        };
        let range = range_of(text, location.span.start, location.span.end);
        let mut fields = vec![
            ("name", Json::text(symbol.name.clone())),
            ("kind", Json::number(kind)),
            (
                "location",
                Json::object(vec![("uri", Json::text(uri)), ("range", range)]),
            ),
        ];
        if let Some(container) = container {
            fields.push((
                "containerName",
                Json::text(program.symbol(container).name.clone()),
            ));
        }
        found.push((location.span.start, Json::object(fields)));
    }
    found.sort_by_key(|(start, _)| *start);
    Json::Array(found.into_iter().map(|(_, symbol)| symbol).collect())
}

/// Типы переменных без записанного типа: `let ⟨Image⟩ image = …`, `for (let ⟨index⟩ i in …)`,
/// `Ok(⟨Image⟩ image) =>`. Подсказка стоит перед именем — там, где тип пишется в Flick.
/// Только в строках `first_line..=last_line`.
pub(crate) fn inlay_hints(
    analysis: &Analysis,
    file: FileId,
    first_line: usize,
    last_line: usize,
) -> Json {
    let program = &analysis.checked.program;
    let typed = &analysis.checked.typed;
    let text = analysis.source_files[file.0].text();
    let mut hints: Vec<(usize, Json)> = Vec::new();
    for (index, symbol) in program.symbols.iter().enumerate() {
        let Some(location) = symbol.location else {
            continue;
        };
        if location.file != file
            || !matches!(
                symbol.kind,
                SymbolKind::Variable { .. } | SymbolKind::LoopVariable | SymbolKind::PatternBinding
            )
            || symbol.name.starts_with('_')
        {
            continue;
        }
        let (line, character) = crate::position_of(text, location.span.start);
        if line < first_line || line > last_line {
            continue;
        }
        // Тип записан, если перед именем не `let`, `var`, `mutable`, `(` или `,`.
        let before = text[..location.span.start].trim_end();
        let previous_word = before
            .rsplit(|character: char| !(character.is_alphanumeric() || character == '_'))
            .next()
            .unwrap_or("");
        let written_without_type = before.ends_with('(')
            || before.ends_with(',')
            || matches!(previous_word, "let" | "var" | "mutable");
        if !written_without_type {
            continue;
        }
        let Some(value_type) = typed.local_types.get(&name_resolution::SymbolId(index)) else {
            continue;
        };
        let label = typed.describe_type(program, value_type);
        hints.push((
            location.span.start,
            Json::object(vec![
                (
                    "position",
                    Json::object(vec![
                        ("line", Json::number(line)),
                        ("character", Json::number(character)),
                    ]),
                ),
                ("label", Json::text(label)),
                ("kind", Json::number(1)),
                ("paddingRight", Json::Boolean(true)),
            ]),
        ));
    }
    hints.sort_by_key(|(start, _)| *start);
    Json::Array(hints.into_iter().map(|(_, hint)| hint).collect())
}
