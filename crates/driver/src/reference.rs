//! `flick describe` и `flick search` — справка из командной строки (пакет 1.5):
//! подпись, описание из `///` и место объявления программы или стандартной библиотеки;
//! поиск по словам в именах и описаниях. Объявления собирает `documentation.rs` —
//! тот же сбор, что у страницы `flick doc`.

use std::collections::HashSet;

use language_server::json::Json;
use parser::ParsedFile;
use source_files::SourceFile;

use crate::documentation::{Entry, Member, collect_entries};

/// Все объявления программы и библиотеки (справка смотрит и туда, и туда).
fn all_entries(
    source_files: &[SourceFile],
    parsed: &[ParsedFile],
) -> std::collections::BTreeMap<String, Vec<Entry>> {
    let modules: HashSet<String> = source_files
        .iter()
        .filter_map(|file| program_checking::module_of_text(file.text()))
        .map(str::to_string)
        .collect();
    collect_entries(source_files, parsed, &modules)
}

/// Совпадение с запросом: целое объявление или его поле/вариант/метод.
enum Found<'a> {
    Declaration {
        module: &'a str,
        entry: &'a Entry,
    },
    Member {
        module: &'a str,
        entry: &'a Entry,
        member: &'a Member,
    },
}

impl Found<'_> {
    /// Полное имя совпадения.
    fn full_name(&self) -> String {
        match self {
            Found::Declaration { module, entry } => format!("{module}.{}", entry.name),
            Found::Member {
                module,
                entry,
                member,
            } => format!("{module}.{}.{}", entry.name, member.name),
        }
    }
}

/// Ищет `query`: полное имя (`standard.collections.RingQueue.Push`), короткое
/// (`RingQueue`, `RingQueue.Push`, `Push`) — по программе и библиотеке.
fn find<'a>(
    by_module: &'a std::collections::BTreeMap<String, Vec<Entry>>,
    query: &str,
) -> Vec<Found<'a>> {
    let mut found = Vec::new();
    for (module, entries) in by_module {
        for entry in entries {
            let full_name = format!("{module}.{}", entry.name);
            if full_name == query || entry.name == query {
                found.push(Found::Declaration { module, entry });
            }
            for member in &entry.members {
                if format!("{full_name}.{}", member.name) == query
                    || format!("{}.{}", entry.name, member.name) == query
                    || member.name == query
                {
                    found.push(Found::Member {
                        module,
                        entry,
                        member,
                    });
                }
            }
        }
    }
    found
}

/// Описание одного совпадения текстом: имя, подпись, место, описание из `///`.
fn render_found(found: &Found) -> String {
    let (kind, signature, file, line, documentation) = match found {
        Found::Declaration { entry, .. } => (
            entry.kind,
            &entry.signature,
            &entry.file,
            entry.line,
            &entry.documentation,
        ),
        Found::Member { member, .. } => (
            "member",
            &member.signature,
            &member.file,
            member.line,
            &member.documentation,
        ),
    };
    let mut text = format!(
        "{} ({kind})\n{signature}\n{file}:{line}\n",
        found.full_name()
    );
    if !documentation.is_empty() {
        text.push('\n');
        text.push_str(documentation);
        text.push('\n');
    }
    if let Found::Declaration { entry, .. } = found
        && !entry.members.is_empty()
    {
        text.push_str("\nMembers:\n");
        for member in &entry.members {
            text.push_str(&format!("  {}\n", member.signature));
        }
    }
    text
}

/// Описание одного совпадения объектом JSON (для программ и ИИ).
fn found_json(found: &Found) -> Json {
    let (kind, signature, file, line, documentation, members) = match found {
        Found::Declaration { entry, .. } => (
            entry.kind,
            &entry.signature,
            &entry.file,
            entry.line,
            &entry.documentation,
            entry
                .members
                .iter()
                .map(|member| {
                    Json::object(vec![
                        ("name", Json::text(member.name.clone())),
                        ("signature", Json::text(member.signature.clone())),
                        ("documentation", Json::text(member.documentation.clone())),
                        ("file", Json::text(member.file.clone())),
                        ("line", Json::number(member.line)),
                    ])
                })
                .collect::<Vec<_>>(),
        ),
        Found::Member { member, .. } => (
            "member",
            &member.signature,
            &member.file,
            member.line,
            &member.documentation,
            Vec::new(),
        ),
    };
    Json::object(vec![
        ("name", Json::text(found.full_name())),
        ("kind", Json::text(kind)),
        ("signature", Json::text(signature.clone())),
        ("file", Json::text(file.clone())),
        ("line", Json::number(line)),
        ("documentation", Json::text(documentation.clone())),
        ("members", Json::Array(members)),
    ])
}

/// `flick describe [--json] <путь> <имя>`: текст отчёта и найдено ли что-нибудь.
pub(crate) fn describe(
    source_files: &[SourceFile],
    parsed: &[ParsedFile],
    query: &str,
    as_json: bool,
) -> (String, bool) {
    let by_module = all_entries(source_files, parsed);
    let found = find(&by_module, query);
    if found.is_empty() {
        return (String::new(), false);
    }
    if as_json {
        let list: Vec<Json> = found.iter().map(found_json).collect();
        return (Json::Array(list).render() + "\n", true);
    }
    let text = found
        .iter()
        .map(render_found)
        .collect::<Vec<_>>()
        .join("\n");
    (text, true)
}

/// Первая строка описания, коротко — для строки поиска.
fn summary(documentation: &str) -> String {
    let line = documentation.lines().next().unwrap_or("");
    let short: String = line.chars().take(120).collect();
    if line.chars().count() > 120 {
        format!("{short}…")
    } else {
        short
    }
}

/// `flick search <путь> <слова>`: строки обо всех объявлениях и членах, где встречаются
/// все слова (в имени, подписи или описании), и число найденного.
pub(crate) fn search(
    source_files: &[SourceFile],
    parsed: &[ParsedFile],
    words: &[String],
) -> (String, usize) {
    let words: Vec<String> = words.iter().map(|word| word.to_lowercase()).collect();
    let by_module = all_entries(source_files, parsed);
    let mut lines: Vec<String> = Vec::new();
    let mut matches = |haystack: String,
                       name: String,
                       kind: &str,
                       file: &str,
                       line: usize,
                       documentation: &str| {
        let haystack = haystack.to_lowercase();
        if words.iter().all(|word| haystack.contains(word)) {
            lines.push(format!(
                "{name} ({kind}) — {file}:{line} — {}",
                summary(documentation)
            ));
        }
    };
    for (module, entries) in &by_module {
        for entry in entries {
            let full_name = format!("{module}.{}", entry.name);
            matches(
                format!("{full_name} {} {}", entry.signature, entry.documentation),
                full_name.clone(),
                entry.kind,
                &entry.file,
                entry.line,
                &entry.documentation,
            );
            for member in &entry.members {
                matches(
                    format!(
                        "{full_name}.{} {} {}",
                        member.name, member.signature, member.documentation
                    ),
                    format!("{full_name}.{}", member.name),
                    "member",
                    &member.file,
                    member.line,
                    &member.documentation,
                );
            }
        }
    }
    lines.sort();
    let count = lines.len();
    if count == 0 {
        return (String::new(), 0);
    }
    (lines.join("\n") + "\n", count)
}
