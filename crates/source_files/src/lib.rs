//! Хранение исходных файлов и позиций в них.
//!
//! Внутри компилятора любая позиция в тексте — это байтовое смещение (`Span`).
//! Номера строк и столбцов вычисляются только тогда, когда их нужно показать человеку.

/// Номер файла в программе: его позиция в списке файлов, переданном компилятору.
/// Диапазон `Span` всегда относится к одному файлу; вместе с `FileId` он точно указывает место
/// в программе из многих файлов.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId(pub usize);

/// Полуоткрытый диапазон байтов `[start, end)` в тексте исходного файла.
/// Диапазоны упорядочены по началу, затем по концу.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        assert!(
            start <= end,
            "начало диапазона ({start}) больше его конца ({end})"
        );
        Self { start, end }
    }

    pub fn len(self) -> usize {
        self.end - self.start
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }

    /// Наименьший диапазон, покрывающий оба переданных.
    pub fn join(self, other: Span) -> Span {
        Span {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }
}

/// Позиция для показа человеку. Строки и столбцы нумеруются с единицы,
/// столбец считается в символах Unicode, а не в байтах.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineAndColumn {
    pub line: usize,
    pub column: usize,
}

/// Исходный файл: имя для сообщений, текст и таблица начал строк.
#[derive(Debug, Clone)]
pub struct SourceFile {
    name: String,
    text: String,
    line_start_offsets: Vec<usize>,
}

impl SourceFile {
    /// Создаёт файл из текста. Метка порядка байтов UTF-8 (BOM), которую
    /// добавляют некоторые редакторы Windows, отбрасывается.
    pub fn new(name: impl Into<String>, text: impl Into<String>) -> Self {
        let mut text = text.into();
        if text.starts_with('\u{FEFF}') {
            text.remove(0);
        }

        let mut line_start_offsets = vec![0];
        line_start_offsets.extend(text.match_indices('\n').map(|(index, _)| index + 1));

        Self {
            name: name.into(),
            text,
            line_start_offsets,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Фрагмент текста, который покрывает диапазон. Границы диапазона
    /// должны лежать на границах символов (лексер всегда это гарантирует).
    pub fn slice(&self, span: Span) -> &str {
        &self.text[span.start..span.end]
    }

    pub fn line_count(&self) -> usize {
        self.line_start_offsets.len()
    }

    /// Байтовое смещение начала строки. Строки нумеруются с единицы.
    pub fn line_start_offset(&self, line_number: usize) -> usize {
        self.line_start_offsets[line_number - 1]
    }

    /// Текст строки без символов перевода строки (`\n` и `\r\n`).
    pub fn line_text(&self, line_number: usize) -> &str {
        let start = self.line_start_offset(line_number);
        let end = self
            .line_start_offsets
            .get(line_number)
            .copied()
            .unwrap_or(self.text.len());
        self.text[start..end].trim_end_matches(['\n', '\r'])
    }

    /// Переводит байтовое смещение в строку и столбец. Смещение должно лежать
    /// на границе символа и не превышать длину текста.
    pub fn locate(&self, byte_offset: usize) -> LineAndColumn {
        // Первое начало строки всегда 0, поэтому результат не меньше 1.
        let line_index = self
            .line_start_offsets
            .partition_point(|&start| start <= byte_offset)
            - 1;
        let line_start = self.line_start_offsets[line_index];
        let column = self.text[line_start..byte_offset].chars().count() + 1;
        LineAndColumn {
            line: line_index + 1,
            column,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locates_positions_on_several_lines() {
        let file = SourceFile::new("test.flick", "abc\ndef\n\nxyz");
        assert_eq!(file.locate(0), LineAndColumn { line: 1, column: 1 });
        assert_eq!(file.locate(2), LineAndColumn { line: 1, column: 3 });
        assert_eq!(file.locate(4), LineAndColumn { line: 2, column: 1 });
        assert_eq!(file.locate(8), LineAndColumn { line: 3, column: 1 });
        assert_eq!(file.locate(9), LineAndColumn { line: 4, column: 1 });
        assert_eq!(file.locate(12), LineAndColumn { line: 4, column: 4 });
    }

    #[test]
    fn counts_columns_in_characters_not_bytes() {
        // Каждая русская буква занимает 2 байта.
        let file = SourceFile::new("test.flick", "// привет x");
        let offset_of_x = file.text().find('x').unwrap();
        assert_eq!(
            file.locate(offset_of_x),
            LineAndColumn {
                line: 1,
                column: 11
            }
        );
    }

    #[test]
    fn line_text_excludes_line_terminators() {
        let file = SourceFile::new("test.flick", "first\r\nsecond\nthird");
        assert_eq!(file.line_text(1), "first");
        assert_eq!(file.line_text(2), "second");
        assert_eq!(file.line_text(3), "third");
        assert_eq!(file.line_count(), 3);
    }

    #[test]
    fn strips_byte_order_mark() {
        let file = SourceFile::new("test.flick", "\u{FEFF}let");
        assert_eq!(file.text(), "let");
        assert_eq!(file.locate(0), LineAndColumn { line: 1, column: 1 });
    }

    #[test]
    fn empty_file_has_one_empty_line() {
        let file = SourceFile::new("test.flick", "");
        assert_eq!(file.line_count(), 1);
        assert_eq!(file.line_text(1), "");
        assert_eq!(file.locate(0), LineAndColumn { line: 1, column: 1 });
    }

    #[test]
    fn span_join_covers_both_spans() {
        let joined = Span::new(2, 5).join(Span::new(8, 9));
        assert_eq!(joined, Span::new(2, 9));
        assert_eq!(joined.len(), 7);
        assert!(!joined.is_empty());
    }
}
