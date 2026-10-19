//! Изменяемость: что можно менять присваиванием, `exclusive`-аргументом и `exclusive this`.
//!
//! Менять можно только «место», корень которого изменяем: переменную `var` или `mutable`,
//! параметр `exclusive` или `owned`, `exclusive this`. Поле (`state.buttons`) и элемент
//! (`values[index]`) изменяемы, если изменяем их корень (`state`, `values`).

use name_resolution::{Resolution, SymbolId, SymbolKind};
use syntax_tree::{Expression, ExpressionKind};

use crate::checker::{Access, Checker};

/// С чего начинается место в памяти.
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
        match self.place_root(place) {
            PlaceRoot::Local(symbol) => {
                let Some(Access::ReadOnly(reason)) = self.local_access.get(&symbol).copied() else {
                    return;
                };
                let name = self.symbol_name(symbol);
                let message = match action {
                    None => format!("cannot change `{name}`: it is {}", reason.description()),
                    Some(action) => format!("{action}, but `{name}` is {}", reason.description()),
                };
                self.error(place.span, message, Some(reason.help().to_string()));
            }
            PlaceRoot::Constant(symbol) => {
                let name = self.symbol_name(symbol);
                let message = match action {
                    None => format!("cannot change the constant `{name}`"),
                    Some(action) => format!("{action}, but `{name}` is a constant"),
                };
                self.error(place.span, message, None);
            }
            // Временное значение можно отдать `exclusive`-параметру: оно принадлежит вызову.
            PlaceRoot::Temporary if action.is_none() => {
                self.error(
                    place.span,
                    "cannot change a temporary value".to_string(),
                    Some("store it in a `var` first".to_string()),
                );
            }
            PlaceRoot::Temporary | PlaceRoot::Unknown => {}
        }
    }
}
