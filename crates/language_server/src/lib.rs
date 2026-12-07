//! Сервер языка для редакторов (протокол Language Server Protocol): `flick lsp`.
//!
//! Редактор (VS Code и другие) запускает `flick lsp` и говорит с ним через стандартные ввод
//! и вывод. Сервер умеет:
//! - сообщения компилятора прямо в тексте — после каждой правки (программа — папка файла);
//! - тип выражения под курсором;
//! - переход к объявлению имени — и в файлы стандартной библиотеки: её тексты встроены в
//!   компилятор, поэтому сервер кладёт их копию во временную папку и открывает оттуда;
//! - приведение файла к одному виду (`flick format`).

mod completion;
pub mod json;
mod outline;
mod positions;
mod protocol;
mod references;

use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use diagnostics::Severity;
use program_checking::CheckedProgram;
use source_files::{FileId, SourceFile};

pub use json::{Json, parse as parse_json};
use positions::{offset_of, position_of};
use protocol::{read_message, write_message};

/// Проверенная программа одной папки: её файлы и итог проверки.
pub(crate) struct Analysis {
    source_files: Vec<SourceFile>,
    checked: CheckedProgram,
    /// Счёт памяти регионов (`flick memory`): считается при первой просьбе подсказок —
    /// перевод в IR дороже проверки.
    regions: std::cell::OnceCell<Vec<optimization::RegionReport>>,
}

impl Analysis {
    fn new(source_files: Vec<SourceFile>, checked: CheckedProgram) -> Analysis {
        Analysis {
            source_files,
            checked,
            regions: std::cell::OnceCell::new(),
        }
    }

    /// Регионы программы и сколько памяти им нужно; пусто, если в программе ошибки.
    pub(crate) fn region_reports(&self) -> &[optimization::RegionReport] {
        self.regions.get_or_init(|| {
            if self.checked.has_errors() {
                return Vec::new();
            }
            let files = program_checking::program_files(&self.source_files, &self.checked.parsed);
            let lowered =
                lowering::lower_program(&files, &self.checked.program, &self.checked.typed);
            let mut module = lowered.module;
            optimization::optimize_module_without_inlining(&mut module);
            optimization::region_reports(&module)
        })
    }
}

struct Server {
    /// Открытые в редакторе файлы: путь → текст (может ещё не быть сохранён).
    documents: HashMap<PathBuf, String>,
    /// Последняя проверка каждой папки-программы.
    analyses: HashMap<PathBuf, Rc<Analysis>>,
    /// Последняя проверка каждого файла, когда он разбирался без ошибок: по ней —
    /// подсказки при наборе (недописанный текст разобрать нельзя).
    parsed_analyses: HashMap<PathBuf, Rc<Analysis>>,
    /// Файлы, о которых редактору уже сообщали (чтобы стереть исправленное).
    published: HashSet<PathBuf>,
    /// Куда кладутся копии файлов стандартной библиотеки для перехода к объявлениям.
    library_folder: PathBuf,
    is_shutting_down: bool,
}

/// Папка копий библиотеки: своя для каждой версии текстов (по их отпечатку), поэтому
/// разные версии `flick` не мешают друг другу, а копия одной версии не меняется.
fn default_library_folder() -> PathBuf {
    // FNV-1a по именам и текстам.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for file in standard_library::FILES {
        for byte in file.name.bytes().chain(file.text.bytes()) {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    std::env::temp_dir().join(format!("flick-standard-{hash:016x}"))
}

/// Обслуживает редактор, пока тот не закончит (`exit`) или не закроет поток.
pub fn serve(input: &mut impl BufRead, output: &mut impl Write) -> io::Result<()> {
    let mut server = Server {
        documents: HashMap::new(),
        analyses: HashMap::new(),
        parsed_analyses: HashMap::new(),
        published: HashSet::new(),
        library_folder: default_library_folder(),
        is_shutting_down: false,
    };
    while let Some(text) = read_message(input)? {
        let Ok(message) = json::parse(&text) else {
            continue;
        };
        let method = message.get("method").and_then(Json::as_text).unwrap_or("");
        if method == "exit" {
            return Ok(());
        }
        let replies = server.handle(method, &message);
        for reply in replies {
            write_message(output, &reply)?;
        }
    }
    Ok(())
}

impl Server {
    /// Ответ на запрос и уведомления, которые нужно отправить.
    fn handle(&mut self, method: &str, message: &Json) -> Vec<Json> {
        let id = message.get("id").cloned();
        let params = message.get("params").cloned().unwrap_or(Json::Null);
        let mut replies = Vec::new();
        let result = match method {
            "initialize" => Some(Ok(Json::object(vec![
                (
                    "capabilities",
                    Json::object(vec![
                        // Редактор присылает весь текст файла при каждой правке.
                        ("textDocumentSync", Json::number(1)),
                        ("hoverProvider", Json::Boolean(true)),
                        (
                            "completionProvider",
                            Json::object(vec![(
                                "triggerCharacters",
                                Json::Array(vec![Json::text(".")]),
                            )]),
                        ),
                        ("definitionProvider", Json::Boolean(true)),
                        ("referencesProvider", Json::Boolean(true)),
                        (
                            "signatureHelpProvider",
                            Json::object(vec![(
                                "triggerCharacters",
                                Json::Array(vec![Json::text("("), Json::text(",")]),
                            )]),
                        ),
                        ("renameProvider", Json::Boolean(true)),
                        ("codeActionProvider", Json::Boolean(true)),
                        ("documentFormattingProvider", Json::Boolean(true)),
                        ("documentSymbolProvider", Json::Boolean(true)),
                        ("inlayHintProvider", Json::Boolean(true)),
                    ]),
                ),
                (
                    "serverInfo",
                    Json::object(vec![("name", Json::text("flick"))]),
                ),
            ]))),
            "shutdown" => {
                self.is_shutting_down = true;
                Some(Ok(Json::Null))
            }
            "textDocument/didOpen" => {
                if let (Some(path), Some(text)) = (
                    params
                        .at(&["textDocument", "uri"])
                        .and_then(Json::as_text)
                        .and_then(path_of_uri),
                    params.at(&["textDocument", "text"]).and_then(Json::as_text),
                ) {
                    self.documents.insert(path.clone(), text.to_string());
                    replies.extend(self.analyze(&path));
                }
                None
            }
            "textDocument/didChange" => {
                let path = params
                    .at(&["textDocument", "uri"])
                    .and_then(Json::as_text)
                    .and_then(path_of_uri);
                // Полный текст: последнее изменение в списке.
                let text = match params.get("contentChanges") {
                    Some(Json::Array(changes)) => changes
                        .last()
                        .and_then(|change| change.get("text"))
                        .and_then(Json::as_text),
                    _ => None,
                };
                if let (Some(path), Some(text)) = (path, text) {
                    self.documents.insert(path.clone(), text.to_string());
                    replies.extend(self.analyze(&path));
                }
                None
            }
            "textDocument/didSave" => {
                if let Some(path) = params
                    .at(&["textDocument", "uri"])
                    .and_then(Json::as_text)
                    .and_then(path_of_uri)
                {
                    replies.extend(self.analyze(&path));
                }
                None
            }
            "textDocument/didClose" => {
                if let Some(path) = params
                    .at(&["textDocument", "uri"])
                    .and_then(Json::as_text)
                    .and_then(path_of_uri)
                {
                    self.documents.remove(&path);
                }
                None
            }
            "textDocument/hover" => Some(Ok(self.hover(&params).unwrap_or(Json::Null))),
            "textDocument/completion" => Some(Ok(self.completion(&params))),
            "textDocument/signatureHelp" => {
                Some(Ok(self.signature_help(&params).unwrap_or(Json::Null)))
            }
            "textDocument/definition" => Some(Ok(self.definition(&params).unwrap_or(Json::Null))),
            "textDocument/formatting" => Some(self.formatting(&params)),
            "textDocument/references" => Some(Ok(self
                .references(&params)
                .unwrap_or(Json::Array(Vec::new())))),
            "textDocument/rename" => Some(self.rename(&params)),
            "textDocument/codeAction" => Some(Ok(self.code_actions(&params))),
            "textDocument/documentSymbol" => Some(Ok(self
                .document_symbols(&params)
                .unwrap_or(Json::Array(Vec::new())))),
            "textDocument/inlayHint" => Some(Ok(self
                .inlay_hints(&params)
                .unwrap_or(Json::Array(Vec::new())))),
            _ if id.is_some() => Some(Err((-32601, format!("`{method}` is not supported")))),
            _ => None,
        };
        if let (Some(id), Some(result)) = (id, result) {
            let mut fields = vec![("jsonrpc", Json::text("2.0")), ("id", id)];
            match result {
                Ok(value) => fields.push(("result", value)),
                Err((code, message)) => fields.push((
                    "error",
                    Json::object(vec![
                        ("code", Json::Number(f64::from(code))),
                        ("message", Json::text(message)),
                    ]),
                )),
            }
            replies.insert(0, Json::object(fields));
        }
        let _ = self.is_shutting_down;
        replies
    }

    /// Проверяет программу файла (его папку) и сообщает редактору итог по каждому файлу.
    fn analyze(&mut self, path: &Path) -> Vec<Json> {
        if path.starts_with(&self.library_folder) {
            self.analyze_library();
            return Vec::new();
        }
        let Some(root) = path.parent().map(Path::to_path_buf) else {
            return Vec::new();
        };
        let mut paths = collect_source_paths(&root);
        if !paths.contains(&path.to_path_buf()) {
            paths.push(path.to_path_buf());
        }
        let mut source_files = Vec::new();
        for file_path in &paths {
            let text = match self.documents.get(file_path) {
                Some(text) => text.clone(),
                None => match std::fs::read_to_string(file_path) {
                    Ok(text) => text,
                    Err(_) => continue,
                },
            };
            source_files.push(SourceFile::new(file_path.display().to_string(), text));
        }
        let user_file_count = source_files.len();
        program_checking::add_standard_library(&mut source_files);
        let checked = program_checking::check_program(&source_files);
        let mut notifications = Vec::new();
        let mut reported = HashSet::new();
        for (index, source_file) in source_files.iter().enumerate().take(user_file_count) {
            let file_path = PathBuf::from(source_file.name());
            let diagnostics: Vec<Json> = checked.diagnostics[index]
                .iter()
                .map(|diagnostic| {
                    let mut message = diagnostic.message.clone();
                    if let Some(help) = &diagnostic.help {
                        message.push_str("\nhelp: ");
                        message.push_str(help);
                    }
                    Json::object(vec![
                        (
                            "range",
                            range_of(
                                source_file.text(),
                                diagnostic.span.start,
                                diagnostic.span.end,
                            ),
                        ),
                        (
                            "severity",
                            Json::number(match diagnostic.severity {
                                Severity::Error => 1,
                                Severity::Warning => 2,
                            }),
                        ),
                        ("code", Json::text(diagnostic.code.name())),
                        ("source", Json::text("flick")),
                        ("message", Json::text(message)),
                    ])
                })
                .collect();
            notifications.push(publish(&file_path, diagnostics));
            reported.insert(file_path);
        }
        // Файлы этой папки, о которых сообщали раньше, а теперь их нет: стереть.
        for old in self.published.iter() {
            if old.parent() == Some(root.as_path()) && !reported.contains(old) {
                notifications.push(publish(old, Vec::new()));
            }
        }
        self.published
            .retain(|old| old.parent() != Some(root.as_path()));
        self.published.extend(reported);
        let analysis = Rc::new(Analysis::new(source_files, checked));
        // Файл, который сейчас правят, разобрался без ошибок: запомнить для подсказок.
        let name = path.display().to_string();
        if let Some(index) = analysis
            .source_files
            .iter()
            .position(|file| file.name() == name)
            && !diagnostics::has_errors(&analysis.checked.parsed[index].diagnostics)
        {
            self.parsed_analyses
                .insert(path.to_path_buf(), Rc::clone(&analysis));
        }
        self.analyses.insert(root, analysis);
        notifications
    }

    /// Открыт файл из копии библиотеки: проверяется сама библиотека (под настоящими путями
    /// копий), чтобы и в ней работали подсказки и переходы. Сообщений нет — библиотека
    /// проверена при сборке компилятора, а править копию незачем.
    fn analyze_library(&mut self) {
        let source_files: Vec<SourceFile> = standard_library::FILES
            .iter()
            .map(|file| {
                let path = self.library_path(file.name).unwrap_or_default();
                SourceFile::new(path.display().to_string(), file.text)
            })
            .collect();
        let checked = program_checking::check_program(&source_files);
        let analysis = Rc::new(Analysis::new(source_files, checked));
        for source_file in &analysis.source_files {
            let path = PathBuf::from(source_file.name());
            if let Some(folder) = path.parent() {
                self.analyses
                    .insert(folder.to_path_buf(), Rc::clone(&analysis));
            }
            self.parsed_analyses.insert(path, Rc::clone(&analysis));
        }
    }

    /// Путь копии файла библиотеки (`<standard>/collections/hash_map.flick`); копия
    /// создаётся при первом обращении. `None` — это не файл библиотеки.
    fn library_path(&self, name: &str) -> Option<PathBuf> {
        let relative = name.strip_prefix("<standard>/")?;
        // По частям: в Windows путь получает свои `\` (с ним сверяются пути от редактора).
        let path = relative
            .split('/')
            .fold(self.library_folder.clone(), |path, part| path.join(part));
        if !path.exists() {
            let text = standard_library::FILES
                .iter()
                .find(|file| file.name == name)?
                .text;
            std::fs::create_dir_all(path.parent()?).ok()?;
            // Сначала во временный файл рядом, затем переименование: два сервера сразу не
            // оставят половину текста.
            let partial = path.with_extension(format!("partial-{}", std::process::id()));
            std::fs::write(&partial, text).ok()?;
            std::fs::rename(&partial, &path).ok()?;
        }
        Some(path)
    }

    /// Место в файле для редактора: файлы программы — как есть, файлы библиотеки — копии.
    fn location_json(&self, analysis: &Analysis, place: name_resolution::Location) -> Option<Json> {
        let source_file = analysis.source_files.get(place.file.0)?;
        let path = match self.library_path(source_file.name()) {
            Some(path) => path,
            None => PathBuf::from(source_file.name()),
        };
        if !path.is_absolute() {
            return None;
        }
        Some(Json::object(vec![
            ("uri", Json::text(uri_of_path(&path))),
            (
                "range",
                range_of(source_file.text(), place.span.start, place.span.end),
            ),
        ]))
    }

    /// Подпись функции, аргументы которой сейчас пишут, и номер текущего аргумента.
    fn signature_help(&self, params: &Json) -> Option<Json> {
        let path = params
            .at(&["textDocument", "uri"])
            .and_then(Json::as_text)
            .and_then(path_of_uri)?;
        let line = params.at(&["position", "line"]).and_then(Json::as_index)?;
        let character = params
            .at(&["position", "character"])
            .and_then(Json::as_index)?;
        let analysis = self.parsed_analyses.get(&path)?;
        let text = match self.documents.get(&path) {
            Some(text) => text.clone(),
            None => std::fs::read_to_string(&path).ok()?,
        };
        let name = path.display().to_string();
        let index = analysis
            .source_files
            .iter()
            .position(|file| file.name() == name)?;
        let offset = offset_of(&text, line, character);
        let parsed_offset = map_offset(analysis.source_files[index].text(), &text, offset);
        completion::signature_help(analysis, FileId(index), &text[..offset], parsed_offset)
    }

    /// Подсказки при наборе: имена в области видимости или, после `.`, поля и методы.
    fn completion(&self, params: &Json) -> Json {
        let empty = Json::Array(Vec::new());
        let Some(path) = params
            .at(&["textDocument", "uri"])
            .and_then(Json::as_text)
            .and_then(path_of_uri)
        else {
            return empty;
        };
        let (Some(line), Some(character)) = (
            params.at(&["position", "line"]).and_then(Json::as_index),
            params
                .at(&["position", "character"])
                .and_then(Json::as_index),
        ) else {
            return empty;
        };
        let Some(analysis) = self.parsed_analyses.get(&path) else {
            return empty;
        };
        let text = match self.documents.get(&path) {
            Some(text) => text.clone(),
            None => std::fs::read_to_string(&path).unwrap_or_default(),
        };
        let name = path.display().to_string();
        let Some(index) = analysis
            .source_files
            .iter()
            .position(|file| file.name() == name)
        else {
            return empty;
        };
        let offset = offset_of(&text, line, character);
        let parsed_offset = map_offset(analysis.source_files[index].text(), &text, offset);
        Json::Array(completion::items(
            analysis,
            FileId(index),
            &text[..offset],
            parsed_offset,
        ))
    }

    /// Проверка, где лежит файл, номер файла и смещение курсора.
    fn locate(&self, params: &Json) -> Option<(&Analysis, FileId, usize)> {
        let path = params
            .at(&["textDocument", "uri"])
            .and_then(Json::as_text)
            .and_then(path_of_uri)?;
        let line = params.at(&["position", "line"]).and_then(Json::as_index)?;
        let character = params
            .at(&["position", "character"])
            .and_then(Json::as_index)?;
        let analysis: &Analysis = self.analyses.get(path.parent()?)?;
        let name = path.display().to_string();
        let index = analysis
            .source_files
            .iter()
            .position(|file| file.name() == name)?;
        let offset = offset_of(analysis.source_files[index].text(), line, character);
        Some((analysis, FileId(index), offset))
    }

    /// Проверка папки файла и номер файла в ней — если проверен именно тот текст, что
    /// открыт в редакторе (иначе места в проверке уже не совпадают с текстом).
    fn current_file(&self, params: &Json) -> Option<(&Analysis, FileId, String)> {
        let uri = params
            .at(&["textDocument", "uri"])
            .and_then(Json::as_text)?;
        let path = path_of_uri(uri)?;
        let analysis: &Analysis = self.analyses.get(path.parent()?)?;
        let name = path.display().to_string();
        let index = analysis
            .source_files
            .iter()
            .position(|file| file.name() == name)?;
        if let Some(open) = self.documents.get(&path)
            && open != analysis.source_files[index].text()
        {
            return None;
        }
        Some((analysis, FileId(index), uri.to_string()))
    }

    /// Оглавление файла.
    fn document_symbols(&self, params: &Json) -> Option<Json> {
        let (analysis, file, uri) = self.current_file(params)?;
        Some(outline::document_symbols(analysis, file, &uri))
    }

    /// Типы переменных в видимых строках.
    fn inlay_hints(&self, params: &Json) -> Option<Json> {
        let (analysis, file, _) = self.current_file(params)?;
        let first_line = params
            .at(&["range", "start", "line"])
            .and_then(Json::as_index)
            .unwrap_or(0);
        let last_line = params
            .at(&["range", "end", "line"])
            .and_then(Json::as_index)
            .unwrap_or(usize::MAX);
        Some(outline::inlay_hints(analysis, file, first_line, last_line))
    }

    /// Под курсором имя функции, типа, поля, константы: его подпись и описание `///`
    /// (из любого файла программы или библиотеки). Иначе — тип выражения.
    fn hover(&self, params: &Json) -> Option<Json> {
        let (analysis, file, offset) = self.locate(params)?;
        if let Some(target) = references::target_at(analysis, file, offset)
            && let Some(declaration) = references::declaration(analysis, &target)
            && is_documented_kind(analysis, &target)
            && let Some(source_file) = analysis.source_files.get(declaration.file.0)
        {
            let (signature, documentation) =
                outline::declaration_summary(source_file.text(), declaration.span.start);
            let mut value = format!("```flick\n{signature}\n```");
            if !documentation.is_empty() {
                value.push_str("\n\n");
                value.push_str(&documentation);
            }
            return Some(Json::object(vec![(
                "contents",
                Json::object(vec![
                    ("kind", Json::text("markdown")),
                    ("value", Json::text(value)),
                ]),
            )]));
        }
        self.expression_hover(analysis, file, offset)
    }

    /// Тип выражения под курсором (самого короткого, которое его накрывает).
    fn expression_hover(&self, analysis: &Analysis, file: FileId, offset: usize) -> Option<Json> {
        let typed = &analysis.checked.typed;
        let program = &analysis.checked.program;
        let (location, value_type) = typed
            .expression_types
            .iter()
            .filter(|(location, _)| {
                location.file == file
                    && location.span.start <= offset
                    && offset <= location.span.end
            })
            .min_by_key(|(location, _)| location.span.len())?;
        let source_file = &analysis.source_files[file.0];
        let text: String = source_file
            .slice(location.span)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let shown: String = if text.chars().count() > 60 {
            format!("{}...", text.chars().take(57).collect::<String>())
        } else {
            text
        };
        let description = typed.describe_type(program, value_type);
        Some(Json::object(vec![
            (
                "contents",
                Json::object(vec![
                    ("kind", Json::text("markdown")),
                    (
                        "value",
                        Json::text(format!("```flick\n{shown} : {description}\n```")),
                    ),
                ]),
            ),
            (
                "range",
                range_of(source_file.text(), location.span.start, location.span.end),
            ),
        ]))
    }

    /// Где объявлено имя под курсором.
    fn definition(&self, params: &Json) -> Option<Json> {
        let (analysis, file, offset) = self.locate(params)?;
        let target = references::target_at(analysis, file, offset)?;
        self.location_json(analysis, references::declaration(analysis, &target)?)
    }

    /// Все места имени под курсором в файлах программы.
    fn references(&self, params: &Json) -> Option<Json> {
        let (analysis, file, offset) = self.locate(params)?;
        let target = references::target_at(analysis, file, offset)?;
        Some(Json::Array(
            references::occurrences(analysis, &target)
                .into_iter()
                .filter_map(|place| self.location_json(analysis, place))
                .collect(),
        ))
    }

    /// Новое имя во всех местах. Встроенные имена и имена библиотеки не меняются.
    /// «Быстрые исправления»: готовые правки сообщений под выбранным местом —
    /// те же, что применяет `flick fix` (стиль имён, `import`, эффекты, `;`…).
    fn code_actions(&self, params: &Json) -> Json {
        let empty = Json::Array(Vec::new());
        let Some((analysis, file, _)) = self.current_file(params) else {
            return empty;
        };
        let text = analysis.source_files[file.0].text();
        let (Some(start_line), Some(start_character), Some(end_line), Some(end_character)) = (
            params
                .at(&["range", "start", "line"])
                .and_then(Json::as_index),
            params
                .at(&["range", "start", "character"])
                .and_then(Json::as_index),
            params
                .at(&["range", "end", "line"])
                .and_then(Json::as_index),
            params
                .at(&["range", "end", "character"])
                .and_then(Json::as_index),
        ) else {
            return empty;
        };
        let start = offset_of(text, start_line, start_character);
        let end = offset_of(text, end_line, end_character);
        let mut actions = Vec::new();
        for diagnostic in &analysis.checked.diagnostics[file.0] {
            if diagnostic.span.start > end || diagnostic.span.end < start {
                continue;
            }
            for fix in &diagnostic.fixes {
                let mut changes: Vec<(String, Vec<Json>)> = Vec::new();
                let mut complete = true;
                for edit in &fix.edits {
                    let name = edit
                        .file
                        .as_deref()
                        .unwrap_or(analysis.source_files[file.0].name());
                    let Some(target) = analysis
                        .source_files
                        .iter()
                        .position(|source_file| source_file.name() == name)
                    else {
                        complete = false;
                        break;
                    };
                    let path = PathBuf::from(name);
                    if !path.is_absolute() || path.starts_with(&self.library_folder) {
                        complete = false;
                        break;
                    }
                    let uri = uri_of_path(&path);
                    let replacement = Json::object(vec![
                        (
                            "range",
                            range_of(
                                analysis.source_files[target].text(),
                                edit.span.start,
                                edit.span.end,
                            ),
                        ),
                        ("newText", Json::text(edit.replacement.clone())),
                    ]);
                    match changes.iter_mut().find(|(existing, _)| *existing == uri) {
                        Some((_, edits)) => edits.push(replacement),
                        None => changes.push((uri, vec![replacement])),
                    }
                }
                if !complete || changes.is_empty() {
                    continue;
                }
                let fields: Vec<(&str, Json)> = changes
                    .iter()
                    .map(|(uri, edits)| (uri.as_str(), Json::Array(edits.clone())))
                    .collect();
                actions.push(Json::object(vec![
                    ("title", Json::text(fix.description.clone())),
                    ("kind", Json::text("quickfix")),
                    (
                        "edit",
                        Json::object(vec![("changes", Json::object(fields))]),
                    ),
                ]));
            }
        }
        Json::Array(actions)
    }

    fn rename(&self, params: &Json) -> Result<Json, (i32, String)> {
        let invalid = |message: &str| (-32602, message.to_string());
        let new_name = params
            .get("newName")
            .and_then(Json::as_text)
            .ok_or_else(|| invalid("no new name"))?;
        let is_name = new_name
            .chars()
            .next()
            .is_some_and(|first| first.is_alphabetic() || first == '_')
            && new_name
                .chars()
                .all(|character| character.is_alphanumeric() || character == '_');
        if !is_name || completion::is_keyword(new_name) {
            return Err(invalid(&format!("`{new_name}` is not a name")));
        }
        let (analysis, file, offset) = self
            .locate(params)
            .ok_or_else(|| invalid("nothing to rename here"))?;
        let target = references::target_at(analysis, file, offset)
            .ok_or_else(|| invalid("nothing to rename here"))?;
        let declared_in_program =
            references::declaration(analysis, &target).is_some_and(|location| {
                let path = PathBuf::from(analysis.source_files[location.file.0].name());
                path.is_absolute() && !path.starts_with(&self.library_folder)
            });
        if !declared_in_program {
            return Err(invalid(&format!(
                "`{}` is built in or comes from the standard library",
                references::name_of(analysis, &target)
            )));
        }
        let mut changes: Vec<(String, Json)> = Vec::new();
        for place in references::occurrences(analysis, &target) {
            let source_file = &analysis.source_files[place.file.0];
            let path = PathBuf::from(source_file.name());
            if !path.is_absolute() || path.starts_with(&self.library_folder) {
                continue;
            }
            let uri = uri_of_path(&path);
            let edit = Json::object(vec![
                (
                    "range",
                    range_of(source_file.text(), place.span.start, place.span.end),
                ),
                ("newText", Json::text(new_name)),
            ]);
            match changes.iter_mut().find(|(known, _)| *known == uri) {
                Some((_, Json::Array(edits))) => edits.push(edit),
                _ => changes.push((uri, Json::Array(vec![edit]))),
            }
        }
        Ok(Json::object(vec![("changes", Json::Object(changes))]))
    }

    /// Весь файл в одном виде — одна правка на весь текст.
    fn formatting(&self, params: &Json) -> Result<Json, (i32, String)> {
        let path = params
            .at(&["textDocument", "uri"])
            .and_then(Json::as_text)
            .and_then(path_of_uri)
            .ok_or((-32602, "a document without a path".to_string()))?;
        let text = match self.documents.get(&path) {
            Some(text) => text.clone(),
            None => std::fs::read_to_string(&path).map_err(|error| (-32603, error.to_string()))?,
        };
        // С ошибками разбора файл не трогается (как у `flick format`).
        let Ok(formatted) = formatter::format_source(&path.display().to_string(), &text) else {
            return Ok(Json::Array(Vec::new()));
        };
        if formatted == text {
            return Ok(Json::Array(Vec::new()));
        }
        Ok(Json::Array(vec![Json::object(vec![
            ("range", range_of(&text, 0, text.len())),
            ("newText", Json::text(formatted)),
        ])]))
    }
}

/// Место `offset` нового текста в старом. Строки сопоставляются: одинаковые начало и
/// конец файла, а между ними — общие строки (наибольшая общая подпоследовательность).
/// На неизменённой строке место то же; на изменённой — начало соответствующей старой
/// строки плюс общее начало строк (там, где сейчас пишут).
fn map_offset(old: &str, new: &str, offset: usize) -> usize {
    let old_lines: Vec<&str> = old.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = new.split_inclusive('\n').collect();
    let starts = |lines: &[&str]| -> Vec<usize> {
        let mut position = 0;
        lines
            .iter()
            .map(|line| {
                let start = position;
                position += line.len();
                start
            })
            .collect()
    };
    let old_starts = starts(&old_lines);
    let new_starts = starts(&new_lines);
    // Строка курсора и место в ней.
    let line = new_starts
        .iter()
        .rposition(|start| *start <= offset)
        .unwrap_or(0);
    let column = offset - new_starts.get(line).copied().unwrap_or(0);
    let cursor_line = new_lines.get(line).copied().unwrap_or("");

    let prefix = old_lines
        .iter()
        .zip(&new_lines)
        .take_while(|(left, right)| left == right)
        .count();
    let suffix = old_lines
        .iter()
        .rev()
        .zip(new_lines.iter().rev())
        .take_while(|(left, right)| left == right)
        .count()
        .min(old_lines.len() - prefix)
        .min(new_lines.len() - prefix);
    // Старая строка, соответствующая строке курсора, и одинакова ли она.
    let (old_line, same) = if line < prefix {
        (line, true)
    } else if line >= new_lines.len() - suffix {
        (old_lines.len() - (new_lines.len() - line), true)
    } else {
        let changed_old = &old_lines[prefix..old_lines.len() - suffix];
        let changed_new = &new_lines[prefix..new_lines.len() - suffix];
        match common_lines(changed_old, changed_new) {
            Some(matches) => {
                let index = line - prefix;
                match matches[index] {
                    Some(found) => (prefix + found, true),
                    // Новая строка: после последней общей строки выше курсора.
                    None => (
                        prefix
                            + matches[..index]
                                .iter()
                                .rev()
                                .find_map(|found| found.map(|found| found + 1))
                                .unwrap_or(0),
                        false,
                    ),
                }
            }
            None => (prefix, false),
        }
    };
    let Some(old_text) = old_lines.get(old_line) else {
        return old.len();
    };
    let column = if same {
        column
    } else {
        // Общее начало новой и старой строки — до него место точное.
        old_text
            .bytes()
            .zip(cursor_line.bytes())
            .take_while(|(left, right)| left == right)
            .count()
            .min(column)
    };
    let mut mapped = (old_starts[old_line] + column).min(old.len());
    while !old.is_char_boundary(mapped) {
        mapped -= 1;
    }
    mapped
}

/// Для каждой строки `new` — номер такой же строки `old` в наибольшей общей
/// подпоследовательности. `None`, если частей слишком много для быстрого ответа.
fn common_lines(old: &[&str], new: &[&str]) -> Option<Vec<Option<usize>>> {
    if old.len().saturating_mul(new.len()) > 4_000_000 {
        return None;
    }
    let width = new.len() + 1;
    // `lengths[i * width + j]` — длина общей части `old[i..]` и `new[j..]`.
    let mut lengths = vec![0u32; (old.len() + 1) * width];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            lengths[i * width + j] = if old[i] == new[j] {
                lengths[(i + 1) * width + j + 1] + 1
            } else {
                lengths[(i + 1) * width + j].max(lengths[i * width + j + 1])
            };
        }
    }
    let mut matches = vec![None; new.len()];
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        if old[i] == new[j] {
            matches[j] = Some(i);
            i += 1;
            j += 1;
        } else if lengths[(i + 1) * width + j] >= lengths[i * width + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    Some(matches)
}

/// Место в файле программы для редактора (у встроенных файлов библиотеки места на диске нет).
fn publish(path: &Path, diagnostics: Vec<Json>) -> Json {
    Json::object(vec![
        ("jsonrpc", Json::text("2.0")),
        ("method", Json::text("textDocument/publishDiagnostics")),
        (
            "params",
            Json::object(vec![
                ("uri", Json::text(uri_of_path(path))),
                ("diagnostics", Json::Array(diagnostics)),
            ]),
        ),
    ])
}

fn range_of(text: &str, start: usize, end: usize) -> Json {
    let point = |offset: usize| {
        let (line, character) = position_of(text, offset);
        Json::object(vec![
            ("line", Json::number(line)),
            ("character", Json::number(character)),
        ])
    };
    Json::object(vec![("start", point(start)), ("end", point(end))])
}

/// `.flick`-файлы папки и её вложенных папок.
fn collect_source_paths(root: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "flick")
            {
                paths.push(path);
            }
        }
    }
    paths.sort();
    paths
}

/// `file:///home/me/game/main.flick` → путь (`file:///C:/game/main.flick` → `C:/game/...`).
fn path_of_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut decoded = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(hex) = rest.get(index + 1..index + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            decoded.push(byte);
            index += 3;
            continue;
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    let mut path = String::from_utf8(decoded).ok()?;
    // Windows: `/C:/...`.
    if path.len() > 2 && path.as_bytes()[0] == b'/' && path.as_bytes()[2] == b':' {
        path.remove(0);
    }
    Some(PathBuf::from(native_path_text(path)))
}

/// Путь в том виде, в каком его дают папки системы: файлы программы сверяются по имени
/// текстом, а редактор пишет `c:/game/main.flick`, когда в папке — `C:\game\main.flick`.
/// В Windows — обратные косые черты и заглавная буква диска; в других системах — как есть.
fn native_path_text(path: String) -> String {
    if cfg!(windows) {
        let mut path = path.replace('/', "\\");
        if path.len() > 1 && path.as_bytes()[1] == b':' {
            path[..1].make_ascii_uppercase();
        }
        path
    } else {
        path
    }
}

fn uri_of_path(path: &Path) -> String {
    let text = path.display().to_string().replace('\\', "/");
    let mut uri = String::from("file://");
    if !text.starts_with('/') {
        uri.push('/');
    }
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~:".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

#[cfg(test)]
mod tests;

/// У каких имён в подсказке — подпись и описание: объявления верхнего уровня, методы,
/// варианты, поля (у переменных и параметров — тип выражения).
fn is_documented_kind(analysis: &Analysis, target: &references::Target) -> bool {
    use name_resolution::SymbolKind;
    match target {
        references::Target::Field(..) => true,
        references::Target::Symbol(symbol) => matches!(
            analysis.checked.program.symbol(*symbol).kind,
            SymbolKind::Struct
                | SymbolKind::Enum
                | SymbolKind::EnumVariant { .. }
                | SymbolKind::Method { .. }
                | SymbolKind::TypeAlias
                | SymbolKind::DistinctType
                | SymbolKind::Registers
                | SymbolKind::Constant
                | SymbolKind::Function
                | SymbolKind::Task
                | SymbolKind::Contract
        ),
    }
}
