//! Парсер Flick: превращает токены в дерево синтаксиса.
//!
//! Парсер написан методом рекурсивного спуска: на каждую конструкцию языка
//! приходится одна функция, которая читает токены и вызывает функции для вложенных частей.
//! Он не останавливается на первой ошибке: после ошибки пропускает испорченную команду
//! или объявление и продолжает, чтобы показать все ошибки файла за один запуск.

mod expressions;
mod items;
mod parser;
mod statements;
#[cfg(test)]
mod tests;
mod types;

use diagnostics::Diagnostic;
use source_files::SourceFile;
use syntax_tree::SyntaxTree;

use crate::parser::Parser;

/// Результат разбора одного файла.
#[derive(Debug)]
pub struct ParsedFile {
    /// Дерево всегда строится, даже если в файле есть ошибки: в нём остаётся всё, что удалось разобрать.
    pub tree: SyntaxTree,
    /// Сообщения лексера и парсера, упорядоченные по положению в файле.
    pub diagnostics: Vec<Diagnostic>,
}

/// Разбирает файл целиком: сначала лексер, затем парсер.
pub fn parse(source_file: &SourceFile) -> ParsedFile {
    let lexed_file = lexer::tokenize(source_file);
    let mut parser = Parser::new(source_file, lexed_file.tokens);
    let tree = parser.parse_syntax_tree();

    let mut diagnostics = lexed_file.diagnostics;
    diagnostics.extend(parser.into_diagnostics());
    // Сортировка устойчивая: сообщения с одной позицией остаются в порядке появления.
    diagnostics.sort_by_key(|diagnostic| diagnostic.span.start);

    ParsedFile { tree, diagnostics }
}
