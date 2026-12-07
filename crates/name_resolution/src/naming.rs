//! Правила именования (схема C из `syntax-v1.1.md`) и подсказки похожих имён.

use crate::symbols::SymbolKind;

/// Стиль, которому должно следовать имя.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamingStyle {
    /// Типы, функции, константы, варианты, параметры типа: `InputEvent`, `OpenFile`.
    PascalCase,
    /// Переменные, параметры, поля, регистры: `elapsedSeconds`.
    CamelCase,
    /// Части пути модуля: `game`, `drivers`, `level_loading`.
    ModuleSegment,
}

impl NamingStyle {
    /// Стиль имени объявленного символа. `None` — у имени нет правила стиля
    /// (встроенные имена, `this`): готовые правки переименования для них не нужны.
    pub fn for_symbol(kind: SymbolKind) -> Option<Self> {
        match kind {
            SymbolKind::Struct
            | SymbolKind::Enum
            | SymbolKind::EnumVariant { .. }
            | SymbolKind::Method { .. }
            | SymbolKind::TypeAlias
            | SymbolKind::DistinctType
            | SymbolKind::Registers
            | SymbolKind::Constant
            | SymbolKind::Function
            | SymbolKind::Task
            | SymbolKind::Test
            | SymbolKind::Benchmark
            | SymbolKind::TypeParameter
            | SymbolKind::Contract => Some(Self::PascalCase),
            SymbolKind::Parameter
            | SymbolKind::Variable { .. }
            | SymbolKind::LoopVariable
            | SymbolKind::PatternBinding
            | SymbolKind::Region => Some(Self::CamelCase),
            SymbolKind::BuiltinType | SymbolKind::Receiver => None,
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            NamingStyle::PascalCase => "PascalCase",
            NamingStyle::CamelCase => "camelCase",
            NamingStyle::ModuleSegment => "lowercase",
        }
    }

    pub fn is_followed_by(self, name: &str) -> bool {
        let mut characters = name.chars();
        let Some(first) = characters.next() else {
            return false;
        };
        match self {
            NamingStyle::PascalCase => first.is_ascii_uppercase() && !name.contains('_'),
            NamingStyle::CamelCase => first.is_ascii_lowercase() && !name.contains('_'),
            NamingStyle::ModuleSegment => {
                first.is_ascii_lowercase()
                    && characters.all(|character| {
                        character.is_ascii_lowercase()
                            || character.is_ascii_digit()
                            || character == '_'
                    })
            }
        }
    }

    /// Имя, приведённое к стилю. `None`, если предложить нечего (например, имя `_`).
    pub fn convert(self, name: &str) -> Option<String> {
        let converted = match self {
            NamingStyle::PascalCase => to_pascal_case(name),
            NamingStyle::CamelCase => {
                let pascal = to_pascal_case(name);
                let mut characters = pascal.chars();
                match characters.next() {
                    Some(first) => first.to_ascii_lowercase().to_string() + characters.as_str(),
                    None => String::new(),
                }
            }
            NamingStyle::ModuleSegment => name.to_ascii_lowercase(),
        };
        (!converted.is_empty() && converted != name && self.is_followed_by(&converted))
            .then_some(converted)
    }
}

/// `elapsed_seconds` → `ElapsedSeconds`, `MAX_SPEED` → `MaxSpeed`, `projectile` → `Projectile`.
fn to_pascal_case(name: &str) -> String {
    name.split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let is_shouting =
                part.len() > 1 && !part.chars().any(|character| character.is_ascii_lowercase());
            let mut characters = part.chars();
            let first = characters
                .next()
                .map(|character| character.to_ascii_uppercase());
            let rest: String = if is_shouting {
                characters.as_str().to_ascii_lowercase()
            } else {
                characters.as_str().to_string()
            };
            first.map_or(String::new(), |first| first.to_string() + &rest)
        })
        .collect()
}

/// Самое похожее имя из кандидатов, если оно достаточно похоже, чтобы быть опечаткой.
pub(crate) fn most_similar_name<'a>(
    name: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    // Для коротких имён (до трёх букв) подсказка по опечатке была бы угадыванием.
    let allowed_distance = name.chars().count() / 3;
    candidates
        .into_iter()
        .filter(|candidate| *candidate != name)
        .map(|candidate| (edit_distance(name, candidate), candidate))
        .filter(|(distance, _)| *distance <= allowed_distance)
        .min()
        .map(|(_, candidate)| candidate)
}

/// Расстояние Левенштейна: сколько вставок, удалений и замен букв отделяет одно слово от другого.
/// Замена буквы на ту же в другом регистре считается половиной ошибки, поэтому округляется вниз.
fn edit_distance(first: &str, second: &str) -> usize {
    let first: Vec<char> = first.chars().collect();
    let second: Vec<char> = second.chars().collect();
    // Считаем в удвоенных единицах, чтобы смена регистра стоила 1, а остальное — 2.
    let mut previous_row: Vec<usize> = (0..=second.len()).map(|column| column * 2).collect();
    for (row, first_character) in first.iter().enumerate() {
        let mut current_row = vec![(row + 1) * 2];
        for (column, second_character) in second.iter().enumerate() {
            let substitution_cost = if first_character == second_character {
                0
            } else if first_character.eq_ignore_ascii_case(second_character) {
                1
            } else {
                2
            };
            let value = (previous_row[column] + substitution_cost)
                .min(previous_row[column + 1] + 2)
                .min(current_row[column] + 2);
            current_row.push(value);
        }
        previous_row = current_row;
    }
    previous_row[second.len()] / 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_are_recognized() {
        assert!(NamingStyle::PascalCase.is_followed_by("InputEvent"));
        assert!(NamingStyle::PascalCase.is_followed_by("T"));
        assert!(!NamingStyle::PascalCase.is_followed_by("inputEvent"));
        assert!(!NamingStyle::PascalCase.is_followed_by("Input_Event"));
        assert!(NamingStyle::CamelCase.is_followed_by("elapsedSeconds"));
        assert!(!NamingStyle::CamelCase.is_followed_by("ElapsedSeconds"));
        assert!(!NamingStyle::CamelCase.is_followed_by("elapsed_seconds"));
        assert!(!NamingStyle::CamelCase.is_followed_by("_hidden"));
        assert!(NamingStyle::ModuleSegment.is_followed_by("level_loading2"));
        assert!(!NamingStyle::ModuleSegment.is_followed_by("Levels"));
    }

    #[test]
    fn names_are_converted_to_the_expected_style() {
        let pascal = NamingStyle::PascalCase;
        let camel = NamingStyle::CamelCase;
        assert_eq!(pascal.convert("projectile").as_deref(), Some("Projectile"));
        assert_eq!(pascal.convert("input_event").as_deref(), Some("InputEvent"));
        assert_eq!(pascal.convert("MAX_SPEED").as_deref(), Some("MaxSpeed"));
        assert_eq!(
            camel.convert("elapsed_seconds").as_deref(),
            Some("elapsedSeconds")
        );
        assert_eq!(camel.convert("Count").as_deref(), Some("count"));
        assert_eq!(camel.convert("_").as_deref(), None);
        assert_eq!(
            NamingStyle::ModuleSegment.convert("Game").as_deref(),
            Some("game")
        );
    }

    #[test]
    fn similar_names_are_suggested_only_when_close() {
        let candidates = ["RegisterKey", "RegisterMouse", "Ignore"];
        assert_eq!(
            most_similar_name("RegisterKye", candidates),
            Some("RegisterKey")
        );
        assert_eq!(
            most_similar_name("registerKey", candidates),
            Some("RegisterKey")
        );
        assert_eq!(most_similar_name("Unrelated", candidates), None);
        assert_eq!(most_similar_name("Ignore", candidates), None);
    }
}
