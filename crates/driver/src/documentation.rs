//! `flick doc <путь> <файл.html>`: справочник по открытым объявлениям программы — одна
//! страница HTML без внешних файлов (открывается в любом браузере, без сети).
//!
//! Для каждого модуля программы — открытые типы, функции, константы и контракты: подпись
//! (как в исходном тексте) и описание из комментариев `///` над объявлением. У структуры —
//! её открытые поля, у перечисления — варианты, у типа — открытые методы из `extend`.
//! Описание — простой текст: `код` в обратных кавычках, блоки ```` ``` ````, абзацы.

use std::collections::{BTreeMap, HashSet};

use parser::ParsedFile;
use source_files::SourceFile;
use syntax_tree::{Item, ItemKind};

/// Объявление в справочнике.
pub(crate) struct Entry {
    pub name: String,
    pub kind: &'static str,
    pub signature: String,
    pub documentation: String,
    pub members: Vec<Member>,
    /// Файл и строка объявления — для `flick describe` и `flick search`.
    pub file: String,
    pub line: usize,
}

/// Поле, вариант или метод объявления.
pub(crate) struct Member {
    pub name: String,
    pub signature: String,
    pub documentation: String,
    pub file: String,
    pub line: usize,
}

/// Объявления названных модулей по тексту программы (общее у `flick doc`, `flick describe`
/// и `flick search`): модуль → объявления, отсортированные по имени.
pub(crate) fn collect_entries(
    source_files: &[SourceFile],
    parsed: &[ParsedFile],
    modules: &HashSet<String>,
) -> BTreeMap<String, Vec<Entry>> {
    // Модуль → объявления (модуль может быть в нескольких файлах).
    let mut by_module: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
    for (source_file, parsed_file) in source_files.iter().zip(parsed) {
        let Some(module) = program_checking::module_of_text(source_file.text()) else {
            continue;
        };
        if !modules.contains(module) {
            continue;
        }
        let entries = by_module.entry(module.to_string()).or_default();
        for item in &parsed_file.tree.items {
            add_item(source_file, item, entries);
        }
    }
    for entries in by_module.values_mut() {
        entries.sort_by(|first, second| first.name.cmp(&second.name));
    }
    by_module.retain(|_, entries| !entries.is_empty());
    by_module
}

/// Страница справочника по модулям `modules` (остальные файлы — библиотека — не входят).
pub fn render_documentation(
    source_files: &[SourceFile],
    parsed: &[ParsedFile],
    modules: &HashSet<String>,
    title: &str,
) -> String {
    let by_module = collect_entries(source_files, parsed, modules);
    render_page(&by_module, title)
}

fn add_item(source_file: &SourceFile, item: &Item, entries: &mut Vec<Entry>) {
    let text = source_file.text();
    let place = |offset: usize| {
        (
            source_file.name().to_string(),
            source_file.locate(offset).line,
        )
    };
    let documentation = item
        .documentation
        .map(|span| documentation_text(&text[span.start..span.end]))
        .unwrap_or_default();
    let item_text = &text[item.span.start..item.span.end];
    match &item.kind {
        ItemKind::Extend(extend) => {
            // Открытые методы — к своему типу (если он объявлен в этом модуле выше или
            // ниже — привязка после сбора), иначе отдельной записью `extend`.
            let methods: Vec<Member> = extend
                .methods
                .iter()
                .filter(|method| method.is_public)
                .filter_map(|method| match &method.kind {
                    ItemKind::Function(function) => {
                        let (file, line) = place(method.span.start);
                        Some(Member {
                            name: function.name.text.clone(),
                            signature: normalize(
                                &text[method.span.start..function.body.span.start],
                            ),
                            documentation: method
                                .documentation
                                .map(|span| documentation_text(&text[span.start..span.end]))
                                .unwrap_or_default(),
                            file,
                            line,
                        })
                    }
                    _ => None,
                })
                .collect();
            if methods.is_empty() {
                return;
            }
            let type_name = extend.type_name.text.clone();
            if let Some(owner) = entries
                .iter_mut()
                .find(|entry| entry.name == type_name && entry.kind != "extend")
            {
                owner.members.extend(methods);
            } else if let Some(previous) = entries
                .iter_mut()
                .find(|entry| entry.name == type_name && entry.kind == "extend")
            {
                previous.members.extend(methods);
            } else {
                let (file, line) = place(item.span.start);
                entries.push(Entry {
                    name: type_name,
                    kind: "extend",
                    signature: normalize(header(item_text)),
                    documentation,
                    members: methods,
                    file,
                    line,
                });
            }
            return;
        }
        _ if !item.is_public => return,
        _ => {}
    }
    let (name, kind, signature, members) = match &item.kind {
        ItemKind::Struct(declaration) => (
            declaration.name.text.clone(),
            "struct",
            normalize(header(item_text)),
            declaration
                .fields
                .iter()
                .filter(|field| field.is_public)
                .map(|field| {
                    let (file, line) = place(field.span.start);
                    Member {
                        name: field.name.text.clone(),
                        signature: normalize(&text[field.span.start..field.span.end]),
                        documentation: documentation_above(text, field.span.start),
                        file,
                        line,
                    }
                })
                .collect(),
        ),
        ItemKind::Enum(declaration) => (
            declaration.name.text.clone(),
            "enum",
            normalize(header(item_text)),
            declaration
                .variants
                .iter()
                .map(|variant| {
                    let (file, line) = place(variant.span.start);
                    Member {
                        name: variant.name.text.clone(),
                        signature: normalize(&text[variant.span.start..variant.span.end]),
                        documentation: documentation_above(text, variant.span.start),
                        file,
                        line,
                    }
                })
                .collect(),
        ),
        ItemKind::Function(function) => (
            function.name.text.clone(),
            "function",
            normalize(&text[item.span.start..function.body.span.start]),
            Vec::new(),
        ),
        ItemKind::Constant(constant) => {
            // Значение — если короткое (у таблиц — нет).
            let whole = normalize(item_text);
            let signature = if whole.len() <= 100 {
                whole
            } else {
                normalize(item_text.split('=').next().unwrap_or(item_text))
            };
            (
                constant.name.text.clone(),
                "constant",
                signature,
                Vec::new(),
            )
        }
        ItemKind::TypeAlias(alias) => (
            alias.name.text.clone(),
            "type",
            normalize(item_text),
            Vec::new(),
        ),
        ItemKind::Contract(contract) => (
            contract.name.text.clone(),
            "contract",
            normalize(header(item_text)),
            contract
                .methods
                .iter()
                .map(|method| {
                    let (file, line) = place(method.name.span.start);
                    Member {
                        name: method.name.text.clone(),
                        signature: normalize(
                            text[method.name.span.start..].lines().next().unwrap_or(""),
                        ),
                        documentation: documentation_above(text, method.name.span.start),
                        file,
                        line,
                    }
                })
                .collect(),
        ),
        ItemKind::Registers(registers) => (
            registers.name.text.clone(),
            "registers",
            normalize(header(item_text)),
            Vec::new(),
        ),
        ItemKind::Import(_) | ItemKind::HardwarePermissions(_) | ItemKind::Extend(_) => return,
    };
    // Методы, объявленные выше типа (`extend` раньше `struct`), переходят к нему.
    let mut members = members;
    if let Some(position) = entries
        .iter()
        .position(|entry| entry.name == name && entry.kind == "extend")
    {
        members.extend(entries.remove(position).members);
    }
    let (file, line) = place(item.span.start);
    entries.push(Entry {
        name,
        kind,
        signature,
        documentation,
        members,
        file,
        line,
    });
}

/// Начало объявления до тела `{`.
fn header(item_text: &str) -> &str {
    item_text.split('{').next().unwrap_or(item_text)
}

/// Подпись в одну строку: пробелы схлопнуты, переносы списка параметров убраны.
fn normalize(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .replace("( ", "(")
        .replace(" )", ")")
        .replace(",)", ")")
        .trim()
        .to_string()
}

/// Текст комментариев `///` без самих знаков.
fn documentation_text(comments: &str) -> String {
    comments
        .lines()
        .map(|line| {
            let line = line.trim_start();
            let line = line.strip_prefix("///").unwrap_or(line);
            line.strip_prefix(' ').unwrap_or(line)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Комментарии `///` в строках прямо над местом `offset` (у полей и вариантов).
fn documentation_above(text: &str, offset: usize) -> String {
    let line_start = text[..offset].rfind('\n').map_or(0, |at| at + 1);
    let mut lines: Vec<&str> = Vec::new();
    for line in text[..line_start].lines().rev() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("///") {
            lines.push(trimmed);
        } else {
            break;
        }
    }
    lines.reverse();
    documentation_text(&lines.join("\n"))
}

// ----- HTML -----

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Описание: абзацы, блоки кода ```` ``` ````, `код` в строке.
fn render_documentation_text(text: &str) -> String {
    let mut html = String::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut code: Option<Vec<&str>> = None;
    let flush = |paragraph: &mut Vec<&str>, html: &mut String| {
        if !paragraph.is_empty() {
            html.push_str("<p>");
            html.push_str(&inline_code(&paragraph.join(" ")));
            html.push_str("</p>");
            paragraph.clear();
        }
    };
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            match code.take() {
                Some(lines) => {
                    html.push_str("<pre class=\"example\">");
                    html.push_str(&escape(&lines.join("\n")));
                    html.push_str("</pre>");
                }
                None => {
                    flush(&mut paragraph, &mut html);
                    code = Some(Vec::new());
                }
            }
            continue;
        }
        if let Some(lines) = &mut code {
            lines.push(line);
        } else if line.trim().is_empty() {
            flush(&mut paragraph, &mut html);
        } else {
            paragraph.push(line.trim());
        }
    }
    if let Some(lines) = code {
        html.push_str("<pre class=\"example\">");
        html.push_str(&escape(&lines.join("\n")));
        html.push_str("</pre>");
    }
    flush(&mut paragraph, &mut html);
    html
}

/// `код` → `<code>`.
fn inline_code(text: &str) -> String {
    let escaped = escape(text);
    let mut result = String::new();
    for (index, part) in escaped.split('`').enumerate() {
        if index % 2 == 1 {
            result.push_str("<code>");
            result.push_str(part);
            result.push_str("</code>");
        } else {
            result.push_str(part);
        }
    }
    result
}

fn anchor(module: &str, name: &str) -> String {
    format!("{module}.{name}")
}

fn render_page(modules: &BTreeMap<String, Vec<Entry>>, title: &str) -> String {
    let mut navigation = String::new();
    let mut content = String::new();
    let mut total = 0;
    for (module, entries) in modules {
        navigation.push_str(&format!(
            "<details open><summary>{}</summary><ul>",
            escape(module)
        ));
        content.push_str(&format!(
            "<section class=\"module\" id=\"{0}\"><h2>{0}</h2>",
            escape(module)
        ));
        for entry in entries {
            total += 1;
            let id = escape(&anchor(module, &entry.name));
            navigation.push_str(&format!(
                "<li data-name=\"{}\"><a href=\"#{id}\"><span class=\"kind\">{}</span> {}</a></li>",
                escape(&entry.name.to_lowercase()),
                entry.kind,
                escape(&entry.name)
            ));
            content.push_str(&format!(
                "<article class=\"entry\" id=\"{id}\" data-name=\"{}\"><h3><span class=\"kind\">{}</span> {}</h3><pre class=\"signature\">{}</pre>{}",
                escape(&entry.name.to_lowercase()),
                entry.kind,
                escape(&entry.name),
                escape(&entry.signature),
                render_documentation_text(&entry.documentation)
            ));
            if !entry.members.is_empty() {
                content.push_str("<dl class=\"members\">");
                for member in &entry.members {
                    content.push_str(&format!(
                        "<dt><code>{}</code></dt><dd>{}</dd>",
                        escape(&member.signature),
                        render_documentation_text(&member.documentation)
                    ));
                }
                content.push_str("</dl>");
            }
            content.push_str("</article>");
        }
        navigation.push_str("</ul></details>");
        content.push_str("</section>");
    }
    format!(
        r#"<!doctype html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<style>
:root {{
  --background: #fbfaf8; --surface: #ffffff; --text: #1d1d1f; --muted: #6b6b70;
  --line: #e4e2dd; --accent: #2f5bd3; --code: #f2f0eb;
}}
@media (prefers-color-scheme: dark) {{
  :root {{
    --background: #16171a; --surface: #1d1f23; --text: #e8e8ea; --muted: #9a9ba2;
    --line: #2d3036; --accent: #8fb0ff; --code: #26292f;
  }}
}}
* {{ box-sizing: border-box; }}
body {{ margin: 0; background: var(--background); color: var(--text);
  font: 15px/1.55 system-ui, -apple-system, "Segoe UI", sans-serif; }}
.layout {{ display: grid; grid-template-columns: 280px 1fr; min-height: 100vh; }}
nav {{ position: sticky; top: 0; height: 100vh; overflow: auto; padding: 20px 16px;
  border-right: 1px solid var(--line); background: var(--surface); }}
nav h1 {{ font-size: 17px; margin: 0 0 12px; }}
nav input {{ width: 100%; padding: 8px 10px; border: 1px solid var(--line); border-radius: 8px;
  background: var(--background); color: var(--text); font: inherit; margin-bottom: 12px; }}
nav summary {{ cursor: pointer; font-weight: 600; margin: 8px 0 4px; }}
nav ul {{ list-style: none; margin: 0; padding: 0 0 0 4px; }}
nav li a {{ display: block; padding: 2px 6px; border-radius: 6px; color: var(--text);
  text-decoration: none; font-size: 14px; }}
nav li a:hover {{ background: var(--code); }}
main {{ padding: 28px 40px 80px; max-width: 980px; }}
.summary {{ color: var(--muted); margin: 0 0 24px; }}
h2 {{ font-size: 22px; margin: 36px 0 12px; padding-bottom: 6px; border-bottom: 1px solid var(--line); }}
h3 {{ font-size: 17px; margin: 0 0 8px; }}
.kind {{ color: var(--muted); font-weight: 400; font-size: 0.85em; }}
.entry {{ background: var(--surface); border: 1px solid var(--line); border-radius: 10px;
  padding: 16px 18px; margin: 12px 0; }}
pre, code {{ font-family: ui-monospace, "Cascadia Code", Menlo, Consolas, monospace; font-size: 13.5px; }}
pre {{ background: var(--code); padding: 10px 12px; border-radius: 8px; overflow-x: auto; margin: 8px 0; }}
pre.signature {{ white-space: pre-wrap; }}
code {{ background: var(--code); padding: 1px 4px; border-radius: 4px; }}
pre code {{ background: none; padding: 0; }}
p {{ margin: 8px 0; }}
dl.members {{ margin: 12px 0 0; border-top: 1px solid var(--line); padding-top: 8px; }}
dl.members dt {{ margin-top: 8px; }}
dl.members dt code {{ background: none; padding: 0; font-weight: 600; }}
dl.members dd {{ margin: 2px 0 0 16px; color: var(--muted); }}
dl.members dd p {{ margin: 2px 0; }}
.hidden {{ display: none; }}
@media (max-width: 760px) {{
  .layout {{ grid-template-columns: 1fr; }}
  nav {{ position: static; height: auto; border-right: none; border-bottom: 1px solid var(--line); }}
  main {{ padding: 20px 16px 60px; }}
}}
</style>
</head>
<body>
<div class="layout">
<nav>
<h1>{title}</h1>
<input id="search" type="search" placeholder="Поиск по имени" autocomplete="off">
{navigation}
</nav>
<main>
<p class="summary">{total} открытых объявлений в {module_count} модулях. Создано командой <code>flick doc</code>.</p>
{content}
</main>
</div>
<script>
const search = document.getElementById("search");
search.addEventListener("input", () => {{
  const wanted = search.value.trim().toLowerCase();
  for (const element of document.querySelectorAll("[data-name]")) {{
    element.classList.toggle("hidden", wanted !== "" && !element.dataset.name.includes(wanted));
  }}
  // Модули без найденного — тоже скрыть (и в списке, и на странице).
  for (const group of document.querySelectorAll("nav details, section.module")) {{
    const shown = group.querySelector("[data-name]:not(.hidden)");
    group.classList.toggle("hidden", shown === null);
  }}
}});
</script>
</body>
</html>
"#,
        title = escape(title),
        module_count = modules.len(),
    )
}
