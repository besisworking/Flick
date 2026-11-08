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
    region_hints(analysis, file, first_line, last_line, &mut hints);
    hints.sort_by_key(|(start, _)| *start);
    Json::Array(hints.into_iter().map(|(_, hint)| hint).collect())
}

/// Память регионов (`flick memory`) в конце строки `region … capacity N`: «at most 15 933
/// bytes», «needs 135 bytes > capacity» или «size known when running».
fn region_hints(
    analysis: &Analysis,
    file: FileId,
    first_line: usize,
    last_line: usize,
    hints: &mut Vec<(usize, Json)>,
) {
    let text = analysis.source_files[file.0].text();
    for report in analysis.region_reports() {
        let Some(position) = report.position else {
            continue;
        };
        let offset = position.offset as usize;
        if position.file as usize != file.0
            || !text
                .get(offset..)
                .is_some_and(|rest| rest.starts_with("region"))
        {
            continue;
        }
        let line_end = text[offset..]
            .find('\n')
            .map_or(text.len(), |at| offset + at);
        let line_end = text[..line_end].trim_end().len();
        let (line, character) = crate::position_of(text, line_end);
        if line < first_line || line > last_line {
            continue;
        }
        let label = match (&report.usage, report.capacity) {
            (optimization::RegionUsage::AtMost(bytes), Some(capacity)) if *bytes > capacity => {
                format!(
                    "needs up to {} bytes — more than the capacity",
                    group_digits(*bytes)
                )
            }
            (optimization::RegionUsage::AtMost(bytes), _) => {
                format!("at most {} bytes", group_digits(*bytes))
            }
            (optimization::RegionUsage::Unknown(_), _) => {
                "size known when running (flick memory)".to_string()
            }
        };
        hints.push((
            line_end,
            Json::object(vec![
                (
                    "position",
                    Json::object(vec![
                        ("line", Json::number(line)),
                        ("character", Json::number(character)),
                    ]),
                ),
                ("label", Json::text(label)),
                ("paddingLeft", Json::Boolean(true)),
            ]),
        ));
    }
}

/// `65536` → `65 536`.
fn group_digits(number: u64) -> String {
    let digits = number.to_string();
    let mut grouped = String::new();
    for (position, digit) in digits.chars().enumerate() {
        if position > 0 && (digits.len() - position).is_multiple_of(3) {
            grouped.push(' ');
        }
        grouped.push(digit);
    }
    grouped
}

/// Подпись объявления, имя которого начинается в `offset`, и его описание из `///` над ним.
/// Подпись — строки от начала строки объявления до тела `{` (параметры на нескольких
/// строках — в одну строку), не длиннее 400 знаков.
pub(crate) fn declaration_summary(text: &str, offset: usize) -> (String, String) {
    let line_start = text[..offset.min(text.len())]
        .rfind('\n')
        .map_or(0, |at| at + 1);
    let rest = &text[line_start..];
    let mut signature = String::new();
    // Строки — пока скобки параметров не закрылись (по строке на параметр у длинных).
    let mut depth: i32 = 0;
    for line in rest.lines().take(40) {
        let before_body = line.split('{').next().unwrap_or(line);
        if !signature.is_empty() {
            signature.push(' ');
        }
        signature.push_str(before_body.trim());
        depth += before_body.matches('(').count() as i32;
        depth -= before_body.matches(')').count() as i32;
        if line.contains('{') || depth <= 0 {
            break;
        }
    }
    let mut signature = signature
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("( ", "(")
        .replace(" )", ")")
        .replace(",)", ")");
    if signature.chars().count() > 400 {
        signature = signature.chars().take(400).collect::<String>() + "...";
    }
    // `///` прямо над строкой объявления.
    let mut comments: Vec<&str> = Vec::new();
    for line in text[..line_start].lines().rev() {
        let trimmed = line.trim_start();
        match trimmed.strip_prefix("///") {
            Some(comment) => comments.push(comment.strip_prefix(' ').unwrap_or(comment)),
            None => break,
        }
    }
    comments.reverse();
    (signature, comments.join("\n"))
}
