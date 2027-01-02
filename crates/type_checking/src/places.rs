//! Изменяемость: что можно менять присваиванием, `exclusive`-аргументом и `exclusive this`.
//!
//! Менять можно только «место», корень которого изменяем: переменную `var` или `mutable`,
//! параметр `exclusive` или `owned`, `exclusive this`. Поле (`state.buttons`) и элемент
//! (`values[index]`) изменяемы, если изменяем их корень (`state`, `values`).

use diagnostics::codes;
use name_resolution::{Resolution, SymbolId, SymbolKind};
use syntax_tree::{Expression, ExpressionKind};

use crate::checker::{Access, Checker};

/// С чего начинается место в памяти.
#[derive(PartialEq, Eq)]
enum PlaceRoot {
    Local(SymbolId),
    Constant(SymbolId),
    /// Результат вызова или литерал: у такого значения нет имени, и менять его бессмысленно.
    Temporary,
    /// Ошибка в имени уже показана: молчим.
    Unknown,
}

impl Checker<'_> {
    fn place_root(&self, expression: &Expression) -> PlaceRoot {
        match &expression.kind {
            ExpressionKind::Name(name) => self.root_of_name(name.span),
            ExpressionKind::This => self.root_of_name(expression.span),
            ExpressionKind::Member { object, member } => match self.resolution(member.span) {
                Some(Resolution::Reference(_)) => self.root_of_name(member.span),
                Some(_) => PlaceRoot::Unknown,
                None => self.place_root(object),
            },
            ExpressionKind::Index { object, .. } => self.place_root(object),
            ExpressionKind::Parenthesized(inner) => self.place_root(inner),
            _ => PlaceRoot::Temporary,
        }
    }

    fn root_of_name(&self, span: source_files::Span) -> PlaceRoot {
        match self.resolution(span) {
            Some(Resolution::Reference(symbol)) => match self.symbol_kind(*symbol) {
                kind if kind.is_local() => PlaceRoot::Local(*symbol),
                SymbolKind::Constant => PlaceRoot::Constant(*symbol),
                _ => PlaceRoot::Unknown,
            },
            _ => PlaceRoot::Unknown,
        }
    }

    /// Сообщает, если место нельзя менять. `action` описывает, что именно его меняет
    /// (`None` — обычное присваивание).
    pub(crate) fn require_changeable(&mut self, place: &Expression, action: Option<String>) {
        // Компонент вектора SIMD живёт внутри регистра: его можно присвоить (`position.x = 1.0`),
        // но нельзя отдать `exclusive`-параметру как отдельное место в памяти.
        if action.is_some()
            && let ExpressionKind::Member { object, .. } = &place.kind
            && self.is_vector_value(object)
        {
            self.error(
                codes::CANNOT_ASSIGN,
                place.span,
                "a component of a SIMD vector cannot be passed to be changed".to_string(),
                Some(
                    "change the whole vector, or assign the component: `vector.x = ...`"
                        .to_string(),
                ),
            );
            return;
        }
        if action.is_none()
            && let ExpressionKind::Index { index, .. } = &place.kind
            && crate::expressions::is_range(index)
        {
            self.error(
                codes::CANNOT_ASSIGN,
                place.span,
                "a slice cannot be assigned".to_string(),
                Some("change its elements: `slice[index] = value`".to_string()),
            );
            return;
        }
        match self.place_root(place) {
            PlaceRoot::Local(symbol) => {
                // Изменение захваченного лямбдой делает захват `exclusive` (указателем):
                // отметка во всех активных телах лямбд, которые захватывают эту переменную.
                // Разрешено, если внешняя переменная изменяема; иначе — ошибка с её причиной.
                for frame in &mut self.lambda_capture_frames {
                    if let Some(is_mutated) = frame.get_mut(&symbol) {
                        *is_mutated = true;
                    }
                }
                let Some(Access::ReadOnly(reason)) = self.local_access.get(&symbol).copied() else {
                    return;
                };
                let name = self.symbol_name(symbol);
                let message = match action {
                    None => format!("cannot change `{name}`: it is {}", reason.description()),
                    Some(action) => format!("{action}, but `{name}` is {}", reason.description()),
                };
                self.error(
                    codes::CANNOT_ASSIGN,
                    place.span,
                    message,
                    Some(reason.help().to_string()),
                );
            }
            PlaceRoot::Constant(symbol) => {
                let name = self.symbol_name(symbol);
                let message = match action {
                    None => format!("cannot change the constant `{name}`"),
                    Some(action) => format!("{action}, but `{name}` is a constant"),
                };
                self.error(codes::CANNOT_ASSIGN, place.span, message, None);
            }
            // Временное значение можно отдать `exclusive`-параметру: оно принадлежит вызову.
            PlaceRoot::Temporary if action.is_none() => {
                self.error(
                    codes::CANNOT_ASSIGN,
                    place.span,
                    "cannot change a temporary value".to_string(),
                    Some("store it in a `var` first".to_string()),
                );
            }
            PlaceRoot::Temporary | PlaceRoot::Unknown => {}
        }
    }

    /// Изменяемый захват лямбды — `exclusive`-аргумент вызова: та же переменная не может
    /// идти в этот вызов ещё и другим аргументом (писатель рядом с читателем или писателем).
    /// Полный разбор псевдонимов захвата (поля, элементы, выражения) — проверка памяти захвата.
    pub(crate) fn check_capture_conflicts(&mut self, assigned: &[Option<&syntax_tree::Argument>]) {
        for (position, argument) in assigned.iter().enumerate() {
            let Some(argument) = argument else { continue };
            if !matches!(argument.value.kind, ExpressionKind::Lambda { .. }) {
                continue;
            }
            let location = self.location(argument.value.span);
            let Some(captures) = self.lambda_captures.get(&location).cloned() else {
                continue;
            };
            for capture in captures.iter().filter(|capture| capture.is_mutated) {
                for (other_position, other) in assigned.iter().enumerate() {
                    if other_position == position {
                        continue;
                    }
                    let Some(other) = other else { continue };
                    if self.place_root(&other.value) == PlaceRoot::Local(capture.symbol) {
                        let name = self.symbol_name(capture.symbol);
                        self.error(
                            codes::EXCLUSIVE_ALIAS,
                            other.value.span,
                            format!(
                                "`{name}` is changed by the lambda and also passed to the same call"
                            ),
                            Some(
                                "pass separate data, or change the variable after the call"
                                    .to_string(),
                            ),
                        );
                    }
                }
            }
        }
    }

    fn is_vector_value(&self, expression: &Expression) -> bool {
        let location = self.location(expression.span);
        self.expression_types
            .get(&location)
            .and_then(|value_type| self.underlying_primitive(value_type))
            .is_some_and(crate::types::Primitive::is_vector)
    }
}
