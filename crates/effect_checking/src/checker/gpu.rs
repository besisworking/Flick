//! Код видеокарты (`gpu-v1.md`): ядро и всё, что оно вызывает, — подмножество Flick,
//! которое умеет видеокарта, и правило «свой элемент» для массивов, в которые ядро пишет.

use std::collections::{BTreeSet, HashSet};

use diagnostics::codes;
use name_resolution::{Location, Resolution, SymbolId, SymbolKind};
use source_files::{FileId, Span};
use syntax_tree::{
    Block, ElseBranch, Expression, ExpressionKind, MatchArmBody, PassingMode, Statement,
    StatementKind,
};
use type_checking::{Primitive, Type};

use super::EffectChecker;

/// Обход одной функции кода видеокарты.
struct GpuWalk {
    /// Ядро, от которого пришли (для сообщений).
    kernel_name: String,
    /// Функция — само ядро: в нём (и только в нём) есть массивы `GpuArray`.
    is_kernel: bool,
    /// Функция — само ядро или шейдер (а не то, что они вызывают).
    is_root: bool,
    /// «kernel» или «shader» — для сообщений.
    root_word: &'static str,
    /// `thread` ядра — первый параметр.
    thread: Option<SymbolId>,
    /// Массивы-параметры ядра: символ и пишет ли в него ядро (`exclusive`).
    arrays: Vec<(SymbolId, bool)>,
    /// Текстуры-параметры ядра или шейдера: символ и пишет ли в неё ядро (`exclusive`).
    textures: Vec<(SymbolId, bool)>,
    /// Массивы счётчиков (`GpuArrayAtomic`): только через их неделимые операции.
    atomic_arrays: Vec<SymbolId>,
    /// Больше нуля — внутри `if (thread.localIndex == 0)`: здесь один поток на группу.
    leader_depth: usize,
    /// Как ядро пишет в каждый массив: свой элемент потока или элемент группы
    /// (`array[thread.groupIndex]` у потока 0 группы) — и где впервые.
    write_modes: Vec<(SymbolId, bool, Span)>,
    /// Функции, которые вызывает эта функция (дальше проверяются и они).
    callees: Vec<usize>,
    /// Больше нуля — внутри выражения, о котором уже сказано.
    quiet: usize,
}

impl EffectChecker<'_> {
    pub(crate) fn check_gpu_code(&mut self) {
        let mut reported: BTreeSet<(usize, usize, usize, String)> = BTreeSet::new();
        for kernel in 0..self.functions.len() {
            let declaration = self.functions[kernel].declaration;
            let root_word = if declaration.kernel.is_some() {
                "kernel"
            } else if declaration.shader.is_some() {
                "shader"
            } else {
                continue;
            };
            let kernel_name = self.functions[kernel].display_name.clone();
            let mut visited: HashSet<usize> = HashSet::new();
            let mut pending = vec![kernel];
            while let Some(function) = pending.pop() {
                if !visited.insert(function) {
                    continue;
                }
                let errors =
                    self.walk_gpu_function(function, kernel == function, &kernel_name, root_word);
                let file = self.functions[function].file;
                for (span, message, help, callees) in errors {
                    pending.extend(callees);
                    let Some(span) = span else {
                        continue;
                    };
                    if reported.insert((file.0, span.start, span.end, message.clone())) {
                        self.current_file = file;
                        self.error(codes::GPU_RESTRICTION, span, message, Some(help));
                    }
                }
            }
        }
    }

    /// Ошибки функции (место, сообщение, подсказка) и последней строкой — её вызовы.
    #[allow(clippy::type_complexity)]
    fn walk_gpu_function(
        &mut self,
        function: usize,
        is_root: bool,
        kernel_name: &str,
        root_word: &'static str,
    ) -> Vec<(Option<Span>, String, String, Vec<usize>)> {
        let file = self.functions[function].file;
        let declaration = self.functions[function].declaration;
        let name = self.functions[function].display_name.clone();
        let is_kernel = is_root && declaration.kernel.is_some();
        let mut walk = GpuWalk {
            kernel_name: kernel_name.to_string(),
            is_kernel,
            is_root,
            root_word,
            thread: None,
            arrays: Vec::new(),
            textures: Vec::new(),
            atomic_arrays: Vec::new(),
            leader_depth: 0,
            write_modes: Vec::new(),
            callees: Vec::new(),
            quiet: 0,
        };
        let mut errors: Vec<(Option<Span>, String, String, Vec<usize>)> = Vec::new();
        for (position, parameter) in declaration.parameters.iter().enumerate() {
            let Some(symbol) = self.declared_symbol(file, parameter.name.span) else {
                continue;
            };
            let Some(parameter_type) = self.typed.local_types.get(&symbol) else {
                continue;
            };
            if is_kernel && position == 0 {
                walk.thread = Some(symbol);
                continue;
            }
            if self.is_named_builtin(parameter_type, "GroupValues") {
                errors.push((
                    Some(parameter.span),
                    format!("`{name}` cannot take `GroupValues`: they exist only in the kernel that shared them"),
                    "read the values in the kernel and pass them on".to_string(),
                    Vec::new(),
                ));
                continue;
            }
            if self.is_named_builtin(parameter_type, "GpuTexture")
                || self.is_named_builtin(parameter_type, "GpuTextureFloat")
            {
                if is_root {
                    walk.textures
                        .push((symbol, parameter.passing == Some(PassingMode::Exclusive)));
                } else {
                    errors.push((
                        Some(parameter.span),
                        format!("`{name}` runs on the GPU ({root_word} `{kernel_name}` calls it), so it cannot take a `GpuTexture`"),
                        "only the kernel or shader itself reads its textures; pass the colors instead".to_string(),
                        Vec::new(),
                    ));
                }
                continue;
            }
            if self.is_gpu_array(parameter_type) {
                if is_kernel && self.is_named_builtin(parameter_type, "GpuArrayAtomic") {
                    walk.atomic_arrays.push(symbol);
                } else if is_kernel {
                    walk.arrays
                        .push((symbol, parameter.passing == Some(PassingMode::Exclusive)));
                } else if is_root && !self.is_named_builtin(parameter_type, "GpuArrayAtomic") {
                    // Шейдер читает свой массив по любому номеру (писать — нельзя: он `shared`).
                    walk.arrays.push((symbol, false));
                } else {
                    let array_word = if self.is_named_builtin(parameter_type, "GpuArrayAtomic") {
                        "GpuArrayAtomic"
                    } else {
                        "GpuArray"
                    };
                    errors.push((
                        Some(parameter.span),
                        format!("`{name}` runs on the GPU ({root_word} `{kernel_name}` calls it), so it cannot take a `{array_word}`"),
                        "only the kernel or shader itself indexes its arrays; pass the elements instead".to_string(),
                        Vec::new(),
                    ));
                }
                continue;
            }
            if let Some(problem) = self.gpu_type_problem(parameter_type, 0) {
                errors.push((
                    Some(parameter.span),
                    self.gpu_message(&name, &walk, &format!("a `{problem}` parameter")),
                    gpu_help(),
                    Vec::new(),
                ));
            }
        }
        let mut found: Vec<(Span, String, String)> = Vec::new();
        self.gpu_block(file, &declaration.body, &mut walk, &name, &mut found);
        for (span, message, help) in found {
            errors.push((Some(span), message, help, Vec::new()));
        }
        errors.push((None, String::new(), String::new(), walk.callees));
        errors
    }

    fn gpu_message(&self, name: &str, walk: &GpuWalk, what: &str) -> String {
        if walk.is_root {
            format!(
                "{} `{name}` runs on the GPU, so it cannot use {what}",
                walk.root_word
            )
        } else {
            format!(
                "`{name}` runs on the GPU ({} `{}` calls it), so it cannot use {what}",
                walk.root_word, walk.kernel_name
            )
        }
    }

    fn gpu_block(
        &mut self,
        file: FileId,
        block: &Block,
        walk: &mut GpuWalk,
        name: &str,
        found: &mut Vec<(Span, String, String)>,
    ) {
        for statement in &block.statements {
            self.gpu_statement(file, statement, walk, name, found);
        }
    }

    fn gpu_statement(
        &mut self,
        file: FileId,
        statement: &Statement,
        walk: &mut GpuWalk,
        name: &str,
        found: &mut Vec<(Span, String, String)>,
    ) {
        let forbidden = match &statement.kind {
            StatementKind::Region(_) => Some("a `region`"),
            StatementKind::Parallel(_) => Some("`parallel`"),
            StatementKind::Hardware(_) => Some("`hardware`"),
            StatementKind::Assembly(_) => Some("`assembly`"),
            _ => None,
        };
        if let Some(what) = forbidden {
            found.push((
                statement.span,
                self.gpu_message(name, walk, what),
                gpu_help(),
            ));
            return;
        }
        match &statement.kind {
            StatementKind::VariableDeclaration(declaration) => {
                self.gpu_expression(file, &declaration.initializer, walk, name, found);
            }
            StatementKind::Assignment {
                target,
                operator,
                value,
            } => {
                self.gpu_expression(file, target, walk, name, found);
                self.gpu_expression(file, value, walk, name, found);
                // Составное присваивание с методом-знаком — вызов метода.
                if operator.is_some() {
                    let location = Location {
                        file,
                        span: statement.span,
                    };
                    if let Some(&method) = self.typed.call_targets.get(&location) {
                        self.gpu_call_target(method, statement.span, walk, name, found);
                    }
                }
            }
            StatementKind::Expression(expression) => {
                self.gpu_expression(file, expression, walk, name, found);
            }
            StatementKind::If(if_statement) => {
                let mut current = Some(if_statement);
                while let Some(branch) = current {
                    self.gpu_expression(file, &branch.condition, walk, name, found);
                    let is_leader =
                        self.is_group_leader_check(file, &branch.condition, walk.thread);
                    walk.leader_depth += usize::from(is_leader);
                    self.gpu_block(file, &branch.then_block, walk, name, found);
                    walk.leader_depth -= usize::from(is_leader);
                    current = match &branch.else_branch {
                        Some(ElseBranch::If(next)) => Some(next),
                        Some(ElseBranch::Block(block)) => {
                            self.gpu_block(file, block, walk, name, found);
                            None
                        }
                        None => None,
                    };
                }
            }
            StatementKind::For(for_statement) => {
                self.gpu_expression(file, &for_statement.iterable, walk, name, found);
                if let Some(maximum) = &for_statement.maximum_iterations {
                    self.gpu_expression(file, maximum, walk, name, found);
                }
                self.gpu_block(file, &for_statement.body, walk, name, found);
            }
            StatementKind::While(while_statement) => {
                self.gpu_expression(file, &while_statement.condition, walk, name, found);
                self.gpu_block(file, &while_statement.body, walk, name, found);
            }
            StatementKind::Loop(body) => self.gpu_block(file, body, walk, name, found),
            StatementKind::Return(Some(value)) => {
                self.gpu_expression(file, value, walk, name, found);
            }
            _ => {}
        }
    }

    fn gpu_expression(
        &mut self,
        file: FileId,
        expression: &Expression,
        walk: &mut GpuWalk,
        name: &str,
        found: &mut Vec<(Span, String, String)>,
    ) {
        let location = Location {
            file,
            span: expression.span,
        };
        // Тип самого выражения: текст, регион, `uint64`... Одно сообщение на выражение:
        // его части дальше проверяются молча (но вызовы в них всё равно собираются).
        let mut silenced = false;
        if walk.quiet == 0
            && let Some(value_type) = self.typed.expression_types.get(&location)
            && !self.is_gpu_array(value_type)
            && let Some(problem) = self.gpu_type_problem(value_type, 0)
        {
            found.push((
                expression.span,
                self.gpu_message(name, walk, &format!("`{problem}`")),
                gpu_help(),
            ));
            walk.quiet += 1;
            silenced = true;
        }
        self.gpu_expression_parts(file, expression, location, walk, name, found);
        if silenced {
            walk.quiet -= 1;
        }
    }

    fn gpu_expression_parts(
        &mut self,
        file: FileId,
        expression: &Expression,
        location: Location,
        walk: &mut GpuWalk,
        name: &str,
        found: &mut Vec<(Span, String, String)>,
    ) {
        match &expression.kind {
            ExpressionKind::Name(path_name) => {
                if let Some(symbol) = self.referenced(file, path_name.span) {
                    if self.is_group_values(symbol) {
                        found.push((
                            expression.span,
                            format!(
                                "kernel `{name}` reads `{}` only by thread: `{}[i]` or `{}.Count()`",
                                path_name.text, path_name.text, path_name.text
                            ),
                            "values shared with the group live in the group's memory; they cannot be copied"
                                .to_string(),
                        ));
                    } else if walk.atomic_arrays.contains(&symbol) {
                        found.push((
                            expression.span,
                            format!(
                                "kernel `{name}` uses `{}` only through its atomic operations: `{}.AddWrapping(i, 1)`",
                                path_name.text, path_name.text
                            ),
                            "a `GpuArrayAtomic` cannot be copied or passed on inside the GPU code"
                                .to_string(),
                        ));
                    } else if walk.textures.iter().any(|(texture, _)| *texture == symbol) {
                        found.push((
                            expression.span,
                            format!(
                                "{} `{name}` uses `{}` only through its methods: `{}.Read(x, y)`, `{}.Sample(point)`",
                                walk.root_word, path_name.text, path_name.text, path_name.text
                            ),
                            "a `GpuTexture` cannot be copied or passed on inside the GPU code"
                                .to_string(),
                        ));
                    } else if walk.arrays.iter().any(|(array, _)| *array == symbol) {
                        found.push((
                            expression.span,
                            format!(
                                "{} `{name}` uses `{}` only by its elements: `{}[{}]`",
                                walk.root_word,
                                path_name.text,
                                path_name.text,
                                if walk.is_kernel { "thread.index" } else { "i" }
                            ),
                            "a `GpuArray` cannot be copied or passed on inside the GPU code"
                                .to_string(),
                        ));
                    } else if matches!(
                        self.program.symbol(symbol).kind,
                        SymbolKind::Function | SymbolKind::Method { .. }
                    ) {
                        found.push((
                            expression.span,
                            self.gpu_message(name, walk, "functions as values"),
                            "call the function directly: the GPU has no indirect calls".to_string(),
                        ));
                    }
                }
            }
            ExpressionKind::Index { object, index } => {
                let is_group_values = matches!(&object.kind, ExpressionKind::Name(values_name)
                    if self.referenced(file, values_name.span)
                        .is_some_and(|symbol| self.is_group_values(symbol)));
                if is_group_values {
                    // `values[i]`: любой поток группы — значения уже общие.
                } else if let ExpressionKind::Name(array_name) = &object.kind
                    && let Some(symbol) = self.referenced(file, array_name.span)
                    && let Some(&(_, writes)) =
                        walk.arrays.iter().find(|(array, _)| *array == symbol)
                {
                    // Массив, в который ядро пишет: каждый поток — только свой элемент, или
                    // поток 0 группы — элемент своей группы.
                    let by_group = writes
                        && walk.leader_depth > 0
                        && self.is_thread_field(file, index, walk.thread, "groupIndex");
                    if by_group || (writes && self.is_own_element(file, index, walk.thread)) {
                        match walk.write_modes.iter().find(|(array, _, _)| *array == symbol) {
                            Some(&(_, mode, _)) if mode != by_group => found.push((
                                index.span,
                                format!(
                                    "kernel `{name}` writes `{}` both by thread (`[thread.index]`) and by group (`[thread.groupIndex]`)",
                                    array_name.text
                                ),
                                "the element of group 3 is also the element of thread 3: use one way per array"
                                    .to_string(),
                            )),
                            Some(_) => {}
                            None => walk.write_modes.push((symbol, by_group, index.span)),
                        }
                    } else if writes {
                        found.push((
                            index.span,
                            format!(
                                "kernel `{name}` writes into `{}`, so each thread uses only its own element: `{}[thread.index]`",
                                array_name.text, array_name.text
                            ),
                            "other threads change the other elements at the same time; read them from a `shared` array; one result per group is `array[thread.groupIndex]` inside `if (thread.localIndex == 0)`"
                                .to_string(),
                        ));
                    }
                } else {
                    self.gpu_expression(file, object, walk, name, found);
                }
                self.gpu_expression(file, index, walk, name, found);
            }
            ExpressionKind::Member { object, .. } => {
                self.gpu_expression(file, object, walk, name, found);
            }
            ExpressionKind::Call {
                callee, arguments, ..
            } => {
                if let Some(&target) = self.typed.call_targets.get(&location) {
                    self.gpu_call_target(target, expression.span, walk, name, found);
                    // Получатель метода (`numbers.Count()`, `vector.Length()`).
                    if let ExpressionKind::Member { object, member } = &callee.kind
                        && let ExpressionKind::Name(texture_name) = &object.kind
                        && let Some(&(_, writes)) =
                            self.referenced(file, texture_name.span).and_then(|symbol| {
                                walk.textures.iter().find(|(texture, _)| *texture == symbol)
                            })
                    {
                        self.gpu_texture_call(
                            file,
                            (&texture_name.text, writes),
                            &member.text,
                            arguments,
                            expression.span,
                            walk,
                            name,
                            found,
                        );
                    } else if let ExpressionKind::Member { object, .. } = &callee.kind {
                        let is_array_count = matches!(&object.kind, ExpressionKind::Name(array_name)
                        if self.referenced(file, array_name.span).is_some_and(|symbol| {
                            walk.arrays.iter().any(|(array, _)| *array == symbol)
                                || walk.atomic_arrays.contains(&symbol)
                                || self.is_group_values(symbol)
                        }));
                        if !is_array_count {
                            self.gpu_expression(file, object, walk, name, found);
                        }
                    }
                } else {
                    found.push((
                        expression.span,
                        self.gpu_message(name, walk, "calls through function values"),
                        "call the function directly: the GPU has no indirect calls".to_string(),
                    ));
                }
                for argument in arguments {
                    self.gpu_expression(file, &argument.value, walk, name, found);
                }
            }
            ExpressionKind::Unary { operand, .. } => {
                if let Some(&target) = self.typed.call_targets.get(&location) {
                    self.gpu_call_target(target, expression.span, walk, name, found);
                }
                self.gpu_expression(file, operand, walk, name, found);
            }
            ExpressionKind::Binary { left, right, .. } => {
                if let Some(&target) = self.typed.call_targets.get(&location) {
                    self.gpu_call_target(target, expression.span, walk, name, found);
                }
                self.gpu_expression(file, left, walk, name, found);
                self.gpu_expression(file, right, walk, name, found);
            }
            ExpressionKind::Conditional {
                condition,
                when_true,
                when_false,
            } => {
                self.gpu_expression(file, condition, walk, name, found);
                self.gpu_expression(file, when_true, walk, name, found);
                self.gpu_expression(file, when_false, walk, name, found);
            }
            ExpressionKind::Parenthesized(inner) | ExpressionKind::Try(inner) => {
                self.gpu_expression(file, inner, walk, name, found);
            }
            ExpressionKind::ValueLiteral { fields, .. } => {
                for field in fields {
                    self.gpu_expression(file, &field.value, walk, name, found);
                }
            }
            ExpressionKind::Success(value) => {
                if let Some(value) = value {
                    self.gpu_expression(file, value, walk, name, found);
                }
            }
            ExpressionKind::Failure(value) => self.gpu_expression(file, value, walk, name, found),
            ExpressionKind::ArrayLiteral(elements) => {
                for element in elements {
                    self.gpu_expression(file, element, walk, name, found);
                }
            }
            ExpressionKind::TextTemplate(parts) => {
                for value in ExpressionKind::template_values(parts) {
                    self.gpu_expression(file, value, walk, name, found);
                }
            }
            ExpressionKind::Match(match_expression) => {
                for scrutinee in &match_expression.scrutinees {
                    self.gpu_expression(file, scrutinee, walk, name, found);
                }
                for arm in &match_expression.arms {
                    if let Some(guard) = &arm.guard {
                        self.gpu_expression(file, guard, walk, name, found);
                    }
                    match &arm.body {
                        MatchArmBody::Expression(value) => {
                            self.gpu_expression(file, value, walk, name, found);
                        }
                        MatchArmBody::Block(block) => {
                            self.gpu_block(file, block, walk, name, found);
                        }
                    }
                }
            }
            ExpressionKind::Lambda { body, .. } => match body.as_ref() {
                syntax_tree::LambdaBody::Expression(value) => {
                    self.gpu_expression(file, value, walk, name, found);
                }
                syntax_tree::LambdaBody::Block(block) => {
                    self.gpu_block(file, block, walk, name, found);
                }
            },
            ExpressionKind::IntegerLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::StringLiteral(_)
            | ExpressionKind::BooleanLiteral(_)
            | ExpressionKind::This => {}
        }
    }

    /// Вызов в коде видеокарты: своя функция проверяется дальше; из встроенных разрешены
    /// только методы чисел и векторов (`Floor`, `Length`, `int32.From`) и `Count()` массива.
    fn gpu_call_target(
        &mut self,
        target: SymbolId,
        span: Span,
        walk: &mut GpuWalk,
        name: &str,
        found: &mut Vec<(Span, String, String)>,
    ) {
        if let Some(&callee) = self.function_by_symbol.get(&target) {
            walk.callees.push(callee);
            return;
        }
        let symbol = self.program.symbol(target);
        let allowed = match symbol.kind {
            SymbolKind::Method { owner } => {
                let owner = self.program.symbol(owner);
                owner.location.is_none()
                    && (PRIMITIVE_NAMES.contains(&owner.name.as_str())
                        || (owner.name == "GpuArray" && symbol.name == "Count" && walk.is_root)
                        || (owner.name == "GpuArrayAtomic"
                            && symbol.name != "Release"
                            && walk.is_kernel)
                        || (owner.name == "GroupValues" && walk.is_kernel)
                        // Текстура бывает только у ядра или шейдера (иначе уже сказано о
                        // параметре).
                        || ((owner.name == "GpuTexture" || owner.name == "GpuTextureFloat")
                            && !matches!(
                                symbol.name.as_str(),
                                "Release" | "WritePixels" | "BuildMipmaps" | "Levels"
                            ))
                        || owner.name == "GpuThread")
            }
            // Варианты перечислений (`Option.Some(x)`) — просто значения.
            SymbolKind::EnumVariant { .. } => true,
            _ => false,
        };
        if !allowed {
            let callee_name = self.callee_name(target);
            found.push((
                span,
                self.gpu_message(name, walk, &format!("`{callee_name}`")),
                gpu_help(),
            ));
        }
    }

    /// Метод текстуры в ядре или шейдере. В текстуру, в которую ядро пишет, каждый поток
    /// пишет и читает только свою точку: `(thread.x, thread.y)`; сглаженное чтение (оно
    /// берёт соседние точки) — только у текстур для чтения.
    #[allow(clippy::too_many_arguments)]
    fn gpu_texture_call(
        &self,
        file: FileId,
        (texture, writes): (&str, bool),
        method: &str,
        arguments: &[syntax_tree::Argument],
        span: Span,
        walk: &GpuWalk,
        name: &str,
        found: &mut Vec<(Span, String, String)>,
    ) {
        if !writes {
            return;
        }
        match method {
            "Read" | "Write" => {
                let own = arguments.len() >= 2
                    && self.is_thread_field(file, &arguments[0].value, walk.thread, "x")
                    && self.is_thread_field(file, &arguments[1].value, walk.thread, "y");
                if !own {
                    found.push((
                        span,
                        format!(
                            "kernel `{name}` writes into `{texture}`, so each thread uses only its own point: `{texture}.{method}(thread.x, thread.y{})`",
                            if method == "Write" { ", color" } else { "" }
                        ),
                        "other threads change the other points at the same time; read them from a `shared` texture"
                            .to_string(),
                    ));
                }
            }
            method if method.starts_with("Sample") => found.push((
                span,
                format!(
                    "kernel `{name}` writes into `{texture}`, so it cannot `{method}` it: other threads change the points it would read"
                ),
                "sample a `shared` texture; each thread reads its own point with `Read(thread.x, thread.y)`"
                    .to_string(),
            )),
            _ => {}
        }
    }

    /// `thread.index`, где `thread` — первый параметр ядра.
    fn is_own_element(&self, file: FileId, index: &Expression, thread: Option<SymbolId>) -> bool {
        self.is_thread_field(file, index, thread, "index")
    }

    /// `thread.<field>`, где `thread` — первый параметр ядра.
    fn is_thread_field(
        &self,
        file: FileId,
        expression: &Expression,
        thread: Option<SymbolId>,
        field: &str,
    ) -> bool {
        match &expression.kind {
            ExpressionKind::Parenthesized(inner) => {
                self.is_thread_field(file, inner, thread, field)
            }
            ExpressionKind::Member { object, member } if member.text == field => {
                matches!(&object.kind, ExpressionKind::Name(name)
                    if thread.is_some() && self.referenced(file, name.span) == thread)
            }
            _ => false,
        }
    }

    /// `thread.localIndex == 0` (или `0 == thread.localIndex`): ровно один поток группы.
    fn is_group_leader_check(
        &self,
        file: FileId,
        condition: &Expression,
        thread: Option<SymbolId>,
    ) -> bool {
        let condition = match &condition.kind {
            ExpressionKind::Parenthesized(inner) => inner,
            _ => condition,
        };
        let ExpressionKind::Binary {
            operator: syntax_tree::BinaryOperator::Equal,
            left,
            right,
        } = &condition.kind
        else {
            return false;
        };
        let is_zero = |expression: &Expression| matches!(&expression.kind, ExpressionKind::IntegerLiteral(text) if text == "0");
        (self.is_thread_field(file, left, thread, "localIndex") && is_zero(right))
            || (is_zero(left) && self.is_thread_field(file, right, thread, "localIndex"))
    }

    fn referenced(&self, file: FileId, span: Span) -> Option<SymbolId> {
        match self.program.resolutions.get(&Location { file, span })? {
            Resolution::Reference(symbol) => Some(*symbol),
            _ => None,
        }
    }

    /// `GpuArray`, `GpuArrayAtomic` или `GpuTexture`: память, общая с процессором.
    fn is_gpu_array(&self, value_type: &Type) -> bool {
        self.is_named_builtin(value_type, "GpuArray")
            || self.is_named_builtin(value_type, "GpuArrayAtomic")
            || self.is_named_builtin(value_type, "GpuTexture")
            || self.is_named_builtin(value_type, "GpuTextureFloat")
    }

    /// Имя — значения группы (`let values = thread.ShareWithGroup(value)`).
    fn is_group_values(&self, symbol: SymbolId) -> bool {
        self.typed
            .local_types
            .get(&symbol)
            .is_some_and(|value_type| self.is_named_builtin(value_type, "GroupValues"))
    }

    fn is_named_builtin(&self, value_type: &Type, name: &str) -> bool {
        matches!(value_type, Type::Named { symbol, .. }
            if self.program.symbol(*symbol).location.is_none()
                && self.program.symbol(*symbol).name == name)
    }

    /// Что в типе видеокарта не умеет (название для сообщения) или `None`.
    fn gpu_type_problem(&self, value_type: &Type, depth: usize) -> Option<String> {
        if depth > 32 {
            return None;
        }
        match value_type {
            Type::Primitive(primitive) => match primitive {
                Primitive::Void
                | Primitive::Boolean
                | Primitive::Int32
                | Primitive::UInt32
                | Primitive::Float32
                | Primitive::Vector2Float32
                | Primitive::Vector3Float32
                | Primitive::Vector4Float32 => None,
                other => Some(other.name().to_string()),
            },
            Type::Named { symbol, arguments } => {
                let declared = self.program.symbol(*symbol);
                if declared.location.is_none() {
                    return match declared.name.as_str() {
                        "GpuThread" => None,
                        "GroupValues" => arguments
                            .iter()
                            .find_map(|argument| self.gpu_type_problem(argument, depth + 1)),
                        "Option" => arguments
                            .iter()
                            .find_map(|argument| self.gpu_type_problem(argument, depth + 1)),
                        other => Some(other.to_string()),
                    };
                }
                if let Some(base) = self.typed.distinct_bases.get(symbol) {
                    return self.gpu_type_problem(base, depth + 1);
                }
                if let Some(fields) = self.typed.struct_fields.get(symbol) {
                    return fields.iter().find_map(|field| {
                        let field_type = field.field_type.substitute_parameters(*symbol, arguments);
                        self.gpu_type_problem(&field_type, depth + 1)
                    });
                }
                if let Some(variants) = self.typed.enum_variants.get(symbol) {
                    return variants.iter().find_map(|variant| {
                        variant.payload.iter().find_map(|field| {
                            let field_type =
                                field.field_type.substitute_parameters(*symbol, arguments);
                            self.gpu_type_problem(&field_type, depth + 1)
                        })
                    });
                }
                None
            }
            Type::Range(inner) => self.gpu_type_problem(inner, depth + 1),
            Type::Function(_) => Some("function values".to_string()),
            Type::Dynamic(_) => Some("`dynamic` values".to_string()),
            Type::RegisterValue { .. } => Some("device registers".to_string()),
            Type::Parameter(_) | Type::Error => None,
        }
    }
}

/// Встроенные типы-примитивы: их методы (математика, преобразования) есть и на видеокарте;
/// недоступные видеокарте типы ловит проверка типов выражений.
const PRIMITIVE_NAMES: [&str; 15] = [
    "boolean",
    "int8",
    "int16",
    "int32",
    "int64",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "float32",
    "float64",
    "index",
    "vector2_float32",
    "vector3_float32",
    "vector4_float32",
];

fn gpu_help() -> String {
    "the GPU has 32-bit numbers, vectors and structs of them; no memory of its own, system calls or 64-bit numbers (see docs/gpu-v1.md)".to_string()
}
