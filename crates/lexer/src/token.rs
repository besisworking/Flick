//! Токены — «слова» языка Flick, на которые лексер режет исходный текст.

use source_files::Span;

/// Объявляет перечисление ключевых слов и две функции к нему
/// (слово → ключевое слово и обратно) из одного списка, чтобы они не расходились.
macro_rules! define_keywords {
    ($($variant:ident => $text:literal,)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Keyword {
            $($variant,)*
        }

        impl Keyword {
            /// Возвращает ключевое слово, если `text` является им целиком.
            pub fn from_text(text: &str) -> Option<Keyword> {
                match text {
                    $($text => Some(Keyword::$variant),)*
                    _ => None,
                }
            }

            /// Написание ключевого слова в исходном коде.
            pub fn text(self) -> &'static str {
                match self {
                    $(Keyword::$variant => $text,)*
                }
            }
        }
    };
}

define_keywords! {
    // Объявления
    Module => "module",
    Import => "import",
    Function => "function",
    Struct => "struct",
    Enum => "enum",
    Type => "type",
    Distinct => "distinct",
    Registers => "registers",

    // Переменные
    Let => "let",
    Var => "var",
    Mutable => "mutable",
    Constant => "constant",
    Void => "void",

    // Передача данных
    Shared => "shared",
    Exclusive => "exclusive",
    Owned => "owned",

    // Эффекты
    Realtime => "realtime",
    MayBlock => "may_block",
    TouchesHardware => "touches_hardware",
    CompileTime => "compile_time",
    InterruptHandler => "interrupt_handler",

    // Управление
    If => "if",
    Else => "else",
    Is => "is",
    For => "for",
    In => "in",
    While => "while",
    Loop => "loop",
    Match => "match",
    Return => "return",
    Break => "break",
    Continue => "continue",
    MaximumIterations => "maximum_iterations",

    // Ошибки
    Try => "try",
    Ok => "ok",
    Error => "error",

    // Железо
    Hardware => "hardware",
    Region => "region",
    Parallel => "parallel",
    HardwarePermissions => "hardware_permissions",
    ReadOnly => "read_only",
    WriteOnly => "write_only",
    WriteOneToClear => "write_one_to_clear",

    // Видимость
    Public => "public",

    // Методы и контракты
    Extend => "extend",
    Contract => "contract",
    Fulfills => "fulfills",
    This => "this",

    // Слова, которые встречаются в утверждённых документах, но не попали в таблицу
    // ключевых слов синтаксиса v1.1: `task` (параллелизм), `dynamic` (типы), логические значения.
    Task => "task",
    Dynamic => "dynamic",
    True => "true",
    False => "false",
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    // Слова и литералы. Само значение лексер не хранит: его можно взять из текста по диапазону.
    Identifier,
    Keyword(Keyword),
    IntegerLiteral,
    FloatLiteral,
    StringLiteral,
    /// Текст со значениями `$"Счёт: {score} из {total}"` режется на части: начало до первого
    /// `{` (`$"Счёт: {`), середины между значениями (`} из {`) и конец (`}"`). Между частями —
    /// обычные токены выражений.
    TextTemplateStart,
    TextTemplateMiddle,
    TextTemplateEnd,

    // Скобки
    LeftBrace,
    RightBrace,
    LeftParenthesis,
    RightParenthesis,
    LeftBracket,
    RightBracket,

    // Разделители
    Comma,
    Colon,
    Dot,
    DotDot,
    FatArrow,
    /// `?` в условном выражении `условие ? a : b` (синтаксис 1.2).
    Question,

    // Арифметика
    Plus,
    Minus,
    Asterisk,
    Slash,
    Percent,

    // Присваивание и сравнение
    Assign,
    EqualTo,
    NotEqualTo,
    LessThan,
    LessThanOrEqualTo,
    GreaterThan,
    GreaterThanOrEqualTo,

    // Логические и побитовые операции.
    // Сдвига вправо (`>>`) здесь нет намеренно: два подряд идущих `>` могут закрывать
    // вложенные обобщения (`Array<Array<int32>>`), поэтому лексер выдаёт их по отдельности,
    // а парсер сам склеит соседние `>` в сдвиг там, где нужна операция.
    LogicalAnd,
    LogicalOr,
    LogicalNot,
    BitwiseAnd,
    BitwiseOr,
    BitwiseXor,
    BitwiseNot,
    ShiftLeft,
    /// `++` и `--` привычного ввода: команда `x += 1` / `x -= 1` (синтаксис 1.2).
    PlusPlus,
    MinusMinus,

    // Служебные токены
    /// Обычный комментарий `// ...` (до конца строки, без перевода строки).
    Comment,
    /// Документирующий комментарий `/// ...`.
    DocumentationComment,
    /// Один или несколько подряд идущих переводов строки. Команда во Flick заканчивается
    /// концом строки, поэтому парсеру нужно знать, где они были.
    Newline,
    /// Текст, который не удалось разобрать. Причина записана в сообщении об ошибке.
    Invalid,
    EndOfFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    pub fn new(kind: TokenKind, span: Span) -> Self {
        Self { kind, span }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyword_round_trips_through_its_text() {
        for text in [
            "function",
            "may_block",
            "write_one_to_clear",
            "true",
            "task",
        ] {
            let keyword = Keyword::from_text(text).expect(text);
            assert_eq!(keyword.text(), text);
        }
    }

    #[test]
    fn keyword_lookup_is_exact() {
        assert_eq!(Keyword::from_text("Function"), None);
        assert_eq!(Keyword::from_text("functions"), None);
        assert_eq!(Keyword::from_text(""), None);
    }
}
