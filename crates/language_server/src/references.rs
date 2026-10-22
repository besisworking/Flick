//! Все места имени в программе: для «найти все упоминания» и переименования.
//!
//! Имена, которые знает анализ имён (переменные, функции, типы, константы, варианты),
//! берутся из него. Методы, вызванные через значение (`particle.Weight()`), зависят от
//! типов: их места — имена методов в вызовах, цель которых — этот метод.

use name_resolution::{Location, Resolution, SymbolId};
use source_files::{FileId, Span};
use syntax_tree::{
    Block, ElseBranch, Expression, ExpressionKind, ItemKind, MatchArmBody, Statement, StatementKind,
};

use crate::Analysis;

/// Имя под курсором: самое короткое имя, которое его накрывает.
pub(crate) fn symbol_at(analysis: &Analysis, file: FileId, offset: usize) -> Option<SymbolId> {
    let covers = |span: Span| span.start <= offset && offset <= span.end;
    let named = analysis
        .checked
        .program
        .resolutions
        .iter()
        .filter(|(location, _)| location.file == file && covers(location.span))
        .filter_map(|(location, resolution)| match resolution {
            Resolution::Declaration(symbol) | Resolution::Reference(symbol) => {
                Some((location.span.len(), *symbol))
            }
            _ => None,
        });
    let methods = method_calls(analysis, file)
        .into_iter()
        .filter(|(span, _)| covers(*span))
        .map(|(span, symbol)| (span.len(), symbol));
    named
        .chain(methods)
        .min_by_key(|(length, _)| *length)
        .map(|(_, symbol)| symbol)
}

/// Все места имени (объявление и упоминания) во всех файлах программы.
pub(crate) fn occurrences(analysis: &Analysis, symbol: SymbolId) -> Vec<Location> {
    let mut places: Vec<Location> = analysis
        .checked
        .program
        .resolutions
        .iter()
        .filter(|(_, resolution)| {
            matches!(resolution, Resolution::Declaration(found) | Resolution::Reference(found)
                if *found == symbol)
        })
        .map(|(location, _)| *location)
        .collect();
    for index in 0..analysis.source_files.len() {
        let file = FileId(index);
        for (span, target) in method_calls(analysis, file) {
            if target == symbol {
                places.push(Location { file, span });
            }
        }
    }
    places.sort_by_key(|location| (location.file.0, location.span.start));
    places.dedup();
    places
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
            StatementKind::Assignment { target, value } => {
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
            ExpressionKind::Match(match_expression) => {
                self.expression(&match_expression.scrutinee);
                for arm in &match_expression.arms {
                    match &arm.body {
                        MatchArmBody::Expression(value) => self.expression(value),
                        MatchArmBody::Block(block) => self.block(block),
                    }
                }
            }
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
