//! Все места имени в программе: для «найти все упоминания» и переименования.
//!
//! Имена, которые знает анализ имён (переменные, функции, типы, константы, варианты),
//! берутся из него. Методы, вызванные через значение (`particle.Weight()`), и поля
//! (`particle.mass`, `Particle{mass: 1.0}`) зависят от типов: их цели записывает проверка
//! типов.

use name_resolution::{Location, Resolution, SymbolId};
use source_files::{FileId, Span};
use syntax_tree::{
    Block, ElseBranch, Expression, ExpressionKind, ItemKind, MatchArmBody, Statement, StatementKind,
};

use crate::Analysis;

/// Что называет имя: объявление из анализа имён или поле структуры (у полей своих
/// символов нет: поле — это структура и имя).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    Symbol(SymbolId),
    Field(SymbolId, String),
}

/// Имя под курсором: самое короткое имя, которое его накрывает.
pub(crate) fn target_at(analysis: &Analysis, file: FileId, offset: usize) -> Option<Target> {
    let covers = |span: Span| span.start <= offset && offset <= span.end;
    let named = analysis
        .checked
        .program
        .resolutions
        .iter()
        .filter(|(location, _)| location.file == file && covers(location.span))
        .filter_map(|(location, resolution)| match resolution {
            Resolution::Declaration(symbol) | Resolution::Reference(symbol) => {
                Some((location.span.len(), Target::Symbol(*symbol)))
            }
            _ => None,
        });
    let methods = method_calls(analysis, file)
        .into_iter()
        .filter(|(span, _)| covers(*span))
        .map(|(span, symbol)| (span.len(), Target::Symbol(symbol)));
    let fields = field_places(analysis)
        .into_iter()
        .filter(|(place, _, _)| place.file == file && covers(place.span))
        .map(|(place, owner, name)| (place.span.len(), Target::Field(owner, name)));
    named
        .chain(methods)
        .chain(fields)
        .min_by_key(|(length, _)| *length)
        .map(|(_, target)| target)
}

/// Где объявлено имя.
pub(crate) fn declaration(analysis: &Analysis, target: &Target) -> Option<Location> {
    match target {
        Target::Symbol(symbol) => analysis.checked.program.symbol(*symbol).location,
        Target::Field(owner, name) => field_declaration(analysis, *owner, name),
    }
}

/// Как имя называется (для сообщений).
pub(crate) fn name_of(analysis: &Analysis, target: &Target) -> String {
    match target {
        Target::Symbol(symbol) => analysis.checked.program.symbol(*symbol).name.clone(),
        Target::Field(_, name) => name.clone(),
    }
}

/// Все места имени (объявление и упоминания) во всех файлах программы.
pub(crate) fn occurrences(analysis: &Analysis, target: &Target) -> Vec<Location> {
    let mut places: Vec<Location> = match target {
        Target::Symbol(symbol) => {
            let mut places: Vec<Location> = analysis
                .checked
                .program
                .resolutions
                .iter()
                .filter(|(_, resolution)| {
                    matches!(resolution, Resolution::Declaration(found) | Resolution::Reference(found)
                        if found == symbol)
                })
                .map(|(location, _)| *location)
                .collect();
            for index in 0..analysis.source_files.len() {
                let file = FileId(index);
                for (span, found) in method_calls(analysis, file) {
                    if found == *symbol {
                        places.push(Location { file, span });
                    }
                }
            }
            places
        }
        Target::Field(owner, name) => field_places(analysis)
            .into_iter()
            .filter(|(_, found_owner, found_name)| found_owner == owner && found_name == name)
            .map(|(place, _, _)| place)
            .collect(),
    };
    places.sort_by_key(|location| (location.file.0, location.span.start));
    places.dedup();
    places
}

/// Все имена полей: обращения, поля литералов и объявления в структурах.
fn field_places(analysis: &Analysis) -> Vec<(Location, SymbolId, String)> {
    let mut places: Vec<(Location, SymbolId, String)> = analysis
        .checked
        .typed
        .field_targets
        .iter()
        .map(|(location, (owner, name))| (*location, *owner, name.clone()))
        .collect();
    for (index, parsed) in analysis.checked.parsed.iter().enumerate() {
        let file = FileId(index);
        for item in &parsed.tree.items {
            let ItemKind::Struct(structure) = &item.kind else {
                continue;
            };
            let Some(Resolution::Declaration(owner)) =
                analysis.checked.program.resolutions.get(&Location {
                    file,
                    span: structure.name.span,
                })
            else {
                continue;
            };
            for field in &structure.fields {
                places.push((
                    Location {
                        file,
                        span: field.name.span,
                    },
                    *owner,
                    field.name.text.clone(),
                ));
            }
        }
    }
    places
}

fn field_declaration(analysis: &Analysis, owner: SymbolId, name: &str) -> Option<Location> {
    let owner_location = analysis.checked.program.symbol(owner).location?;
    let tree = &analysis.checked.parsed[owner_location.file.0].tree;
    tree.items.iter().find_map(|item| match &item.kind {
        ItemKind::Struct(structure) if structure.name.span == owner_location.span => structure
            .fields
            .iter()
            .find(|field| field.name.text == name)
            .map(|field| Location {
                file: owner_location.file,
                span: field.name.span,
            }),
        _ => None,
    })
}

/// Имена методов в вызовах через значение или тип (`value.Method(...)`) и их цели.
fn method_calls(analysis: &Analysis, file: FileId) -> Vec<(Span, SymbolId)> {
    let mut found = Vec::new();
    let mut walker = Walker {
        analysis,
        file,
        found: &mut found,
    };
    for item in &analysis.checked.parsed[file.0].tree.items {
        match &item.kind {
            ItemKind::Function(function) => walker.block(&function.body),
            ItemKind::Extend(declaration) => {
                for method in &declaration.methods {
                    if let ItemKind::Function(function) = &method.kind {
                        walker.block(&function.body);
                    }
                }
            }
            ItemKind::Constant(constant) => walker.expression(&constant.value),
            _ => {}
        }
    }
    found
}

struct Walker<'w> {
    analysis: &'w Analysis,
    file: FileId,
    found: &'w mut Vec<(Span, SymbolId)>,
}

impl Walker<'_> {
    fn block(&mut self, block: &Block) {
        for statement in &block.statements {
            self.statement(statement);
        }
    }

    fn statement(&mut self, statement: &Statement) {
        match &statement.kind {
            StatementKind::VariableDeclaration(variable) => self.expression(&variable.initializer),
            StatementKind::Assignment { target, value, .. } => {
                self.expression(target);
                self.expression(value);
            }
            StatementKind::Expression(expression) => self.expression(expression),
            StatementKind::If(if_statement) => {
                let mut current = Some(if_statement);
                while let Some(branch) = current {
                    self.expression(&branch.condition);
                    self.block(&branch.then_block);
                    current = match &branch.else_branch {
                        Some(ElseBranch::If(next)) => Some(next),
                        Some(ElseBranch::Block(block)) => {
                            self.block(block);
                            None
                        }
                        None => None,
                    };
                }
            }
            StatementKind::For(for_statement) => {
                self.expression(&for_statement.iterable);
                if let Some(maximum) = &for_statement.maximum_iterations {
                    self.expression(maximum);
                }
                self.block(&for_statement.body);
            }
            StatementKind::While(while_statement) => {
                self.expression(&while_statement.condition);
                if let Some(maximum) = &while_statement.maximum_iterations {
                    self.expression(maximum);
                }
                self.block(&while_statement.body);
            }
            StatementKind::Loop(body)
            | StatementKind::Hardware(body)
            | StatementKind::Parallel(body) => self.block(body),
            StatementKind::Region(region) => {
                self.expression(&region.capacity);
                if let Some(parent) = &region.parent {
                    self.expression(parent);
                }
                self.block(&region.body);
            }
            StatementKind::Return(Some(value)) => self.expression(value),
            StatementKind::Assembly(assembly) => {
                for operand in &assembly.operands {
                    if let Some(value) = &operand.value {
                        self.expression(value);
                    }
                }
            }
            StatementKind::Return(None) | StatementKind::Break | StatementKind::Continue => {}
        }
    }

    fn expression(&mut self, expression: &Expression) {
        match &expression.kind {
            ExpressionKind::Call {
                callee, arguments, ..
            } => {
                if let ExpressionKind::Member { object, member } = &callee.kind {
                    let location = Location {
                        file: self.file,
                        span: expression.span,
                    };
                    if let Some(&target) = self.analysis.checked.typed.call_targets.get(&location) {
                        self.found.push((member.span, target));
                    }
                    self.expression(object);
                } else {
                    self.expression(callee);
                }
                for argument in arguments {
                    self.expression(&argument.value);
                }
            }
            ExpressionKind::Member { object, .. } => self.expression(object),
            ExpressionKind::Index { object, index } => {
                self.expression(object);
                self.expression(index);
            }
            ExpressionKind::Unary { operand, .. } => self.expression(operand),
            ExpressionKind::Binary { left, right, .. } => {
                self.expression(left);
                self.expression(right);
            }
            ExpressionKind::Conditional {
                condition,
                when_true,
                when_false,
            } => {
                self.expression(condition);
                self.expression(when_true);
                self.expression(when_false);
            }
            ExpressionKind::Parenthesized(inner)
            | ExpressionKind::Try(inner)
            | ExpressionKind::Failure(inner) => self.expression(inner),
            ExpressionKind::Success(Some(inner)) => self.expression(inner),
            ExpressionKind::ValueLiteral { fields, .. } => {
                for field in fields {
                    self.expression(&field.value);
                }
            }
            ExpressionKind::ArrayLiteral(elements) => {
                for element in elements {
                    self.expression(element);
                }
            }
            ExpressionKind::TextTemplate(parts) => {
                for value in ExpressionKind::template_values(parts) {
                    self.expression(value);
                }
            }
            ExpressionKind::Match(match_expression) => {
                for scrutinee in &match_expression.scrutinees {
                    self.expression(scrutinee);
                }
                for arm in &match_expression.arms {
                    if let Some(guard) = &arm.guard {
                        self.expression(guard);
                    }
                    match &arm.body {
                        MatchArmBody::Expression(value) => self.expression(value),
                        MatchArmBody::Block(block) => self.block(block),
                    }
                }
            }
            ExpressionKind::Lambda { body, .. } => match body.as_ref() {
                syntax_tree::LambdaBody::Expression(value) => self.expression(value),
                syntax_tree::LambdaBody::Block(block) => self.block(block),
            },
            ExpressionKind::Success(None)
            | ExpressionKind::Name(_)
            | ExpressionKind::This
            | ExpressionKind::IntegerLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::StringLiteral(_)
            | ExpressionKind::BooleanLiteral(_) => {}
        }
    }
}
