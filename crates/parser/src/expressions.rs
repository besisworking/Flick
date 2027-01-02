//! Разбор выражений.
//!
//! Бинарные операции разбираются по приоритетам: каждому оператору назначен уровень,
//! и оператор с более высоким уровнем связывает свои операнды раньше. Порядок уровней
//! зафиксирован в `docs/grammar-v1.md`.

use diagnostics::codes;
use lexer::{Keyword, TokenKind};
use source_files::Span;
use syntax_tree::{
    Argument, BinaryOperator, Block, Expression, ExpressionKind, MatchArm, MatchArmBody,
    MatchExpression, NumberLiteral, Path, Pattern, PatternKind, Statement, TemplatePart,
    TypeReference, UnaryOperator,
};

use crate::parser::{Abort, ParseResult, Parser};

// Уровни приоритета бинарных операций, от самого слабого к самому сильному.
const LEVEL_RANGE: u8 = 1;
const LEVEL_LOGICAL_OR: u8 = 2;
const LEVEL_LOGICAL_AND: u8 = 3;
const LEVEL_COMPARISON: u8 = 4;
const LEVEL_BITWISE_OR: u8 = 5;
const LEVEL_BITWISE_XOR: u8 = 6;
const LEVEL_BITWISE_AND: u8 = 7;
const LEVEL_SHIFT: u8 = 8;
const LEVEL_ADDITIVE: u8 = 9;
const LEVEL_MULTIPLICATIVE: u8 = 10;

/// Бинарный оператор, найденный в начале оставшихся токенов.
#[derive(Clone, Copy)]
struct BinaryOperatorToken {
    operator: BinaryOperator,
    level: u8,
    /// Из скольких токенов состоит оператор (`>>` состоит из двух `>`).
    token_count: usize,
}

impl Parser<'_> {
    pub(crate) fn parse_expression(&mut self) -> ParseResult<Expression> {
        let condition = self.parse_binary_expression(LEVEL_RANGE)?;
        if !self.at(TokenKind::Question) {
            return Ok(condition);
        }
        self.parse_conditional_rest(condition)
    }

    /// `условие ? a : b`: ветви — выражения без тернарника верхнего уровня
    /// (вложенный — только в скобках). Вычисляется только нужная ветвь.
    fn parse_conditional_rest(&mut self, condition: Expression) -> ParseResult<Expression> {
        let question = self.advance(); // `?`
        self.skip_line_breaks();
        let when_true = self.parse_binary_expression(LEVEL_RANGE)?;
        self.skip_line_breaks();
        self.expect(
            TokenKind::Colon,
            "`:` between the branches of `condition ? a : b`",
        )?;
        self.skip_line_breaks();
        let when_false = self.parse_binary_expression(LEVEL_RANGE)?;
        let span = condition.span.join(when_false.span);
        let expression = Expression {
            kind: ExpressionKind::Conditional {
                condition: Box::new(condition),
                when_true: Box::new(when_true),
                when_false: Box::new(when_false),
            },
            span,
        };
        if self.at(TokenKind::Question) {
            self.report_error(
                codes::NEEDS_PARENTHESES,
                question.span,
                "a nested conditional expression needs parentheses",
                Some("write `a ? b : (c ? d : e)`"),
            );
            // Разбираем остаток цепочки, чтобы не плодить ошибки за первой.
            return self.parse_conditional_rest(expression);
        }
        Ok(expression)
    }

    // ----- Бинарные операции -----

    /// Составное присваивание в начале оставшихся токенов: знак операции и вплотную
    /// за ним `=` (`+=`, `<<=`; `>>=` — три токена `>`, `>`, `=`). Возвращает операцию
    /// и число токенов вместе с `=`. Это команда, не часть выражения, поэтому разбор
    /// выражения останавливается перед таким знаком.
    pub(crate) fn peek_compound_assignment(&self) -> Option<(BinaryOperator, usize)> {
        let token = self.current();
        let operator = match token.kind {
            TokenKind::Plus => BinaryOperator::Add,
            TokenKind::Minus => BinaryOperator::Subtract,
            TokenKind::Asterisk => BinaryOperator::Multiply,
            TokenKind::Slash => BinaryOperator::Divide,
            TokenKind::Percent => BinaryOperator::Remainder,
            TokenKind::BitwiseAnd => BinaryOperator::BitwiseAnd,
            TokenKind::BitwiseOr => BinaryOperator::BitwiseOr,
            TokenKind::BitwiseXor => BinaryOperator::BitwiseXor,
            TokenKind::ShiftLeft => BinaryOperator::ShiftLeft,
            TokenKind::GreaterThan => {
                // `>>=`: лексер выдаёт `>` и `>=` вплотную (или `>`, `>`, `=`).
                // Одиночный `>` со `=` рядом — не операция.
                let second = self.nth(1);
                if second.span.start != token.span.end {
                    return None;
                }
                if second.kind == TokenKind::GreaterThanOrEqualTo {
                    return Some((BinaryOperator::ShiftRight, 2));
                }
                let third = self.nth(2);
                if second.kind == TokenKind::GreaterThan
                    && third.kind == TokenKind::Assign
                    && third.span.start == second.span.end
                {
                    return Some((BinaryOperator::ShiftRight, 3));
                }
                return None;
            }
            _ => return None,
        };
        let next = self.nth(1);
        if next.kind == TokenKind::Assign && next.span.start == token.span.end {
            return Some((operator, 2));
        }
        None
    }

    fn peek_binary_operator(&self) -> Option<BinaryOperatorToken> {
        if self.peek_compound_assignment().is_some() {
            return None;
        }
        let token = self.current();
        let (operator, level) = match token.kind {
            TokenKind::Asterisk => (BinaryOperator::Multiply, LEVEL_MULTIPLICATIVE),
            TokenKind::Slash => (BinaryOperator::Divide, LEVEL_MULTIPLICATIVE),
            TokenKind::Percent => (BinaryOperator::Remainder, LEVEL_MULTIPLICATIVE),
            TokenKind::Plus => (BinaryOperator::Add, LEVEL_ADDITIVE),
            TokenKind::Minus => (BinaryOperator::Subtract, LEVEL_ADDITIVE),
            TokenKind::ShiftLeft => (BinaryOperator::ShiftLeft, LEVEL_SHIFT),
            TokenKind::GreaterThan => {
                // Лексер не выдаёт `>>`, чтобы не ломать `Array<Array<int32>>`.
                // В выражении два `>` вплотную друг к другу — это сдвиг вправо.
                let next = self.nth(1);
                if next.kind == TokenKind::GreaterThan && next.span.start == token.span.end {
                    return Some(BinaryOperatorToken {
                        operator: BinaryOperator::ShiftRight,
                        level: LEVEL_SHIFT,
                        token_count: 2,
                    });
                }
                (BinaryOperator::Greater, LEVEL_COMPARISON)
            }
            TokenKind::BitwiseAnd => (BinaryOperator::BitwiseAnd, LEVEL_BITWISE_AND),
            TokenKind::BitwiseXor => (BinaryOperator::BitwiseXor, LEVEL_BITWISE_XOR),
            TokenKind::BitwiseOr => (BinaryOperator::BitwiseOr, LEVEL_BITWISE_OR),
            TokenKind::EqualTo => (BinaryOperator::Equal, LEVEL_COMPARISON),
            TokenKind::NotEqualTo => (BinaryOperator::NotEqual, LEVEL_COMPARISON),
            TokenKind::LessThan => (BinaryOperator::Less, LEVEL_COMPARISON),
            TokenKind::LessThanOrEqualTo => (BinaryOperator::LessOrEqual, LEVEL_COMPARISON),
            TokenKind::GreaterThanOrEqualTo => (BinaryOperator::GreaterOrEqual, LEVEL_COMPARISON),
            TokenKind::LogicalAnd => (BinaryOperator::LogicalAnd, LEVEL_LOGICAL_AND),
            TokenKind::LogicalOr => (BinaryOperator::LogicalOr, LEVEL_LOGICAL_OR),
            TokenKind::DotDot => (BinaryOperator::Range, LEVEL_RANGE),
            _ => return None,
        };
        Some(BinaryOperatorToken {
            operator,
            level,
            token_count: 1,
        })
    }

    /// Разбирает цепочку операций уровня не ниже `minimum_level`.
    /// Левая часть накапливается в цикле, а правая разбирается рекурсивно с уровнем на единицу
    /// выше: так `a - b - c` читается как `(a - b) - c`.
    fn parse_binary_expression(&mut self, minimum_level: u8) -> ParseResult<Expression> {
        let mut left = self.parse_unary_expression()?;

        while let Some(found) = self.peek_binary_operator() {
            if found.level < minimum_level {
                break;
            }

            let operator_token = self.current();
            for _ in 0..found.token_count {
                self.advance();
            }
            // Строка, оканчивающаяся оператором, продолжается на следующей.
            self.skip_line_breaks();
            let right = self.parse_binary_expression(found.level + 1)?;

            if found.operator == BinaryOperator::LogicalOr
                && (is_logical_and(&left) || is_logical_and(&right))
            {
                self.report_error(codes::NEEDS_PARENTHESES,
                    operator_token.span,
                    "`&&` and `||` cannot be mixed without parentheses",
                    Some("add parentheses to show the intended grouping, for example `(a && b) || c`"),
                );
            }

            let span = left.span.join(right.span);
            left = Expression {
                kind: ExpressionKind::Binary {
                    operator: found.operator,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };

            // Сравнения и диапазоны нельзя писать цепочкой: `a < b < c` читается неочевидно.
            if (found.level == LEVEL_COMPARISON || found.level == LEVEL_RANGE)
                && let Some(next) = self.peek_binary_operator()
                && next.level == found.level
            {
                let message = if found.level == LEVEL_COMPARISON {
                    "comparison operators cannot be chained"
                } else {
                    "range operators cannot be chained"
                };
                let span = self.current().span;
                self.report_error(
                    codes::NEEDS_PARENTHESES,
                    span,
                    message,
                    Some("add parentheses to show the intended order"),
                );
            }
        }

        Ok(left)
    }

    // ----- Префиксные операции -----

    fn parse_unary_expression(&mut self) -> ParseResult<Expression> {
        let token = self.current();
        let operator = match token.kind {
            TokenKind::Minus => Some(UnaryOperator::Negate),
            TokenKind::LogicalNot => Some(UnaryOperator::LogicalNot),
            TokenKind::BitwiseNot => Some(UnaryOperator::BitwiseNot),
            _ => None,
        };

        if let Some(operator) = operator {
            self.advance();
            let operand = self.parse_unary_expression()?;
            let span = token.span.join(operand.span);
            return Ok(Expression {
                kind: ExpressionKind::Unary {
                    operator,
                    operand: Box::new(operand),
                },
                span,
            });
        }

        // `try` относится только к следующему за ним выражению с вызовами и точками:
        // `try Read() + 1` означает `(try Read()) + 1`.
        if token.kind == TokenKind::Keyword(Keyword::Try) {
            self.advance();
            let operand = self.parse_unary_expression()?;
            let span = token.span.join(operand.span);
            return Ok(Expression {
                kind: ExpressionKind::Try(Box::new(operand)),
                span,
            });
        }

        self.parse_postfix_expression()
    }

    // ----- Точка, вызов, индекс, литерал значения -----

    fn parse_postfix_expression(&mut self) -> ParseResult<Expression> {
        let mut expression = self.parse_primary_expression()?;

        loop {
            let token = self.current();
            match token.kind {
                TokenKind::Dot => {
                    self.advance();
                    self.skip_line_breaks();
                    let member = self.expect_identifier()?;
                    let span = expression.span.join(member.span);
                    expression = Expression {
                        kind: ExpressionKind::Member {
                            object: Box::new(expression),
                            member,
                        },
                        span,
                    };
                }
                TokenKind::LeftParenthesis => {
                    expression = self.parse_call(expression, Vec::new())?;
                }
                TokenKind::LeftBracket => {
                    self.advance();
                    let (index, close) = self.with_newlines_ignored(|parser| {
                        let index = parser.parse_expression()?;
                        let close = parser.expect(TokenKind::RightBracket, "`]`")?;
                        Ok((index, close))
                    })?;
                    let span = expression.span.join(close.span);
                    expression = Expression {
                        kind: ExpressionKind::Index {
                            object: Box::new(expression),
                            index: Box::new(index),
                        },
                        span,
                    };
                }
                // `value.ReadValue<LevelHeader>()` или `Array<int32>{...}`: угловые скобки после
                // имени бывают и знаком «меньше». Пробуем прочитать список типов и проверяем,
                // что за ним идёт вызов или литерал; иначе откатываемся и считаем `<` сравнением.
                TokenKind::LessThan if is_name_or_member(&expression) => {
                    let allow_literal = expression_as_path(&expression).is_some();
                    let type_arguments = self.speculate(|parser| {
                        let arguments = parser.parse_type_argument_list()?;
                        let next = parser.current();
                        let is_call = next.kind == TokenKind::LeftParenthesis;
                        let is_literal = allow_literal
                            && next.kind == TokenKind::LeftBrace
                            && parser.is_attached_to_previous(next);
                        Ok(if is_call || is_literal {
                            Some(arguments)
                        } else {
                            None
                        })
                    });
                    let Some(type_arguments) = type_arguments else {
                        break;
                    };

                    let literal_type = if self.at(TokenKind::LeftBrace) {
                        expression_as_path(&expression)
                    } else {
                        None
                    };
                    expression = match literal_type {
                        Some(path) => {
                            let type_reference = TypeReference {
                                path,
                                arguments: type_arguments,
                                function: None,
                                is_dynamic: false,
                                span: Span::new(expression.span.start, self.previous_end()),
                            };
                            self.parse_value_literal(type_reference)?
                        }
                        None => self.parse_call(expression, type_arguments)?,
                    };
                }
                // `Microseconds{500}`: скобка вплотную к имени типа начинает литерал значения.
                // Скобка блока всегда стоит первой на своей строке, поэтому путаницы нет.
                TokenKind::LeftBrace if self.is_attached_to_previous(token) => {
                    let Some(path) = expression_as_path(&expression) else {
                        break;
                    };
                    let type_reference = TypeReference {
                        path,
                        arguments: Vec::new(),
                        function: None,
                        is_dynamic: false,
                        span: expression.span,
                    };
                    expression = self.parse_value_literal(type_reference)?;
                }
                _ => break,
            }
        }

        Ok(expression)
    }

    fn parse_call(
        &mut self,
        callee: Expression,
        type_arguments: Vec<TypeReference>,
    ) -> ParseResult<Expression> {
        let (arguments, brackets) = self.parse_bracketed(
            TokenKind::LeftParenthesis,
            "`(`",
            TokenKind::RightParenthesis,
            "`)`",
            Self::parse_argument,
        )?;
        let span = callee.span.join(brackets);
        Ok(Expression {
            kind: ExpressionKind::Call {
                callee: Box::new(callee),
                type_arguments,
                arguments,
            },
            span,
        })
    }

    fn parse_value_literal(&mut self, type_reference: TypeReference) -> ParseResult<Expression> {
        let (fields, braces) = self.parse_bracketed(
            TokenKind::LeftBrace,
            "`{`",
            TokenKind::RightBrace,
            "`}`",
            Self::parse_argument,
        )?;

        let has_named = fields.iter().any(|field| field.name.is_some());
        let has_positional = fields.iter().any(|field| field.name.is_none());
        if has_named && has_positional {
            self.report_error(
                codes::INVALID_VALUE_LITERAL,
                braces,
                "value fields must be either all named or all positional",
                Some("write `Type{name: value, ...}` or `Type{value, ...}`"),
            );
        }

        let span = type_reference.span.join(braces);
        Ok(Expression {
            kind: ExpressionKind::ValueLiteral {
                type_reference,
                fields,
            },
            span,
        })
    }

    /// Аргумент вызова или поле значения: `value` или `name: value`.
    fn parse_argument(&mut self) -> ParseResult<Argument> {
        let is_named = self.at(TokenKind::Identifier) && self.nth(1).kind == TokenKind::Colon;
        let name = if is_named {
            let name = self.expect_identifier()?;
            self.advance(); // `:`
            self.skip_line_breaks();
            Some(name)
        } else {
            None
        };
        // `split bodies`: слово `split` перед именем (а не имя `split` само по себе).
        let is_split = self.at(TokenKind::Identifier)
            && self.text_of(self.current()) == "split"
            && self.nth(1).kind == TokenKind::Identifier;
        if is_split {
            self.advance();
        }
        let value = self.parse_expression()?;
        Ok(Argument {
            name,
            value,
            is_split,
        })
    }

    /// Пробный разбор лямбды `(a, b) => тело` (текущий токен — `(`). `None`, если это не
    /// лямбда (нет `=>` после списка параметров) — тогда разбирается как скобочное выражение.
    fn try_parse_lambda(&mut self) -> ParseResult<Option<ExpressionKind>> {
        self.advance(); // `(`
        let parameters = self.with_newlines_ignored(|parser| {
            let mut parameters = Vec::new();
            if !parser.at(TokenKind::RightParenthesis) {
                loop {
                    parameters.push(parser.expect_identifier()?);
                    if parser.eat(TokenKind::Comma).is_none() {
                        break;
                    }
                }
            }
            parser.expect(TokenKind::RightParenthesis, "`)`")?;
            Ok(parameters)
        })?;
        if self.eat(TokenKind::FatArrow).is_none() {
            return Ok(None);
        }
        self.skip_line_breaks();
        let body = if self.at(TokenKind::LeftBrace) {
            syntax_tree::LambdaBody::Block(
                self.with_newlines_respected(|parser| parser.parse_block())?,
            )
        } else {
            syntax_tree::LambdaBody::Expression(self.parse_expression()?)
        };
        Ok(Some(ExpressionKind::Lambda {
            parameters,
            body: Box::new(body),
        }))
    }

    // ----- Простые выражения -----

    fn parse_primary_expression(&mut self) -> ParseResult<Expression> {
        let token = self.current();
        let kind = match token.kind {
            TokenKind::IntegerLiteral => {
                self.advance();
                ExpressionKind::IntegerLiteral(self.text_of(token).to_string())
            }
            TokenKind::FloatLiteral => {
                self.advance();
                ExpressionKind::FloatLiteral(self.text_of(token).to_string())
            }
            TokenKind::StringLiteral => {
                self.advance();
                let written = self.text_of(token);
                // `$"…"` без значений — обычный текст, `{{` и `}}` в нём — сами скобки.
                match written.strip_prefix('$') {
                    Some(plain) => ExpressionKind::StringLiteral(single_braces(plain)),
                    None => ExpressionKind::StringLiteral(written.to_string()),
                }
            }
            TokenKind::TextTemplateStart => self.parse_text_template()?,
            TokenKind::Keyword(Keyword::True) => {
                self.advance();
                ExpressionKind::BooleanLiteral(true)
            }
            TokenKind::Keyword(Keyword::False) => {
                self.advance();
                ExpressionKind::BooleanLiteral(false)
            }
            TokenKind::Keyword(Keyword::This) => {
                self.advance();
                ExpressionKind::This
            }
            TokenKind::Identifier => {
                self.advance();
                ExpressionKind::Name(self.name_from_token(token))
            }
            TokenKind::LeftParenthesis => {
                // `(a, b) => …` — лямбда; иначе `(выражение)` — скобки.
                if let Some(lambda) = self.speculate(|parser| parser.try_parse_lambda()) {
                    lambda
                } else {
                    self.advance();
                    let inner = self.with_newlines_ignored(|parser| {
                        let inner = parser.parse_expression()?;
                        parser.expect(TokenKind::RightParenthesis, "`)`")?;
                        Ok(inner)
                    })?;
                    ExpressionKind::Parenthesized(Box::new(inner))
                }
            }
            TokenKind::Keyword(Keyword::Ok) => {
                self.advance();
                self.expect(TokenKind::LeftParenthesis, "`(` after `ok`")?;
                let value = self.with_newlines_ignored(|parser| {
                    if parser.eat(TokenKind::RightParenthesis).is_some() {
                        return Ok(None);
                    }
                    let value = parser.parse_expression()?;
                    parser.expect(TokenKind::RightParenthesis, "`)`")?;
                    Ok(Some(Box::new(value)))
                })?;
                ExpressionKind::Success(value)
            }
            TokenKind::Keyword(Keyword::Error) => {
                self.advance();
                self.expect(TokenKind::LeftParenthesis, "`(` after `error`")?;
                let value = self.with_newlines_ignored(|parser| {
                    let value = parser.parse_expression()?;
                    parser.expect(TokenKind::RightParenthesis, "`)`")?;
                    Ok(value)
                })?;
                ExpressionKind::Failure(Box::new(value))
            }
            TokenKind::Keyword(Keyword::Match) => return self.parse_match_expression(),
            TokenKind::LeftBracket => {
                let (elements, brackets) = self.parse_bracketed(
                    TokenKind::LeftBracket,
                    "`[`",
                    TokenKind::RightBracket,
                    "`]`",
                    Self::parse_expression,
                )?;
                return Ok(Expression {
                    kind: ExpressionKind::ArrayLiteral(elements),
                    span: brackets,
                });
            }
            _ => return Err(self.error_expected("an expression")),
        };

        Ok(Expression {
            kind,
            span: Span::new(token.span.start, self.previous_end()),
        })
    }

    /// `$"Счёт: {score} из {total}"`: части текста и выражения между ними (лексер уже
    /// разрезал литерал на `TextTemplateStart`, `TextTemplateMiddle` и `TextTemplateEnd`).
    /// В частях `{{` и `}}` становятся самими скобками.
    fn parse_text_template(&mut self) -> ParseResult<ExpressionKind> {
        let start = self.advance();
        let written = self.text_of(start);
        // `$"…{`: без `$"` и `{`.
        let mut parts = vec![TemplatePart::Text(single_braces(
            &written[2..written.len() - 1],
        ))];
        loop {
            let value = self.parse_expression()?;
            // `{time:2}`: цифр после точки.
            let fraction_digits = if self.eat(TokenKind::Colon).is_some() {
                let digits = self.current();
                if digits.kind != TokenKind::IntegerLiteral {
                    return Err(self
                        .error_expected("the number of digits after the point, like `{time:2}`"));
                }
                self.advance();
                Some(NumberLiteral {
                    text: self.text_of(digits).to_string(),
                    span: digits.span,
                })
            } else {
                None
            };
            parts.push(TemplatePart::Value {
                value,
                fraction_digits,
            });
            let token = self.current();
            match token.kind {
                TokenKind::TextTemplateMiddle => {
                    self.advance();
                    let written = self.text_of(token);
                    parts.push(TemplatePart::Text(single_braces(
                        &written[1..written.len() - 1],
                    )));
                }
                TokenKind::TextTemplateEnd => {
                    self.advance();
                    let written = self.text_of(token);
                    parts.push(TemplatePart::Text(single_braces(
                        &written[1..written.len() - 1],
                    )));
                    return Ok(ExpressionKind::TextTemplate(parts));
                }
                _ => return Err(self.error_expected("`}` to end the value in the text")),
            }
        }
    }

    // ----- match -----

    fn parse_match_expression(&mut self) -> ParseResult<Expression> {
        let match_token = self.advance(); // `match`
        if !self.at(TokenKind::LeftParenthesis) {
            return Err(self.error_expected("`(` after `match`"));
        }
        self.advance();
        // `match (value)` или несколько значений: `match (level, player)`.
        let scrutinees = self.with_newlines_ignored(|parser| {
            let mut scrutinees = vec![parser.parse_expression()?];
            while parser.eat(TokenKind::Comma).is_some() {
                scrutinees.push(parser.parse_expression()?);
            }
            parser.expect(TokenKind::RightParenthesis, "`,` or `)`")?;
            Ok(scrutinees)
        })?;

        self.skip_line_breaks();
        self.expect(TokenKind::LeftBrace, "`{`")?;

        let mut arms = Vec::new();
        let end = loop {
            self.skip_line_breaks();
            let token = self.current();
            match token.kind {
                TokenKind::RightBrace => break self.advance().span.end,
                TokenKind::EndOfFile => {
                    let _ = self.error_expected("`}` to close the `match`");
                    break token.span.end;
                }
                _ => {}
            }

            let checkpoint = self.checkpoint();
            match self.parse_match_arm() {
                Ok(arm) => arms.push(arm),
                Err(Abort) => self.recover_from_statement_error(checkpoint),
            }
        };

        Ok(Expression {
            kind: ExpressionKind::Match(MatchExpression { scrutinees, arms }),
            span: Span::new(match_token.span.start, end),
        })
    }

    /// `Образец => выражение` или `Образец =>` и блок на следующей строке.
    fn parse_match_arm(&mut self) -> ParseResult<MatchArm> {
        let first = self.parse_pattern()?;
        // `Circle(_) | Square(_) =>`: несколько шаблонов одной ветки.
        let pattern = if self.at(TokenKind::BitwiseOr) {
            let mut choices = vec![first];
            while self.at(TokenKind::BitwiseOr) {
                self.advance();
                self.skip_line_breaks();
                choices.push(self.parse_pattern()?);
            }
            let span = Span::new(choices[0].span.start, choices[choices.len() - 1].span.end);
            Pattern {
                kind: PatternKind::Alternatives(choices),
                span,
            }
        } else {
            first
        };
        // `Some(speed) if speed > limit =>`.
        let guard = if self.at(TokenKind::Keyword(Keyword::If)) {
            self.advance();
            Some(self.parse_expression()?)
        } else {
            None
        };
        self.expect(TokenKind::FatArrow, "`=>`")?;
        self.skip_line_breaks();

        let body = if self.at(TokenKind::LeftBrace) {
            MatchArmBody::Block(self.parse_block()?)
        } else if matches!(
            self.current().kind,
            TokenKind::Keyword(Keyword::Return | Keyword::Break | Keyword::Continue)
        ) {
            // `Error(_) => return 0`: ветка — блок из одной команды выхода.
            let start = self.current().span.start;
            let kind = self.parse_exit()?;
            MatchArmBody::Block(single_statement_block(kind, start, self.previous_end()))
        } else {
            // `Ok(value) => total = value`: присваивание — тоже блок из одной команды.
            let start = self.current().span.start;
            match self.parse_expression_or_assignment()? {
                syntax_tree::StatementKind::Expression(expression) => {
                    MatchArmBody::Expression(expression)
                }
                kind => {
                    MatchArmBody::Block(single_statement_block(kind, start, self.previous_end()))
                }
            }
        };

        let span = Span::new(pattern.span.start, self.previous_end());
        self.expect_end_of_line()?;
        Ok(MatchArm {
            pattern,
            guard,
            body,
            span,
        })
    }

    pub(crate) fn parse_pattern(&mut self) -> ParseResult<Pattern> {
        let token = self.current();
        match token.kind {
            TokenKind::Identifier => {
                if self.text_of(token) == "_" {
                    self.advance();
                    return Ok(Pattern {
                        kind: PatternKind::Wildcard,
                        span: token.span,
                    });
                }

                let path: Path = self.parse_path()?;
                if self.at(TokenKind::LeftParenthesis) {
                    let (arguments, brackets) = self.parse_bracketed(
                        TokenKind::LeftParenthesis,
                        "`(`",
                        TokenKind::RightParenthesis,
                        "`)`",
                        Self::parse_pattern,
                    )?;
                    let span = path.span.join(brackets);
                    Ok(Pattern {
                        kind: PatternKind::Constructor { path, arguments },
                        span,
                    })
                } else {
                    let span = path.span;
                    Ok(Pattern {
                        kind: PatternKind::Name(path),
                        span,
                    })
                }
            }
            TokenKind::IntegerLiteral
            | TokenKind::FloatLiteral
            | TokenKind::StringLiteral
            | TokenKind::Keyword(Keyword::True | Keyword::False) => {
                let literal = self.parse_primary_expression()?;
                let span = literal.span;
                Ok(Pattern {
                    kind: PatternKind::Literal(Box::new(literal)),
                    span,
                })
            }
            TokenKind::Minus => {
                self.advance();
                if !matches!(
                    self.current().kind,
                    TokenKind::IntegerLiteral | TokenKind::FloatLiteral
                ) {
                    return Err(self.error_expected("a number after `-`"));
                }
                let number = self.parse_primary_expression()?;
                let span = token.span.join(number.span);
                let negated = Expression {
                    kind: ExpressionKind::Unary {
                        operator: UnaryOperator::Negate,
                        operand: Box::new(number),
                    },
                    span,
                };
                Ok(Pattern {
                    kind: PatternKind::Literal(Box::new(negated)),
                    span,
                })
            }
            // Шаблоны нескольких значений: `(Ok(level), _)`.
            TokenKind::LeftParenthesis => {
                let (parts, span) = self.parse_bracketed(
                    TokenKind::LeftParenthesis,
                    "`(`",
                    TokenKind::RightParenthesis,
                    "`)`",
                    Self::parse_pattern,
                )?;
                Ok(Pattern {
                    kind: PatternKind::Tuple(parts),
                    span,
                })
            }
            _ => Err(self.error_expected("a pattern")),
        }
    }
}

fn is_name_or_member(expression: &Expression) -> bool {
    matches!(
        expression.kind,
        ExpressionKind::Name(_) | ExpressionKind::Member { .. }
    )
}

/// `engine.math.Vector3` как путь к типу, если выражение состоит только из имён через точку.
fn expression_as_path(expression: &Expression) -> Option<Path> {
    match &expression.kind {
        ExpressionKind::Name(name) => Some(Path {
            segments: vec![name.clone()],
            span: expression.span,
        }),
        ExpressionKind::Member { object, member } => {
            let mut path = expression_as_path(object)?;
            path.segments.push(member.clone());
            path.span = expression.span;
            Some(path)
        }
        _ => None,
    }
}

fn is_logical_and(expression: &Expression) -> bool {
    matches!(
        expression.kind,
        ExpressionKind::Binary {
            operator: BinaryOperator::LogicalAnd,
            ..
        }
    )
}

pub(crate) fn single_statement_block(
    kind: syntax_tree::StatementKind,
    start: usize,
    end: usize,
) -> Block {
    let span = Span::new(start, end);
    Block {
        statements: vec![Statement { kind, span }],
        span,
    }
}

/// `{{` и `}}` текста со значениями — сами скобки.
fn single_braces(written: &str) -> String {
    written.replace("{{", "{").replace("}}", "}")
}
