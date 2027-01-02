//! Проверка одной функции: откуда данные каждого значения и куда их можно положить.

use std::collections::{BTreeSet, HashMap, HashSet};

use diagnostics::{Code, Diagnostic, codes};
use name_resolution::{Location, Resolution, ResolvedProgram, SymbolId, SymbolKind};
use source_files::{FileId, Span};
use syntax_tree::{
    Argument, Block, ElseBranch, Expression, ExpressionKind, FunctionDeclaration, IfStatement,
    Item, ItemKind, MatchArmBody, MatchExpression, PassingMode, Pattern, PatternKind, Statement,
    StatementKind,
};
use type_checking::{Type, TypedProgram};

/// Все функции и методы файла с телами.
pub(crate) fn function_declarations(items: &[Item]) -> Vec<&FunctionDeclaration> {
    let mut declarations = Vec::new();
    for item in items {
        match &item.kind {
            ItemKind::Function(declaration) => declarations.push(declaration),
            ItemKind::Extend(extend) => {
                for method in &extend.methods {
                    if let ItemKind::Function(declaration) = &method.kind {
                        declarations.push(declaration);
                    }
                }
            }
            _ => {}
        }
    }
    declarations
}

/// Откуда данные значения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Origin {
    /// Выделено в регионе этой функции; `site` — место выделения (для правила C:
    /// два массива из разных мест — разные данные).
    Allocation { region: SymbolId, site: Span },
    /// Данные вызывающего: параметр, `this` или регион, переданный параметром.
    Parameter(SymbolId),
    /// Постоянные данные программы (`[2, 3, 5]`, константа-таблица): живут всё время работы
    /// программы и не меняются.
    Frozen,
}

/// Сведения о переменной функции.
#[derive(Debug, Clone)]
struct LocalInfo {
    /// Регионы, внутри которых объявлена переменная (от внешнего к внутреннему).
    enclosing_regions: Vec<SymbolId>,
    is_parameter: bool,
}

/// Место, переданное в вызов: корень и путь полей и элементов (`state.cursor.x`,
/// `values[0..half]`).
#[derive(Debug, Clone)]
struct Place {
    root: SymbolId,
    path: Vec<Step>,
}

/// Шаг пути к месту.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Field(String),
    /// Элементы массива: известный промежуток `начало..конец` или любые (`None`).
    Elements(Option<(Bound, Bound)>),
}

/// Граница промежутка элементов: число или имя переменной (имена в функции не
/// повторяются, поэтому одно имя — одно значение в пределах одного выражения).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Bound {
    Constant(i128),
    Name(String),
}

impl Step {
    /// Могут ли два шага дойти до одних данных.
    fn may_meet(&self, other: &Step) -> bool {
        match (self, other) {
            (Step::Field(first), Step::Field(second)) => first == second,
            (
                Step::Elements(Some((first_start, first_end))),
                Step::Elements(Some((second_start, second_end))),
            ) => {
                // `values[0..half]` и `values[half..count]`: одна граница у обоих — не
                // пересекаются (срез с неверными границами остановил бы программу).
                if first_end == second_start || second_end == first_start {
                    return false;
                }
                match (first_start, first_end, second_start, second_end) {
                    (
                        Bound::Constant(first_start),
                        Bound::Constant(first_end),
                        Bound::Constant(second_start),
                        Bound::Constant(second_end),
                    ) => first_start < second_end && second_start < first_end,
                    _ => true,
                }
            }
            _ => true,
        }
    }
}

impl Place {
    fn overlaps(&self, other: &Place) -> bool {
        self.root == other.root
            && self
                .path
                .iter()
                .zip(&other.path)
                .all(|(first, second)| first.may_meet(second))
    }
}

/// Промежуток элементов, который называет индекс: `3` — `3..4`, `a..b` — `a..b`.
fn index_range(index: &Expression) -> Option<(Bound, Bound)> {
    let bound = |expression: &Expression| match &expression.kind {
        ExpressionKind::IntegerLiteral(text) => {
            let digits: String = text.chars().filter(|character| *character != '_').collect();
            digits.parse::<i128>().ok().map(Bound::Constant)
        }
        ExpressionKind::Name(name) => Some(Bound::Name(name.text.clone())),
        ExpressionKind::Parenthesized(inner) => match &inner.kind {
            ExpressionKind::Name(name) => Some(Bound::Name(name.text.clone())),
            _ => None,
        },
        _ => None,
    };
    match &index.kind {
        ExpressionKind::Binary {
            operator: syntax_tree::BinaryOperator::Range,
            left,
            right,
        } => Some((bound(left)?, bound(right)?)),
        ExpressionKind::IntegerLiteral(_) => {
            let Some(Bound::Constant(value)) = bound(index) else {
                return None;
            };
            Some((Bound::Constant(value), Bound::Constant(value + 1)))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// Сбор происхождения переменных (повторяется, пока что-то меняется).
    Collect,
    /// Проверка и сообщения.
    Check,
}

pub(crate) struct FunctionChecker<'a> {
    file: FileId,
    program: &'a ResolvedProgram,
    typed: &'a TypedProgram,
    pass: Pass,
    locals: HashMap<SymbolId, LocalInfo>,
    /// Регионы функции: какие регионы их окружают.
    regions: HashMap<SymbolId, Vec<SymbolId>>,
    /// Параметры типа `Region`.
    region_parameters: HashSet<SymbolId>,
    /// Разделы региона (`let part = try frame.NewPartition(n)`): переменная → регион, из
    /// которого вырезан раздел. Раздел живёт столько же, сколько его регион.
    partitions: HashMap<SymbolId, SymbolId>,
    origins: HashMap<SymbolId, BTreeSet<Origin>>,
    is_changed: bool,
    /// Переменные `for (exclusive ...)` и массивы, элементы которых они меняют.
    exclusive_elements: HashMap<SymbolId, SymbolId>,
    /// Массивы, которые сейчас меняет `for (exclusive ...)`.
    locked_roots: Vec<SymbolId>,
    /// Аргументы последнего проверенного вызова: для сравнения задач в `parallel`.
    last_call_arguments: Option<Vec<PassedArgument>>,
    /// Обязательства и результаты уже проверенных функций (см. `Summaries`).
    summaries: &'a Summaries,
    /// Номер каждого параметра этой функции (`this` — первый).
    parameter_positions: HashMap<SymbolId, usize>,
    /// Обязательства этой функции: что она кладёт из одного параметра в другой.
    found_requirements: BTreeSet<(usize, usize)>,
    /// Откуда данные значений, которые эта функция возвращает.
    found_results: BTreeSet<ResultSource>,
    diagnostics: Vec<Diagnostic>,
}

/// Обязательства функций перед вызывающими: `(a, b)` — функция кладёт данные параметра
/// номер `a` в данные параметра номер `b` (в его регион или в его поля). Сама функция не
/// знает, сколько живут данные вызывающего, поэтому проверяет это каждый вызов: данные
/// аргумента `a` должны жить не меньше данных аргумента `b`. Так обобщённая очередь может
/// класть элементы в свой массив без аннотаций времени жизни.
pub(crate) type Requirements = HashMap<SymbolId, BTreeSet<(usize, usize)>>;

/// Откуда может быть то, что функция возвращает: из данных параметра с этим номером или из
/// постоянных данных программы. Без этого результат вызова считался бы указывающим на
/// данные всех аргументов сразу, и `books[0] = try ReadCodebook(work, bits)` выглядело бы
/// как запись данных `work` в данные `bits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ResultSource {
    Parameter(usize),
    Frozen,
}

/// Сводки функций с телами, собранные до неподвижной точки.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Summaries {
    pub(crate) requirements: Requirements,
    pub(crate) results: HashMap<SymbolId, BTreeSet<ResultSource>>,
    /// Функции, для которых сводка результата известна (у остальных результат может
    /// указывать на данные любого аргумента).
    pub(crate) declared: HashSet<SymbolId>,
}

impl<'a> FunctionChecker<'a> {
    pub(crate) fn new(
        file: FileId,
        program: &'a ResolvedProgram,
        typed: &'a TypedProgram,
        summaries: &'a Summaries,
    ) -> Self {
        FunctionChecker {
            file,
            program,
            typed,
            pass: Pass::Collect,
            locals: HashMap::new(),
            regions: HashMap::new(),
            region_parameters: HashSet::new(),
            partitions: HashMap::new(),
            origins: HashMap::new(),
            is_changed: false,
            last_call_arguments: None,
            exclusive_elements: HashMap::new(),
            locked_roots: Vec::new(),
            summaries,
            parameter_positions: HashMap::new(),
            found_requirements: BTreeSet::new(),
            found_results: BTreeSet::new(),
            diagnostics: Vec::new(),
        }
    }

    /// Обязательства, найденные в проверенной функции.
    pub(crate) fn requirements(&self) -> &BTreeSet<(usize, usize)> {
        &self.found_requirements
    }

    /// Откуда данные возвращаемых значений проверенной функции.
    pub(crate) fn results(&self) -> &BTreeSet<ResultSource> {
        &self.found_results
    }

    /// Запоминает, что эти данные могут уйти из функции результатом.
    ///
    /// Постоянные данные отмечаются, только если значение целиком из них (`return Primes`).
    /// Смешанное значение — например, массив региона, элементы которого ссылаются на пустую
    /// таблицу-константу, — иначе стало бы «только для чтения» целиком: происхождение не
    /// различает уровни вложенности. Это то же упрощение, что было до сводок результатов.
    fn record_result(&mut self, origins: &BTreeSet<Origin>) {
        let only_frozen = origins.iter().all(|origin| *origin == Origin::Frozen);
        for origin in origins {
            if *origin == Origin::Frozen && !only_frozen {
                continue;
            }
            let source = match self.lifetime(*origin) {
                Origin::Parameter(parameter) => match self.parameter_positions.get(&parameter) {
                    Some(&position) => ResultSource::Parameter(position),
                    None => continue,
                },
                Origin::Frozen => ResultSource::Frozen,
                // Данные своего региона вернуть нельзя — об этом сообщает `return`.
                Origin::Allocation { .. } => continue,
            };
            self.found_results.insert(source);
        }
    }

    pub(crate) fn into_diagnostics(self) -> Vec<Diagnostic> {
        self.diagnostics
    }

    pub(crate) fn check(&mut self, declaration: &FunctionDeclaration) {
        if let Some(receiver) = &declaration.receiver
            && let Some(symbol) = self.declared_at(receiver.span)
        {
            self.declare_parameter(symbol);
            self.parameter_positions.insert(symbol, 0);
        }
        let first_parameter = usize::from(declaration.receiver.is_some());
        for (position, parameter) in declaration.parameters.iter().enumerate() {
            if let Some(symbol) = self.declared_at(parameter.name.span) {
                self.declare_parameter(symbol);
                self.parameter_positions
                    .insert(symbol, first_parameter + position);
                if self.is_region_type(self.typed.local_types.get(&symbol)) {
                    self.region_parameters.insert(symbol);
                }
            }
        }
        // Происхождение переменных растёт от прохода к проходу; проходов не больше, чем
        // нужно, чтобы значение дошло по цепочке присваиваний.
        for _ in 0..32 {
            self.is_changed = false;
            self.walk_block(&declaration.body, &mut Vec::new());
            if !self.is_changed {
                break;
            }
        }
        self.pass = Pass::Check;
        self.walk_block(&declaration.body, &mut Vec::new());
    }

    // ----- Помощники -----

    fn location(&self, span: Span) -> Location {
        Location {
            file: self.file,
            span,
        }
    }

    fn resolution(&self, span: Span) -> Option<&'a Resolution> {
        self.program.resolutions.get(&self.location(span))
    }

    fn declared_at(&self, span: Span) -> Option<SymbolId> {
        match self.resolution(span)? {
            Resolution::Declaration(symbol) => Some(*symbol),
            _ => None,
        }
    }

    fn referenced_at(&self, span: Span) -> Option<SymbolId> {
        match self.resolution(span)? {
            Resolution::Reference(symbol) => Some(*symbol),
            _ => None,
        }
    }

    fn name_of(&self, symbol: SymbolId) -> &'a str {
        &self.program.symbol(symbol).name
    }

    fn error(&mut self, code: Code, span: Span, message: String, help: &str) {
        if self.pass == Pass::Check {
            self.diagnostics
                .push(Diagnostic::error(code, message, span).with_help(help.to_string()));
        }
    }

    fn declare_parameter(&mut self, symbol: SymbolId) {
        self.locals.insert(
            symbol,
            LocalInfo {
                enclosing_regions: Vec::new(),
                is_parameter: true,
            },
        );
        self.add_origins(symbol, &BTreeSet::from([Origin::Parameter(symbol)]));
    }

    fn declare_local(&mut self, symbol: SymbolId, regions: &[SymbolId]) {
        self.locals.entry(symbol).or_insert_with(|| LocalInfo {
            enclosing_regions: regions.to_vec(),
            is_parameter: false,
        });
    }

    fn add_origins(&mut self, symbol: SymbolId, origins: &BTreeSet<Origin>) {
        let entry = self.origins.entry(symbol).or_default();
        for origin in origins {
            if entry.insert(*origin) {
                self.is_changed = true;
            }
        }
    }

    /// Число, `boolean` или `distinct` над ними.
    fn is_number_like(&self, value_type: &Type) -> bool {
        match value_type {
            Type::Primitive(_) => true,
            Type::Named { symbol, .. } => self
                .typed
                .distinct_bases
                .get(symbol)
                .is_some_and(|base| self.is_number_like(base)),
            _ => false,
        }
    }

    /// Встроенный `Text`.
    fn is_text(&self, value_type: &Type) -> bool {
        matches!(value_type, Type::Named { symbol, .. }
            if self.program.symbol(*symbol).location.is_none() && self.name_of(*symbol) == "Text")
    }

    fn is_region_type(&self, value_type: Option<&Type>) -> bool {
        let region = self
            .program
            .symbols
            .iter()
            .position(|symbol| symbol.location.is_none() && symbol.name == "Region");
        matches!(value_type, Some(Type::Named { symbol, .. }) if Some(symbol.0) == region)
    }

    fn expression_type(&self, expression: &Expression) -> Option<&'a Type> {
        self.typed
            .expression_types
            .get(&self.location(expression.span))
    }

    /// Может ли значение типа хранить данные из памяти (массивы, регионы). Числа и
    /// структуры из чисел — нет: их копия ни на что не указывает.
    fn carries_data_of_kind(
        &self,
        value_type: &Type,
        visited: &mut HashSet<SymbolId>,
        counts_text: bool,
    ) -> bool {
        match value_type {
            // Функция-значение — адрес кода, данных у неё нет (замыканий во Flick нет).
            Type::Primitive(_)
            | Type::Range(_)
            | Type::RegisterValue { .. }
            | Type::Function(_) => false,
            // `dynamic` указывает на копию значения в регионе.
            Type::Parameter(_) | Type::Error | Type::Dynamic(_) => true,
            Type::Named { symbol, arguments } => {
                let name = self.name_of(*symbol);
                if self.program.symbol(*symbol).location.is_none()
                    && (name == "Array"
                        || name == "Columns"
                        || name == "Region"
                        || name == "Atomic"
                        || (counts_text && name == "Text"))
                {
                    return true;
                }
                if arguments
                    .iter()
                    .any(|argument| self.carries_data_of_kind(argument, visited, counts_text))
                {
                    return true;
                }
                if !visited.insert(*symbol) {
                    return false;
                }
                if let Some(base) = self.typed.distinct_bases.get(symbol) {
                    return self.carries_data_of_kind(base, visited, counts_text);
                }
                let fields = self.typed.struct_fields.get(symbol).into_iter().flatten();
                let payloads = self
                    .typed
                    .enum_variants
                    .get(symbol)
                    .into_iter()
                    .flatten()
                    .flat_map(|variant| variant.payload.iter());
                fields
                    .chain(payloads)
                    .any(|field| self.carries_data_of_kind(&field.field_type, visited, counts_text))
            }
        }
    }

    /// Несёт ли данные ошибка, которую `try` вернёт из функции (у `Option` ошибки нет).
    fn try_error_carries_data(&self, inner: &Expression) -> bool {
        match self.expression_type(inner) {
            Some(Type::Named { symbol, .. })
                if self.program.symbol(*symbol).location.is_none()
                    && self.name_of(*symbol) == "Option" =>
            {
                false
            }
            Some(Type::Named { symbol, arguments })
                if self.program.symbol(*symbol).location.is_none()
                    && self.name_of(*symbol) == "Result"
                    && arguments.len() == 2 =>
            {
                self.carries_data_of_kind(&arguments[1], &mut HashSet::new(), true)
            }
            _ => true,
        }
    }

    fn expression_carries_data(&self, expression: &Expression) -> bool {
        self.expression_type(expression).is_none_or(|value_type| {
            self.carries_data_of_kind(value_type, &mut HashSet::new(), true)
        })
    }

    // ----- Время жизни -----

    /// Для сравнения времени жизни: данные, выделенные в регионе вызывающего (переданном
    /// параметром), живут как данные этого параметра.
    fn lifetime(&self, origin: Origin) -> Origin {
        match origin {
            Origin::Allocation { region, site } if self.partitions.contains_key(&region) => self
                .lifetime(Origin::Allocation {
                    region: self.partitions[&region],
                    site,
                }),
            Origin::Allocation { region, .. } if self.region_parameters.contains(&region) => {
                Origin::Parameter(region)
            }
            other => other,
        }
    }

    /// Переживут ли данные `origin` переменную `local`.
    fn outlives_local(&self, origin: Origin, local: SymbolId) -> bool {
        match self.lifetime(origin) {
            Origin::Parameter(_) | Origin::Frozen => true,
            // Параметр живёт до конца функции — дольше любого её региона.
            Origin::Allocation { region, .. } => self
                .locals
                .get(&local)
                .is_none_or(|info| info.enclosing_regions.contains(&region)),
        }
    }

    /// Переживут ли данные `origin` данные `target` (можно ли положить одно в другое).
    fn outlives_origin(&self, origin: Origin, target: Origin) -> bool {
        match (self.lifetime(origin), self.lifetime(target)) {
            // Постоянные данные живут дольше всего; в них самих ничего не кладут (запись
            // запрещена отдельно).
            (Origin::Frozen, _) | (_, Origin::Frozen) => true,
            (Origin::Parameter(_), Origin::Allocation { .. }) => true,
            (
                Origin::Allocation { region, .. },
                Origin::Allocation {
                    region: target_region,
                    ..
                },
            ) => {
                region == target_region
                    || self
                        .regions
                        .get(&target_region)
                        .is_some_and(|enclosing| enclosing.contains(&region))
            }
            (Origin::Parameter(first), Origin::Parameter(second)) => first == second,
            (Origin::Allocation { .. }, Origin::Parameter(_)) => false,
        }
    }

    /// Данные `origin` кладутся в данные `target` (сама функция или вызов `callee`).
    /// Если оба — данные параметров этой функции, решать вызывающему: это обязательство
    /// функции. Иначе данные должны жить не меньше. Возвращает `true`, если сообщена ошибка.
    fn require_stored(
        &mut self,
        origin: Origin,
        target: Origin,
        span: Span,
        callee: Option<SymbolId>,
    ) -> bool {
        if self.outlives_origin(origin, target) {
            return false;
        }
        if let (Origin::Parameter(source), Origin::Parameter(destination)) =
            (self.lifetime(origin), self.lifetime(target))
            && let (Some(&from), Some(&into)) = (
                self.parameter_positions.get(&source),
                self.parameter_positions.get(&destination),
            )
        {
            self.found_requirements.insert((from, into));
            return false;
        }
        let what = self.describe_origin(origin);
        let into = self.describe_origin(target);
        let message = match callee {
            Some(callee) => format!(
                "`{}` stores {what} in {into}, which would outlive it",
                self.name_of(callee)
            ),
            None => format!("{what} cannot be stored in {into}: it would outlive its region"),
        };
        self.error(codes::REGION_ESCAPE,
            span,
            message,
            "data may only point to data that lives at least as long (regions further out, or the caller's data)",
        );
        true
    }

    fn describe_origin(&self, origin: Origin) -> String {
        match origin {
            Origin::Allocation { region, .. } => {
                format!("data of region `{}`", self.name_of(region))
            }
            Origin::Parameter(parameter) if self.region_parameters.contains(&parameter) => {
                format!("data of region `{}`", self.name_of(parameter))
            }
            Origin::Parameter(parameter) => format!("data of `{}`", self.name_of(parameter)),
            Origin::Frozen => "read-only data".to_string(),
        }
    }

    /// Запись в постоянные данные программы невозможна: они лежат в памяти только для чтения.
    fn reject_frozen_change(&mut self, origins: &BTreeSet<Origin>, span: Span, what: &str) {
        if origins.contains(&Origin::Frozen) {
            self.error(
                codes::READ_ONLY_DATA,
                span,
                format!("{what} read-only data (a constant table or the bytes of a text)"),
                "copy it into a region first: `var copy = try frame.CopyOf(table)`",
            );
        }
    }

    // ----- Команды -----

    /// `parallel { A(x)  B(y) }`: правило C между задачами. То, что одна задача меняет
    /// (`exclusive`), другая не может ни менять, ни читать — иначе задачи, идущие
    /// одновременно, увидели бы данные наполовину изменёнными (гонка данных).
    fn walk_parallel(&mut self, body: &Block, regions: &mut Vec<SymbolId>) {
        let mut tasks: Vec<(String, Vec<PassedArgument>)> = Vec::new();
        for statement in &body.statements {
            self.last_call_arguments = None;
            self.walk_statement(statement, regions);
            let name = match &statement.kind {
                StatementKind::Expression(expression) => self
                    .typed
                    .call_targets
                    .get(&self.location(expression.span))
                    .map_or("this task", |target| self.name_of(*target)),
                _ => "this task",
            };
            if let Some(arguments) = self.last_call_arguments.take() {
                tasks.push((name.to_string(), arguments));
            }
        }
        // Регион в двух задачах: обе выделяли бы в нём память одновременно, сдвигая один
        // указатель «занято» — гонка. Регион получает не больше одной задачи блока.
        for (index, (first_task, first_arguments)) in tasks.iter().enumerate() {
            for argument in first_arguments.iter().filter(|argument| argument.is_region) {
                let other = tasks.iter().skip(index + 1).find(|(_, arguments)| {
                    arguments.iter().any(|other| {
                        other.is_region
                            && named_regions(other)
                                .iter()
                                .any(|region| named_regions(argument).contains(region))
                    })
                });
                if let Some((second_task, _)) = other {
                    self.error(codes::PARALLEL_CONFLICT,
                        argument.span,
                        format!(
                            "the same region is passed to `{first_task}` and `{second_task}` in one `parallel` block"
                        ),
                        "two tasks would allocate in one region at the same time; give each task its own region",
                    );
                }
            }
        }
        for (index, (changer, changed)) in tasks.iter().enumerate() {
            for argument in changed {
                if argument.passing != Some(PassingMode::Exclusive) || argument.is_region {
                    continue;
                }
                let conflict = tasks
                    .iter()
                    .enumerate()
                    .filter(|(other_index, _)| *other_index != index)
                    .find_map(|(_, (user, used))| {
                        used.iter()
                            .any(|other| !other.is_region && same_data(argument, other))
                            .then_some(user)
                    });
                if let Some(user) = conflict {
                    let name = argument.place.as_ref().map_or_else(
                        || "this value".to_string(),
                        |place| format!("`{}`", self.name_of(place.root)),
                    );
                    self.error(codes::PARALLEL_CONFLICT,
                        argument.span,
                        format!(
                            "{name} is changed by `{changer}` and also used by `{user}` in the same `parallel` block"
                        ),
                        "tasks in `parallel` run at the same time: data one task changes must not be visible to another (rule C); move one of the calls out of the block",
                    );
                }
            }
        }
    }

    fn walk_block(&mut self, block: &Block, regions: &mut Vec<SymbolId>) {
        for statement in &block.statements {
            self.walk_statement(statement, regions);
        }
    }

    fn walk_statement(&mut self, statement: &Statement, regions: &mut Vec<SymbolId>) {
        match &statement.kind {
            StatementKind::VariableDeclaration(declaration) => {
                // `let part = try frame.NewPartition(n)`: новый раздел, а не копия региона.
                if let Some(parent) = self.partition_parent(&declaration.initializer) {
                    if let Some(symbol) = self.declared_at(declaration.name.span) {
                        self.declare_local(symbol, regions);
                        self.partitions.insert(symbol, parent);
                    }
                    return;
                }
                let origins = self.origins_of(&declaration.initializer, regions);
                self.reject_region_copy(&declaration.initializer);
                if let Some(symbol) = self.declared_at(declaration.name.span) {
                    self.declare_local(symbol, regions);
                    self.check_store_into_local(&origins, symbol, declaration.initializer.span);
                    self.add_origins(symbol, &origins);
                }
            }
            StatementKind::Assignment { target, value, .. } => {
                let origins = self.origins_of(value, regions);
                self.reject_region_copy(value);
                self.check_assignment(target, &origins, value.span);
            }
            StatementKind::Expression(expression) => {
                self.origins_of(expression, regions);
            }
            StatementKind::If(if_statement) => self.walk_if(if_statement, regions),
            StatementKind::For(for_statement) => {
                let origins = self.origins_of(&for_statement.iterable, regions);
                if let Some(maximum) = &for_statement.maximum_iterations {
                    self.origins_of(maximum, regions);
                }
                let iterated_root =
                    place_of(&for_statement.iterable).and_then(|place| self.place_root(&place));
                if let Some(symbol) = self.declared_at(for_statement.variable.name.span) {
                    self.declare_local(symbol, regions);
                    self.add_origins(symbol, &origins);
                    if for_statement.variable.passing == Some(PassingMode::Exclusive)
                        && let Some(root) = iterated_root
                    {
                        self.exclusive_elements.insert(symbol, root);
                    }
                }
                let locks = for_statement.variable.passing == Some(PassingMode::Exclusive);
                if locks {
                    self.reject_frozen_change(
                        &origins,
                        for_statement.iterable.span,
                        "`for (exclusive ...)` would change",
                    );
                }
                if locks && let Some(root) = iterated_root {
                    self.locked_roots.push(root);
                }
                self.walk_block(&for_statement.body, regions);
                if locks && iterated_root.is_some() {
                    self.locked_roots.pop();
                }
            }
            StatementKind::While(while_statement) => {
                self.origins_of(&while_statement.condition, regions);
                if let Some(limit) = &while_statement.maximum_iterations {
                    self.origins_of(limit, regions);
                }
                self.walk_block(&while_statement.body, regions);
            }
            StatementKind::Loop(body) | StatementKind::Hardware(body) => {
                self.walk_block(body, regions)
            }
            StatementKind::Parallel(body) => self.walk_parallel(body, regions),
            // Регистры — целые числа: данных, на которые они бы указывали, нет.
            StatementKind::Assembly(assembly) => {
                for operand in &assembly.operands {
                    if let Some(value) = &operand.value {
                        self.origins_of(value, regions);
                    }
                }
            }
            StatementKind::Return(Some(value)) => {
                let origins = self.origins_of(value, regions);
                self.record_result(&origins);
                self.reject_region_copy(value);
                for origin in origins {
                    if let Origin::Allocation { region, .. } = self.lifetime(origin) {
                        self.error(codes::REGION_ESCAPE,
                            value.span,
                            format!(
                                "data of region `{}` cannot be returned: the region ends with its block",
                                self.name_of(region)
                            ),
                            "allocate it in a region the caller passes in: `shared Region frame`",
                        );
                    }
                }
            }
            StatementKind::Return(None) | StatementKind::Break | StatementKind::Continue => {}
            StatementKind::Region(region) => {
                // Регион-родитель (`in frame`) — не данные: его проверяет проверка типов
                // (пока блок идёт, `frame` отдан внутреннему региону).
                self.origins_of(&region.capacity, regions);
                if let Some(symbol) = self.declared_at(region.name.span) {
                    self.regions.insert(symbol, regions.clone());
                    regions.push(symbol);
                    self.walk_block(&region.body, regions);
                    regions.pop();
                } else {
                    self.walk_block(&region.body, regions);
                }
            }
        }
    }

    fn walk_if(&mut self, if_statement: &IfStatement, regions: &mut Vec<SymbolId>) {
        self.origins_of(&if_statement.condition, regions);
        self.walk_block(&if_statement.then_block, regions);
        match &if_statement.else_branch {
            Some(ElseBranch::If(else_if)) => self.walk_if(else_if, regions),
            Some(ElseBranch::Block(block)) => self.walk_block(block, regions),
            None => {}
        }
    }

    /// Данные `origins` кладутся в переменную `local` целиком.
    fn check_store_into_local(&mut self, origins: &BTreeSet<Origin>, local: SymbolId, span: Span) {
        for origin in origins {
            if !self.outlives_local(*origin, local) {
                let what = self.describe_origin(*origin);
                self.error(codes::REGION_ESCAPE,
                    span,
                    format!(
                        "{what} cannot be stored in `{}`: `{}` lives longer than the region",
                        self.name_of(local),
                        self.name_of(local)
                    ),
                    "declare the variable inside the `region` block, or allocate the data in an outer region",
                );
            }
        }
    }

    /// `target = value`: значение кладётся в переменную или в её данные (поле, элемент).
    fn check_assignment(&mut self, target: &Expression, origins: &BTreeSet<Origin>, span: Span) {
        let Some(place) = place_of(target) else {
            return;
        };
        let Some(root) = self.place_root(&place) else {
            return;
        };
        self.check_not_locked(root, target.span);
        // Переменная `for (exclusive ...)` — это элемент массива: запись идёт в данные массива.
        let (data_owner, is_element) = match self.exclusive_elements.get(&root) {
            Some(array) => (*array, true),
            None => (root, false),
        };
        let writes_into_data = is_element || !place.path.is_empty();
        if writes_into_data {
            let owner_origins = self.origins.get(&data_owner).cloned().unwrap_or_default();
            self.reject_frozen_change(&owner_origins, target.span, "this would change");
        }
        let owner_is_parameter = self
            .locals
            .get(&data_owner)
            .is_some_and(|info| info.is_parameter);
        let mut reported = false;
        if writes_into_data || owner_is_parameter {
            let mut target_origins: BTreeSet<Origin> =
                self.origins.get(&data_owner).cloned().unwrap_or_default();
            if owner_is_parameter {
                target_origins.insert(Origin::Parameter(data_owner));
            }
            'origins: for origin in origins {
                for target_origin in &target_origins {
                    if self.require_stored(*origin, *target_origin, span, None) {
                        reported = true;
                        break 'origins;
                    }
                }
            }
        }
        if !reported {
            self.check_store_into_local(origins, data_owner, span);
        }
        self.add_origins(data_owner, origins);
    }

    fn check_not_locked(&mut self, symbol: SymbolId, span: Span) {
        if self.locked_roots.contains(&symbol) {
            self.error(
                codes::EXCLUSIVE_ALIAS,
                span,
                format!(
                    "`{}` cannot be used while `for (exclusive ...)` changes its elements",
                    self.name_of(symbol)
                ),
                "change the elements through the loop variable, or loop with `for (let ...)`",
            );
        }
    }

    fn place_root(&self, place: &PlaceSyntax) -> Option<SymbolId> {
        self.referenced_at(place.root_span)
    }

    /// Регион нельзя скопировать, сохранить или вернуть.
    fn reject_region_copy(&mut self, value: &Expression) {
        if self.is_region_type(self.expression_type(value)) {
            self.error(
                codes::REGION_MISUSE,
                value.span,
                "a region cannot be copied, stored or returned".to_string(),
                "allocate in it (`frame.NewArray(...)`) or pass it to a `Region` parameter",
            );
        }
    }

    // ----- Выражения -----

    /// Откуда данные значения выражения (пусто — значение ни на что не указывает).
    fn origins_of(
        &mut self,
        expression: &Expression,
        regions: &mut Vec<SymbolId>,
    ) -> BTreeSet<Origin> {
        let origins = self.raw_origins(expression, regions);
        if self.expression_carries_data(expression) {
            origins
        } else {
            BTreeSet::new()
        }
    }

    fn raw_origins(
        &mut self,
        expression: &Expression,
        regions: &mut Vec<SymbolId>,
    ) -> BTreeSet<Origin> {
        match &expression.kind {
            ExpressionKind::IntegerLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::StringLiteral(_)
            | ExpressionKind::BooleanLiteral(_) => BTreeSet::new(),
            ExpressionKind::Name(name) => self.name_origins(name.span),
            ExpressionKind::This => self.name_origins(expression.span),
            ExpressionKind::Member { object, member } => {
                if matches!(self.resolution(member.span), Some(Resolution::Reference(_))) {
                    // Путь к константе, варианту или функции (`File.Open` как значение).
                    return self.name_origins(member.span);
                }
                self.origins_of_projection(object, regions)
            }
            ExpressionKind::Index { object, index } => {
                self.origins_of(index, regions);
                self.origins_of_projection(object, regions)
            }
            ExpressionKind::Call {
                callee, arguments, ..
            } => self.call_origins(callee, arguments, expression.span, regions),
            ExpressionKind::Unary { operand, .. } => {
                self.origins_of(operand, regions);
                BTreeSet::new()
            }
            ExpressionKind::Binary { left, right, .. } => {
                self.origins_of(left, regions);
                self.origins_of(right, regions);
                BTreeSet::new()
            }
            ExpressionKind::Conditional {
                condition,
                when_true,
                when_false,
            } => {
                self.origins_of(condition, regions);
                // Значение может прийти из любой ветви: происхождение — объединение.
                let mut origins = self.origins_of(when_true, regions);
                origins.extend(self.origins_of(when_false, regions));
                origins
            }
            ExpressionKind::Try(inner) => {
                let origins = self.origins_of(inner, regions);
                // Ошибка уходит из функции результатом.
                if self.try_error_carries_data(inner) {
                    self.record_result(&origins);
                }
                origins
            }
            ExpressionKind::Parenthesized(inner) | ExpressionKind::Failure(inner) => {
                self.origins_of(inner, regions)
            }
            ExpressionKind::Success(value) => match value {
                Some(value) => self.origins_of(value, regions),
                None => BTreeSet::new(),
            },
            ExpressionKind::ValueLiteral { fields, .. } => {
                let mut origins = BTreeSet::new();
                for field in fields {
                    origins.extend(self.origins_of(&field.value, regions));
                }
                origins
            }
            ExpressionKind::Match(match_expression) => {
                self.match_origins(match_expression, regions)
            }
            ExpressionKind::Lambda { body, .. } => {
                // Значение-лямбда само данных региона не держит; тело обходится.
                match body.as_ref() {
                    syntax_tree::LambdaBody::Expression(expression) => {
                        self.origins_of(expression, regions);
                    }
                    syntax_tree::LambdaBody::Block(block) => self.walk_block(block, regions),
                }
                BTreeSet::new()
            }
            ExpressionKind::ArrayLiteral(elements) => {
                for element in elements {
                    self.origins_of(element, regions);
                }
                BTreeSet::from([Origin::Frozen])
            }
            // Текст со значениями сам памяти не держит: его пишет `Console.Print` или
            // `frame.TextOf` — в регион вызова.
            ExpressionKind::TextTemplate(parts) => {
                for value in ExpressionKind::template_values(parts) {
                    self.origins_of(value, regions);
                }
                BTreeSet::new()
            }
        }
    }

    /// Поле или элемент: данные те же, что у целого (но регион читать так нельзя).
    fn origins_of_projection(
        &mut self,
        object: &Expression,
        regions: &mut Vec<SymbolId>,
    ) -> BTreeSet<Origin> {
        self.raw_origins(object, regions)
    }

    fn name_origins(&mut self, span: Span) -> BTreeSet<Origin> {
        let Some(symbol) = self.referenced_at(span) else {
            return BTreeSet::new();
        };
        self.check_not_locked(symbol, span);
        match self.program.symbol(symbol).kind {
            SymbolKind::Region => {
                self.error(codes::REGION_MISUSE,
                    span,
                    "a region can only allocate or be passed to a `Region` parameter".to_string(),
                    "write `frame.NewArray(count, initial)` or pass `frame` to a function taking `shared Region frame`",
                );
                BTreeSet::new()
            }
            kind if kind.is_local() => self.origins.get(&symbol).cloned().unwrap_or_default(),
            SymbolKind::Constant => BTreeSet::from([Origin::Frozen]),
            // Функция-значение: её вызов не знает обязательств функции, поэтому функция,
            // которая кладёт данные одного параметра в другой, значением стать не может.
            SymbolKind::Function | SymbolKind::Method { .. } => {
                if self
                    .summaries
                    .requirements
                    .get(&symbol)
                    .is_some_and(|requirements| !requirements.is_empty())
                {
                    self.error(codes::INVALID_FUNCTION_VALUE,
                        span,
                        format!(
                            "`{}` stores data of one parameter in another, so it cannot be a function value",
                            self.name_of(symbol)
                        ),
                        "the call through the value could not check where the data goes; call the function directly",
                    );
                }
                BTreeSet::new()
            }
            _ => BTreeSet::new(),
        }
    }

    fn match_origins(
        &mut self,
        match_expression: &MatchExpression,
        regions: &mut Vec<SymbolId>,
    ) -> BTreeSet<Origin> {
        let partition_parent = match match_expression.scrutinees.as_slice() {
            [single] => self.partition_call_parent(single),
            _ => None,
        };
        let scrutinees: Vec<BTreeSet<Origin>> = match_expression
            .scrutinees
            .iter()
            .map(|scrutinee| self.origins_of(scrutinee, regions))
            .collect();
        let mut origins = BTreeSet::new();
        for arm in &match_expression.arms {
            match (&arm.pattern.kind, scrutinees.as_slice()) {
                (_, [single]) => self.bind_pattern(&arm.pattern, single, regions),
                // Несколько значений: каждая часть шаблона — из своего значения.
                (PatternKind::Tuple(parts), several) => {
                    for (part, part_origins) in parts.iter().zip(several) {
                        self.bind_pattern(part, part_origins, regions);
                    }
                }
                _ => {}
            }
            // `Ok(part)` у `frame.NewPartition(n)`: переменная — новый раздел региона.
            if let Some(parent) = partition_parent {
                for symbol in self.pattern_symbols(&arm.pattern) {
                    let is_region = self
                        .typed
                        .local_types
                        .get(&symbol)
                        .is_some_and(|value_type| {
                            matches!(value_type, type_checking::Type::Named { symbol, .. }
                            if self.program.symbol(*symbol).name == "Region"
                                && self.program.symbol(*symbol).location.is_none())
                        });
                    if is_region {
                        self.partitions.insert(symbol, parent);
                    }
                }
            }
            if let Some(guard) = &arm.guard {
                let _ = self.origins_of(guard, regions);
            }
            match &arm.body {
                MatchArmBody::Expression(value) => origins.extend(self.origins_of(value, regions)),
                MatchArmBody::Block(block) => self.walk_block(block, regions),
            }
        }
        origins
    }

    /// Переменные, которые объявляет шаблон.
    fn pattern_symbols(&self, pattern: &Pattern) -> Vec<SymbolId> {
        match &pattern.kind {
            PatternKind::Name(path) => path
                .segments
                .last()
                .and_then(|last| self.declared_at(last.span))
                .into_iter()
                .collect(),
            PatternKind::Constructor { arguments, .. } | PatternKind::Tuple(arguments) => arguments
                .iter()
                .flat_map(|argument| self.pattern_symbols(argument))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn bind_pattern(
        &mut self,
        pattern: &Pattern,
        origins: &BTreeSet<Origin>,
        regions: &[SymbolId],
    ) {
        match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Literal(_) => {}
            PatternKind::Name(path) => {
                if let Some(last) = path.segments.last()
                    && let Some(symbol) = self.declared_at(last.span)
                {
                    self.declare_local(symbol, regions);
                    self.add_origins(symbol, origins);
                }
            }
            PatternKind::Constructor { arguments, .. }
            | PatternKind::Tuple(arguments)
            | PatternKind::Alternatives(arguments) => {
                for argument in arguments {
                    self.bind_pattern(argument, origins, regions);
                }
            }
        }
    }

    // ----- Вызовы -----

    fn call_origins(
        &mut self,
        callee: &Expression,
        arguments: &[Argument],
        span: Span,
        regions: &mut Vec<SymbolId>,
    ) -> BTreeSet<Origin> {
        let target = self.typed.call_targets.get(&self.location(span)).copied();
        // `value.Method(...)`: значение перед точкой передаётся первым (получатель).
        let is_method = target.is_some_and(|target| {
            matches!(self.program.symbol(target).kind, SymbolKind::Method { .. })
        });
        let receiver = match &callee.kind {
            ExpressionKind::Member { object, .. } if is_method => Some(object.as_ref()),
            _ => None,
        };

        if let Some(target) = target
            && self.program.symbol(target).location.is_none()
            && matches!(
                self.name_of(target),
                "NewArray" | "NewColumns" | "NewAtomic" | "NewDynamic"
            )
            && matches!(self.program.symbol(target).kind,
                SymbolKind::Method { owner } if self.name_of(owner) == "Region")
        {
            return self.new_array_origins(receiver, arguments, span, regions);
        }
        // `frame.CopyOf(array)`: элементы копируются в регион. Данные, на которые указывают
        // сами элементы, остаются прежними — они должны пережить регион.
        if let Some(target) = target
            && self.program.symbol(target).location.is_none()
            && self.name_of(target) == "CopyOf"
        {
            let origins = self.new_array_origins(receiver, &[], span, regions);
            let Some(&allocation) = origins.iter().next() else {
                return origins;
            };
            let mut result = origins;
            for argument in arguments {
                let source = self.origins_of(&argument.value, regions);
                // Элементы без ссылок (числа, структуры из чисел): копия ни от чего не
                // зависит — источник может жить меньше копии.
                let elements_refer = self
                    .expression_type(&argument.value)
                    .and_then(|array| match array {
                        Type::Named { arguments, .. } => arguments.first().cloned(),
                        _ => None,
                    })
                    .is_none_or(|element| {
                        self.carries_data_of_kind(&element, &mut HashSet::new(), true)
                    });
                if !elements_refer {
                    continue;
                }
                for origin in &source {
                    let nested_is_frozen = *origin == Origin::Frozen;
                    if !nested_is_frozen {
                        self.require_stored(*origin, allocation, argument.value.span, None);
                    }
                }
                // Сами элементы теперь в регионе. Если элементы — ручки массивов постоянной
                // таблицы, их данные по-прежнему только для чтения (текст не меняется и так).
                let nested_changeable = self
                    .expression_type(&argument.value)
                    .and_then(|array| match array {
                        Type::Named { arguments, .. } => arguments.first(),
                        _ => None,
                    })
                    .is_none_or(|element| {
                        self.carries_data_of_kind(element, &mut HashSet::new(), false)
                    });
                result.extend(
                    source
                        .into_iter()
                        .filter(|origin| *origin != Origin::Frozen || nested_changeable),
                );
            }
            return result;
        }
        // `frame.GrowArray(array, count, filler)`: те же данные, продлённые на месте (если
        // массив — последнее выделение региона); результат указывает туда же, куда массив.
        // Заполнитель копируется в новые элементы: его данные должны пережить регион массива.
        if let Some(target) = target
            && self.program.symbol(target).location.is_none()
            && self.name_of(target) == "GrowArray"
        {
            if let Some(receiver) = receiver {
                self.region_argument_origins(receiver);
            }
            let Some(array_argument) = arguments.first() else {
                return BTreeSet::new();
            };
            let origins = self.origins_of(&array_argument.value, regions);
            if let Some(count) = arguments.get(1) {
                self.origins_of(&count.value, regions);
            }
            if let Some(filler) = arguments.get(2) {
                let initial = self.origins_of(&filler.value, regions);
                for origin in &initial {
                    for allocation in &origins {
                        self.require_stored(*origin, *allocation, filler.value.span, None);
                    }
                }
            }
            return origins;
        }
        // `name.Bytes()`: те же байты, что у текста, — живут столько же, но только для
        // чтения. `name.Characters()`: тот же текст.
        if let Some(target) = target
            && self.program.symbol(target).location.is_none()
            && matches!(self.name_of(target), "Bytes" | "Characters" | "Part")
            && let Some(receiver) = receiver
        {
            for argument in arguments {
                self.origins_of(&argument.value, regions);
            }
            let mut origins = self.origins_of(receiver, regions);
            if self.name_of(target) == "Bytes" {
                origins.insert(Origin::Frozen);
            }
            return origins;
        }
        // `frame.Concatenate(a, b)`, `frame.TextOf(x)`, `frame.TextFromBytes(bytes)`: новый
        // текст в регионе. Байты копируются, поэтому откуда были аргументы, неважно; данные
        // результата — региона.
        if let Some(target) = target
            && self.program.symbol(target).location.is_none()
            && matches!(
                self.name_of(target),
                "Concatenate"
                    | "TextOf"
                    | "TextFromBytes"
                    | "ReadFile"
                    | "ReadFileText"
                    | "ReadFolder"
            )
        {
            for argument in arguments {
                self.origins_of(&argument.value, regions);
            }
            let Some(receiver) = receiver else {
                return BTreeSet::new();
            };
            return match self.region_of(receiver) {
                Some(Origin::Allocation { region, .. }) => {
                    BTreeSet::from([Origin::Allocation { region, site: span }])
                }
                Some(other) => BTreeSet::from([other]),
                None => {
                    self.error(
                        codes::REGION_MISUSE,
                        receiver.span,
                        "a new text needs a region by its name".to_string(),
                        "write `frame.Concatenate(first, second)`",
                    );
                    BTreeSet::new()
                }
            };
        }

        // Аргументы в порядке записи и их способы передачи.
        let signature = target.and_then(|target| self.typed.functions.get(&target));
        // Третье — номер параметра вызываемой функции (`this` — первый): для обязательств.
        let mut passed: Vec<(&Expression, Option<PassingMode>, Option<usize>)> = Vec::new();
        let first_parameter =
            usize::from(signature.is_some_and(|signature| signature.receiver.is_some()));
        if let Some(receiver) = receiver {
            let passing = signature
                .and_then(|signature| signature.receiver.as_ref())
                .and_then(|(passing, _)| *passing);
            passed.push((receiver, passing, Some(0)));
        }
        for (position, argument) in arguments.iter().enumerate() {
            let parameter_index = signature.and_then(|signature| match &argument.name {
                Some(name) => signature
                    .parameters
                    .iter()
                    .position(|parameter| parameter.name.as_deref() == Some(name.text.as_str())),
                None => (position < signature.parameters.len()).then_some(position),
            });
            let mut passing = parameter_index.and_then(|index| {
                signature.and_then(|signature| signature.parameters[index].passing)
            });
            // Вызов функции-значения: способы передачи — из её типа.
            if target.is_none()
                && let Some(Type::Function(function)) = self.expression_type(callee)
                && let Some((value_passing, _)) = function.parameters.get(position)
            {
                passing = *value_passing;
            }
            passed.push((
                &argument.value,
                passing,
                parameter_index.map(|index| first_parameter + index),
            ));
        }

        let mut all_origins = BTreeSet::new();
        let mut checked: Vec<PassedArgument> = Vec::new();
        let mut positions: Vec<Option<usize>> = Vec::new();
        // Тексты со значениями: номер среди переданных и номер параметра.
        let templates: Vec<(usize, usize)> = passed
            .iter()
            .enumerate()
            .filter(|(_, (value, _, _))| matches!(value.kind, ExpressionKind::TextTemplate(_)))
            .filter_map(|(index, (_, _, position))| position.map(|position| (index, position)))
            .collect();
        for (value, passing, position) in passed {
            positions.push(position);
            let is_region = self.is_region_type(self.expression_type(value));
            let origins = if is_region {
                self.region_argument_origins(value)
            } else {
                self.origins_of(value, regions)
            };
            if passing == Some(PassingMode::Exclusive) {
                self.reject_frozen_change(
                    &origins,
                    value.span,
                    "an `exclusive` parameter may change",
                );
            }
            all_origins.extend(origins.iter().copied());
            // Число или `boolean`, переданное без слова, — копия в регистре: оно ни на что не
            // указывает, и `this.Report(this.position)` — не второе имя `this` (правило C).
            // Составные значения передаются адресом, поэтому для них правило остаётся.
            let is_plain_copy = passing.is_none()
                && !is_region
                && self
                    .expression_type(value)
                    .is_some_and(|value_type| self.is_number_like(value_type));
            let place = if is_plain_copy {
                None
            } else {
                place_of(value).and_then(|syntax| {
                    self.place_root(&syntax).map(|root| Place {
                        root,
                        path: syntax.path,
                    })
                })
            };
            let is_unchanging_text = passing.is_none()
                && self
                    .expression_type(value)
                    .is_some_and(|value_type| self.is_text(value_type));
            checked.push(PassedArgument {
                place,
                origins,
                passing,
                is_region,
                is_unchanging_text,
                span: value.span,
            });
        }
        // Захват лямбды — аргументы вызова (правило C на время вызова): читаемое как
        // `shared`, изменяемое телом как `exclusive`. Место — сама переменная вызывающего;
        // так захват конфликтует с другими аргументами и приёмником по тем же правилам.
        for argument in arguments {
            if !matches!(argument.value.kind, ExpressionKind::Lambda { .. }) {
                continue;
            }
            let Some(captures) = self
                .typed
                .lambda_captures
                .get(&self.location(argument.value.span))
                .cloned()
            else {
                continue;
            };
            for capture in captures {
                let origins = self
                    .origins
                    .get(&capture.symbol)
                    .cloned()
                    .unwrap_or_default();
                let value_type = self.typed.local_types.get(&capture.symbol);
                let passing = capture.is_mutated.then_some(PassingMode::Exclusive);
                if capture.is_mutated {
                    self.reject_frozen_change(
                        &origins,
                        argument.value.span,
                        "the lambda changes its capture",
                    );
                }
                // Число/boolean читаемого захвата — копия в регистре: места нет, как у
                // обычного аргумента без слова. Изменяемое едет указателем — место есть.
                let is_plain_copy = !capture.is_mutated
                    && value_type.is_some_and(|value_type| self.is_number_like(value_type));
                let place = (!is_plain_copy).then_some(Place {
                    root: capture.symbol,
                    path: Vec::new(),
                });
                let is_unchanging_text = !capture.is_mutated
                    && value_type.is_some_and(|value_type| self.is_text(value_type));
                all_origins.extend(origins.iter().copied());
                checked.push(PassedArgument {
                    place,
                    origins,
                    passing,
                    is_region: false,
                    is_unchanging_text,
                    span: argument.value.span,
                });
                positions.push(None);
            }
        }
        self.check_exclusive_arguments(&checked);
        // Обязательства вызываемой функции: данные одного аргумента она кладёт в данные
        // другого.
        if let Some(target) = target
            && let Some(requirements) = self.summaries.requirements.get(&target)
        {
            for &(from, into) in requirements {
                let argument_at = |wanted: usize| {
                    positions
                        .iter()
                        .position(|position| *position == Some(wanted))
                        .map(|index| (checked[index].origins.clone(), checked[index].span))
                };
                let (Some((sources, span)), Some((destinations, _))) =
                    (argument_at(from), argument_at(into))
                else {
                    continue;
                };
                'pairs: for source in &sources {
                    for destination in &destinations {
                        if self.require_stored(*source, *destination, span, Some(target)) {
                            break 'pairs;
                        }
                    }
                }
            }
        }
        // Текст со значениями живёт только во время вызова: функция не должна оставлять его
        // у себя (класть в другой аргумент или возвращать).
        if self.pass == Pass::Check
            && let Some(target) = target
            && self.summaries.declared.contains(&target)
        {
            for &(index, position) in &templates {
                let is_stored =
                    self.summaries
                        .requirements
                        .get(&target)
                        .is_some_and(|requirements| {
                            requirements.iter().any(|(from, _)| *from == position)
                        });
                let is_returned =
                    self.summaries.results.get(&target).is_some_and(|results| {
                        results.contains(&ResultSource::Parameter(position))
                    });
                if is_stored || is_returned {
                    let name = self.program.symbol(target).name.clone();
                    let what = if is_stored { "keeps" } else { "returns" };
                    self.error(codes::REGION_ESCAPE,
                        checked[index].span,
                        format!("`{name}` {what} this text, but a text with values lives only while the call runs"),
                        "make it in a region first: `let line = try frame.TextOf($\"...\")`",
                    );
                }
            }
        }
        // Результат функции с известной сводкой указывает только туда, куда она его берёт.
        let result = match target {
            Some(target) if self.summaries.declared.contains(&target) => {
                let mut result = BTreeSet::new();
                for source in self.summaries.results.get(&target).into_iter().flatten() {
                    match *source {
                        ResultSource::Frozen => {
                            result.insert(Origin::Frozen);
                        }
                        ResultSource::Parameter(wanted) => {
                            if let Some(index) = positions
                                .iter()
                                .position(|position| *position == Some(wanted))
                            {
                                result.extend(checked[index].origins.iter().copied());
                            }
                        }
                    }
                }
                result
            }
            _ => all_origins,
        };
        self.last_call_arguments = Some(checked);
        result
    }

    /// Регион, из которого `try frame.NewPartition(n)` вырезает раздел.
    fn partition_parent(&mut self, value: &Expression) -> Option<SymbolId> {
        let ExpressionKind::Try(inner) = &value.kind else {
            return None;
        };
        self.partition_call_parent(inner)
    }

    /// Регион, из которого вызов `frame.NewPartition(n)` вырезает раздел (для `try` и для
    /// `match (frame.NewPartition(n)) { Ok(part) => ... }`).
    fn partition_call_parent(&mut self, inner: &Expression) -> Option<SymbolId> {
        let ExpressionKind::Call { callee, .. } = &inner.kind else {
            return None;
        };
        let target = self
            .typed
            .call_targets
            .get(&self.location(inner.span))
            .copied()?;
        if self.program.symbol(target).location.is_some() || self.name_of(target) != "NewPartition"
        {
            return None;
        }
        let ExpressionKind::Member { object, .. } = &callee.kind else {
            return None;
        };
        match self.region_of(object)? {
            Origin::Allocation { region, .. } => Some(region),
            _ => None,
        }
    }

    /// Регион как аргумент: допустим, только если это сам регион по имени.
    fn region_argument_origins(&mut self, value: &Expression) -> BTreeSet<Origin> {
        match self.region_of(value) {
            Some(origin) => BTreeSet::from([origin]),
            None => {
                self.error(
                    codes::REGION_MISUSE,
                    value.span,
                    "only a region itself can be passed here".to_string(),
                    "pass the region by its name: `Spawn(frame)`",
                );
                BTreeSet::new()
            }
        }
    }

    /// Какой регион назван выражением: регион функции или регион-параметр.
    fn region_of(&self, value: &Expression) -> Option<Origin> {
        let ExpressionKind::Name(name) = &value.kind else {
            return None;
        };
        let symbol = self.referenced_at(name.span)?;
        if self.program.symbol(symbol).kind == SymbolKind::Region {
            Some(Origin::Allocation {
                region: symbol,
                site: value.span,
            })
        } else if self.region_parameters.contains(&symbol) || self.partitions.contains_key(&symbol)
        {
            // Регион вызывающего: каждое выделение в нём — свои данные (для правила C),
            // а живут они как данные параметра (см. `lifetime`).
            Some(Origin::Allocation {
                region: symbol,
                site: value.span,
            })
        } else {
            None
        }
    }

    /// `frame.NewArray(count, initial)`: новые данные региона `frame`. Начальное значение
    /// кладётся в регион, поэтому должно жить не меньше региона.
    fn new_array_origins(
        &mut self,
        receiver: Option<&Expression>,
        arguments: &[Argument],
        span: Span,
        regions: &mut Vec<SymbolId>,
    ) -> BTreeSet<Origin> {
        let Some(receiver) = receiver else {
            return BTreeSet::new();
        };
        let Some(region_origin) = self.region_of(receiver) else {
            self.error(
                codes::REGION_MISUSE,
                receiver.span,
                "`NewArray` needs a region by its name".to_string(),
                "write `frame.NewArray(count, initial)`",
            );
            return BTreeSet::new();
        };
        let allocation = match region_origin {
            Origin::Allocation { region, .. } => Origin::Allocation { region, site: span },
            other => other,
        };
        let mut origins = BTreeSet::from([allocation]);
        for argument in arguments {
            let initial = self.origins_of(&argument.value, regions);
            for origin in &initial {
                self.require_stored(*origin, allocation, argument.value.span, None);
            }
            origins.extend(initial);
        }
        origins
    }

    /// Правило C: то, что передано как `exclusive`, не передаётся в тот же вызов ещё раз.
    fn check_exclusive_arguments(&mut self, arguments: &[PassedArgument]) {
        for (index, argument) in arguments.iter().enumerate() {
            if argument.passing != Some(PassingMode::Exclusive) || argument.is_region {
                continue;
            }
            for (other_index, other) in arguments.iter().enumerate() {
                if other_index == index || other.is_region || other.is_unchanging_text {
                    continue;
                }
                if same_data(argument, other) {
                    let name = argument.place.as_ref().map_or_else(
                        || "this value".to_string(),
                        |place| format!("`{}`", self.name_of(place.root)),
                    );
                    self.error(codes::EXCLUSIVE_ALIAS,
                        argument.span,
                        format!("{name} is passed as `exclusive` and also as another argument of the same call"),
                        "data changed through one name must not be visible through another at the same time (rule C)",
                    );
                    break;
                }
            }
        }
    }
}

/// Видны ли через два аргумента одни и те же данные: одно место (`state` и
/// `state.buttons`) или разные имена одних данных (ручки массива из одного места
/// выделения, один параметр).
fn same_data(first: &PassedArgument, second: &PassedArgument) -> bool {
    let (same_place, different_roots) = match (&first.place, &second.place) {
        (Some(first_place), Some(second_place)) => (
            first_place.overlaps(second_place),
            first_place.root != second_place.root,
        ),
        _ => (false, true),
    };
    same_place || (different_roots && !first.origins.is_disjoint(&second.origins))
}

/// Какие регионы передаёт аргумент-регион (у каждого упоминания свой `site`, поэтому
/// сравниваются сами регионы).
fn named_regions(argument: &PassedArgument) -> Vec<SymbolId> {
    argument
        .origins
        .iter()
        .filter_map(|origin| match origin {
            Origin::Allocation { region, .. } => Some(*region),
            Origin::Parameter(_) | Origin::Frozen => None,
        })
        .collect()
}

/// Аргумент вызова для проверки правила C.
struct PassedArgument {
    place: Option<Place>,
    origins: BTreeSet<Origin>,
    passing: Option<PassingMode>,
    /// Регион как аргумент: в нём только выделяют, правило C его не касается.
    is_region: bool,
    /// `Text`, переданный без слова: его байты не меняются никогда, поэтому через
    /// `exclusive`-аргумент их не изменить, и правило C его не касается.
    is_unchanging_text: bool,
    span: Span,
}

/// Место в тексте: корень (`state`, `this`) и путь полей и индексов.
struct PlaceSyntax {
    root_span: Span,
    path: Vec<Step>,
}

fn place_of(expression: &Expression) -> Option<PlaceSyntax> {
    match &expression.kind {
        ExpressionKind::Name(name) => Some(PlaceSyntax {
            root_span: name.span,
            path: Vec::new(),
        }),
        ExpressionKind::This => Some(PlaceSyntax {
            root_span: expression.span,
            path: Vec::new(),
        }),
        ExpressionKind::Parenthesized(inner) => place_of(inner),
        ExpressionKind::Member { object, member } => {
            let mut place = place_of(object)?;
            place.path.push(Step::Field(member.text.clone()));
            Some(place)
        }
        ExpressionKind::Index { object, index } => {
            let mut place = place_of(object)?;
            place.path.push(Step::Elements(index_range(index)));
            Some(place)
        }
        _ => None,
    }
}
