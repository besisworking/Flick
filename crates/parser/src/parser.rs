//! Ядро парсера: чтение токенов, сообщения об ошибках и восстановление после них.

use diagnostics::{Code, Diagnostic, Fix, codes};
use lexer::{Keyword, Token, TokenKind};
use source_files::{SourceFile, Span};
use syntax_tree::{Item, ModuleDeclaration, Name, Path, SyntaxTree};

/// Признак того, что разбор конструкции не удался. Сообщение об ошибке к этому моменту
/// уже записано, поэтому сам признак ничего не несёт: он лишь прерывает разбор
/// до ближайшей точки восстановления.
pub(crate) struct Abort;

pub(crate) type ParseResult<T> = Result<T, Abort>;

/// Сохранённое состояние парсера для пробного разбора с откатом.
#[derive(Clone, Copy)]
pub(crate) struct Checkpoint {
    position: usize,
    newline_insensitive_depth: usize,
    diagnostic_count: usize,
}

pub(crate) struct Parser<'source> {
    source_file: &'source SourceFile,
    /// Токены без комментариев; подряд идущие переводы строк слиты в один.
    tokens: Vec<Token>,
    /// Документирующие комментарии: индекс токена, перед которым они стоят, и их диапазон.
    documentation: Vec<(usize, Span)>,
    /// Индекс следующего непрочитанного токена в `tokens`.
    position: usize,
    /// Больше нуля внутри скобок `( )`, `[ ]` и литерала `Type{ }`:
    /// там переводы строк ничего не значат и пропускаются.
    newline_insensitive_depth: usize,
    /// Разбираются ли сейчас методы внутри `extend`: только там разрешён параметр `this`.
    pub(crate) is_inside_extend: bool,
    diagnostics: Vec<Diagnostic>,
}

impl<'source> Parser<'source> {
    pub(crate) fn new(source_file: &'source SourceFile, raw_tokens: Vec<Token>) -> Self {
        let mut tokens: Vec<Token> = Vec::with_capacity(raw_tokens.len());
        let mut documentation = Vec::new();

        for token in raw_tokens {
            match token.kind {
                TokenKind::Comment => {}
                TokenKind::DocumentationComment => documentation.push((tokens.len(), token.span)),
                // Строка с одним комментарием после удаления комментария оставляет два перевода
                // строки подряд (и ни одного, если они в начале файла): оставляем только один.
                TokenKind::Newline => {
                    if tokens
                        .last()
                        .is_some_and(|last| last.kind != TokenKind::Newline)
                    {
                        tokens.push(token);
                    }
                }
                _ => tokens.push(token),
            }
        }

        Self {
            source_file,
            tokens,
            documentation,
            position: 0,
            newline_insensitive_depth: 0,
            is_inside_extend: false,
            diagnostics: Vec::new(),
        }
    }

    pub(crate) fn into_diagnostics(self) -> Vec<Diagnostic> {
        self.diagnostics
    }

    // ----- Файл целиком -----

    pub(crate) fn parse_syntax_tree(&mut self) -> SyntaxTree {
        self.skip_line_breaks();
        let module = self.parse_module_declaration();

        let mut items = Vec::new();
        loop {
            self.skip_line_breaks();
            if self.at(TokenKind::EndOfFile) {
                break;
            }

            let start_position = self.position;
            let saved_depth = self.newline_insensitive_depth;
            match self.parse_item() {
                Ok(item) => items.push(item),
                Err(Abort) => {
                    self.newline_insensitive_depth = saved_depth;
                    self.recover_to_next_item();
                    if self.position == start_position {
                        self.position += 1;
                    }
                }
            }
        }

        SyntaxTree { module, items }
    }

    /// Объявления внутри `{ ... }` блока `extend` до закрывающей скобки (сама `{` уже прочитана).
    pub(crate) fn parse_extend_members(&mut self) -> Vec<Item> {
        let mut members = Vec::new();
        loop {
            self.skip_line_breaks();
            match self.current().kind {
                TokenKind::RightBrace => {
                    self.advance();
                    break;
                }
                TokenKind::EndOfFile => {
                    let _ = self.error_expected("`}` to close `extend`");
                    break;
                }
                _ => {}
            }

            let start_position = self.position;
            let saved_depth = self.newline_insensitive_depth;
            let was_inside_extend = self.is_inside_extend;
            self.is_inside_extend = true;
            let result = self.parse_item();
            self.is_inside_extend = was_inside_extend;
            match result {
                Ok(item) => members.push(item),
                Err(Abort) => {
                    self.newline_insensitive_depth = saved_depth;
                    self.recover_to_next_method();
                    if self.position == start_position {
                        self.position += 1;
                    }
                }
            }
        }
        members
    }

    fn parse_module_declaration(&mut self) -> Option<ModuleDeclaration> {
        let token = self.current();
        if token.kind != TokenKind::Keyword(Keyword::Module) {
            self.report_error(
                codes::MISSING_MODULE_DECLARATION,
                token.span,
                "a Flick file must begin with a `module` declaration",
                Some("add a first line such as `module game.simulation`"),
            );
            return None;
        }

        self.advance();
        let result = self.parse_path().and_then(|path| {
            let span = Span::new(token.span.start, path.span.end);
            self.expect_end_of_line()?;
            Ok(ModuleDeclaration { path, span })
        });

        match result {
            Ok(module) => Some(module),
            Err(Abort) => {
                self.skip_to_end_of_statement();
                None
            }
        }
    }

    // ----- Чтение токенов -----

    /// Индекс токена, который разбирается сейчас. Внутри скобок переводы строк пропускаются.
    fn significant_index(&self, skip: usize) -> usize {
        let mut index = self.position;
        let mut remaining = skip;
        loop {
            if self.newline_insensitive_depth > 0 {
                while self.tokens[index].kind == TokenKind::Newline {
                    index += 1;
                }
            }
            if remaining == 0 || self.tokens[index].kind == TokenKind::EndOfFile {
                return index;
            }
            index += 1;
            remaining -= 1;
        }
    }

    pub(crate) fn current_index(&self) -> usize {
        self.significant_index(0)
    }

    pub(crate) fn current(&self) -> Token {
        self.tokens[self.significant_index(0)]
    }

    /// Токен через `distance` значимых токенов от текущего.
    pub(crate) fn nth(&self, distance: usize) -> Token {
        self.tokens[self.significant_index(distance)]
    }

    /// Возвращает текущий токен и переходит к следующему. Конец файла не проходится никогда.
    pub(crate) fn advance(&mut self) -> Token {
        let index = self.significant_index(0);
        let token = self.tokens[index];
        if token.kind != TokenKind::EndOfFile {
            self.position = index + 1;
        }
        token
    }

    pub(crate) fn at(&self, kind: TokenKind) -> bool {
        self.current().kind == kind
    }

    pub(crate) fn at_keyword(&self, keyword: Keyword) -> bool {
        self.at(TokenKind::Keyword(keyword))
    }

    pub(crate) fn eat(&mut self, kind: TokenKind) -> Option<Token> {
        if self.at(kind) {
            Some(self.advance())
        } else {
            None
        }
    }

    pub(crate) fn eat_keyword(&mut self, keyword: Keyword) -> Option<Token> {
        self.eat(TokenKind::Keyword(keyword))
    }

    /// Последний прочитанный токен.
    pub(crate) fn previous_token(&self) -> Option<Token> {
        self.position.checked_sub(1).map(|index| self.tokens[index])
    }

    /// Конец последнего прочитанного токена (для диапазонов узлов дерева).
    pub(crate) fn previous_end(&self) -> usize {
        self.previous_token().map_or(0, |token| token.span.end)
    }

    /// Стоит ли токен вплотную к предыдущему (без пробела и перевода строки).
    /// По этому признаку `Type{...}` отличается от блока: у значения скобка прикреплена к имени.
    pub(crate) fn is_attached_to_previous(&self, token: Token) -> bool {
        self.previous_token()
            .is_some_and(|previous| previous.span.end == token.span.start)
    }

    /// Пропускает переводы строк. Нужен там, где строка по правилам языка продолжается:
    /// после оператора, запятой, `=`, `=>`, точки и перед открывающей `{` блока.
    pub(crate) fn skip_line_breaks(&mut self) {
        while self.tokens[self.position].kind == TokenKind::Newline {
            self.position += 1;
        }
    }

    /// Выполняет разбор внутри скобок, где переводы строк игнорируются.
    pub(crate) fn with_newlines_ignored<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> ParseResult<T>,
    ) -> ParseResult<T> {
        self.newline_insensitive_depth += 1;
        let result = parse(self);
        self.newline_insensitive_depth -= 1;
        result
    }

    /// Разбор блока лямбды внутри скобок вызова: переводы строк снова разделяют команды
    /// (в аргументах они игнорируются, но блок лямбды — обычный блок со своими командами).
    pub(crate) fn with_newlines_respected<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> ParseResult<T>,
    ) -> ParseResult<T> {
        let saved_depth = self.newline_insensitive_depth;
        self.newline_insensitive_depth = 0;
        let result = parse(self);
        self.newline_insensitive_depth = saved_depth;
        result
    }

    pub(crate) fn name_from_token(&self, token: Token) -> Name {
        Name {
            text: self.source_file.slice(token.span).to_string(),
            span: token.span,
        }
    }

    pub(crate) fn text_of(&self, token: Token) -> &str {
        self.source_file.slice(token.span)
    }

    /// Текст исходника в диапазоне — для готовых правок.
    pub(crate) fn span_text(&self, span: Span) -> &str {
        self.source_file.slice(span)
    }

    /// Записывает предупреждение (с подсказкой и правками) — для привычного ввода.
    pub(crate) fn push_warning(&mut self, diagnostic: Diagnostic) {
        self.diagnostics.push(diagnostic);
    }

    pub(crate) fn documentation_before(&self, token_index: usize) -> Option<Span> {
        let mut spans = self
            .documentation
            .iter()
            .filter(|(next_token_index, _)| *next_token_index == token_index)
            .map(|(_, span)| *span);
        let first = spans.next()?;
        let last = spans.next_back().unwrap_or(first);
        Some(first.join(last))
    }

    // ----- Ожидание конкретных токенов -----

    pub(crate) fn expect(&mut self, kind: TokenKind, description: &str) -> ParseResult<Token> {
        if self.at(kind) {
            Ok(self.advance())
        } else {
            Err(self.error_expected(description))
        }
    }

    pub(crate) fn expect_keyword(
        &mut self,
        keyword: Keyword,
        description: &str,
    ) -> ParseResult<Token> {
        self.expect(TokenKind::Keyword(keyword), description)
    }

    /// Слово на своём месте (`at` в регистрах): не ключевое, в другом месте это имя.
    pub(crate) fn expect_word(&mut self, word: &str, description: &str) -> ParseResult<Token> {
        let token = self.current();
        if token.kind == TokenKind::Identifier && self.text_of(token) == word {
            Ok(self.advance())
        } else {
            Err(self.error_expected(description))
        }
    }

    pub(crate) fn expect_identifier(&mut self) -> ParseResult<Name> {
        let token = self.current();
        if token.kind == TokenKind::Identifier {
            self.advance();
            Ok(self.name_from_token(token))
        } else {
            Err(self.error_expected("a name"))
        }
    }

    /// Команда или объявление должны заканчиваться концом строки.
    /// Закрывающая скобка блока и конец файла тоже допустимы и не поглощаются.
    pub(crate) fn expect_end_of_line(&mut self) -> ParseResult<()> {
        // Недопустимый текст (например, `;`) лексер уже объяснил. Пропускаем его, чтобы сама
        // команда осталась в дереве и ошибка не повторялась.
        while self.at(TokenKind::Invalid) {
            self.advance();
        }

        match self.current().kind {
            TokenKind::Newline => {
                self.advance();
                Ok(())
            }
            TokenKind::RightBrace | TokenKind::EndOfFile => Ok(()),
            TokenKind::Invalid => Err(Abort),
            _ => {
                let token = self.current();
                let found = self.describe_token(token);
                self.report_error(
                    codes::EXPECTED_END_OF_LINE,
                    token.span,
                    format!("expected end of line, found {found}"),
                    Some("every statement goes on its own line (Flick has no semicolons)"),
                );
                Err(Abort)
            }
        }
    }

    // ----- Разбор списков -----

    /// Читает элементы через запятую до закрывающего знака `closing` (он тоже читается).
    /// Открывающий знак к этому моменту прочитан, а режим игнорирования переводов строк включён.
    pub(crate) fn parse_comma_separated<T>(
        &mut self,
        closing: TokenKind,
        closing_description: &str,
        mut parse_element: impl FnMut(&mut Self) -> ParseResult<T>,
    ) -> ParseResult<(Vec<T>, Token)> {
        let mut elements = Vec::new();
        if let Some(close) = self.eat(closing) {
            return Ok((elements, close));
        }

        loop {
            elements.push(parse_element(self)?);
            let Some(comma) = self.eat(TokenKind::Comma) else {
                break;
            };
            if self.at(closing) {
                self.report_error(
                    codes::TRAILING_COMMA,
                    comma.span,
                    "trailing commas are not allowed",
                    Some("remove the comma after the last element"),
                );
                if let Some(diagnostic) = self.diagnostics.last_mut() {
                    diagnostic
                        .fixes
                        .push(Fix::replace("remove the comma", comma.span, ""));
                }
                break;
            }
        }

        let close = self.expect(closing, closing_description)?;
        Ok((elements, close))
    }

    /// Читает список в скобках: `( a, b )`, `[ a ]` или `{ a, b }` у значения.
    /// Возвращает элементы и диапазон от открывающей до закрывающей скобки.
    pub(crate) fn parse_bracketed<T>(
        &mut self,
        opening: TokenKind,
        opening_description: &str,
        closing: TokenKind,
        closing_description: &str,
        parse_element: impl FnMut(&mut Self) -> ParseResult<T>,
    ) -> ParseResult<(Vec<T>, Span)> {
        let open = self.expect(opening, opening_description)?;
        let (elements, close) = self.with_newlines_ignored(|parser| {
            parser.parse_comma_separated(closing, closing_description, parse_element)
        })?;
        Ok((elements, open.span.join(close.span)))
    }

    /// Читает `{`, затем по одному элементу на строку до `}`. Так устроены поля структуры,
    /// варианты перечисления, регистры и список разрешений.
    pub(crate) fn parse_braced_lines<T>(
        &mut self,
        mut parse_element: impl FnMut(&mut Self) -> ParseResult<T>,
    ) -> ParseResult<(Vec<T>, Span)> {
        self.skip_line_breaks();
        let open = self.expect(TokenKind::LeftBrace, "`{`")?;
        let mut elements = Vec::new();

        loop {
            self.skip_line_breaks();
            let token = self.current();
            match token.kind {
                TokenKind::RightBrace => {
                    let close = self.advance();
                    return Ok((elements, open.span.join(close.span)));
                }
                TokenKind::EndOfFile => {
                    let _ = self.error_expected("`}` to close the block");
                    return Ok((elements, open.span.join(token.span)));
                }
                _ => {}
            }

            let checkpoint = self.checkpoint();
            let result = match parse_element(self) {
                Ok(element) => self.expect_end_of_line().map(|()| element),
                Err(abort) => Err(abort),
            };
            match result {
                Ok(element) => elements.push(element),
                Err(Abort) => self.recover_from_statement_error(checkpoint),
            }
        }
    }

    // ----- Разбор путей -----

    /// Имя через точки: `engine.collections.Array`.
    pub(crate) fn parse_path(&mut self) -> ParseResult<Path> {
        let first = self.expect_identifier()?;
        let mut span = first.span;
        let mut segments = vec![first];
        while self.eat(TokenKind::Dot).is_some() {
            let segment = self.expect_identifier()?;
            span = span.join(segment.span);
            segments.push(segment);
        }
        Ok(Path { segments, span })
    }

    // ----- Пробный разбор -----

    pub(crate) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            position: self.position,
            newline_insensitive_depth: self.newline_insensitive_depth,
            diagnostic_count: self.diagnostics.len(),
        }
    }

    pub(crate) fn restore(&mut self, checkpoint: Checkpoint) {
        self.position = checkpoint.position;
        self.newline_insensitive_depth = checkpoint.newline_insensitive_depth;
        self.diagnostics.truncate(checkpoint.diagnostic_count);
    }

    /// Пробует разобрать конструкцию. Если получилось (`Some`), разбор продолжается с того места,
    /// где он закончился. Если нет, парсер возвращается назад, а сообщения об ошибках,
    /// появившиеся во время попытки, отбрасываются.
    pub(crate) fn speculate<T>(
        &mut self,
        attempt: impl FnOnce(&mut Self) -> ParseResult<Option<T>>,
    ) -> Option<T> {
        let checkpoint = self.checkpoint();
        match attempt(self) {
            Ok(Some(value)) => Some(value),
            Ok(None) | Err(Abort) => {
                self.restore(checkpoint);
                None
            }
        }
    }

    // ----- Сообщения об ошибках -----

    /// Записывает ошибку и не прерывает разбор (для случаев, когда дерево можно построить дальше).
    pub(crate) fn report_error(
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

    /// Записывает ошибку «ожидалось X, найдено Y» и возвращает признак прерывания.
    /// Если на этом месте стоит токен `Invalid`, лексер уже объяснил проблему, и ошибка не дублируется.
    pub(crate) fn error_expected(&mut self, expected: &str) -> Abort {
        let token = self.current();
        if token.kind != TokenKind::Invalid {
            let found = self.describe_token(token);
            self.report_error(
                codes::UNEXPECTED_TOKEN,
                token.span,
                format!("expected {expected}, found {found}"),
                None,
            );
        }
        Abort
    }

    pub(crate) fn describe_token(&self, token: Token) -> String {
        let text = self.source_file.slice(token.span);
        match token.kind {
            TokenKind::Identifier => format!("identifier `{text}`"),
            TokenKind::Keyword(_) => format!("keyword `{text}`"),
            TokenKind::IntegerLiteral | TokenKind::FloatLiteral => format!("number `{text}`"),
            TokenKind::StringLiteral => "string literal".to_string(),
            TokenKind::Newline => "end of line".to_string(),
            TokenKind::EndOfFile => "end of file".to_string(),
            TokenKind::Invalid => "invalid text".to_string(),
            TokenKind::Comment | TokenKind::DocumentationComment => "a comment".to_string(),
            _ => format!("`{text}`"),
        }
    }

    // ----- Восстановление после ошибок -----

    /// Пропускает остаток испорченной команды: до конца строки с учётом вложенных скобок.
    /// Если за строкой следует блок (заголовок `if`, `for` и т. п.), пропускает и блок,
    /// чтобы его содержимое не породило лавину ложных ошибок.
    /// Закрывающую `}` внешнего блока не трогает.
    pub(crate) fn skip_to_end_of_statement(&mut self) {
        let mut nesting = 0usize;
        loop {
            let token = self.tokens[self.position];
            match token.kind {
                TokenKind::EndOfFile => return,
                TokenKind::Newline => {
                    self.position += 1;
                    if nesting == 0 {
                        let next = self.tokens[self.position].kind;
                        if next == TokenKind::LeftBrace || next == TokenKind::Keyword(Keyword::Else)
                        {
                            continue;
                        }
                        return;
                    }
                }
                TokenKind::LeftBrace | TokenKind::LeftParenthesis | TokenKind::LeftBracket => {
                    nesting += 1;
                    self.position += 1;
                }
                TokenKind::RightBrace => {
                    if nesting == 0 {
                        return;
                    }
                    nesting -= 1;
                    self.position += 1;
                }
                TokenKind::RightParenthesis | TokenKind::RightBracket => {
                    nesting = nesting.saturating_sub(1);
                    self.position += 1;
                }
                _ => self.position += 1,
            }
        }
    }

    /// Восстановление внутри блока: пропускает испорченную команду и гарантирует,
    /// что разбор сдвинулся вперёд (иначе цикл по командам мог бы застрять).
    /// `checkpoint` снят перед началом команды: из него берутся исходная позиция
    /// и режим переводов строк (ошибка могла прервать разбор внутри скобок).
    pub(crate) fn recover_from_statement_error(&mut self, checkpoint: Checkpoint) {
        self.newline_insensitive_depth = checkpoint.newline_insensitive_depth;
        self.skip_to_end_of_statement();
        let stuck = self.position == checkpoint.position;
        let at_block_end = matches!(
            self.tokens[self.position].kind,
            TokenKind::RightBrace | TokenKind::EndOfFile
        );
        if stuck && !at_block_end {
            self.position += 1;
        }
    }

    /// Восстановление на верхнем уровне: пропускает всё до начала следующего объявления.
    /// Началом считается ключевое слово объявления в начале строки: либо в первом столбце,
    /// либо вне фигурных скобок.
    /// Восстановление внутри `extend`: до следующего объявления или закрывающей `}` блока.
    pub(crate) fn recover_to_next_method(&mut self) {
        let mut nesting = 0usize;
        loop {
            let token = self.tokens[self.position];
            match token.kind {
                TokenKind::EndOfFile => return,
                TokenKind::Newline => {
                    self.position += 1;
                    let next = self.tokens[self.position];
                    if nesting == 0
                        && (is_item_start(next.kind) || next.kind == TokenKind::RightBrace)
                    {
                        return;
                    }
                }
                TokenKind::LeftBrace => {
                    nesting += 1;
                    self.position += 1;
                }
                TokenKind::RightBrace => {
                    if nesting == 0 {
                        return;
                    }
                    nesting -= 1;
                    self.position += 1;
                }
                _ => self.position += 1,
            }
        }
    }

    pub(crate) fn recover_to_next_item(&mut self) {
        let mut nesting = 0usize;
        loop {
            let token = self.tokens[self.position];
            match token.kind {
                TokenKind::EndOfFile => return,
                TokenKind::Newline => {
                    self.position += 1;
                    let next = self.tokens[self.position];
                    if is_item_start(next.kind) {
                        let at_first_column = self.source_file.locate(next.span.start).column == 1;
                        if nesting == 0 || at_first_column {
                            return;
                        }
                    }
                }
                TokenKind::LeftBrace => {
                    nesting += 1;
                    self.position += 1;
                }
                TokenKind::RightBrace => {
                    nesting = nesting.saturating_sub(1);
                    self.position += 1;
                }
                _ => self.position += 1,
            }
        }
    }
}

/// Слова, с которых может начинаться объявление верхнего уровня.
fn is_item_start(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Keyword(
            Keyword::Module
                | Keyword::Import
                | Keyword::Struct
                | Keyword::Enum
                | Keyword::Type
                | Keyword::Distinct
                | Keyword::Constant
                | Keyword::Function
                | Keyword::Task
                | Keyword::Registers
                | Keyword::HardwarePermissions
                | Keyword::Extend
                | Keyword::Contract
                | Keyword::Public
                | Keyword::Realtime
                | Keyword::MayBlock
                | Keyword::TouchesHardware
                | Keyword::CompileTime
                | Keyword::InterruptHandler
        )
    )
}
