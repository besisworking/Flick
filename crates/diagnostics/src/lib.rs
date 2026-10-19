//! Сообщения компилятора об ошибках и предупреждениях.
//!
//! Хорошее сообщение показывает строку кода, подчёркивает проблемное место
//! и подсказывает, как исправить. Формат близок к тому, что выводит `rustc`:
//!
//! ```text
//! error: Flick does not use semicolons
//!  --> example.flick:1:10
//!   |
//! 1 | let x = 5;
//!   |          ^
//!   = help: remove the `;`
//! ```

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub message: String,
    pub span: Span,
    pub help: Option<String>,
}

impl Diagnostic {
    pub fn error(message: impl Into<String>, span: Span) -> Self {
        Self {
            severity: Severity::Error,
            message: message.into(),
            span,
            help: None,
        }
    }

    pub fn warning(message: impl Into<String>, span: Span) -> Self {
        Self {
            severity: Severity::Warning,
            message: message.into(),
            span,
            help: None,
        }
    }

    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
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
            format!("{}: {}", self.severity.label(), self.message),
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
        let diagnostic = Diagnostic::error("Flick does not use semicolons", Span::new(9, 10))
            .with_help("remove the `;`");

        let expected = [
            "error: Flick does not use semicolons".to_string(),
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
        let diagnostic = Diagnostic::warning("odd word", Span::new(start, start + 5));

        let expected = [
            "warning: odd word".to_string(),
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
        let diagnostic = Diagnostic::error("long", Span::new(3, 9));
        let rendered = diagnostic.render(&file);
        assert!(
            rendered.ends_with(&format!("  | {}^^", " ".repeat(3))),
            "{rendered}"
        );
    }

    #[test]
    fn shows_single_caret_for_empty_span_at_end_of_file() {
        let file = SourceFile::new("test.flick", "abc");
        let diagnostic = Diagnostic::error("unexpected end of file", Span::new(3, 3));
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
        let diagnostic = Diagnostic::error("semicolon", Span::new(2, 3));
        let rendered = diagnostic.render(&file);
        assert!(rendered.contains("1 |     x;"), "{rendered}");
        assert!(
            rendered.ends_with(&format!("  | {}^", " ".repeat(5))),
            "{rendered}"
        );
    }

    #[test]
    fn warnings_are_not_errors() {
        let warning = Diagnostic::warning("tab", Span::new(0, 1));
        let error = Diagnostic::error("bad", Span::new(0, 1));
        assert!(!has_errors(std::slice::from_ref(&warning)));
        assert!(has_errors(&[warning, error]));
    }
}
