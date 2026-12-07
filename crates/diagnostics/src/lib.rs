//! Сообщения компилятора об ошибках и предупреждениях.
//!
//! Хорошее сообщение показывает строку кода, подчёркивает проблемное место
//! и подсказывает, как исправить. Формат близок к тому, что выводит `rustc`:
//!
//! ```text
//! error[semicolon]: Flick does not use semicolons
//!  --> example.flick:1:10
//!   |
//! 1 | let x = 5;
//!   |          ^
//!   = help: remove the `;`
//! ```
//!
//! У каждого сообщения есть устойчивый код (`codes.rs`) и, где исправление однозначно,
//! готовые правки текста (`fixes`): их применяют редактор и `flick fix`.

pub mod codes;

pub use codes::Code;

use source_files::{LineAndColumn, SourceFile, Span};

/// Сколько пробелов занимает табуляция при показе строки кода.
const TAB_DISPLAY_WIDTH: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    fn label(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

impl Severity {
    /// Имя важности для машинного вывода: `error`, `warning`.
    pub fn name(self) -> &'static str {
        self.label()
    }
}

/// Замена байтов `span` файла на `replacement` (пустая — удаление, пустой `span` — вставка).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub span: Span,
    pub replacement: String,
    /// Другой файл программы, если правка не в файле сообщения: переименование общего
    /// имени задевает все файлы, где оно написано. `None` — файл самого сообщения.
    pub file: Option<String>,
}

/// Готовое исправление: что оно делает и какие замены текста нужны. Исправление
/// записывается, только если оно однозначно — его можно применить без человека.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fix {
    pub description: String,
    pub edits: Vec<TextEdit>,
}

impl Fix {
    /// Исправление одной заменой в файле сообщения.
    pub fn replace(
        description: impl Into<String>,
        span: Span,
        replacement: impl Into<String>,
    ) -> Self {
        Self {
            description: description.into(),
            edits: vec![TextEdit {
                span,
                replacement: replacement.into(),
                file: None,
            }],
        }
    }

    /// Исправление из готовых замен (возможно, в нескольких файлах).
    pub fn new(description: impl Into<String>, edits: Vec<TextEdit>) -> Self {
        Self {
            description: description.into(),
            edits,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: Code,
    pub severity: Severity,
    pub message: String,
    pub span: Span,
    pub help: Option<String>,
    pub fixes: Vec<Fix>,
}

impl Diagnostic {
    pub fn error(code: Code, message: impl Into<String>, span: Span) -> Self {
        Self::new(code, Severity::Error, message, span)
    }

    pub fn warning(code: Code, message: impl Into<String>, span: Span) -> Self {
        Self::new(code, Severity::Warning, message, span)
    }

    fn new(code: Code, severity: Severity, message: impl Into<String>, span: Span) -> Self {
        Self {
            code,
            severity,
            message: message.into(),
            span,
            help: None,
            fixes: Vec::new(),
        }
    }

    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    pub fn with_fix(mut self, fix: Fix) -> Self {
        self.fixes.push(fix);
        self
    }

    /// Превращает сообщение в текст для человека. Если диапазон занимает
    /// несколько строк, подчёркивается только его часть на первой строке.
    pub fn render(&self, source_file: &SourceFile) -> String {
        let LineAndColumn { line, column } = source_file.locate(self.span.start);
        let line_text = source_file.line_text(line);
        let line_start = source_file.line_start_offset(line);
        let line_end = line_start + line_text.len();

        let text_before_span = &line_text[..(self.span.start - line_start).min(line_text.len())];
        let highlight_end = self.span.end.min(line_end).max(self.span.start);
        let highlighted_text = &source_file.text()[self.span.start..highlight_end];

        let caret_count = display_width(highlighted_text).max(1);
        let gutter_width = line.to_string().len();
        let blank_gutter = " ".repeat(gutter_width);

        let mut lines = vec![
            format!("{}[{}]: {}", self.severity.label(), self.code, self.message),
            format!("{blank_gutter}--> {}:{line}:{column}", source_file.name()),
            format!("{blank_gutter} |"),
            format!(
                "{line:>gutter_width$} | {}",
                line_text.replace('\t', &" ".repeat(TAB_DISPLAY_WIDTH))
            ),
            format!(
                "{blank_gutter} | {}{}",
                " ".repeat(display_width(text_before_span)),
                "^".repeat(caret_count)
            ),
        ];
        if let Some(help) = &self.help {
            lines.push(format!("{blank_gutter} = help: {help}"));
        }
        lines.join("\n")
    }
}

impl Diagnostic {
    /// Сообщение как объект JSON (одной строкой) — для `flick check --json`:
    /// `code`, `severity`, `file`, `start` и `end` (строка, столбец в символах с 1,
    /// байт с 0), `message`, `help` (или `null`), `fixes` (готовые замены текста).
    pub fn render_json(&self, source_file: &SourceFile) -> String {
        let help = self
            .help
            .as_deref()
            .map_or_else(|| "null".to_string(), json_text);
        let fixes: Vec<String> = self
            .fixes
            .iter()
            .map(|fix| {
                let edits: Vec<String> = fix
                    .edits
                    .iter()
                    .map(|edit| {
                        // Файл пишется, только когда правка не в файле сообщения.
                        let file = edit.file.as_deref().map_or_else(String::new, |name| {
                            format!("\"file\":{},", json_text(name))
                        });
                        format!(
                            "{{{file}\"start\":{},\"end\":{},\"replacement\":{}}}",
                            json_place(source_file, edit.span.start),
                            json_place(source_file, edit.span.end),
                            json_text(&edit.replacement)
                        )
                    })
                    .collect();
                format!(
                    "{{\"description\":{},\"edits\":[{}]}}",
                    json_text(&fix.description),
                    edits.join(",")
                )
            })
            .collect();
        format!(
            "{{\"code\":{},\"severity\":{},\"file\":{},\"start\":{},\"end\":{},\"message\":{},\"help\":{help},\"fixes\":[{}]}}",
            json_text(self.code.name()),
            json_text(self.severity.name()),
            json_text(source_file.name()),
            json_place(source_file, self.span.start),
            json_place(source_file, self.span.end),
            json_text(&self.message),
            fixes.join(",")
        )
    }
}

/// Место в файле для JSON: `{"line":3,"column":5,"offset":40}`.
fn json_place(source_file: &SourceFile, offset: usize) -> String {
    let LineAndColumn { line, column } = source_file.locate(offset);
    format!("{{\"line\":{line},\"column\":{column},\"offset\":{offset}}}")
}

/// Текст в кавычках JSON с экранированием.
pub fn json_text(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for character in text.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            control if u32::from(control) < 0x20 => {
                quoted.push_str(&format!("\\u{:04x}", u32::from(control)));
            }
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

/// Есть ли среди сообщений хотя бы одна ошибка (предупреждения не считаются).
pub fn has_errors(diagnostics: &[Diagnostic]) -> bool {
    diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == Severity::Error)
}

fn display_width(text: &str) -> usize {
    text.chars()
        .map(|character| {
            if character == '\t' {
                TAB_DISPLAY_WIDTH
            } else {
                1
            }
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_error_with_help() {
        let file = SourceFile::new("test.flick", "let x = 5;\n");
        let diagnostic = Diagnostic::error(
            codes::SEMICOLON,
            "Flick does not use semicolons",
            Span::new(9, 10),
        )
        .with_help("remove the `;`");

        let expected = [
            "error[semicolon]: Flick does not use semicolons".to_string(),
            " --> test.flick:1:10".to_string(),
            "  |".to_string(),
            "1 | let x = 5;".to_string(),
            format!("  | {}^", " ".repeat(9)),
            "  = help: remove the `;`".to_string(),
        ]
        .join("\n");
        assert_eq!(diagnostic.render(&file), expected);
    }

    #[test]
    fn underlines_whole_span_and_aligns_gutter_for_wide_line_numbers() {
        let mut text = "\n".repeat(11);
        text.push_str("abc defgh\n");
        let file = SourceFile::new("test.flick", text);
        let start = file.line_start_offset(12) + 4;
        let diagnostic =
            Diagnostic::warning(codes::UNUSED_NAME, "odd word", Span::new(start, start + 5));

        let expected = [
            "warning[unused-name]: odd word".to_string(),
            "  --> test.flick:12:5".to_string(),
            "   |".to_string(),
            "12 | abc defgh".to_string(),
            format!("   | {}^^^^^", " ".repeat(4)),
        ]
        .join("\n");
        assert_eq!(diagnostic.render(&file), expected);
    }

    #[test]
    fn clips_multiline_span_to_first_line() {
        let file = SourceFile::new("test.flick", "ab cd\nef gh\n");
        let diagnostic = Diagnostic::error(codes::UNEXPECTED_TOKEN, "long", Span::new(3, 9));
        let rendered = diagnostic.render(&file);
        assert!(
            rendered.ends_with(&format!("  | {}^^", " ".repeat(3))),
            "{rendered}"
        );
    }

    #[test]
    fn shows_single_caret_for_empty_span_at_end_of_file() {
        let file = SourceFile::new("test.flick", "abc");
        let diagnostic = Diagnostic::error(
            codes::UNEXPECTED_TOKEN,
            "unexpected end of file",
            Span::new(3, 3),
        );
        let rendered = diagnostic.render(&file);
        assert!(rendered.contains("1:4"), "{rendered}");
        assert!(
            rendered.ends_with(&format!("  | {}^", " ".repeat(3))),
            "{rendered}"
        );
    }

    #[test]
    fn expands_tabs_so_carets_stay_aligned() {
        let file = SourceFile::new("test.flick", "\tx;\n");
        let diagnostic = Diagnostic::error(codes::UNEXPECTED_TOKEN, "semicolon", Span::new(2, 3));
        let rendered = diagnostic.render(&file);
        assert!(rendered.contains("1 |     x;"), "{rendered}");
        assert!(
            rendered.ends_with(&format!("  | {}^", " ".repeat(5))),
            "{rendered}"
        );
    }

    #[test]
    fn warnings_are_not_errors() {
        let warning = Diagnostic::warning(codes::TAB_CHARACTER, "tab", Span::new(0, 1));
        let error = Diagnostic::error(codes::UNEXPECTED_TOKEN, "bad", Span::new(0, 1));
        assert!(!has_errors(std::slice::from_ref(&warning)));
        assert!(has_errors(&[warning, error]));
    }
}
