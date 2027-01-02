//! Команда `flick` — точка входа компилятора.
//!
//! Пока это отладочные команды для проверки первых этапов компилятора:
//! `flick tokens <файл>` показывает токены, `flick parse <файл>` показывает дерево программы,
//! `flick check <путь>` проверяет программу (разбор, анализ имён, типы, эффекты),
//! `flick names <путь>` показывает, к какому объявлению относится каждое имя,
//! `flick types <путь>` показывает тип каждого выражения,
//! `flick ir [--unoptimized] <путь>` показывает программу в промежуточном представлении (IR),
//! `flick run [--interpreter] [--time] <путь> <функция> [аргументы]` переводит функцию в
//! машинный код и выполняет её (или выполняет интерпретатором IR),
//! `flick test [--interpreter] <путь> [часть имени]` запускает проверки (`test Name { ... }`),
//! `flick benchmark <путь> [часть имени]` замеряет `benchmark Name { ... }`,
//! `flick format [--check] <путь>` приводит файлы к одному виду,
//! `flick doc <путь> <файл.html>` пишет справочник по открытым объявлениям,
//! `flick lsp` обслуживает редактор (сообщения, типы, переходы, форматирование).
//! Остальные команды появятся вместе с генератором машинного кода.

use std::io::{BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

mod documentation;
mod reference;
mod trace;

use diagnostics::{Diagnostic, Severity, TextEdit, has_errors};
use intermediate_representation::{IrType, Module, render_module, verify_functions, verify_module};
use interpreter::{Machine, Value};
use lowering::lower_program;
use name_resolution::render_resolutions;
use native_execution::{CodeGenerator, CompiledProgram, GpuSetup, NativeValue, TRAP_EXIT_CODE};
use source_files::SourceFile;
use std::collections::HashMap;
use type_checking::render_types;

const USAGE: &str = "\
flick: the Flick compiler (early development)

Usage:
  flick tokens <file>    print the tokens of a source file (lexer debugging)
  flick parse <file>     print the syntax tree of a source file (parser debugging)
  flick check [--json] <path>
                         check a program: a .flick file or a folder with .flick files;
                         --json prints the messages as one JSON object for tools: every
                         message has a stable code, its place, help and ready fixes
  flick explain [<code>] explain a message code (from `error[code]`) with an example;
                         without a code: list all codes
  flick describe [--json] <path> <name>
                         signature, `///` description and place of a declaration
                         (program or standard library); name: `RingQueue`,
                         `RingQueue.Push` or `standard.collections.RingQueue.Push`
  flick search <path> <words...>
                         find declarations by words in their names and `///` descriptions
  flick eval <expression>
                         evaluate an expression with the interpreter and print its value
  flick card             print the language card: the whole language on examples,
                         for a person or an AI writing Flick code
  flick new <name>       create a program folder <name> with a first module and
                         AGENTS.md (the language card and the commands to use)
  flick fix [--dry-run] [--upgrade] <path>
                         apply the ready fixes of the messages (naming style, missing
                         or unused `import`, missing effects), up to 5 rounds;
                         --dry-run only prints what would change;
                         --upgrade also brings code to the canonical style (`x = x + y`
                         becomes `x += y`)
  flick names <path>     print what every name in the program refers to
  flick types <path>     print the type of every expression in the program
  flick build [-o <file>] <path>
                         build a standalone executable of the program (its `Main`):
                         the Flick runtime with the program's machine code inside;
                         -o names the file (default: the program's name in this folder)
  flick ir [--unoptimized] <path>
                         print the program in the intermediate representation (IR),
                         after optimizations unless --unoptimized is given
  flick run [--interpreter] [--time] [--repeat N] <path> [-- arguments...]
                         run the program: its `Main(Array<Text> arguments)` gets the
                         arguments; an integer result is the exit code
  flick run [--interpreter] [--time] [--repeat N] <path> <function> [arguments...]
                         compile a function to machine code and run it, for example:
                         flick run examples/program engine.math.SumOfSquares 10
                         --interpreter runs the IR interpreter instead of machine code,
                         kernels and drawing (`Gpu.Run`, `Gpu.Draw`) run on the video
                         card if there is one;
                         --cpu runs them on the processor, --gpu requires a video card,
                         --time prints how long compiling and running took,
                         --repeat N runs it N times and reports the best time,
                         --cranelift translates with Cranelift instead of our own
                         x86-64 code generator (the default on x86-64 with AVX2)
  flick trace <path> --at file:line [--print \"a; b\"] [--when \"condition\"]
              [--limit N] [--json] [function arguments | -- arguments]
                         values at a point without changing the code: the interpreter
                         runs the unoptimized program with marks before that line and
                         shows the local variables (or the --print expressions, split
                         by `;`) on each pass, only when --when holds, at most --limit
                         passes (default 1); a loop header line points at its body;
                         --json prints one JSON object for tools
  flick test [--interpreter] [--cranelift] <path> [name]
                         run every `test` of the program with the interpreter and as
                         machine code; the answers must agree
                         name: only tests whose full name contains it
                         --interpreter runs the tests with the interpreter only,
                         --cranelift translates with Cranelift
  flick gpu <path> <output.spv>
                         translate the program's kernels (`kernel(...) function`) and
                         shaders (`vertex`/`fragment function`) to a SPIR-V module for
                         Vulkan and describe what each of them takes
  flick format [--check] <path>
                         bring the files to one style (indentation, spaces, blank lines);
                         --check only lists the files that would change
  flick doc <path> <output.html>
                         write a reference of the program's public declarations (types,
                         functions, constants, fields, methods) with their `///` comments
                         as one HTML page, for example: flick doc library/standard api.html
  flick memory <path>    how many bytes each region of the program takes at most, or
                         why it is known only when the program runs
  flick version          the commit flick was built from
  flick lsp              serve an editor (Language Server Protocol over standard input
                         and output): errors while typing, types under the cursor,
                         going to declarations, formatting
  flick benchmark [--cranelift] <path> [name]
                         compile every `benchmark` of the program to machine code and
                         report its best and median time
                         name: only benchmarks whose full name contains it;
                         --cranelift translates with Cranelift";

/// Генератор, который выбирает флаг: `--cranelift` — Cranelift, `--own-code` — свой
/// (он и так основной; флаг оставлен для старых команд).
fn chosen_generator(flag: &str) -> Option<CodeGenerator> {
    match flag {
        "--cranelift" => Some(CodeGenerator::Cranelift),
        "--own-code" => Some(CodeGenerator::Own),
        _ => None,
    }
}

fn main() -> ExitCode {
    // Всё — на потоке с большим стеком: программы Flick и рекурсивный интерпретатор берут
    // больше, чем у главного потока Windows.
    program_runtime::run_on_a_large_stack(main_on_a_large_stack)
}

fn main_on_a_large_stack() -> ExitCode {
    screen::enable_console_colors();
    // Готовая программа (`flick build` без `flick_runtime` рядом): файл несёт в себе
    // машинный код — это не компилятор, а сама программа.
    if let Some(exit_code) = program_runtime::run_built_program() {
        return exit_code;
    }
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.as_slice() {
        [command, path] if command == "tokens" => run_on_file(path, show_tokens),
        [command, path] if command == "parse" => run_on_file(path, show_syntax_tree),
        [command, path] if command == "check" => {
            run_on_program(path, &ProgramOutput::DiagnosticsOnly)
        }
        [command, flag, path] if command == "check" && flag == "--json" => {
            run_on_program(path, &ProgramOutput::DiagnosticsJson)
        }
        [command] if command == "explain" => list_codes(),
        [command, code] if command == "explain" => explain_code(code),
        [command] if command == "card" => print_card(),
        [command, name] if command == "new" => create_program(name),
        [command, path, name] if command == "describe" => run_on_program(
            path,
            &ProgramOutput::Describe {
                name: name.clone(),
                as_json: false,
            },
        ),
        [command, flag, path, name] if command == "describe" && flag == "--json" => run_on_program(
            path,
            &ProgramOutput::Describe {
                name: name.clone(),
                as_json: true,
            },
        ),
        [command, path, words @ ..] if command == "search" && !words.is_empty() => run_on_program(
            path,
            &ProgramOutput::Search {
                words: words.to_vec(),
            },
        ),
        [command, expression] if command == "eval" => evaluate_expression(expression),
        [command, path] if command == "fix" => fix_files(path, false, false),
        [command, flag, path] if command == "fix" && flag == "--dry-run" => {
            fix_files(path, true, false)
        }
        [command, flag, path] if command == "fix" && flag == "--upgrade" => {
            fix_files(path, false, true)
        }
        [command, flag, flag2, path]
            if command == "fix" && flag == "--upgrade" && flag2 == "--dry-run" =>
        {
            fix_files(path, true, true)
        }
        [command, path] if command == "types" => run_on_program(path, &ProgramOutput::Types),
        [command, path, output] if command == "gpu" => run_on_program(
            path,
            &ProgramOutput::Gpu {
                output: output.clone(),
            },
        ),
        [command, path] if command == "names" => run_on_program(path, &ProgramOutput::Names),
        [command, path] if command == "memory" => run_on_program(path, &ProgramOutput::Memory),
        [command, path] if command == "ir" => {
            run_on_program(path, &ProgramOutput::Ir { is_optimized: true })
        }
        [command, flag, path] if command == "ir" && flag == "--unoptimized" => run_on_program(
            path,
            &ProgramOutput::Ir {
                is_optimized: false,
            },
        ),
        [command, rest @ ..] if command == "test" => match parse_test_options(rest) {
            Some((path, output)) => run_on_program(path, &output),
            None => {
                eprintln!("{USAGE}");
                ExitCode::from(2)
            }
        },
        [command, rest @ ..] if command == "trace" => match trace::parse_trace_options(rest) {
            Some((path, options)) => trace::trace_program(path, &options),
            None => {
                eprintln!(
                    "usage: flick trace <path> --at file:line [--print \"a; b\"] \
                     [--when \"condition\"] [--limit N] [--json] [function arguments | -- arguments]"
                );
                ExitCode::from(2)
            }
        },
        [command, path] if command == "format" => format_files(path, false),
        [command, path, output] if command == "doc" => run_on_program(
            path,
            &ProgramOutput::Documentation {
                output: output.clone(),
            },
        ),
        [command, flag, path] if command == "format" && flag == "--check" => {
            format_files(path, true)
        }
        [command, rest @ ..] if command == "benchmark" => {
            let (generator, rest) = match rest.split_first() {
                Some((flag, tail)) if chosen_generator(flag).is_some() => {
                    (chosen_generator(flag).unwrap_or(CodeGenerator::Own), tail)
                }
                _ => (CodeGenerator::default_for_this_machine(), rest),
            };
            match rest {
                [path] => run_on_program(
                    path,
                    &ProgramOutput::Benchmark {
                        name_filter: None,
                        generator,
                    },
                ),
                [path, filter] => run_on_program(
                    path,
                    &ProgramOutput::Benchmark {
                        name_filter: Some(filter.clone()),
                        generator,
                    },
                ),
                _ => {
                    eprintln!("{USAGE}");
                    ExitCode::from(2)
                }
            }
        }
        [command] if command == "version" || command == "--version" => show_version(),
        [command] if command == "lsp" => {
            let mut input = std::io::stdin().lock();
            let mut output = std::io::stdout().lock();
            match language_server::serve(&mut input, &mut output) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("error: the editor connection broke: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        [command, flag, path, names @ ..]
            if command == "native-tests" && chosen_generator(flag).is_some() =>
        {
            let generator = chosen_generator(flag).unwrap_or(CodeGenerator::Cranelift);
            run_on_program(path, &ProgramOutput::NativeTests(names.to_vec(), generator))
        }
        [command, path, names @ ..] if command == "native-tests" => run_on_program(
            path,
            &ProgramOutput::NativeTests(names.to_vec(), CodeGenerator::default_for_this_machine()),
        ),
        [command, rest @ ..] if command == "build" => {
            let (output, path) = match rest {
                [path] => (None, path),
                [flag, file, path] if flag == "-o" => (Some(file.clone()), path),
                _ => {
                    eprintln!("{USAGE}");
                    return ExitCode::from(2);
                }
            };
            run_on_program(path, &ProgramOutput::Build { output })
        }
        [command, rest @ ..] if command == "run" => match parse_run_options(rest) {
            Some((path, run)) => run_on_program(path, &ProgramOutput::Run(run)),
            None => {
                eprintln!("{USAGE}");
                ExitCode::from(2)
            }
        },
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Отчёт `flick check --json`: число файлов, ошибок и предупреждений и все сообщения —
/// по одному на строку, чтобы отчёт читался и глазами.
fn diagnostics_json(source_files: &[SourceFile], diagnostics: &[Vec<Diagnostic>]) -> String {
    let mut lines = Vec::new();
    let mut error_count = 0;
    let mut warning_count = 0;
    for (source_file, file_diagnostics) in source_files.iter().zip(diagnostics) {
        for diagnostic in file_diagnostics {
            match diagnostic.severity {
                Severity::Error => error_count += 1,
                Severity::Warning => warning_count += 1,
            }
            lines.push(diagnostic.render_json(source_file));
        }
    }
    let list = if lines.is_empty() {
        String::new()
    } else {
        format!("\n{}\n", lines.join(",\n"))
    };
    format!(
        "{{\"files\":{},\"errors\":{error_count},\"warnings\":{warning_count},\"diagnostics\":[{list}]}}\n",
        source_files.len()
    )
}

/// `flick explain`: все коды сообщений с первой строкой объяснения.
fn list_codes() -> ExitCode {
    let mut text = String::from("Message codes (flick explain <code> shows one):\n\n");
    let width = diagnostics::codes::ALL
        .iter()
        .map(|code| code.name().len())
        .max()
        .unwrap_or(0);
    for code in diagnostics::codes::ALL {
        text.push_str(&format!("  {:width$}  {}\n", code.name(), code.summary()));
    }
    print_to_standard_output(&text).unwrap_or(ExitCode::SUCCESS)
}

/// `flick explain <код>`: объяснение с неверным и исправленным примером.
fn explain_code(name: &str) -> ExitCode {
    let name = name
        .trim_start_matches("error[")
        .trim_start_matches("warning[");
    let name = name.trim_end_matches(']');
    match diagnostics::Code::from_name(name) {
        Some(code) => {
            let text = format!("{}\n\n{}\n", code.name(), code.explanation());
            print_to_standard_output(&text).unwrap_or(ExitCode::SUCCESS)
        }
        None => {
            eprintln!("error: there is no message code `{name}`; `flick explain` lists them all");
            ExitCode::from(2)
        }
    }
}

/// `flick eval '<выражение>'`: выражение вычисляется интерпретатором (эталоном смысла),
/// значение печатается так же, как его показал бы `Console.PrintLine`. Выражение
/// оборачивается в маленькую программу, поэтому ошибки называют место внутри `<eval>`.
fn evaluate_expression(expression: &str) -> ExitCode {
    let text = format!(
        "module eval\n\nmay_block function void Main()\n{{\n    Console.PrintLine({expression})\n}}\n"
    );
    let mut source_files = vec![SourceFile::new("<eval>", text)];
    program_checking::add_standard_library(&mut source_files);
    let checked = program_checking::check_program(&source_files);
    let mut has_errors = false;
    for (source_file, diagnostics) in source_files.iter().zip(&checked.diagnostics) {
        for diagnostic in diagnostics {
            eprintln!("\n{}", diagnostic.render(source_file));
            has_errors |= matches!(diagnostic.severity, Severity::Error);
        }
    }
    if has_errors {
        return ExitCode::FAILURE;
    }
    let files = program_checking::program_files(&source_files, &checked.parsed);
    let lowered = lower_program(&files, &checked.program, &checked.typed);
    for (source_file, diagnostics) in source_files.iter().zip(&lowered.diagnostics) {
        for diagnostic in diagnostics {
            eprintln!("\n{}", diagnostic.render(source_file));
            has_errors = true;
        }
    }
    if has_errors {
        return ExitCode::FAILURE;
    }
    let Some(function) = lowered.module.function_by_name("eval.Main") else {
        eprintln!("error: the expression did not produce a function to run");
        return ExitCode::FAILURE;
    };
    let mut machine = Machine::new(&lowered.module);
    let outcome = machine.call(function, Vec::new());
    if let Some(exit_code) = print_to_standard_output(machine.output()) {
        return exit_code;
    }
    match outcome {
        Ok(_) => ExitCode::SUCCESS,
        Err(trap) => {
            eprintln!("the expression stopped: {trap}{}", place(&machine));
            ExitCode::from(TRAP_EXIT_CODE as u8)
        }
    }
}

/// Карточка языка: весь язык на примерах, встроенная в компилятор. Каждый её блок ```flick
/// проверяет тест `tests/card_command.rs`, поэтому карточка не может устареть.
const LANGUAGE_CARD: &str = include_str!("../../../docs/flick-card.md");

/// `flick card`: печатает карточку языка.
fn print_card() -> ExitCode {
    print_to_standard_output(LANGUAGE_CARD).unwrap_or(ExitCode::SUCCESS)
}

/// `flick new <имя>`: создаёт папку программы с первым модулем и `AGENTS.md`
/// (карточка языка и команды). Имя — путь модуля: строчные буквы, цифры, `_`, точки.
fn create_program(name: &str) -> ExitCode {
    let is_module_path = !name.is_empty()
        && name.split('.').all(|part| {
            part.starts_with(|character: char| character.is_ascii_lowercase())
                && part.chars().all(|character| {
                    character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
                })
        });
    if !is_module_path {
        eprintln!(
            "error: the program name `{name}` must be a module path: lowercase letters, \
             digits and `_`, dots between parts (for example `game` or `my_game.tools`)"
        );
        return ExitCode::from(2);
    }
    let folder = Path::new(name);
    if folder.exists() {
        eprintln!("error: `{name}` already exists; choose another name for the program");
        return ExitCode::from(2);
    }
    let main_source = format!(
        "module {name}\n\
         \n\
         /// Точка входа программы: `flick run {name} {name}.Main`.\n\
         public may_block function void Main()\n\
         {{\n\
         \x20   Console.PrintLine(\"Привет, Flick!\")\n\
         \x20   Console.PrintLine($\"2 + 2 = {{Add(2, 2)}}\")\n\
         }}\n\
         \n\
         /// Складывает два числа.\n\
         public realtime function int32 Add(int32 first, int32 second)\n\
         {{\n\
         \x20   return first + second\n\
         }}\n\
         \n\
         test AddingWorks\n\
         {{\n\
         \x20   Test.ExpectEqual(Add(2, 2), 4)\n\
         }}\n"
    );
    let agents = format!(
        "# {name} — программа на Flick\n\
         \n\
         Компилятор — команда `flick`. Команды выполняются из папки, где лежит папка `{name}`:\n\
         \n\
         - `flick check {name}` — проверить программу; `--json` — сообщения для программ и ИИ\n\
         \x20 (код, место, подсказка, готовые правки).\n\
         - `flick fix {name}` — применить готовые правки (стиль имён, `import`, эффекты).\n\
         - `flick test {name}` — запустить проверки интерпретатором и машинным кодом.\n\
         - `flick run {name} {name}.Main` — выполнить программу.\n\
         - `flick format {name}` — привести код к единому виду.\n\
         - `flick explain <код>` — объяснить код сообщения на примере.\n\
         - `flick card` — карточка языка (она же ниже).\n\
         \n\
         Пиши код по карточке ниже. После каждой правки — `flick check`; ошибки исправляй\n\
         по одной, начиная с первой. Перед сдачей — `flick test`.\n\
         \n\
         ---\n\
         \n\
         {LANGUAGE_CARD}"
    );
    let writes = [
        (folder.join("main.flick"), main_source),
        (folder.join("AGENTS.md"), agents),
    ];
    if let Err(error) = std::fs::create_dir(folder) {
        eprintln!("error: cannot create the folder `{name}`: {error}");
        return ExitCode::from(2);
    }
    for (path, text) in &writes {
        if let Err(error) = std::fs::write(path, text) {
            eprintln!("error: cannot write `{}`: {error}", path.display());
            return ExitCode::from(2);
        }
    }
    let report = format!(
        "created {name}/main.flick and {name}/AGENTS.md\n\
         next: flick check {name}, flick test {name}, flick run {name} {name}.Main\n"
    );
    print_to_standard_output(&report).unwrap_or(ExitCode::SUCCESS)
}

// ----- Команды для одного файла -----

/// Читает файл, выполняет команду, печатает её вывод и сообщения об ошибках.
fn run_on_file(path: &str, command: fn(&SourceFile) -> (String, Vec<Diagnostic>)) -> ExitCode {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("error: cannot read `{path}`: {error}");
            return ExitCode::from(2);
        }
    };

    let source_file = SourceFile::new(path, text);
    let (output, diagnostics) = command(&source_file);

    if let Some(exit_code) = print_to_standard_output(&output) {
        return exit_code;
    }

    for diagnostic in &diagnostics {
        eprintln!("\n{}", diagnostic.render(&source_file));
    }

    if has_errors(&diagnostics) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn show_tokens(source_file: &SourceFile) -> (String, Vec<Diagnostic>) {
    let lexed_file = lexer::tokenize(source_file);

    let mut output = String::new();
    for token in &lexed_file.tokens {
        let position = source_file.locate(token.span.start);
        output.push_str(&format!(
            "{:>4}:{:<3} {:<28} {:?}\n",
            position.line,
            position.column,
            format!("{:?}", token.kind),
            source_file.slice(token.span)
        ));
    }
    (output, lexed_file.diagnostics)
}

fn show_syntax_tree(source_file: &SourceFile) -> (String, Vec<Diagnostic>) {
    let parsed_file = parser::parse(source_file);
    (
        syntax_tree::render_tree(&parsed_file.tree),
        parsed_file.diagnostics,
    )
}

// ----- Команды для всей программы -----

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProgramOutput {
    DiagnosticsOnly,
    /// Сообщения одним объектом JSON на стандартный вывод (`flick check --json`).
    DiagnosticsJson,
    Names,
    Types,
    /// Перевести в IR и напечатать (только для программы без ошибок).
    Ir {
        is_optimized: bool,
    },
    /// Перевести ядра видеокарты в SPIR-V и записать модуль в файл `output`.
    Gpu {
        output: String,
    },
    /// Справочник по открытым объявлениям — страница HTML в файл `output`.
    Documentation {
        output: String,
    },
    /// Подпись, описание и место объявления (`flick describe`).
    Describe {
        name: String,
        as_json: bool,
    },
    /// Поиск по именам и описаниям (`flick search`).
    Search {
        words: Vec<String>,
    },
    /// Перевести в IR и посчитать память каждого региона (`flick memory`).
    Memory,
    /// Перевести в IR и выполнить функцию.
    Run(RunOptions),
    /// Собрать исполняемый файл программы (`flick build`); `output` — его имя.
    Build {
        output: Option<String>,
    },
    /// Перевести в IR и запустить все проверки.
    Test {
        use_interpreter_only: bool,
        /// Чем переводить в машинный код (основной — свой генератор, `--cranelift` — Cranelift).
        generator: CodeGenerator,
        /// Только проверки, в полном имени которых есть этот текст.
        name_filter: Option<String>,
    },
    /// Перевести в IR и в машинный код и замерить все `benchmark`.
    Benchmark {
        name_filter: Option<String>,
        /// Чем переводить в машинный код (основной — свой генератор, `--cranelift` — Cranelift).
        generator: CodeGenerator,
    },
    /// Внутренняя команда `flick test`: выполнить названные проверки машинным кодом в этом
    /// процессе и сообщить вывод каждой (`native-tests <путь> <имена>`).
    NativeTests(Vec<String>, CodeGenerator),
}

/// `flick test [--interpreter] <путь> [часть имени]`.
fn parse_test_options(arguments: &[String]) -> Option<(&str, ProgramOutput)> {
    let mut use_interpreter_only = false;
    let mut generator = CodeGenerator::default_for_this_machine();
    let mut rest = arguments;
    while let Some((first, remaining)) = rest.split_first() {
        match first.as_str() {
            "--interpreter" => use_interpreter_only = true,
            flag if chosen_generator(flag).is_some() => {
                generator = chosen_generator(flag).unwrap_or(generator);
            }
            _ => break,
        }
        rest = remaining;
    }
    let (path, name_filter) = match rest {
        [path] => (path, None),
        [path, filter] => (path, Some(filter.clone())),
        _ => return None,
    };
    Some((
        path.as_str(),
        ProgramOutput::Test {
            use_interpreter_only,
            generator,
            name_filter,
        },
    ))
}

impl ProgramOutput {
    /// Нужен ли перевод в IR (иначе — только проверка программы).
    fn needs_ir(&self) -> bool {
        matches!(
            self,
            ProgramOutput::Ir { .. }
                | ProgramOutput::Gpu { .. }
                | ProgramOutput::Memory
                | ProgramOutput::Run(_)
                | ProgramOutput::Build { .. }
                | ProgramOutput::Test { .. }
                | ProgramOutput::Benchmark { .. }
                | ProgramOutput::NativeTests(..)
        )
    }
}

/// Разбирает все файлы программы, анализирует имена, проверяет типы и эффекты
/// и печатает сообщения обо всех файлах. Для `ir` и `run` затем переводит программу в IR.
fn run_on_program(path: &str, output_kind: &ProgramOutput) -> ExitCode {
    let file_paths = match collect_source_paths(Path::new(path)) {
        Ok(file_paths) => file_paths,
        Err(error) => {
            eprintln!("error: cannot read `{path}`: {error}");
            return ExitCode::from(2);
        }
    };
    if file_paths.is_empty() {
        eprintln!("error: there are no `.flick` files in `{path}`");
        return ExitCode::from(2);
    }

    let mut source_files = Vec::new();
    for file_path in &file_paths {
        match std::fs::read_to_string(file_path) {
            Ok(text) => source_files.push(SourceFile::new(file_path.display().to_string(), text)),
            Err(error) => {
                eprintln!("error: cannot read `{}`: {error}", file_path.display());
                return ExitCode::from(2);
            }
        }
    }
    // Модули самой программы: её проверки и замеры (а не библиотечные).
    let user_modules: std::collections::HashSet<String> = source_files
        .iter()
        .filter_map(|file| program_checking::module_of_text(file.text()))
        .map(str::to_string)
        .collect();
    program_checking::add_standard_library(&mut source_files);
    let checked = program_checking::check_program(&source_files);
    let program_files = program_checking::program_files(&source_files, &checked.parsed);
    let program = &checked.program;
    let typed_program = &checked.typed;

    if let ProgramOutput::Documentation { output } = output_kind {
        // Справочник пишется и при ошибках в программе: он нужен по тексту объявлений.
        let title = Path::new(path).file_name().map_or_else(
            || path.to_string(),
            |name| name.to_string_lossy().to_string(),
        );
        let page = documentation::render_documentation(
            &source_files,
            &checked.parsed,
            &user_modules,
            &format!("{title}: справочник"),
        );
        return match std::fs::write(output, page) {
            Ok(()) => {
                println!("wrote {output}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("error: cannot write `{output}`: {error}");
                ExitCode::from(2)
            }
        };
    }
    if let ProgramOutput::Describe { name, as_json } = output_kind {
        // Справка доступна и при ошибках в программе: она по тексту объявлений.
        let (text, found) = reference::describe(&source_files, &checked.parsed, name, *as_json);
        if let Some(exit_code) = print_to_standard_output(&text) {
            return exit_code;
        }
        if !found {
            eprintln!(
                "error: no declaration named `{name}` in the program or the standard library"
            );
            return ExitCode::from(2);
        }
        return ExitCode::SUCCESS;
    }
    if let ProgramOutput::Search { words } = output_kind {
        let (text, count) = reference::search(&source_files, &checked.parsed, words);
        if let Some(exit_code) = print_to_standard_output(&text) {
            return exit_code;
        }
        if count == 0 {
            eprintln!("nothing found for `{}`", words.join(" "));
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    let output = match output_kind {
        ProgramOutput::DiagnosticsOnly
        | ProgramOutput::DiagnosticsJson
        | ProgramOutput::Documentation { .. }
        | ProgramOutput::Describe { .. }
        | ProgramOutput::Search { .. }
        | ProgramOutput::Ir { .. }
        | ProgramOutput::Gpu { .. }
        | ProgramOutput::Memory
        | ProgramOutput::Run(_)
        | ProgramOutput::Build { .. }
        | ProgramOutput::Test { .. }
        | ProgramOutput::Benchmark { .. }
        | ProgramOutput::NativeTests(..) => String::new(),
        ProgramOutput::Names => render_resolutions(program, &program_files),
        ProgramOutput::Types => render_types(typed_program, program, &program_files),
    };
    if let Some(exit_code) = print_to_standard_output(&output) {
        return exit_code;
    }

    if let ProgramOutput::DiagnosticsJson = output_kind {
        let report = diagnostics_json(&source_files, &checked.diagnostics);
        if let Some(exit_code) = print_to_standard_output(&report) {
            return exit_code;
        }
        return if checked.has_errors() {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        };
    }

    let mut error_count = 0;
    let mut warning_count = 0;
    for (source_file, diagnostics) in source_files.iter().zip(&checked.diagnostics) {
        for diagnostic in diagnostics {
            eprintln!("\n{}", diagnostic.render(source_file));
            match diagnostic.severity {
                Severity::Error => error_count += 1,
                Severity::Warning => warning_count += 1,
            }
        }
    }

    let file_word = if source_files.len() == 1 {
        "file"
    } else {
        "files"
    };
    // Для `ir` и `run` итог проверки печатается, только если есть что сообщить.
    let is_quiet = output_kind.needs_ir() && error_count + warning_count == 0;
    if !is_quiet {
        eprintln!(
            "\nchecked {} {file_word}: {error_count} error(s), {warning_count} warning(s)",
            source_files.len()
        );
    }
    if error_count > 0 {
        return ExitCode::FAILURE;
    }
    if !output_kind.needs_ir() {
        return ExitCode::SUCCESS;
    }

    let lowered = lower_program(&program_files, program, typed_program);
    let mut is_lowered = true;
    for (source_file, diagnostics) in source_files.iter().zip(&lowered.diagnostics) {
        for diagnostic in diagnostics {
            eprintln!("\n{}", diagnostic.render(source_file));
            is_lowered = false;
        }
    }
    if !is_lowered {
        return ExitCode::FAILURE;
    }
    // Ошибка в IR — это ошибка компилятора, а не программы. Весь модуль до оптимизаций
    // проверяет отладочная сборка (ею идут тесты компилятора); после оптимизаций нужные
    // программе функции проверяются всегда (ниже).
    let verification_errors = if cfg!(debug_assertions) {
        verify_module(&lowered.module)
    } else {
        Vec::new()
    };
    if !verification_errors.is_empty() {
        eprintln!("internal compiler error: the generated IR is malformed");
        for error in &verification_errors {
            eprintln!("  {error}");
        }
        return ExitCode::from(3);
    }
    if let ProgramOutput::Memory = output_kind {
        // Без встраивания: причины — на строках своей программы, а не внутри библиотеки.
        let mut module = lowered.module.clone();
        optimization::optimize_module_without_inlining(&mut module);
        print_region_usage(&module, &source_files);
        return ExitCode::SUCCESS;
    }
    if let ProgramOutput::Gpu { output } = output_kind {
        return write_gpu_module(
            &lowered.module,
            &lowered.kernels,
            &lowered.shaders,
            &lowered.group_kernels,
            &lowered.fragment_settings,
            output,
        );
    }
    // Ядра и шейдеры для видеокарты — из IR до оптимизаций (драйвер видеокарты оптимизирует
    // сам); с ними — смешивание и стороны пиксельных шейдеров по именам. Готовой программе
    // (`flick build`) — тоже: план видеокарты сохраняется в файл.
    let has_video_card_code = !(lowered.kernels.is_empty() && lowered.shaders.is_empty());
    let gpu_program = match &output_kind {
        ProgramOutput::Run(options)
            if !options.use_interpreter
                && options.processor != KernelPlace::Processor
                && has_video_card_code =>
        {
            Some(gpu_module(&lowered))
        }
        ProgramOutput::Build { .. } if has_video_card_code => Some(gpu_module(&lowered)),
        _ => None,
    };
    let tests = lowered.tests;
    let tests_that_stop = lowered.tests_that_stop;
    let benchmarks = lowered.benchmarks;
    let mut module = lowered.module;
    // Структура ветвлений (для генератора SPIR-V) — свойство перевода; в отладочной
    // сборке она проверяется у каждой программы, включая библиотеку и проверки.
    if cfg!(debug_assertions) {
        for function in &module.functions {
            if let Err(error) = intermediate_representation::check_structure(function) {
                eprintln!(
                    "internal compiler error: `{}` is not structured: {error}",
                    function.name
                );
                return ExitCode::from(3);
            }
        }
    }
    // `FLICK_UNOPTIMIZED=1` — программа выполняется как переведена, без оптимизаций: так
    // `tools/fuzz` сверяет оптимизатор с ним самим выключенным.
    let is_unoptimized = std::env::var_os("FLICK_UNOPTIMIZED").is_some();
    if !is_unoptimized
        && !matches!(
            output_kind,
            ProgramOutput::Ir {
                is_optimized: false
            }
        )
    {
        let roots = optimization_roots(
            output_kind,
            &module,
            &tests,
            &tests_that_stop,
            &benchmarks,
            &lowered.kernels,
            &lowered.shaders,
            &user_modules,
        );
        let needed: Vec<usize> = match roots {
            Some(roots) => {
                optimization::optimize_module_from(&mut module, &roots);
                let reachable = module.reachable_from(&roots);
                (0..module.functions.len())
                    .filter(|index| reachable[*index])
                    .collect()
            }
            None => {
                optimization::optimize_module(&mut module);
                (0..module.functions.len()).collect()
            }
        };
        // Проверяются функции, которые будут выполняться (остальные не менялись).
        let verification_errors = verify_functions(&module, &needed);
        if !verification_errors.is_empty() {
            eprintln!("internal compiler error: an optimization produced malformed IR");
            for error in &verification_errors {
                eprintln!("  {error}");
            }
            return ExitCode::from(3);
        }
    }
    match output_kind {
        ProgramOutput::Memory => ExitCode::SUCCESS,
        ProgramOutput::Build { output } => {
            build_executable(&module, gpu_program, path, output.as_deref())
        }
        ProgramOutput::Run(options) => {
            if let Err(exit_code) = attach_video_card(&module, gpu_program, options) {
                return exit_code;
            }
            run_function(&module, options)
        }
        ProgramOutput::NativeTests(names, generator) => {
            run_native_tests(&module, names, *generator)
        }
        ProgramOutput::Test {
            use_interpreter_only,
            generator,
            name_filter,
        } => {
            // Только проверки самой программы: проверки библиотеки запускаются отдельно.
            let own_tests: Vec<_> = tests
                .iter()
                .copied()
                .filter(|test| {
                    module.functions[test.0]
                        .name
                        .rsplit_once('.')
                        .is_some_and(|(module_path, _)| user_modules.contains(module_path))
                })
                .filter(|test| {
                    name_filter.as_ref().is_none_or(|filter| {
                        module.functions[test.0].name.contains(filter.as_str())
                    })
                })
                .collect();
            run_tests(
                &module,
                &own_tests,
                &tests_that_stop,
                path,
                *use_interpreter_only,
                *generator,
            )
        }
        ProgramOutput::Benchmark {
            name_filter,
            generator,
        } => {
            let chosen: Vec<_> = benchmarks
                .iter()
                .copied()
                .filter(|benchmark| {
                    let name = &module.functions[benchmark.0].name;
                    name.rsplit_once('.')
                        .is_some_and(|(module_path, _)| user_modules.contains(module_path))
                        && name_filter
                            .as_ref()
                            .is_none_or(|filter| name.contains(filter.as_str()))
                })
                .collect();
            run_benchmarks(&module, &chosen, *generator)
        }
        _ => print_to_standard_output(&render_module(&module)).unwrap_or(ExitCode::SUCCESS),
    }
}

/// С каких функций начинается то, что будет исполнено: точка входа, проверки или замеры
/// программы, ядра и шейдеры. Оптимизируется только то, до чего от них можно дойти;
/// `None` — весь модуль (печать IR).
#[allow(clippy::too_many_arguments)]
fn optimization_roots(
    output_kind: &ProgramOutput,
    module: &Module,
    tests: &[intermediate_representation::FunctionId],
    tests_that_stop: &[intermediate_representation::FunctionId],
    benchmarks: &[intermediate_representation::FunctionId],
    kernels: &[(intermediate_representation::FunctionId, [u32; 3])],
    shaders: &[(
        intermediate_representation::FunctionId,
        intermediate_representation::ShaderStage,
        bool,
    )],
    user_modules: &std::collections::HashSet<String>,
) -> Option<Vec<intermediate_representation::FunctionId>> {
    let is_own = |function: &intermediate_representation::FunctionId| {
        module.functions[function.0]
            .name
            .rsplit_once('.')
            .is_some_and(|(module_path, _)| user_modules.contains(module_path))
    };
    let mut roots: Vec<_> = kernels.iter().map(|(kernel, _)| *kernel).collect();
    roots.extend(shaders.iter().map(|(shader, _, _)| *shader));
    match output_kind {
        ProgramOutput::Build { .. } => roots.extend(
            (0..module.functions.len())
                .map(intermediate_representation::FunctionId)
                .filter(|function| {
                    module.functions[function.0].name.rsplit('.').next() == Some("Main")
                }),
        ),
        ProgramOutput::Run(options) => match &options.function {
            Some(name) => roots.extend(module.function_by_name(name)),
            None => roots.extend(
                (0..module.functions.len())
                    .map(intermediate_representation::FunctionId)
                    .filter(|function| {
                        module.functions[function.0].name.rsplit('.').next() == Some("Main")
                    }),
            ),
        },
        ProgramOutput::NativeTests(names, _) => {
            roots.extend(
                names
                    .iter()
                    .filter_map(|name| module.function_by_name(name)),
            );
        }
        ProgramOutput::Test { .. } => {
            roots.extend(tests.iter().chain(tests_that_stop).copied().filter(is_own));
        }
        ProgramOutput::Benchmark { .. } => {
            roots.extend(benchmarks.iter().copied().filter(is_own));
        }
        _ => return None,
    }
    Some(roots)
}

/// Замеряет каждый `benchmark` в машинном коде: один прогон для разогрева (кэши, страницы
/// памяти), затем повторы, пока не наберётся секунда (не меньше 5 и не больше 1000
/// прогонов). Лучшее время показывает, сколько работа стоит без помех системы, медиана —
/// сколько обычно.
fn run_benchmarks(
    module: &Module,
    benchmarks: &[intermediate_representation::FunctionId],
    generator: CodeGenerator,
) -> ExitCode {
    const MINIMUM_RUNS: usize = 5;
    const MAXIMUM_RUNS: usize = 1000;
    const TIME_BUDGET: Duration = Duration::from_secs(1);
    for benchmark in benchmarks {
        let name = &module.functions[benchmark.0].name;
        let program = match CompiledProgram::compile_with(module, *benchmark, generator) {
            Ok(program) => program,
            Err(error) => {
                eprintln!("error: `{name}` cannot be compiled: {error}");
                return ExitCode::FAILURE;
            }
        };
        if let Err(error) = program.run(&[]) {
            eprintln!("error: `{name}` failed: {error}");
            return ExitCode::FAILURE;
        }
        let mut times = Vec::new();
        let started = Instant::now();
        while times.len() < MINIMUM_RUNS
            || (times.len() < MAXIMUM_RUNS && started.elapsed() < TIME_BUDGET)
        {
            let run_started = Instant::now();
            if let Err(error) = program.run(&[]) {
                eprintln!("error: `{name}` failed: {error}");
                return ExitCode::FAILURE;
            }
            times.push(run_started.elapsed());
        }
        times.sort_unstable();
        let line = format!(
            "benchmark {name} ... best {}, median {}, {} runs\n",
            show_duration(times[0]),
            show_duration(times[times.len() / 2]),
            times.len()
        );
        // Строка сразу: замеры долгие, человек видит, что идёт работа.
        if let Some(exit_code) = print_to_standard_output(&line) {
            return exit_code;
        }
    }
    if benchmarks.is_empty() {
        let _ = print_to_standard_output("no benchmarks\n");
    }
    ExitCode::SUCCESS
}

/// Время в удобных единицах: `850 ns`, `12.4 µs`, `3.21 ms`, `1.50 s`.
fn show_duration(duration: Duration) -> String {
    let nanoseconds = duration.as_secs_f64() * 1e9;
    if nanoseconds < 1e3 {
        format!("{nanoseconds:.0} ns")
    } else if nanoseconds < 1e6 {
        format!("{:.3} µs", nanoseconds / 1e3)
    } else if nanoseconds < 1e9 {
        format!("{:.3} ms", nanoseconds / 1e6)
    } else {
        format!("{:.3} s", nanoseconds / 1e9)
    }
}

/// Выполняет функцию интерпретатором. Из командной строки можно передать только числа
/// и `true`/`false`: их тип берётся из параметров функции.
/// Модуль SPIR-V программы (или почему его нет) и настройки пиксельных шейдеров.
type GpuModule = (
    Result<gpu_code::GpuProgram, String>,
    Vec<(String, gpu_device::Blending, gpu_device::Faces)>,
);

/// Модуль SPIR-V ядер и шейдеров программы и смешивание и стороны пиксельных шейдеров
/// по именам.
fn gpu_module(lowered: &lowering::LoweredProgram) -> GpuModule {
    let settings = lowered
        .fragment_settings
        .iter()
        .map(|(function, blending, faces)| {
            let blending = match blending {
                syntax_tree::Blending::Replace => gpu_device::Blending::Replace,
                syntax_tree::Blending::Alpha => gpu_device::Blending::Alpha,
                syntax_tree::Blending::Add => gpu_device::Blending::Add,
            };
            let faces = match faces {
                syntax_tree::Faces::Both => gpu_device::Faces::Both,
                syntax_tree::Faces::Front => gpu_device::Faces::Front,
            };
            (
                lowered.module.functions[function.0].name.clone(),
                blending,
                faces,
            )
        })
        .collect();
    let program = gpu_code::generate(
        &lowered.module,
        &lowered.kernels,
        &lowered.shaders,
        &lowered.group_kernels,
    );
    (program, settings)
}

/// Подключает видеокарту к машинному коду программы (`Gpu.Run` идёт на ней). Без
/// видеокарты ядра идут на процессоре; с `--gpu` это ошибка.
fn attach_video_card(
    module: &Module,
    gpu_program: Option<GpuModule>,
    options: &RunOptions,
) -> Result<(), ExitCode> {
    let required = options.processor == KernelPlace::VideoCard;
    let Some((program, settings)) = gpu_program else {
        if required && !options.use_interpreter {
            eprintln!(
                "error: `--gpu`: the program has no kernels or shaders (`kernel(...) function`, `vertex function`, `fragment function`)"
            );
            return Err(ExitCode::from(2));
        }
        return Ok(());
    };
    // Без `--gpu` программа идёт дальше на процессоре, но об этом говорится: рисование на
    // процессоре в десятки раз медленнее, и молча это выглядело бы как медленный язык.
    // Нет видеокарты вовсе (проверки без окна) — только с `--time`.
    let refuse = |reason: String, always: bool| {
        if required {
            eprintln!("error: `--gpu`: {reason}");
            Err(ExitCode::from(2))
        } else {
            if always || options.show_time {
                eprintln!("warning: kernels and drawing run on the processor: {reason}");
            }
            Ok(())
        }
    };
    let program = match program {
        Ok(program) => program,
        Err(error) => {
            return refuse(
                format!("the kernels cannot run on a video card: {error}"),
                true,
            );
        }
    };
    let device = match gpu_device::GpuDevice::open() {
        Ok(device) => device,
        Err(error) => return refuse(format!("no video card: {error}"), false),
    };
    match native_execution::GpuRunner::new(device, program, module, &settings) {
        Ok(runner) => {
            if options.show_time {
                eprintln!("video card: {}", runner.device_name());
            }
            native_execution::attach_gpu(runner);
            Ok(())
        }
        Err(error) => refuse(error, true),
    }
}

/// `flick build`: машинный код `Main` своим генератором — внутрь копии этого же файла
/// (`executable_image`): готовый файл при запуске выполняет программу.
fn build_executable(
    module: &Module,
    gpu_program: Option<GpuModule>,
    path: &str,
    output: Option<&str>,
) -> ExitCode {
    let mains: Vec<usize> = (0..module.functions.len())
        .filter(|index| module.functions[*index].name.rsplit('.').next() == Some("Main"))
        .collect();
    let main = match mains.as_slice() {
        [only] => intermediate_representation::FunctionId(*only),
        [] => {
            eprintln!("error: the program has no `Main` function");
            eprintln!("note: write `may_block function int32 Main(Array<Text> arguments)`");
            return ExitCode::from(2);
        }
        _ => {
            eprintln!("error: the program has several `Main` functions");
            return ExitCode::from(2);
        }
    };
    let function = &module.functions[main.0];
    let parameters: Vec<&IrType> = function
        .parameters
        .iter()
        .map(|parameter| function.value_type(*parameter))
        .collect();
    let takes_texts =
        matches!(parameters.as_slice(), [IrType::Array(element)] if **element == IrType::Text);
    if !(parameters.is_empty() || takes_texts) {
        eprintln!(
            "error: a built program's `Main` takes nothing or `Array<Text> arguments` (the command line)"
        );
        return ExitCode::from(2);
    }
    if !native_execution::own_code_runs_here() {
        eprintln!(
            "error: `flick build` needs our own code generator: x86-64 (Linux or Windows) with AVX2"
        );
        return ExitCode::from(2);
    }
    // План видеокарты: ядра и шейдеры, которые она не примет, идут на процессоре (как у
    // `flick run`), об этом — предупреждение.
    let gpu_setup = match gpu_program {
        None => None,
        Some((program, settings)) => {
            match program.and_then(|program| GpuSetup::new(program, module, &settings)) {
                Ok(setup) => Some(setup),
                Err(error) => {
                    eprintln!(
                        "warning: the built program runs its kernels and drawing on the processor: {error}"
                    );
                    None
                }
            }
        }
    };
    let image = match CompiledProgram::image(module, main, gpu_setup.as_ref()) {
        Ok(image) => image,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let host = match runtime_host() {
        Ok(host) => host,
        Err(error) => {
            eprintln!("error: cannot read the Flick runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    let executable = match executable_image::attach(&host, &image) {
        Ok(executable) => executable,
        Err(error) => {
            eprintln!("error: cannot build the executable: {error}");
            return ExitCode::FAILURE;
        }
    };
    let output = match output {
        Some(output) => PathBuf::from(output),
        // Имя программы: имя её папки или файла (без `.flick`) — в текущей папке.
        None => {
            let source = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
            let mut name = source
                .file_stem()
                .map_or_else(|| "program".into(), std::ffi::OsStr::to_os_string);
            name.push(std::env::consts::EXE_SUFFIX);
            PathBuf::from(name)
        }
    };
    if let Err(error) = write_executable(&output, &executable) {
        eprintln!("error: cannot write `{}`: {error}", output.display());
        return ExitCode::FAILURE;
    }
    println!(
        "built {} ({} KB of machine code)",
        output.display(),
        image.len().div_ceil(1024)
    );
    ExitCode::SUCCESS
}

/// Основа готовой программы: `flick_runtime` рядом с `flick` (среда без компилятора,
/// ~1 МБ). Если его нет — сам `flick` (тогда в программе и компилятор, ~15 МБ).
fn runtime_host() -> std::io::Result<Vec<u8>> {
    let this_file = std::env::current_exe()?;
    let runtime =
        this_file.with_file_name(format!("flick_runtime{}", std::env::consts::EXE_SUFFIX));
    match std::fs::read(&runtime) {
        Ok(runtime) => Ok(runtime),
        Err(_) => {
            eprintln!(
                "note: `{}` is not found, so the program carries the whole compiler; `cargo build --release --bin flick_runtime` makes it much smaller",
                runtime.display()
            );
            std::fs::read(this_file)
        }
    }
}

/// Пишет исполняемый файл (на Linux — с правом запуска).
fn write_executable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn run_function(module: &Module, options: &RunOptions) -> ExitCode {
    let main_name;
    let function_name = match &options.function {
        Some(function) => function.as_str(),
        None => {
            // Точка входа: единственная функция `Main` программы.
            let mains: Vec<&str> = module
                .functions
                .iter()
                .map(|function| function.name.as_str())
                .filter(|name| name.rsplit('.').next() == Some("Main"))
                .collect();
            match mains.as_slice() {
                [only] => {
                    main_name = (*only).to_string();
                    main_name.as_str()
                }
                [] => {
                    eprintln!("error: the program has no `Main` function");
                    eprintln!(
                        "note: write `may_block function int32 Main(Array<Text> arguments)`, or name the function to run: `flick run <path> <function>`"
                    );
                    return ExitCode::from(2);
                }
                several => {
                    eprintln!(
                        "error: the program has several `Main` functions: {}",
                        several.join(", ")
                    );
                    return ExitCode::from(2);
                }
            }
        }
    };
    let written_arguments = options.arguments.as_slice();
    let Some(function_id) = module.function_by_name(function_name) else {
        eprintln!("error: there is no function `{function_name}`");
        let mut names: Vec<&str> = module
            .functions
            .iter()
            .map(|function| function.name.as_str())
            .collect();
        names.sort_unstable();
        eprintln!("the program has these functions:\n  {}", names.join("\n  "));
        return ExitCode::from(2);
    };
    let function = &module.functions[function_id.0];
    // `Main(Array<Text> arguments)`: слова командной строки — тексты программы.
    let takes_texts = function.parameters.len() == 1
        && *function.value_type(function.parameters[0]) == IrType::Array(Box::new(IrType::Text));
    if takes_texts {
        return run_with_texts(module, function_id, options);
    }
    if written_arguments.len() != function.parameters.len() {
        eprintln!(
            "error: `{function_name}` takes {} argument(s), got {}",
            function.parameters.len(),
            written_arguments.len()
        );
        return ExitCode::from(2);
    }
    let mut arguments = Vec::new();
    for (written, parameter) in written_arguments.iter().zip(&function.parameters) {
        let parameter_type = function.value_type(*parameter);
        match parse_argument(written, parameter_type) {
            Some(value) => arguments.push(value),
            None => {
                eprintln!(
                    "error: `{written}` is not a value of type `{}`",
                    intermediate_representation::render_type(module, parameter_type)
                );
                eprintln!(
                    "note: only numbers and `true`/`false` can be passed from the command line"
                );
                return ExitCode::from(2);
            }
        }
    }

    // Программа выполняется `repeat` раз; печатается лучшее время — так замер не зависит от
    // случайных задержек системы и честно сравнивается с другими языками.
    let mut best_run_time = Duration::MAX;
    let (result, compile_time) = if options.use_interpreter {
        let mut result = Value::Unit;
        for _ in 0..options.repeat {
            let mut machine = Machine::new(module);
            let started = Instant::now();
            let outcome = machine.call(function_id, arguments.clone());
            // Вывод программы (`Console.Print`) — и при остановке тоже: он уже случился.
            if let Some(exit_code) = print_to_standard_output(machine.output()) {
                return exit_code;
            }
            match outcome {
                Ok(value) => result = value,
                Err(trap) => {
                    eprintln!("the program stopped: {trap}{}", place(&machine));
                    return ExitCode::from(TRAP_EXIT_CODE as u8);
                }
            }
            best_run_time = best_run_time.min(started.elapsed());
        }
        (result, None)
    } else {
        let started = Instant::now();
        let program = match CompiledProgram::compile_with(module, function_id, options.generator) {
            Ok(program) => program,
            Err(error) => {
                eprintln!("error: {error}");
                eprintln!("note: `flick run --interpreter` runs the program without machine code");
                return ExitCode::FAILURE;
            }
        };
        let compile_time = started.elapsed();
        let native_arguments: Vec<NativeValue> = arguments.iter().map(native_value).collect();
        let mut result = NativeValue::Unit;
        for _ in 0..options.repeat {
            let started = Instant::now();
            // Остановка программы в машинном коде завершает процесс сама (код 101).
            match program.run(&native_arguments) {
                Ok(value) => result = value,
                Err(error) => {
                    eprintln!("error: {error}");
                    return ExitCode::FAILURE;
                }
            }
            best_run_time = best_run_time.min(started.elapsed());
        }
        (interpreter_value(result), Some(compile_time))
    };
    // Точка входа `Main`: целый ответ — код завершения процесса, он не печатается.
    let entry_exit_code = match (&options.function, &result) {
        (None, Value::Integer(code)) => Some(ExitCode::from((code & 0xFF) as u8)),
        _ => None,
    };
    let text = match result {
        _ if entry_exit_code.is_some() => String::new(),
        Value::Unit => String::new(),
        // Текст печатается как есть, без кавычек: так результат можно передать дальше.
        Value::Text(text) => format!("{text}\n"),
        value => format!("{value}\n"),
    };
    let exit_code = print_to_standard_output(&text).unwrap_or(ExitCode::SUCCESS);
    if options.show_time {
        print_time_report(options, compile_time, best_run_time);
    }
    entry_exit_code.unwrap_or(exit_code)
}

/// `--time`: время перевода и выполнения, кадры экрана, время видеокарты.
fn print_time_report(options: &RunOptions, compile_time: Option<Duration>, run_time: Duration) {
    let runs = if options.repeat > 1 {
        format!(" (best of {} runs)", options.repeat)
    } else {
        String::new()
    };
    let run_time = run_time.as_secs_f64() * 1000.0;
    match compile_time {
        Some(compile_time) => eprintln!(
            "machine code: compiled in {:.3} ms, ran in {run_time:.3} ms{runs}",
            compile_time.as_secs_f64() * 1000.0
        ),
        None => eprintln!("interpreter: ran in {run_time:.3} ms{runs}"),
    }
    let (by_window, by_video_card, without_window) = screen::frame_counts();
    if by_window + by_video_card + without_window > 0 {
        eprintln!(
            "screen: {by_video_card} frames shown by the video card (Vulkan), {by_window} by the window (GDI), {without_window} without a window"
        );
    }
    if let Some(report) = gpu_device::wait_report() {
        eprintln!("{report}");
    }
}

/// Точка входа с аргументами командной строки: `Main(Array<Text> arguments)`. Целый
/// результат — код завершения процесса.
fn run_with_texts(
    module: &Module,
    function_id: intermediate_representation::FunctionId,
    options: &RunOptions,
) -> ExitCode {
    let texts = options.arguments.clone();
    let started = Instant::now();
    let mut compile_time = None;
    let result = if options.use_interpreter {
        let mut machine = Machine::new(module);
        let arguments = machine.allocate_array(
            texts
                .iter()
                .map(|text| Value::Text(text.as_str().into()))
                .collect(),
        );
        let outcome = machine.call(function_id, vec![arguments]);
        if let Some(exit_code) = print_to_standard_output(machine.output()) {
            return exit_code;
        }
        match outcome {
            Ok(value) => value,
            Err(trap) => {
                eprintln!("the program stopped: {trap}{}", place(&machine));
                return ExitCode::from(TRAP_EXIT_CODE as u8);
            }
        }
    } else {
        let program = match CompiledProgram::compile_with(module, function_id, options.generator) {
            Ok(program) => program,
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::FAILURE;
            }
        };
        compile_time = Some(started.elapsed());
        match program.run(&[NativeValue::Texts(texts)]) {
            Ok(value) => interpreter_value(value),
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::FAILURE;
            }
        }
    };
    if options.show_time {
        let run_time = started.elapsed() - compile_time.unwrap_or_default();
        print_time_report(options, compile_time, run_time);
    }
    match result {
        Value::Integer(code) => ExitCode::from((code & 0xFF) as u8),
        _ => ExitCode::SUCCESS,
    }
}

/// Итог проверки в интерпретаторе: успех или остановка — и что проверка вывела.
/// Итог проверки в интерпретаторе: ошибка с местом остановки (` at файл:строка:столбец`)
/// и вывод.
type InterpretedTest = (Result<(), (interpreter::Trap, String)>, String);

/// Проверки интерпретатором, по ядрам процессора: ответ — по порядку `tests`.
fn interpret_tests(
    module: &Module,
    tests: &[intermediate_representation::FunctionId],
) -> Vec<InterpretedTest> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<InterpretedTest>>> =
        tests.iter().map(|_| std::sync::Mutex::new(None)).collect();
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(tests.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            // Интерпретатор рекурсивен: потоку — стек как у главного с запасом.
            let _ = std::thread::Builder::new()
                .stack_size(64 * 1024 * 1024)
                .spawn_scoped(scope, || {
                    loop {
                        let position = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(test) = tests.get(position) else {
                            break;
                        };
                        let mut machine = Machine::new(module);
                        let outcome = machine
                            .call(*test, Vec::new())
                            .map(|_| ())
                            .map_err(|trap| (trap, place(&machine)));
                        // Экран проверки закрывается с ней: следующая откроет свой.
                        screen::close();
                        audio_output::close();
                        let output = machine.output().to_string();
                        *results[position]
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some((outcome, output));
                    }
                });
        }
    });
    results
        .into_iter()
        .map(|result| {
            result
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .unwrap_or_else(|| (Ok(()), String::new()))
        })
        .collect()
}

/// Запускает проверки по очереди. Каждая выполняется интерпретатором (эталон) и, если не
/// сказано иное, машинным кодом в отдельном процессе `flick run`: остановка машинного кода
/// завершает процесс, а проверки должны идти дальше. Проверка прошла, если обе её
/// версии закончились без остановки и вывели одно и то же.
fn run_tests(
    module: &Module,
    tests: &[intermediate_representation::FunctionId],
    tests_that_stop: &[intermediate_representation::FunctionId],
    path: &str,
    use_interpreter_only: bool,
    generator: CodeGenerator,
) -> ExitCode {
    screen::use_only_headless_screens();
    audio_output::use_only_silent_outputs();
    let mut report = String::new();
    let mut failed = 0;
    // Машинный код — одним процессом (разбор и перевод программы — один раз на все), и
    // одновременно с интерпретатором: проверки независимы. Интерпретатор раздаёт проверки
    // по ядрам процессора — у каждой своя машина, программа общая (только для чтения).
    let (interpreted, native_outputs) = std::thread::scope(|scope| {
        let native = (!use_interpreter_only).then(|| {
            let names: Vec<String> = tests
                .iter()
                .filter(|test| !tests_that_stop.contains(test))
                .map(|test| module.functions[test.0].name.clone())
                .collect();
            scope.spawn(move || native_test_outputs(path, &names, generator))
        });
        let interpreted = interpret_tests(module, tests);
        let native_outputs = match native {
            Some(handle) => handle.join().unwrap_or_default(),
            None => HashMap::new(),
        };
        (interpreted, native_outputs)
    });
    for (test, (outcome, expected_output)) in tests.iter().zip(interpreted) {
        let name = &module.functions[test.0].name;
        let mut problems: Vec<String> = Vec::new();
        if tests_that_stop.contains(test) {
            // `test Name stops`: остановка — это успех, а несбывшееся ожидание — нет.
            match &outcome {
                Ok(_) => {
                    problems.push("the test was expected to stop, but it finished".to_string())
                }
                Err((interpreter::Trap::ExpectationFailed, _)) => {
                    problems.push(expected_output.trim_end().to_string());
                }
                Err(_) => {
                    if !use_interpreter_only && let Some(problem) = native_does_not_stop(path, name)
                    {
                        problems.push(problem);
                    }
                }
            }
        } else if let Err((trap, place)) = &outcome {
            if !expected_output.is_empty() {
                problems.push(expected_output.trim_end().to_string());
            }
            if !matches!(trap, interpreter::Trap::ExpectationFailed) {
                problems.push(format!("the test stopped: {trap}{place}"));
            }
        } else if !use_interpreter_only {
            match native_outputs.get(name) {
                Some(Ok(actual_output)) if *actual_output == expected_output => {}
                Some(Ok(actual_output)) => problems.push(format!(
                    "machine code prints differently from the interpreter (a compiler bug):\ninterpreter:\n{expected_output}machine code:\n{actual_output}"
                )),
                Some(Err(problem)) => problems.push(problem.clone()),
                None => problems.push("machine code did not run this test".to_string()),
            }
        }
        if problems.is_empty() {
            report.push_str(&format!("test {name} ... ok\n"));
        } else {
            failed += 1;
            report.push_str(&format!("test {name} ... FAILED\n"));
            for problem in problems {
                for line in problem.lines() {
                    report.push_str(&format!("    {line}\n"));
                }
            }
        }
    }
    let test_word = if tests.len() == 1 { "test" } else { "tests" };
    report.push_str(&format!(
        "\n{} {test_word}: {} passed, {failed} failed\n",
        tests.len(),
        tests.len() - failed
    ));
    if let Some(exit_code) = print_to_standard_output(&report) {
        return exit_code;
    }
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Проверка `stops` в машинном коде: процесс `flick run` должен остановиться (код
/// остановки), а не закончиться успешно.
fn native_does_not_stop(path: &str, test_name: &str) -> Option<String> {
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => return Some(format!("cannot start machine code: {error}")),
    };
    let output = match std::process::Command::new(executable)
        .args(["run", path, test_name])
        .output()
    {
        Ok(output) => output,
        Err(error) => return Some(format!("cannot start machine code: {error}")),
    };
    (output.status.code() != Some(TRAP_EXIT_CODE))
        .then(|| "the interpreter stops, but machine code does not (a compiler bug)".to_string())
}

/// Метка записей `native-tests`: символ-разделитель записей не встречается в обычном выводе.
const NATIVE_TEST_MARK: &str = "\u{1e}flick-test ";

/// Выполняет проверки машинным кодом в процессах `flick native-tests`: обычно в одном.
/// Остановка машинного кода завершает процесс — тогда проверка, на которой он
/// остановился, считается упавшей, а остальные идут в новом процессе. Ответ — вывод
/// каждой проверки или описание беды.
fn native_test_outputs(
    path: &str,
    names: &[String],
    generator: CodeGenerator,
) -> HashMap<String, Result<String, String>> {
    let mut results = HashMap::new();
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => {
            for name in names {
                results.insert(
                    name.clone(),
                    Err(format!("cannot start machine code: {error}")),
                );
            }
            return results;
        }
    };
    let mut remaining: &[String] = names;
    while !remaining.is_empty() {
        let mut command = std::process::Command::new(&executable);
        command.arg("native-tests").arg(match generator {
            CodeGenerator::Own => "--own-code",
            CodeGenerator::Cranelift => "--cranelift",
        });
        let output = match command.arg(path).args(remaining).output() {
            Ok(output) => output,
            Err(error) => {
                for name in remaining {
                    results.insert(
                        name.clone(),
                        Err(format!("cannot start machine code: {error}")),
                    );
                }
                return results;
            }
        };
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr)
            .trim_end()
            .to_string();
        let finished = parse_native_records(&stdout, &mut results);
        if output.status.success() && finished == remaining.len() {
            break;
        }
        // Остановился на проверке номер `finished` (или не начал ни одной).
        if let Some(stopped) = remaining.get(finished) {
            results.insert(
                stopped.clone(),
                Err(format!(
                    "the interpreter passes, but machine code fails (a compiler bug):\n{stderr}"
                )),
            );
        }
        if finished == 0 && !output.status.success() && stderr.starts_with("error") {
            // Программа не перевелась в машинный код — дальше пробовать нечего.
            for name in remaining {
                results
                    .entry(name.clone())
                    .or_insert_with(|| Err(format!("machine code cannot run: {stderr}")));
            }
            break;
        }
        remaining = &remaining[(finished + 1).min(remaining.len())..];
    }
    results
}

/// Разбирает записи `native-tests`; ответ — сколько проверок закончилось.
fn parse_native_records(
    stdout: &str,
    results: &mut HashMap<String, Result<String, String>>,
) -> usize {
    let mut finished = 0;
    let mut rest = stdout;
    while let Some(start) = rest.find(NATIVE_TEST_MARK) {
        rest = &rest[start + NATIVE_TEST_MARK.len()..];
        let Some((header, after)) = rest.split_once('\n') else {
            break;
        };
        let mut words = header.splitn(3, ' ');
        let (Some(kind), Some(name)) = (words.next(), words.next()) else {
            break;
        };
        match kind {
            "output" => {
                let Some(length) = words.next().and_then(|length| length.parse::<usize>().ok())
                else {
                    break;
                };
                let Some(text) = after.get(..length) else {
                    break;
                };
                results.insert(name.to_string(), Ok(text.to_string()));
                finished += 1;
                rest = &after[length..];
            }
            "error" => {
                let message = words.next().unwrap_or_default();
                results.insert(
                    name.to_string(),
                    Err(format!("machine code cannot run this test: {message}")),
                );
                finished += 1;
                rest = after;
            }
            _ => rest = after,
        }
    }
    finished
}

/// `flick native-tests <путь> <имена>`: проверки машинным кодом по очереди. Перед каждой —
/// запись о начале, после — её вывод (длина в байтах и сам вывод); остановка машинного
/// кода завершает процесс посреди проверки, и `flick test` это видит.
fn run_native_tests(module: &Module, names: &[String], generator: CodeGenerator) -> ExitCode {
    use std::io::Write as _;
    screen::use_only_headless_screens();
    audio_output::use_only_silent_outputs();
    let mut stdout = std::io::stdout();
    for name in names {
        let _ = writeln!(stdout, "{NATIVE_TEST_MARK}start {name}");
        let _ = stdout.flush();
        let Some(function) = module.function_by_name(name) else {
            let _ = writeln!(
                stdout,
                "{NATIVE_TEST_MARK}error {name} there is no such test"
            );
            continue;
        };
        let record = match CompiledProgram::compile_with(module, function, generator)
            .and_then(|program| program.run_capturing_output(&[]))
        {
            Ok((_, output)) => {
                format!("{NATIVE_TEST_MARK}output {name} {}\n{output}", output.len())
            }
            Err(error) => {
                let message = error.to_string().replace('\n', " ");
                format!("{NATIVE_TEST_MARK}error {name} {message}\n")
            }
        };
        screen::close();
        audio_output::close();
        let _ = stdout.write_all(record.as_bytes());
        let _ = stdout.flush();
    }
    ExitCode::SUCCESS
}

/// `flick run [--interpreter] [--time] [--repeat N] <путь> <функция> [аргументы]`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RunOptions {
    /// `None` — точка входа программы `Main`.
    function: Option<String>,
    arguments: Vec<String>,
    use_interpreter: bool,
    show_time: bool,
    repeat: u32,
    /// Где выполняется `Gpu.Run`.
    processor: KernelPlace,
    /// Чем переводить в машинный код (основной — свой генератор, `--cranelift` — Cranelift).
    generator: CodeGenerator,
}

/// Где машинный код выполняет ядра (`Gpu.Run`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KernelPlace {
    /// На видеокарте, если она есть; иначе на процессоре.
    Automatic,
    /// Только на процессоре (`--cpu`).
    Processor,
    /// Только на видеокарте (`--gpu`): без неё — ошибка.
    VideoCard,
}

fn parse_run_options(written: &[String]) -> Option<(&str, RunOptions)> {
    let mut use_interpreter = false;
    let mut show_time = false;
    let mut repeat = 1;
    let mut processor = KernelPlace::Automatic;
    let mut generator = CodeGenerator::default_for_this_machine();
    let mut rest = written;
    while let Some((first, remaining)) = rest.split_first() {
        match first.as_str() {
            "--interpreter" => use_interpreter = true,
            "--time" => show_time = true,
            "--cpu" => processor = KernelPlace::Processor,
            "--gpu" => processor = KernelPlace::VideoCard,
            flag if chosen_generator(flag).is_some() => {
                generator = chosen_generator(flag).unwrap_or(generator);
            }
            "--repeat" => {
                let (count, after_count) = remaining.split_first()?;
                repeat = count.parse().ok().filter(|count| *count > 0)?;
                rest = after_count;
                continue;
            }
            _ => break,
        }
        rest = remaining;
    }
    // `flick run путь` и `flick run путь -- аргументы` — точка входа `Main`;
    // `flick run путь функция аргументы` — одна функция.
    let (path, function, arguments) = match rest {
        [path] => (path, None, &[][..]),
        [path, separator, arguments @ ..] if separator == "--" => (path, None, arguments),
        [path, function, arguments @ ..] => (path, Some(function.clone()), arguments),
        [] => return None,
    };
    Some((
        path,
        RunOptions {
            function,
            arguments: arguments.to_vec(),
            use_interpreter,
            show_time,
            repeat,
            processor,
            generator,
        },
    ))
}

fn native_value(value: &Value) -> NativeValue {
    match value {
        Value::Boolean(value) => NativeValue::Boolean(*value),
        Value::Integer(value) => NativeValue::Integer(*value),
        Value::Float(value) => NativeValue::Float(*value),
        Value::Text(value) => NativeValue::Text(value.to_string()),
        _ => NativeValue::Unit,
    }
}

fn interpreter_value(value: NativeValue) -> Value {
    match value {
        NativeValue::Unit => Value::Unit,
        NativeValue::Boolean(value) => Value::Boolean(value),
        NativeValue::Integer(value) => Value::Integer(value),
        NativeValue::Float(value) => Value::Float(value),
        NativeValue::Text(value) => Value::Text(value.into()),
        NativeValue::Texts(_) => Value::Unit,
    }
}

fn parse_argument(written: &str, parameter_type: &IrType) -> Option<Value> {
    match parameter_type {
        IrType::Boolean => match written {
            "true" => Some(Value::Boolean(true)),
            "false" => Some(Value::Boolean(false)),
            _ => None,
        },
        IrType::Integer(integer_type) => {
            let value: i128 = written.replace('_', "").parse().ok()?;
            integer_type
                .contains(value)
                .then_some(Value::Integer(value))
        }
        IrType::Float32 | IrType::Float64 => {
            let value: f64 = written.replace('_', "").parse().ok()?;
            Some(Value::Float(value))
        }
        IrType::Text => Some(Value::Text(written.into())),
        _ => None,
    }
}

/// `flick format [--check] <путь>`: приводит файлы к одному виду (`formatter`). С
/// `--check` ничего не пишет, а перечисляет файлы, которые изменились бы (код 1, если такие
/// есть) — для проверки перед отправкой кода.
/// Две замены одного файла конфликтуют, если задевают одни и те же байты (вставка
/// внутрь замены — тоже; две вставки в одну точку — тоже). Границы не считаются.
fn edits_conflict(first: &TextEdit, second: &TextEdit) -> bool {
    let (first, second) = (first.span, second.span);
    if first.is_empty() && second.is_empty() {
        return first.start == second.start;
    }
    if first.is_empty() {
        return second.start < first.start && first.start < second.end;
    }
    if second.is_empty() {
        return first.start < second.start && second.start < first.end;
    }
    first.start < second.end && second.start < first.end
}

/// `flick fix [--dry-run]`: применяет готовые правки сообщений по кругу (до 5 кругов).
/// Каждый круг программа проверяется заново: эффекты поднимаются по цепочке вызовов,
/// а одни правки открывают следующие. Конфликтующие замены ждут следующего круга.
fn fix_files(path: &str, dry_run: bool, upgrade: bool) -> ExitCode {
    let file_paths = match collect_source_paths(Path::new(path)) {
        Ok(file_paths) => file_paths,
        Err(error) => {
            eprintln!("error: cannot read `{path}`: {error}");
            return ExitCode::from(2);
        }
    };
    if file_paths.is_empty() {
        eprintln!("error: there are no `.flick` files in `{path}`");
        return ExitCode::from(2);
    }
    let names: Vec<String> = file_paths
        .iter()
        .map(|file_path| file_path.display().to_string())
        .collect();
    let mut texts = Vec::new();
    for file_path in &file_paths {
        match std::fs::read_to_string(file_path) {
            Ok(text) => texts.push(text),
            Err(error) => {
                eprintln!("error: cannot read `{}`: {error}", file_path.display());
                return ExitCode::from(2);
            }
        }
    }
    let originals = texts.clone();
    let mut report = String::new();
    let mut applied = 0usize;
    for _round in 0..5 {
        let mut source_files: Vec<SourceFile> = names
            .iter()
            .zip(&texts)
            .map(|(name, text)| SourceFile::new(name.clone(), text.clone()))
            .collect();
        program_checking::add_standard_library(&mut source_files);
        let checked = program_checking::check_program(&source_files);
        let mut chosen: Vec<Vec<TextEdit>> = vec![Vec::new(); names.len()];
        for (file_index, diagnostics) in checked.diagnostics.iter().enumerate() {
            for diagnostic in diagnostics {
                let Some(fix) = diagnostic.fixes.first() else {
                    continue;
                };
                let mut mapped: Vec<(usize, TextEdit)> = Vec::new();
                let mut writable = true;
                for edit in &fix.edits {
                    let target = match &edit.file {
                        None => file_index,
                        Some(name) => match names.iter().position(|own| own == name) {
                            Some(index) => index,
                            None => {
                                writable = false;
                                break;
                            }
                        },
                    };
                    if target >= names.len() {
                        writable = false;
                        break;
                    }
                    mapped.push((target, edit.clone()));
                }
                if !writable || mapped.is_empty() {
                    continue;
                }
                if mapped.iter().any(|(target, edit)| {
                    chosen[*target]
                        .iter()
                        .any(|accepted| edits_conflict(accepted, edit))
                }) {
                    continue;
                }
                for (target, edit) in mapped {
                    chosen[target].push(edit);
                }
                applied += 1;
                let place = source_files[file_index].locate(diagnostic.span.start);
                report.push_str(&format!(
                    "{}:{}: {}\n",
                    names[file_index], place.line, fix.description
                ));
            }
        }
        // `--upgrade`: канонические кодмоды (`x = x + y` → `x += y`) поверх обычных правок.
        if upgrade {
            for (target, edit) in program_checking::canonical_upgrades(
                &source_files,
                &checked.parsed,
                &checked.program,
                &checked.typed,
            ) {
                if target >= names.len()
                    || chosen[target]
                        .iter()
                        .any(|accepted| edits_conflict(accepted, &edit))
                {
                    continue;
                }
                let place = source_files[target].locate(edit.span.start);
                report.push_str(&format!(
                    "{}:{}: upgrade to canonical syntax\n",
                    names[target], place.line
                ));
                chosen[target].push(edit);
                applied += 1;
            }
        }
        let mut changed_this_round = false;
        for (index, edits) in chosen.iter_mut().enumerate() {
            if edits.is_empty() {
                continue;
            }
            changed_this_round = true;
            edits.sort_by_key(|edit| (edit.span.start, edit.span.end));
            for edit in edits.iter().rev() {
                texts[index].replace_range(edit.span.start..edit.span.end, &edit.replacement);
            }
        }
        if !changed_this_round {
            break;
        }
    }
    finish_fix(
        &file_paths,
        &names,
        &texts,
        &originals,
        &report,
        applied,
        dry_run,
    )
}

/// Записывает исправленные файлы (если не `--dry-run`), печатает отчёт и оставшиеся ошибки.
fn finish_fix(
    file_paths: &[PathBuf],
    names: &[String],
    texts: &[String],
    originals: &[String],
    report: &str,
    applied: usize,
    dry_run: bool,
) -> ExitCode {
    if !dry_run {
        for ((file_path, text), original) in file_paths.iter().zip(texts).zip(originals) {
            if text != original
                && let Err(error) = std::fs::write(file_path, text)
            {
                eprintln!("error: cannot write `{}`: {error}", file_path.display());
                return ExitCode::from(2);
            }
        }
    }
    let verb = if dry_run { "would apply" } else { "applied" };
    let summary = format!("{report}{verb} {applied} fix(es)\n");
    if let Some(exit_code) = print_to_standard_output(&summary) {
        return exit_code;
    }
    // Итог: что осталось после правок (ошибки, которым нужна рука человека).
    let mut source_files: Vec<SourceFile> = names
        .iter()
        .zip(texts)
        .map(|(name, text)| SourceFile::new(name.clone(), text.clone()))
        .collect();
    program_checking::add_standard_library(&mut source_files);
    let checked = program_checking::check_program(&source_files);
    for (source_file, diagnostics) in source_files.iter().zip(&checked.diagnostics) {
        for diagnostic in diagnostics {
            if diagnostic.severity == Severity::Error {
                eprintln!("\n{}", diagnostic.render(source_file));
            }
        }
    }
    if checked.has_errors() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn format_files(path: &str, only_check: bool) -> ExitCode {
    let file_paths = match collect_source_paths(Path::new(path)) {
        Ok(file_paths) => file_paths,
        Err(error) => {
            eprintln!("error: cannot read `{path}`: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut changed = Vec::new();
    let mut failed = false;
    for file_path in &file_paths {
        let name = file_path.display().to_string();
        let text = match std::fs::read_to_string(file_path) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("error: cannot read `{name}`: {error}");
                failed = true;
                continue;
            }
        };
        let formatted = match formatter::format_source(&name, &text) {
            Ok(formatted) => formatted,
            Err(message) => {
                eprintln!("error: {message}");
                failed = true;
                continue;
            }
        };
        if formatted == text {
            continue;
        }
        if !only_check && let Err(error) = std::fs::write(file_path, &formatted) {
            eprintln!("error: cannot write `{name}`: {error}");
            failed = true;
            continue;
        }
        changed.push(name);
    }
    let mut report = String::new();
    for name in &changed {
        report.push_str(&format!("{name}\n"));
    }
    let verb = if only_check {
        "would change"
    } else {
        "changed"
    };
    report.push_str(&format!(
        "{} of {} file(s) {verb}\n",
        changed.len(),
        file_paths.len()
    ));
    if let Some(exit_code) = print_to_standard_output(&report) {
        return exit_code;
    }
    if failed || (only_check && !changed.is_empty()) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Файл `.flick` или все файлы `.flick` в папке и её подпапках, в алфавитном порядке.
fn collect_source_paths(path: &Path) -> std::io::Result<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut file_paths = Vec::new();
    let mut folders = vec![path.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry_path = entry?.path();
            if entry_path.is_dir() {
                folders.push(entry_path);
            } else if entry_path
                .extension()
                .is_some_and(|extension| extension == "flick")
            {
                file_paths.push(entry_path);
            }
        }
    }
    file_paths.sort();
    Ok(file_paths)
}

/// Печатает текст. Возвращает код завершения, если печатать дальше нет смысла.
fn print_to_standard_output(text: &str) -> Option<ExitCode> {
    let mut output = BufWriter::new(std::io::stdout().lock());
    match output
        .write_all(text.as_bytes())
        .and_then(|()| output.flush())
    {
        Ok(()) => None,
        // Читатель закрыл трубу (например, `flick tokens file | head`): это не ошибка.
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Some(ExitCode::SUCCESS),
        Err(error) => {
            eprintln!("error: cannot write the output: {error}");
            Some(ExitCode::from(2))
        }
    }
}

/// `flick gpu`: модуль SPIR-V с ядрами программы и описание того, что каждое ядро ждёт.
fn write_gpu_module(
    module: &Module,
    kernels: &[(intermediate_representation::FunctionId, [u32; 3])],
    shaders: &[(
        intermediate_representation::FunctionId,
        intermediate_representation::ShaderStage,
        bool,
    )],
    groups: &[intermediate_representation::GroupKernel],
    fragment_settings: &[(
        intermediate_representation::FunctionId,
        syntax_tree::Blending,
        syntax_tree::Faces,
    )],
    output: &str,
) -> ExitCode {
    if kernels.is_empty() && shaders.is_empty() {
        eprintln!(
            "error: the program has no kernels or shaders (`kernel(64) function void Name(GpuThread thread, ...)`, `vertex function ...`, `fragment function ...`)"
        );
        return ExitCode::FAILURE;
    }
    let program = match gpu_code::generate(module, kernels, shaders, groups) {
        Ok(program) => program,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let bytes: Vec<u8> = program
        .words
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    if let Err(error) = std::fs::write(output, bytes) {
        eprintln!("error: cannot write `{output}`: {error}");
        return ExitCode::FAILURE;
    }
    let mut text = format!(
        "{output}: SPIR-V 1.3, {} words, {} kernel(s), {} shader(s)\n",
        program.words.len(),
        program.kernels.len(),
        program.shaders.len()
    );
    for kernel in &program.kernels {
        let [x, y, z] = kernel.group_size;
        text.push_str(&format!("\nkernel {} (group {x}×{y}×{z})\n", kernel.name));
        text.push_str(&resource_lines(module, &kernel.textures, &kernel.arrays));
        text.push_str(&format!(
            "  push constants: {} bytes (thread counts at 0, 4, 8; values at {:?})\n",
            kernel.push_constant_size, kernel.value_offsets
        ));
        if let Some(offset) = kernel.srgb_mask_offset {
            text.push_str(&format!(
                "  sRGB mask at {offset}: bit n set if the n-th written texture is sRGB\n"
            ));
        }
        if kernel.group_memory > 0 {
            text.push_str(&format!(
                "  group memory: {} bytes (ShareWithGroup)\n",
                kernel.group_memory
            ));
        }
        text.push_str("  set 1, binding 0: trap record {code, thread}\n");
    }
    for shader in &program.shaders {
        let stage = match shader.stage {
            intermediate_representation::ShaderStage::Vertex => "vertex",
            intermediate_representation::ShaderStage::Fragment => "fragment",
        };
        text.push_str(&format!("\n{stage} shader {}\n", shader.name));
        for (direction, slots) in [("in ", &shader.inputs), ("out", &shader.outputs)] {
            for slot in slots {
                let place = match slot.location {
                    Some(location) => format!("location {location}"),
                    None => "built-in".to_string(),
                };
                text.push_str(&format!(
                    "  {direction} {place}: {} {}\n",
                    intermediate_representation::render_type(module, &slot.value_type),
                    slot.field
                ));
            }
        }
        for slot in &shader.instance_inputs {
            text.push_str(&format!(
                "  in  location {} (per copy): {} {}\n",
                slot.location.unwrap_or(0),
                intermediate_representation::render_type(module, &slot.value_type),
                slot.field
            ));
        }
        if shader.instance_stride > 0 {
            text.push_str(&format!(
                "  copies: array elements of {} bytes (vertex input rate INSTANCE)\n",
                shader.instance_stride
            ));
        }
        text.push_str(&resource_lines(module, &shader.textures, &shader.arrays));
        // Настройки конвейера: смешивание цвета и стороны треугольников.
        if let Some((_, blending, faces)) = fragment_settings
            .iter()
            .find(|(function, _, _)| module.functions[function.0].name == shader.name)
        {
            let blending = match blending {
                syntax_tree::Blending::Replace => "replace (blending off)",
                syntax_tree::Blending::Alpha => {
                    "alpha (color: SRC_ALPHA, ONE_MINUS_SRC_ALPHA; alpha: ONE, ONE_MINUS_SRC_ALPHA; ADD)"
                }
                syntax_tree::Blending::Add => "add (ONE, ONE; ADD)",
            };
            let faces = match faces {
                syntax_tree::Faces::Both => "both (cull mode NONE)",
                syntax_tree::Faces::Front => {
                    "front only (cull mode BACK, front face COUNTER_CLOCKWISE)"
                }
            };
            text.push_str(&format!("  blend: {blending}\n  faces: {faces}\n"));
        }
        text.push_str(&format!(
            "  push constants: {} bytes (values at {:?})\n",
            shader.push_constant_size, shader.value_offsets
        ));
        text.push_str("  set 1, binding 0: trap record {code, thread}\n");
    }
    print_to_standard_output(&text).unwrap_or(ExitCode::SUCCESS)
}

/// Массивы и текстуры набора 0 — строками по номерам привязок.
fn resource_lines(
    module: &intermediate_representation::Module,
    textures: &[gpu_code::TextureBinding],
    arrays: &[gpu_code::ArrayBinding],
) -> String {
    let mut resources: Vec<(u32, String)> = Vec::new();
    for texture in textures {
        resources.push((texture.binding, texture_line(texture)));
    }
    for array in arrays {
        resources.push((
            array.binding,
            format!(
                "  set 0, binding {}: array of {} (stride {} bytes){}\n",
                array.binding,
                intermediate_representation::render_type(module, &array.element),
                array.stride,
                if array.is_atomic {
                    ", atomic counters"
                } else if array.is_written {
                    ", written"
                } else {
                    ", read only"
                }
            ),
        ));
    }
    resources.sort_by_key(|(binding, _)| *binding);
    resources.into_iter().map(|(_, line)| line).collect()
}

/// Строка `flick gpu` о текстуре: что привязать в Vulkan.
fn texture_line(texture: &gpu_code::TextureBinding) -> String {
    format!(
        "  set 0, binding {}: texture {} ({})\n",
        texture.binding,
        if texture.is_float { "RGBA32F" } else { "RGBA8" },
        if texture.is_written {
            format!(
                "storage image {}, written",
                if texture.is_float {
                    "R32G32B32A32_SFLOAT"
                } else {
                    "R8G8B8A8_UNORM"
                }
            )
        } else {
            format!(
                "combined image sampler: {}, {}; mip levels chosen and blended in the shader",
                if texture.sampling.nearest {
                    "nearest"
                } else {
                    "linear"
                },
                if texture.sampling.clamped {
                    "clamp to edge"
                } else {
                    "repeat"
                }
            )
        }
    )
}

/// ` at файл:строка:столбец` — где остановился интерпретатор (если известно), и строки
/// `called from ...` — откуда вызывалась функция остановки.
fn place(machine: &Machine) -> String {
    let mut text = machine
        .stop_position()
        .map(|position| format!(" at {position}"))
        .unwrap_or_default();
    // Одинаковые подряд (рекурсия) — одной строкой с числом.
    let callers = machine.stop_callers();
    let mut index = 0;
    while index < callers.len() {
        let repeats = callers[index..]
            .iter()
            .take_while(|caller| **caller == callers[index])
            .count();
        text.push_str(&format!("\n    called from {}", callers[index]));
        if repeats > 1 {
            text.push_str(&format!(" ({repeats} times)"));
        }
        index += repeats;
    }
    text
}

/// `flick memory`: счёт каждого региона программы (не библиотеки) — сколько байтов он займёт
/// самое большее, или почему это нельзя знать до запуска, и сравнение с ёмкостью.
fn print_region_usage(module: &Module, source_files: &[SourceFile]) {
    let place = |position: Option<intermediate_representation::SourcePosition>| {
        position
            .and_then(|position| {
                let file = source_files.get(position.file as usize)?;
                let at = file.locate(position.offset as usize);
                Some(format!("{}:{}", file.name(), at.line))
            })
            .unwrap_or_else(|| "(place unknown)".to_string())
    };
    let mut reports: Vec<_> = optimization::region_reports(module)
        .into_iter()
        // Только регионы, написанные в самой программе (`region … capacity`), а не в
        // библиотеке и не скрытые внутри вызовов вроде `Gpu.NewTexture`.
        .filter(|report| {
            report.position.is_some_and(|position| {
                source_files
                    .get(position.file as usize)
                    .filter(|file| !file.name().starts_with("<standard>"))
                    .and_then(|file| file.text().get(position.offset as usize..))
                    .is_some_and(|text| text.starts_with("region"))
            })
        })
        .collect();
    reports.sort_by_key(|report| {
        report
            .position
            .map(|position| (position.file, position.offset))
    });
    reports.dedup_by_key(|report| report.position);
    if reports.is_empty() {
        println!("the program creates no regions");
        return;
    }
    for report in reports {
        let capacity = report.capacity.map_or_else(
            || "a capacity known when it runs".to_string(),
            |bytes| format!("capacity {}", group_digits(bytes)),
        );
        println!(
            "{}  {}  ({capacity})",
            place(report.position),
            report.function
        );
        match report.usage {
            optimization::RegionUsage::AtMost(bytes) => {
                print!("  takes at most {} bytes", group_digits(bytes));
                match report.capacity {
                    Some(capacity) if bytes > capacity => println!(
                        " -- MORE than the capacity: set it to at least {}",
                        group_digits(bytes)
                    ),
                    Some(capacity) if capacity > 0 => println!(
                        " -- {}% of the capacity; {} would do",
                        bytes.saturating_mul(100).div_ceil(capacity),
                        group_digits(suggested_capacity(bytes))
                    ),
                    _ => println!(),
                }
            }
            optimization::RegionUsage::Unknown(reasons) => {
                println!("  known only when the program runs:");
                for reason in reasons {
                    println!("    {}: {}", place(reason.position), reason.reason);
                }
            }
        }
    }
}

/// Ёмкость с запасом: счёт, округлённый вверх до 64 байтов.
fn suggested_capacity(bytes: u64) -> u64 {
    bytes.max(1).div_ceil(64) * 64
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

/// `flick version`: коммит, из которого собран `flick` (`build.rs`).
fn show_version() -> ExitCode {
    match option_env!("FLICK_COMMIT").filter(|commit| !commit.is_empty()) {
        Some(commit) => println!("flick {}", commit.get(..7).unwrap_or(commit)),
        None => println!("flick (commit unknown)"),
    }
    ExitCode::SUCCESS
}
