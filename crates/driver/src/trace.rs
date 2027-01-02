//! `flick trace`: значения в точке программы без правки кода.
//!
//! Драйвер сам вставляет отладочные отметки (`Trace.Hit()` и `Trace.Value(label, value)`)
//! перед выбранной строкой, выполняет программу интерпретатором на неоптимизированном IR
//! и сообщает отметки: каждый проход через эту строку — значения локальных переменных
//! (или выражения `--print`), по желанию только при условии `--when`. Отметки не влияют
//! на вывод программы: машинный код их игнорирует, поэтому смысл программы не меняется.

use std::path::Path;
use std::process::ExitCode;

use diagnostics::{Severity, has_errors};
use intermediate_representation::IrType;
use interpreter::{Machine, Value};
use source_files::SourceFile;
use syntax_tree::{Block, ElseBranch, IfStatement, ItemKind, StatementKind, SyntaxTree};

/// Что спросил смотрящий: точка, что показывать, при каком условии и сколько проходов.
pub(crate) struct TraceOptions {
    /// Файл точки: как написано (путь или имя файла).
    pub at_file: String,
    pub at_line: usize,
    /// Выражения для показа (`--print`, через `;`); пусто — все локальные переменные.
    pub print: Vec<String>,
    /// Условие (`--when`): показывать только проходы, где оно верно.
    pub when: Option<String>,
    /// Сколько проходов показать (`--limit`, по умолчанию 1).
    pub limit: usize,
    pub as_json: bool,
    /// Функция для запуска: `None` — точка входа `Main`.
    pub function: Option<String>,
    pub arguments: Vec<String>,
}

/// `flick trace <путь> --at файл:строка [--print "a; b"] [--when "условие"] [--limit N]
/// [--json] [функция аргументы | -- аргументы]`.
pub(crate) fn parse_trace_options(written: &[String]) -> Option<(&str, TraceOptions)> {
    let (path, mut rest) = written.split_first()?;
    let mut at: Option<(String, usize)> = None;
    let mut print = Vec::new();
    let mut when = None;
    let mut limit = 1;
    let mut as_json = false;
    while let Some((first, remaining)) = rest.split_first() {
        match first.as_str() {
            "--at" => {
                let (value, after) = remaining.split_first()?;
                let (file, line) = value.rsplit_once(':')?;
                at = Some((
                    file.to_string(),
                    line.parse().ok().filter(|line| *line > 0)?,
                ));
                rest = after;
                continue;
            }
            "--print" => {
                let (value, after) = remaining.split_first()?;
                print = value
                    .split(';')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect();
                rest = after;
                continue;
            }
            "--when" => {
                let (value, after) = remaining.split_first()?;
                when = Some(value.clone());
                rest = after;
                continue;
            }
            "--limit" => {
                let (value, after) = remaining.split_first()?;
                limit = value.parse().ok().filter(|limit| *limit > 0)?;
                rest = after;
                continue;
            }
            "--json" => as_json = true,
            _ => break,
        }
        rest = remaining;
    }
    let (function, arguments) = match rest {
        [] => (None, &[][..]),
        [separator, arguments @ ..] if separator == "--" => (None, arguments),
        [function, arguments @ ..] => (Some(function.clone()), arguments),
    };
    let (at_file, at_line) = at?;
    Some((
        path,
        TraceOptions {
            at_file,
            at_line,
            print,
            when,
            limit,
            as_json,
            function,
            arguments: arguments.to_vec(),
        },
    ))
}

/// Найденная точка: куда вставить отметки и какие имена видны в этом месте.
struct TracePoint {
    /// Байт начала строки, перед которой вставляются отметки.
    line_start: usize,
    /// Отступ этой строки.
    indent: String,
    /// Имена локальных переменных, видимые в точке (без повторов от затенения).
    locals: Vec<String>,
    /// Точка внутри ядра или шейдера видеокарты: отметки там не работают.
    in_kernel: bool,
}

/// Файл точки: по полному пути, по концу пути или по имени файла.
fn find_file(source_files: &[SourceFile], written: &str) -> Option<usize> {
    let wanted = written.replace('\\', "/");
    source_files.iter().position(|file| {
        let name = file.name().replace('\\', "/");
        name == wanted
            || name.ends_with(&format!("/{wanted}"))
            || name.rsplit('/').next() == Some(wanted.as_str())
    })
}

/// Начало строки, содержащей этот байт, и её отступ.
fn line_start_and_indent(text: &str, offset: usize) -> (usize, String) {
    let start = text[..offset]
        .rfind('\n')
        .map_or(0, |position| position + 1);
    let indent: String = text[start..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    (start, indent)
}

/// Имена без повторов от затенения: последнее объявление имени побеждает.
fn visible_names(scope: &[String]) -> Vec<String> {
    let mut locals: Vec<String> = Vec::new();
    for name in scope.iter().rev() {
        if !locals.contains(name) {
            locals.push(name.clone());
        }
    }
    locals.reverse();
    locals
}

fn mark(
    point: &mut Option<TracePoint>,
    source: &SourceFile,
    offset: usize,
    scope: &[String],
    in_kernel: bool,
) {
    let (line_start, indent) = line_start_and_indent(source.text(), offset);
    *point = Some(TracePoint {
        line_start,
        indent,
        locals: visible_names(scope),
        in_kernel,
    });
}

/// Отметки в начале блока (тело цикла): первый проход — до первой команды тела.
fn mark_block_start(
    point: &mut Option<TracePoint>,
    source: &SourceFile,
    body: &Block,
    scope: &[String],
    loop_variable: Option<&str>,
    in_kernel: bool,
) {
    let mut scope = scope.to_vec();
    if let Some(name) = loop_variable {
        scope.push(name.to_string());
    }
    match body.statements.first() {
        Some(first) => mark(point, source, first.span.start, &scope, in_kernel),
        // Пустое тело: отметки перед закрывающей скобкой, с отступом тела.
        None => {
            let (line_start, indent) =
                line_start_and_indent(source.text(), body.span.end.saturating_sub(1));
            *point = Some(TracePoint {
                line_start,
                indent: format!("{indent}    "),
                locals: visible_names(&scope),
                in_kernel,
            });
        }
    }
}

fn find_in_tree(
    tree: &SyntaxTree,
    source: &SourceFile,
    target_line: usize,
    point: &mut Option<TracePoint>,
) {
    for item in &tree.items {
        match &item.kind {
            ItemKind::Function(function) => {
                let mut scope: Vec<String> = function
                    .parameters
                    .iter()
                    .map(|parameter| parameter.name.text.clone())
                    .collect();
                let in_kernel = function.kernel.is_some() || function.shader.is_some();
                find_in_block(
                    &function.body,
                    source,
                    target_line,
                    &mut scope,
                    in_kernel,
                    point,
                );
            }
            ItemKind::Extend(extend) => {
                let nested = SyntaxTree {
                    module: None,
                    items: extend.methods.clone(),
                };
                find_in_tree(&nested, source, target_line, point);
            }
            _ => {}
        }
        if point.is_some() {
            return;
        }
    }
}

fn find_in_block(
    block: &Block,
    source: &SourceFile,
    target_line: usize,
    scope: &mut Vec<String>,
    in_kernel: bool,
    point: &mut Option<TracePoint>,
) {
    for statement in &block.statements {
        let is_target = source.locate(statement.span.start).line == target_line;
        match &statement.kind {
            StatementKind::For(for_statement) => {
                if is_target {
                    mark_block_start(
                        point,
                        source,
                        &for_statement.body,
                        scope,
                        Some(&for_statement.variable.name.text),
                        in_kernel,
                    );
                    return;
                }
                scope.push(for_statement.variable.name.text.clone());
                find_in_block(
                    &for_statement.body,
                    source,
                    target_line,
                    scope,
                    in_kernel,
                    point,
                );
                scope.pop();
            }
            StatementKind::While(while_statement) => {
                if is_target {
                    mark_block_start(point, source, &while_statement.body, scope, None, in_kernel);
                    return;
                }
                find_in_block(
                    &while_statement.body,
                    source,
                    target_line,
                    scope,
                    in_kernel,
                    point,
                );
            }
            StatementKind::Loop(body) => {
                if is_target {
                    mark_block_start(point, source, body, scope, None, in_kernel);
                    return;
                }
                find_in_block(body, source, target_line, scope, in_kernel, point);
            }
            StatementKind::If(if_statement) => {
                if is_target {
                    mark(point, source, statement.span.start, scope, in_kernel);
                    return;
                }
                find_in_if(if_statement, source, target_line, scope, in_kernel, point);
            }
            StatementKind::Region(region) => {
                if is_target {
                    mark(point, source, statement.span.start, scope, in_kernel);
                    return;
                }
                // Имя региона не показывается: у региона нет вида литерала.
                find_in_block(&region.body, source, target_line, scope, in_kernel, point);
            }
            StatementKind::Hardware(body) | StatementKind::Parallel(body) => {
                if is_target {
                    mark(point, source, statement.span.start, scope, in_kernel);
                    return;
                }
                find_in_block(body, source, target_line, scope, in_kernel, point);
            }
            StatementKind::VariableDeclaration(declaration) => {
                if is_target {
                    mark(point, source, statement.span.start, scope, in_kernel);
                    return;
                }
                scope.push(declaration.name.text.clone());
            }
            _ => {
                if is_target {
                    mark(point, source, statement.span.start, scope, in_kernel);
                    return;
                }
            }
        }
        if point.is_some() {
            return;
        }
    }
}

fn find_in_if(
    if_statement: &IfStatement,
    source: &SourceFile,
    target_line: usize,
    scope: &mut Vec<String>,
    in_kernel: bool,
    point: &mut Option<TracePoint>,
) {
    find_in_block(
        &if_statement.then_block,
        source,
        target_line,
        scope,
        in_kernel,
        point,
    );
    if point.is_some() {
        return;
    }
    match &if_statement.else_branch {
        Some(ElseBranch::If(nested)) => {
            find_in_if(nested, source, target_line, scope, in_kernel, point);
        }
        Some(ElseBranch::Block(block)) => {
            find_in_block(block, source, target_line, scope, in_kernel, point);
        }
        None => {}
    }
}

/// Текст литерала Flick: кавычки и обратные слэши экранируются.
fn escape_text(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Отметки для вставки: «дошло сюда» и значения — все локальные или выражения `--print`,
/// под условием `--when`, если оно есть.
fn build_injection(point: &TracePoint, options: &TraceOptions) -> String {
    let shown: Vec<(String, String)> = if options.print.is_empty() {
        point
            .locals
            .iter()
            .map(|name| (name.clone(), name.clone()))
            .collect()
    } else {
        options
            .print
            .iter()
            .map(|expression| (expression.clone(), expression.clone()))
            .collect()
    };
    let mut lines = vec!["Trace.Hit()".to_string()];
    for (label, expression) in shown {
        lines.push(format!(
            "Trace.Value(\"{}\", {})",
            escape_text(&label),
            expression
        ));
    }
    let mut result = String::new();
    match &options.when {
        Some(condition) => {
            result.push_str(&format!(
                "{}if ({})\n{}{{\n",
                point.indent, condition, point.indent
            ));
            for line in lines {
                result.push_str(&format!("{}    {}\n", point.indent, line));
            }
            result.push_str(&format!("{}}}\n", point.indent));
        }
        None => {
            for line in lines {
                result.push_str(&format!("{}{}\n", point.indent, line));
            }
        }
    }
    result
}

/// `flick trace`: выполняет программу с отметками в точке и сообщает значения.
pub(crate) fn trace_program(path: &str, options: &TraceOptions) -> ExitCode {
    let file_paths = match crate::collect_source_paths(Path::new(path)) {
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
    let Some(file_index) = find_file(&source_files, &options.at_file) else {
        eprintln!("error: the program has no file `{}`", options.at_file);
        return ExitCode::from(2);
    };
    let parsed = parser::parse(&source_files[file_index]);
    if has_errors(&parsed.diagnostics) {
        for diagnostic in &parsed.diagnostics {
            eprintln!("\n{}", diagnostic.render(&source_files[file_index]));
        }
        return ExitCode::FAILURE;
    }
    let mut point = None;
    find_in_tree(
        &parsed.tree,
        &source_files[file_index],
        options.at_line,
        &mut point,
    );
    let Some(point) = point else {
        eprintln!(
            "error: line {} of `{}` does not start a statement",
            options.at_line, options.at_file
        );
        eprintln!(
            "note: the trace point is the first line of a statement; a loop header points at its body"
        );
        return ExitCode::from(2);
    };
    if point.in_kernel {
        eprintln!(
            "error: kernels and shaders run on the video card; trace marks work only in ordinary functions"
        );
        return ExitCode::from(2);
    }
    // Сначала проверяется исходная программа: её ошибки показывают настоящие строки.
    let mut original_files = source_files.clone();
    program_checking::add_standard_library(&mut original_files);
    let original = program_checking::check_program(&original_files);
    if original.has_errors() {
        for (source_file, diagnostics) in original_files.iter().zip(&original.diagnostics) {
            for diagnostic in diagnostics {
                if diagnostic.severity == Severity::Error {
                    eprintln!("\n{}", diagnostic.render(source_file));
                }
            }
        }
        return ExitCode::FAILURE;
    }
    // Отметки вставляются, и программа проверяется снова: ошибки теперь могут быть
    // только в выражениях `--print` / `--when` (или в их сочетании с кодом).
    let injection = build_injection(&point, options);
    let inserted_lines = injection.matches('\n').count();
    let name = source_files[file_index].name().to_string();
    let text = source_files[file_index].text().to_string();
    let new_text = format!(
        "{}{}{}",
        &text[..point.line_start],
        injection,
        &text[point.line_start..]
    );
    source_files[file_index] = SourceFile::new(name, new_text);
    program_checking::add_standard_library(&mut source_files);
    let checked = program_checking::check_program(&source_files);
    if checked.has_errors() {
        for (source_file, diagnostics) in source_files.iter().zip(&checked.diagnostics) {
            for diagnostic in diagnostics {
                if diagnostic.severity == Severity::Error {
                    eprintln!("\n{}", diagnostic.render(source_file));
                }
            }
        }
        eprintln!(
            "\nnote: the trace point inserts {inserted_lines} line(s); places after it are shifted down"
        );
        return ExitCode::FAILURE;
    }
    let files = program_checking::program_files(&source_files, &checked.parsed);
    let lowered = lowering::lower_program(&files, &checked.program, &checked.typed);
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
    run_with_trace(&lowered.module, options)
}

/// Запуск интерпретатором с записью отметок: функция — `Main` или названная.
fn run_with_trace(
    module: &intermediate_representation::Module,
    options: &TraceOptions,
) -> ExitCode {
    let main_name;
    let function_name = match &options.function {
        Some(function) => function.as_str(),
        None => {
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
                    eprintln!(
                        "error: the program has no `Main` function; name the function to run"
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
    let Some(function_id) = module.function_by_name(function_name) else {
        eprintln!("error: there is no function `{function_name}`");
        return ExitCode::from(2);
    };
    let function = &module.functions[function_id.0];
    let takes_texts = function.parameters.len() == 1
        && *function.value_type(function.parameters[0]) == IrType::Array(Box::new(IrType::Text));
    let mut machine = Machine::new(module);
    machine.enable_trace(options.limit);
    let outcome = if takes_texts {
        let arguments = machine.allocate_array(
            options
                .arguments
                .iter()
                .map(|text| Value::Text(text.as_str().into()))
                .collect(),
        );
        machine.call(function_id, vec![arguments])
    } else {
        if options.arguments.len() != function.parameters.len() {
            eprintln!(
                "error: `{function_name}` takes {} argument(s), got {}",
                function.parameters.len(),
                options.arguments.len()
            );
            return ExitCode::from(2);
        }
        let mut arguments = Vec::new();
        for (written, parameter) in options.arguments.iter().zip(&function.parameters) {
            match crate::parse_argument(written, function.value_type(*parameter)) {
                Some(value) => arguments.push(value),
                None => {
                    eprintln!("error: `{written}` is not a value of the parameter type");
                    return ExitCode::from(2);
                }
            }
        }
        machine.call(function_id, arguments)
    };
    report(options, &machine, &outcome)
}

/// Отчёт: проходы через точку со значениями, затем вывод программы.
fn report(
    options: &TraceOptions,
    machine: &Machine,
    outcome: &Result<Value, interpreter::Trap>,
) -> ExitCode {
    let place = format!("{}:{}", options.at_file, options.at_line);
    // Отметка «дошло сюда» начинает проход; значения принадлежат последнему проходу.
    let mut hits: Vec<Vec<(&str, &str)>> = Vec::new();
    for event in machine.trace_events() {
        match &event.value {
            None => hits.push(Vec::new()),
            Some(value) => {
                if hits.is_empty() {
                    hits.push(Vec::new());
                }
                if let Some(last) = hits.last_mut() {
                    last.push((&event.label, value));
                }
            }
        }
    }
    let stopped = match outcome {
        Ok(_) => "end",
        Err(interpreter::Trap::TraceLimitReached) => "limit",
        Err(_) => "trap",
    };
    if options.as_json {
        let hits_json: Vec<String> = hits
            .iter()
            .map(|values| {
                let values: Vec<String> = values
                    .iter()
                    .map(|(label, value)| {
                        format!(
                            "{{\"label\":{},\"value\":{}}}",
                            json_quote(label),
                            json_quote(value)
                        )
                    })
                    .collect();
                format!("{{\"values\":[{}]}}", values.join(","))
            })
            .collect();
        let text = format!(
            "{{\"at\":{},\"hits\":[{}],\"stopped\":{},\"program_output\":{}}}\n",
            json_quote(&place),
            hits_json.join(","),
            json_quote(stopped),
            json_quote(machine.output())
        );
        return crate::print_to_standard_output(&text).unwrap_or(ExitCode::SUCCESS);
    }
    let mut text = String::new();
    if hits.is_empty() {
        text.push_str(&format!("{place}: the point was never reached\n"));
    } else {
        for values in &hits {
            let shown: Vec<String> = values
                .iter()
                .map(|(label, value)| format!("{label} = {value}"))
                .collect();
            text.push_str(&format!("{place}: {}\n", shown.join(", ")));
        }
    }
    text.push_str(&format!("{} hit(s), stopped: {stopped}\n", hits.len()));
    if !machine.output().is_empty() {
        text.push_str("--- program output ---\n");
        text.push_str(machine.output());
    }
    if let Some(exit_code) = crate::print_to_standard_output(&text) {
        return exit_code;
    }
    match outcome {
        Ok(_) | Err(interpreter::Trap::TraceLimitReached) => ExitCode::SUCCESS,
        Err(trap) => {
            eprintln!("the program stopped: {trap}{}", crate::place(machine));
            ExitCode::from(crate::TRAP_EXIT_CODE as u8)
        }
    }
}

/// Строка JSON в кавычках, с экранированием.
fn json_quote(text: &str) -> String {
    let mut result = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                result.push_str(&format!("\\u{:04x}", control as u32));
            }
            other => result.push(other),
        }
    }
    result.push('"');
    result
}
