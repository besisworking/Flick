//! Текстовый вид результатов анализа имён: для тестов и команды `flick names`.
//!
//! Одна строка на каждое имя программы:
//! `input.flick:31:47 keyCode -> refers to pattern variable keyCode declared at input.flick:31:24`.

use std::fmt::Write;

use crate::symbols::{SymbolId, SymbolKind};
use crate::{Location, ProgramFile, Resolution, ResolvedProgram};

pub fn render_resolutions(program: &ResolvedProgram, files: &[ProgramFile]) -> String {
    let mut output = String::new();
    for (location, resolution) in &program.resolutions {
        let source_file = files[location.file.0].source_file;
        let text = source_file.slice(location.span);
        let meaning = match resolution {
            Resolution::Declaration(symbol) => {
                format!("declares {}", describe_symbol(program, *symbol))
            }
            Resolution::Reference(symbol) => {
                let place = match program.symbol(*symbol).location {
                    Some(declaration) => {
                        format!(" declared at {}", format_location(files, declaration))
                    }
                    None => String::new(),
                };
                format!("refers to {}{place}", describe_symbol(program, *symbol))
            }
            Resolution::ModulePath(path) => format!("module path {path}"),
            Resolution::VariantOfMatchedValue { constant: None } => {
                "variant of the matched value (checked with types)".to_string()
            }
            Resolution::VariantOfMatchedValue {
                constant: Some(constant),
            } => format!(
                "variant of the matched value, or {} if the value is not an enum",
                describe_symbol(program, *constant)
            ),
        };
        let _ = writeln!(
            output,
            "{} {text} -> {meaning}",
            format_location(files, *location)
        );
    }
    output
}

fn format_location(files: &[ProgramFile], location: Location) -> String {
    let source_file = files[location.file.0].source_file;
    let position = source_file.locate(location.span.start);
    format!(
        "{}:{}:{}",
        source_file.name(),
        position.line,
        position.column
    )
}

/// «struct game.input.ControllerState», «enum variant Option.Some», «variable count».
fn describe_symbol(program: &ResolvedProgram, symbol: SymbolId) -> String {
    let kind = program.symbol(symbol).kind;
    format!("{} {}", kind.description(), full_name(program, symbol))
}

fn full_name(program: &ResolvedProgram, symbol: SymbolId) -> String {
    let declaration = program.symbol(symbol);
    match (declaration.kind, declaration.module) {
        (SymbolKind::EnumVariant { enumeration }, _) => {
            format!("{}.{}", full_name(program, enumeration), declaration.name)
        }
        (SymbolKind::Method { owner }, _) => {
            format!("{}.{}", full_name(program, owner), declaration.name)
        }
        (_, Some(module)) => format!("{}.{}", program.modules[module.0].path, declaration.name),
        _ => declaration.name.clone(),
    }
}
