//! Сканер читает текст слева направо и выдаёт токены.
//!
//! Принципы работы:
//! - лексер никогда не останавливается на ошибке: он записывает сообщение,
//!   выдаёт токен `Invalid` и идёт дальше, чтобы пользователь увидел все ошибки сразу;
//! - последний токен всегда `EndOfFile`;
//! - диапазоны токенов не пересекаются и идут по порядку (пробелы между ними пропускаются).

use diagnostics::{Code, Diagnostic, Fix, codes};
use source_files::{SourceFile, Span};

use crate::token::{Keyword, Token, TokenKind};

/// Результат работы лексера над одним файлом.
#[derive(Debug)]
pub struct LexedFile {
    pub tokens: Vec<Token>,
    pub diagnostics: Vec<Diagnostic>,
}

pub fn tokenize(source_file: &SourceFile) -> LexedFile {
    let mut scanner = Scanner {
        text: source_file.text(),
        position: 0,
        tokens: Vec::new(),
        diagnostics: Vec::new(),
        open_templates: Vec::new(),
    };
    scanner.scan_all_tokens();
    LexedFile {
        tokens: scanner.tokens,
        diagnostics: scanner.diagnostics,
    }
}

struct Scanner<'source> {
    text: &'source str,
    /// Байтовое смещение следующего непрочитанного символа.
    position: usize,
    tokens: Vec<Token>,
    diagnostics: Vec<Diagnostic>,
    /// Значения шаблона текста, внутри которых идёт сканирование (`$"…{` уже прочитано):
    /// сколько фигурных скобок открыто внутри каждого. Закрывающая скобка при нуле продолжает
    /// текст.
    open_templates: Vec<usize>,
}

impl Scanner<'_> {
    fn scan_all_tokens(&mut self) {
        while let Some(byte) = self.peek_byte() {
            match byte {
                b' ' | b'\t' => self.skip_horizontal_whitespace(),
                b'\n' | b'\r' if !self.open_templates.is_empty() => {
                    let start = self.position;
                    self.open_templates.clear();
                    self.report_error(
                        codes::UNCLOSED_TEXT_VALUE,
                        Span::new(start, start),
                        "a value in a text ends with `}` on the same line",
                        Some("close the value: `$\"Счёт: {score}\"`"),
                    );
                }
                b'\n' => self.scan_line_feed(),
                b'\r' => self.scan_carriage_return(),
                b'/' => self.scan_slash(),
                b'"' => {
                    let start = self.position;
                    self.position += 1; // открывающая кавычка
                    self.scan_text_part(start, false, false);
                }
                b'$' if self.peek_byte_at(1) == Some(b'"') => {
                    let start = self.position;
                    self.position += 2; // `$"`
                    self.scan_text_part(start, false, true);
                }
                b'{' if !self.open_templates.is_empty() => {
                    if let Some(depth) = self.open_templates.last_mut() {
                        *depth += 1;
                    }
                    self.scan_punctuation(byte);
                }
                b'}' if self.open_templates.last() == Some(&0) => {
                    self.open_templates.pop();
                    let start = self.position;
                    self.position += 1; // скобка, закрывающая значение
                    self.scan_text_part(start, true, true);
                }
                b'}' if !self.open_templates.is_empty() => {
                    if let Some(depth) = self.open_templates.last_mut() {
                        *depth -= 1;
                    }
                    self.scan_punctuation(byte);
                }
                b'0'..=b'9' => self.scan_number_literal(),
                b'A'..=b'Z' | b'a'..=b'z' | b'_' => self.scan_word(),
                _ if byte.is_ascii() => self.scan_punctuation(byte),
                _ => self.scan_non_ascii_character(),
            }
        }

        let end_of_file = self.text.len();
        if !self.open_templates.is_empty() {
            self.open_templates.clear();
            self.report_error(
                codes::UNCLOSED_TEXT_VALUE,
                Span::new(end_of_file, end_of_file),
                "a value in a text ends with `}` on the same line",
                Some("close the value: `$\"Счёт: {score}\"`"),
            );
        }
        self.tokens.push(Token::new(
            TokenKind::EndOfFile,
            Span::new(end_of_file, end_of_file),
        ));
    }

    // ----- Вспомогательные операции -----

    fn peek_byte(&self) -> Option<u8> {
        self.peek_byte_at(0)
    }

    fn peek_byte_at(&self, distance: usize) -> Option<u8> {
        self.text.as_bytes().get(self.position + distance).copied()
    }

    /// Следующий символ Unicode. Нужен там, где допустимы не только ASCII-символы.
    fn peek_char(&self) -> Option<char> {
        self.text[self.position..].chars().next()
    }

    fn push_token(&mut self, kind: TokenKind, start: usize) {
        self.tokens
            .push(Token::new(kind, Span::new(start, self.position)));
    }

    fn report_error(
        &mut self,
        code: Code,
        span: Span,
        message: impl Into<String>,
        help: Option<&str>,
    ) {
        let mut diagnostic = Diagnostic::error(code, message, span);
        if let Some(help) = help {
            diagnostic = diagnostic.with_help(help);
        }
        self.diagnostics.push(diagnostic);
    }

    /// Сообщает об ошибке во всём тексте от `start` до текущей позиции
    /// и выдаёт на его месте токен `Invalid`.
    fn reject(&mut self, code: Code, start: usize, message: impl Into<String>, help: Option<&str>) {
        self.report_error(code, Span::new(start, self.position), message, help);
        self.push_token(TokenKind::Invalid, start);
    }

    // ----- Пробелы и переводы строк -----

    fn skip_horizontal_whitespace(&mut self) {
        let start = self.position;
        let mut contains_tab = false;
        while let Some(byte @ (b' ' | b'\t')) = self.peek_byte() {
            contains_tab |= byte == b'\t';
            self.position += 1;
        }

        if contains_tab {
            let span = Span::new(start, self.position);
            let spaces = self.text[start..self.position]
                .bytes()
                .map(|byte| if byte == b'\t' { "    " } else { " " })
                .collect::<String>();
            self.diagnostics.push(
                Diagnostic::warning(codes::TAB_CHARACTER, "tab character in source code", span)
                    .with_help("Flick indents with 4 spaces; replace the tab with spaces")
                    .with_fix(Fix::replace("replace the tab with 4 spaces", span, spaces)),
            );
        }
    }

    fn scan_line_feed(&mut self) {
        let start = self.position;
        self.position += 1;
        self.push_line_break(start);
    }

    fn scan_carriage_return(&mut self) {
        let start = self.position;
        if self.peek_byte_at(1) == Some(b'\n') {
            self.position += 2;
            self.push_line_break(start);
        } else {
            self.position += 1;
            self.reject(
                codes::STRAY_CARRIAGE_RETURN,
                start,
                "stray carriage return (`\\r` without `\\n`)",
                Some("use `\\n` or `\\r\\n` as the line ending"),
            );
        }
    }

    /// Несколько переводов строк подряд (с пробелами между ними) сливаются в один токен,
    /// а в самом начале файла они не значат ничего и пропускаются.
    fn push_line_break(&mut self, start: usize) {
        match self.tokens.last_mut() {
            None => {}
            Some(last) if last.kind == TokenKind::Newline => {
                last.span = Span::new(last.span.start, self.position);
            }
            Some(_) => self.push_token(TokenKind::Newline, start),
        }
    }

    // ----- Комментарии -----

    fn scan_slash(&mut self) {
        let start = self.position;
        match self.peek_byte_at(1) {
            Some(b'/') => self.scan_line_comment(),
            Some(b'*') => self.scan_block_comment_attempt(),
            _ => {
                self.position += 1;
                self.push_token(TokenKind::Slash, start);
            }
        }
    }

    fn scan_line_comment(&mut self) {
        let start = self.position;
        let rest = &self.text[start..];
        // Ровно три косые черты — документирующий комментарий. Четыре и больше — обычный.
        let kind = if rest.starts_with("///") && !rest.starts_with("////") {
            TokenKind::DocumentationComment
        } else {
            TokenKind::Comment
        };

        let mut end = rest
            .find('\n')
            .map_or(self.text.len(), |index| start + index);
        if end > start && self.text.as_bytes()[end - 1] == b'\r' {
            end -= 1; // `\r` из `\r\n` не входит в комментарий
        }
        self.position = end;
        self.push_token(kind, start);
    }

    /// В языке нет блочных комментариев `/* ... */`. Чтобы не получить десяток
    /// лишних ошибок от их содержимого, пропускаем всё до `*/` и сообщаем одну ошибку.
    fn scan_block_comment_attempt(&mut self) {
        let start = self.position;
        let opener = Span::new(start, start + 2);
        self.position = match self.text[start + 2..].find("*/") {
            Some(index) => start + 2 + index + 2,
            None => self.text.len(),
        };
        self.report_error(
            codes::BLOCK_COMMENT,
            opener,
            "block comments do not exist in Flick",
            Some("start every comment line with `//`"),
        );
        self.push_token(TokenKind::Invalid, start);
    }

    // ----- Слова -----

    fn scan_word(&mut self) {
        let start = self.position;
        while self.peek_byte().is_some_and(is_word_byte) {
            self.position += 1;
        }

        let kind = match Keyword::from_text(&self.text[start..self.position]) {
            Some(keyword) => TokenKind::Keyword(keyword),
            None => TokenKind::Identifier,
        };
        self.push_token(kind, start);
    }

    // ----- Числа -----

    fn scan_number_literal(&mut self) {
        let start = self.position;
        let mut kind = TokenKind::IntegerLiteral;

        match (self.peek_byte(), self.peek_byte_at(1)) {
            (Some(b'0'), Some(b'x')) => {
                self.position += 2;
                if self.consume_digits(|byte| byte.is_ascii_hexdigit()) == 0 {
                    self.report_error(
                        codes::MALFORMED_NUMBER,
                        Span::new(start, self.position),
                        "hexadecimal literal has no digits",
                        Some("write at least one digit after `0x`, for example `0x1C`"),
                    );
                    kind = TokenKind::Invalid;
                }
            }
            (Some(b'0'), Some(b'b')) => {
                self.position += 2;
                if self.consume_digits(|byte| matches!(byte, b'0' | b'1')) == 0 {
                    self.report_error(
                        codes::MALFORMED_NUMBER,
                        Span::new(start, self.position),
                        "binary literal has no digits",
                        Some("write at least one digit after `0b`, for example `0b1010`"),
                    );
                    kind = TokenKind::Invalid;
                } else if self.peek_byte().is_some_and(|byte| byte.is_ascii_digit()) {
                    let wrong_digits_start = self.position;
                    self.consume_digits(|byte| byte.is_ascii_digit());
                    self.report_error(
                        codes::MALFORMED_NUMBER,
                        Span::new(wrong_digits_start, self.position),
                        "binary literal can only contain the digits 0 and 1",
                        None,
                    );
                    kind = TokenKind::Invalid;
                }
            }
            _ => {
                self.consume_digits(|byte| byte.is_ascii_digit());

                // Дробная часть: точка считается частью числа, только если за ней цифра.
                // Поэтому `16..19` — это число, диапазон и число, а не дробь `16.`.
                if self.peek_byte() == Some(b'.')
                    && self
                        .peek_byte_at(1)
                        .is_some_and(|byte| byte.is_ascii_digit())
                {
                    self.position += 1;
                    self.consume_digits(|byte| byte.is_ascii_digit());
                    kind = TokenKind::FloatLiteral;
                }

                // Порядок: `e` или `E`, необязательный знак, цифры.
                if matches!(self.peek_byte(), Some(b'e' | b'E')) {
                    let digits_distance = if matches!(self.peek_byte_at(1), Some(b'+' | b'-')) {
                        2
                    } else {
                        1
                    };
                    if self
                        .peek_byte_at(digits_distance)
                        .is_some_and(|byte| byte.is_ascii_digit())
                    {
                        self.position += digits_distance;
                        self.consume_digits(|byte| byte.is_ascii_digit());
                        kind = TokenKind::FloatLiteral;
                    }
                }
            }
        }

        // Буквы вплотную к числу (`12abc`, `0xFFg`, `1_`) — почти всегда опечатка.
        if kind != TokenKind::Invalid
            && let Some(byte) = self.peek_byte()
            && (byte.is_ascii_alphabetic() || byte == b'_')
        {
            let trailing_start = self.position;
            while self.peek_byte().is_some_and(is_word_byte) {
                self.position += 1;
            }
            let (message, help) = if byte == b'_' {
                (
                    "digit separator `_` must be placed between two digits",
                    "remove the `_` or put a digit after it",
                )
            } else {
                (
                    "a number cannot be directly followed by letters",
                    "put a space or an operator between the number and the name",
                )
            };
            self.report_error(
                codes::MALFORMED_NUMBER,
                Span::new(trailing_start, self.position),
                message,
                Some(help),
            );
            kind = TokenKind::Invalid;
        }

        self.push_token(kind, start);
    }

    /// Читает цифры, допуская разделитель `_` строго между двумя цифрами (`1_000_000`).
    /// Возвращает количество прочитанных цифр.
    fn consume_digits(&mut self, is_digit: impl Fn(u8) -> bool) -> usize {
        let mut digit_count = 0;
        loop {
            match self.peek_byte() {
                Some(byte) if is_digit(byte) => {
                    self.position += 1;
                    digit_count += 1;
                }
                Some(b'_') if digit_count > 0 && self.peek_byte_at(1).is_some_and(&is_digit) => {
                    self.position += 1;
                }
                _ => break,
            }
        }
        digit_count
    }

    // ----- Строки -----

    /// Часть текста от `start` (кавычка или скобка уже прочитаны) до закрывающей кавычки или,
    /// в тексте со значениями (`has_values`, `$"…"`), до `{` — начала значения; `{{` и `}}` —
    /// сами скобки. `continuation` — часть после значения.
    fn scan_text_part(&mut self, start: usize, continuation: bool, has_values: bool) {
        loop {
            match self.peek_byte() {
                Some(b'"') => {
                    self.position += 1;
                    let kind = if continuation {
                        TokenKind::TextTemplateEnd
                    } else {
                        TokenKind::StringLiteral
                    };
                    self.push_token(kind, start);
                    return;
                }
                Some(b'{' | b'}') if has_values && self.peek_byte_at(1) == self.peek_byte() => {
                    self.position += 2;
                }
                Some(b'}') if has_values => {
                    let brace = self.position;
                    self.position += 1;
                    self.report_error(
                        codes::LONE_CLOSING_BRACE,
                        Span::new(brace, self.position),
                        "a lone `}` in a text with values",
                        Some("write `}}` for the brace itself, or open a value with `{`"),
                    );
                }
                Some(b'{') if has_values => {
                    self.position += 1;
                    let kind = if continuation {
                        TokenKind::TextTemplateMiddle
                    } else {
                        TokenKind::TextTemplateStart
                    };
                    self.push_token(kind, start);
                    self.open_templates.push(0);
                    return;
                }
                Some(b'\\') => self.scan_escape_sequence(),
                // Строка не может переходить на следующую строку файла.
                Some(b'\n') | None => break,
                Some(b'\r') if self.peek_byte_at(1) == Some(b'\n') => break,
                // Шаг в один байт безопасен: байты продолжения UTF-8 никогда
                // не совпадают с кавычкой, обратной чертой и переводом строки.
                Some(_) => self.position += 1,
            }
        }

        self.open_templates.clear();
        self.reject(
            codes::UNTERMINATED_TEXT,
            start,
            "unterminated string literal",
            Some("close the string with `\"` on the same line"),
        );
    }

    fn scan_escape_sequence(&mut self) {
        let start = self.position; // обратная косая черта
        self.position += 1;

        match self.peek_char() {
            Some('n' | 'r' | 't' | '\\' | '"' | '0') => self.position += 1,
            Some(character) if character != '\n' && character != '\r' => {
                self.position += character.len_utf8();
                self.report_error(codes::UNKNOWN_ESCAPE,
                    Span::new(start, self.position),
                    format!("unknown escape sequence `\\{}`", character.escape_debug()),
                    Some("supported escape sequences: \\n \\r \\t \\\\ \\\" \\0; values go into `$\"…{value}…\"`"),
                );
            }
            // Конец строки или файла: об этом сообщит ошибка незакрытой строки.
            _ => {}
        }
    }

    // ----- Знаки препинания и операции -----

    fn scan_punctuation(&mut self, byte: u8) {
        let start = self.position;

        if byte == b';' {
            self.position += 1;
            let span = Span::new(start, self.position);
            // Привычный `;` в конце строки принимается с предупреждением и готовой правкой;
            // `a = 1; b = 2` надо разнести по строкам — это ошибка, её не исправить автоматически.
            let rest_of_line = self.text[self.position..].split('\n').next().unwrap_or("");
            let rest = rest_of_line.trim();
            let trailing = rest.is_empty() || rest.starts_with("//");
            let mut diagnostic = if trailing {
                Diagnostic::warning(codes::SEMICOLON, "Flick does not use semicolons", span)
            } else {
                Diagnostic::error(codes::SEMICOLON, "Flick does not use semicolons", span)
            };
            diagnostic =
                diagnostic.with_help("a statement ends at the end of the line; remove the `;`");
            if trailing {
                diagnostic = diagnostic.with_fix(Fix::replace("remove the `;`", span, ""));
            }
            self.diagnostics.push(diagnostic);
            self.push_token(TokenKind::Invalid, start);
            return;
        }

        match punctuation_kind(byte, self.peek_byte_at(1)) {
            Some((kind, length)) => {
                self.position += length;
                self.push_token(kind, start);
            }
            None => {
                self.position += 1;
                self.reject(
                    codes::UNEXPECTED_CHARACTER,
                    start,
                    format!("unexpected character `{}`", char::from(byte).escape_debug()),
                    None,
                );
            }
        }
    }

    fn scan_non_ascii_character(&mut self) {
        let start = self.position;
        let Some(character) = self.peek_char() else {
            return; // недостижимо: вызывается, только когда есть следующий байт
        };

        if character.is_alphabetic() {
            // Слово целиком, чтобы вместо ошибки на каждую букву получить одну.
            while let Some(next) = self.peek_char()
                && (next.is_alphanumeric() || next == '_')
            {
                self.position += next.len_utf8();
            }
            self.reject(
                codes::NON_ASCII_NAME,
                start,
                "identifiers can only contain ASCII letters, digits and `_`",
                Some("rename it using English letters"),
            );
            return;
        }

        self.position += character.len_utf8();
        let help = match character {
            '\u{201C}' | '\u{201D}' => {
                Some("typographic quotes are not allowed; use the plain quote `\"`")
            }
            _ => None,
        };
        self.reject(
            codes::UNEXPECTED_CHARACTER,
            start,
            format!("unexpected character `{character}`"),
            help,
        );
    }
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Знак из одного или двух символов. Возвращает вид токена и его длину в байтах.
/// Для двухсимвольных знаков нужен следующий символ (`next`).
fn punctuation_kind(byte: u8, next: Option<u8>) -> Option<(TokenKind, usize)> {
    let result = match (byte, next) {
        (b'{', _) => (TokenKind::LeftBrace, 1),
        (b'}', _) => (TokenKind::RightBrace, 1),
        (b'(', _) => (TokenKind::LeftParenthesis, 1),
        (b')', _) => (TokenKind::RightParenthesis, 1),
        (b'[', _) => (TokenKind::LeftBracket, 1),
        (b']', _) => (TokenKind::RightBracket, 1),
        (b',', _) => (TokenKind::Comma, 1),
        (b':', _) => (TokenKind::Colon, 1),
        (b'.', Some(b'.')) => (TokenKind::DotDot, 2),
        (b'.', _) => (TokenKind::Dot, 1),
        (b'+', Some(b'+')) => (TokenKind::PlusPlus, 2),
        (b'+', _) => (TokenKind::Plus, 1),
        (b'-', Some(b'-')) => (TokenKind::MinusMinus, 2),
        (b'-', _) => (TokenKind::Minus, 1),
        (b'*', _) => (TokenKind::Asterisk, 1),
        (b'%', _) => (TokenKind::Percent, 1),
        (b'=', Some(b'=')) => (TokenKind::EqualTo, 2),
        (b'=', Some(b'>')) => (TokenKind::FatArrow, 2),
        (b'=', _) => (TokenKind::Assign, 1),
        (b'!', Some(b'=')) => (TokenKind::NotEqualTo, 2),
        (b'!', _) => (TokenKind::LogicalNot, 1),
        (b'<', Some(b'=')) => (TokenKind::LessThanOrEqualTo, 2),
        (b'<', Some(b'<')) => (TokenKind::ShiftLeft, 2),
        (b'<', _) => (TokenKind::LessThan, 1),
        (b'>', Some(b'=')) => (TokenKind::GreaterThanOrEqualTo, 2),
        (b'>', _) => (TokenKind::GreaterThan, 1),
        (b'&', Some(b'&')) => (TokenKind::LogicalAnd, 2),
        (b'&', _) => (TokenKind::BitwiseAnd, 1),
        (b'|', Some(b'|')) => (TokenKind::LogicalOr, 2),
        (b'|', _) => (TokenKind::BitwiseOr, 1),
        (b'^', _) => (TokenKind::BitwiseXor, 1),
        (b'~', _) => (TokenKind::BitwiseNot, 1),
        (b'?', _) => (TokenKind::Question, 1),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use diagnostics::{Severity, has_errors};

    use super::*;

    fn lex(text: &str) -> LexedFile {
        tokenize(&SourceFile::new("test.flick", text))
    }

    fn kinds(text: &str) -> Vec<TokenKind> {
        lex(text).tokens.iter().map(|token| token.kind).collect()
    }

    /// Пары «вид токена, его текст» без служебного `EndOfFile`.
    fn lexemes(text: &str) -> Vec<(TokenKind, String)> {
        let file = SourceFile::new("test.flick", text);
        let lexed = tokenize(&file);
        lexed
            .tokens
            .iter()
            .filter(|token| token.kind != TokenKind::EndOfFile)
            .map(|token| (token.kind, file.slice(token.span).to_string()))
            .collect()
    }

    fn error_messages(text: &str) -> Vec<String> {
        lex(text)
            .diagnostics
            .into_iter()
            .filter(|diagnostic| diagnostic.severity == Severity::Error)
            .map(|diagnostic| diagnostic.message)
            .collect()
    }

    fn keyword(keyword: Keyword) -> TokenKind {
        TokenKind::Keyword(keyword)
    }

    // ----- Основы -----

    #[test]
    fn empty_file_gives_only_end_of_file() {
        assert_eq!(kinds(""), vec![TokenKind::EndOfFile]);
        assert_eq!(kinds("   "), vec![TokenKind::EndOfFile]);
    }

    #[test]
    fn simple_declaration() {
        assert_eq!(
            kinds("let x = 5"),
            vec![
                keyword(Keyword::Let),
                TokenKind::Identifier,
                TokenKind::Assign,
                TokenKind::IntegerLiteral,
                TokenKind::EndOfFile,
            ]
        );
    }

    #[test]
    fn keywords_are_recognized_only_as_whole_words() {
        assert_eq!(
            kinds("function functions Function function_"),
            vec![
                keyword(Keyword::Function),
                TokenKind::Identifier,
                TokenKind::Identifier,
                TokenKind::Identifier,
                TokenKind::EndOfFile,
            ]
        );
        assert_eq!(kinds("may_block")[0], keyword(Keyword::MayBlock));
        assert_eq!(
            kinds("true false")[..2],
            [keyword(Keyword::True), keyword(Keyword::False)]
        );
    }

    #[test]
    fn typed_declaration_with_generic_type() {
        assert_eq!(
            lexemes("shared Array<Projectile> projectiles"),
            vec![
                (keyword(Keyword::Shared), "shared".to_string()),
                (TokenKind::Identifier, "Array".to_string()),
                (TokenKind::LessThan, "<".to_string()),
                (TokenKind::Identifier, "Projectile".to_string()),
                (TokenKind::GreaterThan, ">".to_string()),
                (TokenKind::Identifier, "projectiles".to_string()),
            ]
        );
    }

    #[test]
    fn nested_generic_closers_stay_separate() {
        let tokens = kinds("Result<Array<int32>>");
        let greater_count = tokens
            .iter()
            .filter(|kind| **kind == TokenKind::GreaterThan)
            .count();
        assert_eq!(greater_count, 2);
        assert!(!tokens.contains(&TokenKind::Invalid));
    }

    #[test]
    fn value_literal_is_type_name_with_attached_braces() {
        assert_eq!(
            kinds("Microseconds{500}"),
            vec![
                TokenKind::Identifier,
                TokenKind::LeftBrace,
                TokenKind::IntegerLiteral,
                TokenKind::RightBrace,
                TokenKind::EndOfFile,
            ]
        );
    }

    #[test]
    fn operators_of_one_and_two_characters() {
        assert_eq!(
            kinds("=> == != <= >= && || << = < > ! & | ^ ~ + - * / % .. ."),
            vec![
                TokenKind::FatArrow,
                TokenKind::EqualTo,
                TokenKind::NotEqualTo,
                TokenKind::LessThanOrEqualTo,
                TokenKind::GreaterThanOrEqualTo,
                TokenKind::LogicalAnd,
                TokenKind::LogicalOr,
                TokenKind::ShiftLeft,
                TokenKind::Assign,
                TokenKind::LessThan,
                TokenKind::GreaterThan,
                TokenKind::LogicalNot,
                TokenKind::BitwiseAnd,
                TokenKind::BitwiseOr,
                TokenKind::BitwiseXor,
                TokenKind::BitwiseNot,
                TokenKind::Plus,
                TokenKind::Minus,
                TokenKind::Asterisk,
                TokenKind::Slash,
                TokenKind::Percent,
                TokenKind::DotDot,
                TokenKind::Dot,
                TokenKind::EndOfFile,
            ]
        );
    }

    #[test]
    fn named_argument_uses_colon() {
        assert_eq!(
            kinds("Modify(enable: true)"),
            vec![
                TokenKind::Identifier,
                TokenKind::LeftParenthesis,
                TokenKind::Identifier,
                TokenKind::Colon,
                keyword(Keyword::True),
                TokenKind::RightParenthesis,
                TokenKind::EndOfFile,
            ]
        );
    }

    // ----- Числа -----

    #[test]
    fn integer_literals() {
        assert_eq!(
            lexemes("0 42 007 1_000_000 0x1C 0xdead_beef 0b1010 0b1111_0000"),
            vec![
                (TokenKind::IntegerLiteral, "0".to_string()),
                (TokenKind::IntegerLiteral, "42".to_string()),
                (TokenKind::IntegerLiteral, "007".to_string()),
                (TokenKind::IntegerLiteral, "1_000_000".to_string()),
                (TokenKind::IntegerLiteral, "0x1C".to_string()),
                (TokenKind::IntegerLiteral, "0xdead_beef".to_string()),
                (TokenKind::IntegerLiteral, "0b1010".to_string()),
                (TokenKind::IntegerLiteral, "0b1111_0000".to_string()),
            ]
        );
    }

    #[test]
    fn float_literals() {
        assert_eq!(
            lexemes("2.0 0.5 1.5e-3 1e5 2E+4 1_0.2_5"),
            vec![
                (TokenKind::FloatLiteral, "2.0".to_string()),
                (TokenKind::FloatLiteral, "0.5".to_string()),
                (TokenKind::FloatLiteral, "1.5e-3".to_string()),
                (TokenKind::FloatLiteral, "1e5".to_string()),
                (TokenKind::FloatLiteral, "2E+4".to_string()),
                (TokenKind::FloatLiteral, "1_0.2_5".to_string()),
            ]
        );
    }

    #[test]
    fn range_is_not_a_fraction() {
        assert_eq!(
            lexemes("16..19"),
            vec![
                (TokenKind::IntegerLiteral, "16".to_string()),
                (TokenKind::DotDot, "..".to_string()),
                (TokenKind::IntegerLiteral, "19".to_string()),
            ]
        );
    }

    #[test]
    fn member_access_on_number_is_not_a_fraction() {
        assert_eq!(
            kinds("5.ToString")[..3],
            [
                TokenKind::IntegerLiteral,
                TokenKind::Dot,
                TokenKind::Identifier
            ]
        );
    }

    #[test]
    fn hexadecimal_literal_without_digits_is_an_error() {
        assert_eq!(
            error_messages("0x"),
            vec!["hexadecimal literal has no digits"]
        );
        assert_eq!(kinds("0x")[0], TokenKind::Invalid);
    }

    #[test]
    fn binary_literal_errors() {
        assert_eq!(error_messages("0b"), vec!["binary literal has no digits"]);
        assert_eq!(
            error_messages("0b102"),
            vec!["binary literal can only contain the digits 0 and 1"]
        );
    }

    #[test]
    fn letters_after_number_are_an_error() {
        assert_eq!(
            error_messages("12abc"),
            vec!["a number cannot be directly followed by letters"]
        );
        assert_eq!(
            error_messages("1else"),
            vec!["a number cannot be directly followed by letters"]
        );
        assert_eq!(kinds("12abc")[0], TokenKind::Invalid);
    }

    #[test]
    fn misplaced_digit_separator_is_an_error() {
        assert_eq!(
            error_messages("1_"),
            vec!["digit separator `_` must be placed between two digits"]
        );
        assert_eq!(
            error_messages("1__0"),
            vec!["digit separator `_` must be placed between two digits"]
        );
    }

    // ----- Строки -----

    #[test]
    fn string_literal_with_escapes_and_unicode() {
        let text = r#""line\n\ttab \"quoted\" \\ \0 привет""#;
        let tokens = lexemes(text);
        assert_eq!(tokens, vec![(TokenKind::StringLiteral, text.to_string())]);
        assert!(error_messages(text).is_empty());
    }

    #[test]
    fn unterminated_string_stops_at_end_of_line() {
        let lexed = lex("Text a = \"hello\nnext");
        assert_eq!(
            error_messages("Text a = \"hello\nnext"),
            vec!["unterminated string literal"]
        );
        // Лексер продолжает работу со следующей строки.
        assert!(
            lexed
                .tokens
                .iter()
                .any(|token| token.kind == TokenKind::Newline)
        );
        assert_eq!(
            lexed.tokens[lexed.tokens.len() - 2].kind,
            TokenKind::Identifier
        );
    }

    #[test]
    fn unterminated_string_at_end_of_file() {
        assert_eq!(error_messages("\"abc"), vec!["unterminated string literal"]);
        assert_eq!(
            error_messages("\"abc\\"),
            vec!["unterminated string literal"]
        );
    }

    #[test]
    fn values_split_a_text_into_parts() {
        let text = r#"$"Счёт: {score + Point{x: 1}.x} из {Max(a, b)}!""#;
        let tokens: Vec<(TokenKind, String)> = tokenize(&SourceFile::new("test.flick", text))
            .tokens
            .iter()
            .map(|token| {
                (
                    token.kind,
                    text[token.span.start..token.span.end].to_string(),
                )
            })
            .collect();
        let expected = [
            (TokenKind::TextTemplateStart, r#"$"Счёт: {"#),
            (TokenKind::Identifier, "score"),
            (TokenKind::Plus, "+"),
            (TokenKind::Identifier, "Point"),
            (TokenKind::LeftBrace, "{"),
            (TokenKind::Identifier, "x"),
            (TokenKind::Colon, ":"),
            (TokenKind::IntegerLiteral, "1"),
            (TokenKind::RightBrace, "}"),
            (TokenKind::Dot, "."),
            (TokenKind::Identifier, "x"),
            (TokenKind::TextTemplateMiddle, "} из {"),
            (TokenKind::Identifier, "Max"),
            (TokenKind::LeftParenthesis, "("),
            (TokenKind::Identifier, "a"),
            (TokenKind::Comma, ","),
            (TokenKind::Identifier, "b"),
            (TokenKind::RightParenthesis, ")"),
            (TokenKind::TextTemplateEnd, r#"}!""#),
            (TokenKind::EndOfFile, ""),
        ];
        let expected: Vec<(TokenKind, String)> = expected
            .iter()
            .map(|(kind, text)| (*kind, text.to_string()))
            .collect();
        assert_eq!(tokens, expected);
        // Текст внутри значения; `{{` и `}}` — сами скобки; в обычном тексте скобки — просто
        // символы.
        assert_eq!(
            kinds(r#"$"a{Name("b")}c" $"{{x}}" "{x}""#),
            vec![
                TokenKind::TextTemplateStart,
                TokenKind::Identifier,
                TokenKind::LeftParenthesis,
                TokenKind::StringLiteral,
                TokenKind::RightParenthesis,
                TokenKind::TextTemplateEnd,
                TokenKind::StringLiteral,
                TokenKind::StringLiteral,
                TokenKind::EndOfFile,
            ]
        );
        assert_eq!(
            error_messages("$\"a {x\nlet y = 1"),
            vec!["a value in a text ends with `}` on the same line"]
        );
        assert_eq!(
            error_messages(r#"$"a } b""#),
            vec!["a lone `}` in a text with values"]
        );
    }

    #[test]
    fn unknown_escape_sequence_is_reported_but_string_survives() {
        assert_eq!(
            error_messages(r#""a\qb""#),
            vec!["unknown escape sequence `\\q`"]
        );
        assert_eq!(kinds(r#""a\qb""#)[0], TokenKind::StringLiteral);
    }

    // ----- Комментарии -----

    #[test]
    fn line_comments_and_documentation_comments() {
        assert_eq!(
            lexemes("// plain\n/// documentation\n//// still plain\n//"),
            vec![
                (TokenKind::Comment, "// plain".to_string()),
                (TokenKind::Newline, "\n".to_string()),
                (
                    TokenKind::DocumentationComment,
                    "/// documentation".to_string()
                ),
                (TokenKind::Newline, "\n".to_string()),
                (TokenKind::Comment, "//// still plain".to_string()),
                (TokenKind::Newline, "\n".to_string()),
                (TokenKind::Comment, "//".to_string()),
            ]
        );
    }

    #[test]
    fn comment_may_follow_code_and_contain_any_text() {
        assert_eq!(
            lexemes("x // перебираем \"до 4096\" элементов; \u{0001}"),
            vec![
                (TokenKind::Identifier, "x".to_string()),
                (
                    TokenKind::Comment,
                    "// перебираем \"до 4096\" элементов; \u{0001}".to_string()
                ),
            ]
        );
        assert!(lex("x // ; \" ' #").diagnostics.is_empty());
    }

    #[test]
    fn slash_alone_is_division() {
        assert_eq!(kinds("a / b")[1], TokenKind::Slash);
    }

    #[test]
    fn block_comment_gives_one_error_and_no_cascade() {
        let text = "a /* if (x) ; ' # */ b";
        assert_eq!(
            error_messages(text),
            vec!["block comments do not exist in Flick"]
        );
        assert_eq!(
            kinds(text),
            vec![
                TokenKind::Identifier,
                TokenKind::Invalid,
                TokenKind::Identifier,
                TokenKind::EndOfFile,
            ]
        );
    }

    #[test]
    fn unterminated_block_comment_swallows_the_rest_of_the_file() {
        assert_eq!(
            error_messages("a /* b\nc"),
            vec!["block comments do not exist in Flick"]
        );
        assert_eq!(kinds("a /* b\nc").len(), 3);
    }

    // ----- Переводы строк -----

    #[test]
    fn consecutive_line_breaks_collapse_into_one_token() {
        assert_eq!(
            kinds("a\n\n  \n\nb"),
            vec![
                TokenKind::Identifier,
                TokenKind::Newline,
                TokenKind::Identifier,
                TokenKind::EndOfFile,
            ]
        );
    }

    #[test]
    fn leading_line_breaks_are_ignored() {
        assert_eq!(
            kinds("\n\n a"),
            vec![TokenKind::Identifier, TokenKind::EndOfFile]
        );
    }

    #[test]
    fn windows_line_endings_are_supported() {
        let text = "let x = 5\r\n\r\nlet y = 6 // end\r\n";
        let lexed = lex(text);
        assert!(lexed.diagnostics.is_empty());
        let newlines: Vec<_> = lexed
            .tokens
            .iter()
            .filter(|token| token.kind == TokenKind::Newline)
            .collect();
        assert_eq!(newlines.len(), 2);
        assert_eq!(newlines[0].span, Span::new(9, 13));
        // Комментарий не захватывает `\r`.
        assert_eq!(
            lexemes(text)
                .iter()
                .find(|(kind, _)| *kind == TokenKind::Comment)
                .unwrap()
                .1,
            "// end"
        );
    }

    #[test]
    fn stray_carriage_return_is_an_error() {
        assert_eq!(
            error_messages("a\rb"),
            vec!["stray carriage return (`\\r` without `\\n`)"]
        );
    }

    // ----- Ошибки и предупреждения -----

    #[test]
    fn semicolon_gets_a_helpful_error() {
        let lexed = lex("let x = 5;");
        assert_eq!(lexed.diagnostics.len(), 1);
        let diagnostic = &lexed.diagnostics[0];
        assert_eq!(diagnostic.message, "Flick does not use semicolons");
        assert_eq!(diagnostic.span, Span::new(9, 10));
        assert!(diagnostic.help.is_some());
        assert_eq!(
            lexed.tokens[lexed.tokens.len() - 2].kind,
            TokenKind::Invalid
        );
    }

    #[test]
    fn tab_is_a_warning_not_an_error() {
        let lexed = lex("a\t\tb");
        assert_eq!(lexed.diagnostics.len(), 1);
        assert_eq!(lexed.diagnostics[0].severity, Severity::Warning);
        assert_eq!(lexed.diagnostics[0].span, Span::new(1, 3));
        assert!(!has_errors(&lexed.diagnostics));
        assert_eq!(kinds("a\t\tb").len(), 3);
    }

    #[test]
    fn unexpected_ascii_characters() {
        assert_eq!(
            error_messages("# $ @ ` ' \\"),
            vec![
                "unexpected character `#`",
                "unexpected character `$`",
                "unexpected character `@`",
                "unexpected character ```",
                "unexpected character `\\'`",
                "unexpected character `\\\\`",
            ]
        );
    }

    #[test]
    fn non_ascii_identifier_is_one_error_per_word() {
        assert_eq!(
            error_messages("let скорость = 1"),
            vec!["identifiers can only contain ASCII letters, digits and `_`"]
        );
        assert_eq!(
            kinds("let скорость = 1"),
            vec![
                keyword(Keyword::Let),
                TokenKind::Invalid,
                TokenKind::Assign,
                TokenKind::IntegerLiteral,
                TokenKind::EndOfFile,
            ]
        );
    }

    #[test]
    fn typographic_quotes_get_a_hint() {
        let lexed = lex("\u{201C}hi\u{201D}");
        let helps: Vec<_> = lexed
            .diagnostics
            .iter()
            .filter_map(|d| d.help.as_deref())
            .collect();
        assert!(helps.iter().any(|help| help.contains("typographic quotes")));
    }

    #[test]
    fn lexer_keeps_going_after_errors() {
        let text = "let a = 1;\nlet b = #\nlet c = 3";
        let lexed = lex(text);
        assert_eq!(lexed.diagnostics.len(), 2);
        let identifiers = lexed
            .tokens
            .iter()
            .filter(|t| t.kind == TokenKind::Identifier)
            .count();
        assert_eq!(identifiers, 3);
    }

    // ----- Примеры из документов и свойства диапазонов -----

    const EXAMPLES: [(&str, &str); 4] = [
        (
            "projectiles.flick",
            include_str!("../../../examples/projectiles.flick"),
        ),
        (
            "load_level.flick",
            include_str!("../../../examples/load_level.flick"),
        ),
        (
            "nvme_registers.flick",
            include_str!("../../../examples/nvme_registers.flick"),
        ),
        (
            "input_events.flick",
            include_str!("../../../examples/input_events.flick"),
        ),
    ];

    #[test]
    fn examples_from_the_design_documents_lex_without_diagnostics() {
        for (name, text) in EXAMPLES {
            let lexed = tokenize(&SourceFile::new(name, text));
            assert!(
                lexed.diagnostics.is_empty(),
                "{name}: {:?}",
                lexed.diagnostics
            );
            assert!(
                lexed
                    .tokens
                    .iter()
                    .all(|token| token.kind != TokenKind::Invalid),
                "{name} contains invalid tokens"
            );
            assert!(
                lexed.tokens.len() > 20,
                "{name} has suspiciously few tokens"
            );
        }
    }

    #[test]
    fn token_spans_are_ordered_non_overlapping_and_cover_the_whole_text() {
        let mut inputs: Vec<String> = EXAMPLES.iter().map(|(_, text)| text.to_string()).collect();
        inputs.push("a\tb // привет\r\n\"строка с \\q\" 0x 12abc ; # /* x */ скорость".to_string());

        for text in &inputs {
            let file = SourceFile::new("test.flick", text.as_str());
            let lexed = tokenize(&file);
            let mut previous_end = 0;
            for token in &lexed.tokens {
                assert!(
                    token.span.start >= previous_end,
                    "overlap at {:?}",
                    token.span
                );
                assert!(token.span.end <= file.text().len());
                // Срез по диапазону не должен паниковать на границах символов.
                let _ = file.slice(token.span);
                previous_end = token.span.end;
            }
            let last = lexed.tokens.last().unwrap();
            assert_eq!(last.kind, TokenKind::EndOfFile);
            assert_eq!(last.span, Span::new(file.text().len(), file.text().len()));
        }
    }

    #[test]
    fn nvme_example_has_expected_register_tokens() {
        let (_, text) = EXAMPLES[2];
        let lexed = lex(text);
        let keywords: Vec<Keyword> = lexed
            .tokens
            .iter()
            .filter_map(|token| match token.kind {
                TokenKind::Keyword(keyword) => Some(keyword),
                _ => None,
            })
            .collect();
        for expected in [Keyword::Registers, Keyword::ReadOnly, Keyword::Hardware] {
            assert!(keywords.contains(&expected), "missing {expected:?}");
        }
        assert!(
            lexed
                .tokens
                .iter()
                .any(|token| token.kind == TokenKind::DotDot)
        );
    }
}
