//! Текстовый вид типов выражений: для тестов и команды `flick types`.
//!
//! Одна строка на каждое выражение: `simulation.flick:21:20 engine.math.Scale(...) : Vector3`.

use std::fmt::Write;

use name_resolution::{ProgramFile, ResolvedProgram};

use crate::TypedProgram;

/// Длинные выражения сокращаются, чтобы строка оставалась читаемой.
const LONGEST_SHOWN_EXPRESSION: usize = 60;

pub fn render_types(
    typed: &TypedProgram,
    program: &ResolvedProgram,
    files: &[ProgramFile],
) -> String {
    let mut output = String::new();
    for (location, value_type) in &typed.expression_types {
        let source_file = files[location.file.0].source_file;
        let position = source_file.locate(location.span.start);
        let text = shorten(source_file.slice(location.span));
        let _ = writeln!(
            output,
            "{}:{}:{} {text} : {}",
            source_file.name(),
            position.line,
            position.column,
            typed.describe_type(program, value_type)
        );
    }
    output
}

/// Выражение в одну строку, не длиннее `LONGEST_SHOWN_EXPRESSION` символов.
fn shorten(text: &str) -> String {
    let single_line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= LONGEST_SHOWN_EXPRESSION {
        return single_line;
    }
    let shortened: String = single_line
        .chars()
        .take(LONGEST_SHOWN_EXPRESSION - 3)
        .collect();
    format!("{shortened}...")
}
