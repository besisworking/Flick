//! Разбор блоков и команд.

use diagnostics::codes;
use lexer::{Keyword, TokenKind};
use source_files::Span;
use syntax_tree::{
    AssemblyOperand, AssemblyOperandKind, AssemblyStatement, Block, ElseBranch, Expression,
    ExpressionKind, ForStatement, IfStatement, LoopVariable, RegionStatement, Statement,
    StatementKind, VariableDeclaration, WhileStatement,
};

use crate::parser::{Abort, ParseResult, Parser};
use crate::types::passing_mode;

impl Parser<'_> {
    /// Блок в фигурных скобках. Открывающая скобка может стоять на следующей строке.
    pub(crate) fn parse_block(&mut self) -> ParseResult<Block> {
        self.skip_line_breaks();
        let open = self.expect(TokenKind::LeftBrace, "`{`")?;
        let mut statements = Vec::new();

        let end = loop {
            self.skip_line_breaks();
            let token = self.current();
            match token.kind {
                TokenKind::RightBrace => break self.advance().span.end,
                TokenKind::EndOfFile => {
                    let _ = self.error_expected("`}` to close the block");
                    break token.span.end;
                }
                _ => {}
            }

            let checkpoint = self.checkpoint();
            match self.parse_statement() {
                Ok(statement) => statements.push(statement),
                Err(Abort) => self.recover_from_statement_error(checkpoint),
            }
        };

        Ok(Block {
            statements,
            span: Span::new(open.span.start, end),
        })
    }

    /// `return [значение]`, `break`, `continue` — без конца строки (так их можно писать и
    /// веткой `match`: `Error(_) => return 0`).
    pub(crate) fn parse_exit(&mut self) -> ParseResult<StatementKind> {
        let token = self.advance();
        Ok(match token.kind {
            TokenKind::Keyword(Keyword::Break) => StatementKind::Break,
            TokenKind::Keyword(Keyword::Continue) => StatementKind::Continue,
            _ => {
                let has_value = !matches!(
                    self.current().kind,
                    TokenKind::Newline | TokenKind::RightBrace | TokenKind::EndOfFile
                );
                StatementKind::Return(if has_value {
                    Some(self.parse_expression()?)
                } else {
                    None
                })
            }
        })
    }

    /// Одна команда вместе с завершающим концом строки.
    pub(crate) fn parse_statement(&mut self) -> ParseResult<Statement> {
        let token = self.current();
        let kind = match token.kind {
            TokenKind::Keyword(Keyword::Let) => {
                self.advance();
                self.parse_variable_declaration(false, None)?
            }
            TokenKind::Keyword(Keyword::Var) => {
                self.advance();
                self.parse_variable_declaration(true, None)?
            }
            TokenKind::Keyword(Keyword::Mutable) => {
                self.advance();
                let declared_type = self.parse_type()?;
                self.parse_variable_declaration(true, Some(declared_type))?
            }
            TokenKind::Keyword(Keyword::If) => StatementKind::If(self.parse_if_statement()?),
            TokenKind::Keyword(Keyword::For) => StatementKind::For(self.parse_for_statement()?),
            TokenKind::Keyword(Keyword::While) => {
                StatementKind::While(self.parse_while_statement()?)
            }
            TokenKind::Keyword(Keyword::Loop) => {
                self.advance();
                StatementKind::Loop(self.parse_block()?)
            }
            TokenKind::Keyword(Keyword::Hardware) => {
                self.advance();
                StatementKind::Hardware(self.parse_block()?)
            }
            TokenKind::Keyword(Keyword::Parallel) => {
                self.advance();
                StatementKind::Parallel(self.parse_block()?)
            }
            TokenKind::Keyword(Keyword::Region) => {
                StatementKind::Region(self.parse_region_statement()?)
            }
            TokenKind::Keyword(Keyword::Return | Keyword::Break | Keyword::Continue) => {
                self.parse_exit()?
            }
            TokenKind::Identifier if self.is_assembly_start() => {
                StatementKind::Assembly(self.parse_assembly()?)
            }
            TokenKind::Identifier => self.parse_declaration_or_expression_statement()?,
            // `function boolean(int32, int32) less = IsLess`: переменная типа функции.
            TokenKind::Keyword(Keyword::Function)
            | TokenKind::Keyword(
                Keyword::Realtime | Keyword::MayBlock | Keyword::TouchesHardware | Keyword::Dynamic,
            ) => {
                let declared_type = self.parse_type()?;
                self.parse_variable_declaration(false, Some(declared_type))?
            }
            _ => self.parse_expression_or_assignment()?,
        };

        let end = self.previous_end();
        self.expect_end_of_line()?;
        Ok(Statement {
            kind,
            span: Span::new(token.span.start, end),
        })
    }

    // ----- Переменные -----

    /// Продолжение объявления после `let`, `var` или типа: имя, `=` и значение.
    /// Значение обязательно: переменных без начального значения во Flick нет.
    fn parse_variable_declaration(
        &mut self,
        is_mutable: bool,
        declared_type: Option<syntax_tree::TypeReference>,
    ) -> ParseResult<StatementKind> {
        let name = self.expect_identifier()?;
        self.expect(
            TokenKind::Assign,
            "`=` (a variable must have an initial value)",
        )?;
        self.skip_line_breaks();
        let initializer = self.parse_expression()?;
        Ok(StatementKind::VariableDeclaration(VariableDeclaration {
            is_mutable,
            declared_type,
            name,
            initializer,
        }))
    }

    /// Команда, начинающаяся с имени, это либо `Type name = ...`, либо выражение.
    /// Два имени подряд (`float32 distance`) в выражении невозможны, поэтому, если после типа
    /// идёт имя, перед нами объявление; иначе пробный разбор откатывается.
    fn parse_declaration_or_expression_statement(&mut self) -> ParseResult<StatementKind> {
        let declared_type = self.speculate(|parser| {
            let type_reference = parser.parse_type()?;
            Ok(if parser.at(TokenKind::Identifier) {
                Some(type_reference)
            } else {
                None
            })
        });

        match declared_type {
            Some(declared_type) => self.parse_variable_declaration(false, Some(declared_type)),
            None => self.parse_expression_or_assignment(),
        }
    }

    pub(crate) fn parse_expression_or_assignment(&mut self) -> ParseResult<StatementKind> {
        let expression = self.parse_expression()?;
        let compound = self.peek_compound_assignment();
        if compound.is_none() && !self.at(TokenKind::Assign) {
            return Ok(StatementKind::Expression(expression));
        }

        if !matches!(
            expression.kind,
            ExpressionKind::Name(_) | ExpressionKind::Member { .. } | ExpressionKind::Index { .. }
        ) {
            self.report_error(
                codes::CANNOT_ASSIGN,
                expression.span,
                "cannot assign to this expression",
                Some("only a variable, a field or an element can be assigned to"),
            );
        }

        let operator = match compound {
            Some((operator, token_count)) => {
                for _ in 0..token_count {
                    self.advance(); // знак операции и `=`
                }
                Some(operator)
            }
            None => {
                self.advance(); // `=`
                None
            }
        };
        self.skip_line_breaks();
        let value = self.parse_expression()?;
        Ok(StatementKind::Assignment {
            target: expression,
            operator,
            value,
        })
    }

    // ----- Условия и циклы -----

    /// Условие в круглых скобках после ключевого слова: `if (...)`, `while (...)`.
    fn parse_parenthesized_condition(
        &mut self,
        keyword: &str,
    ) -> ParseResult<syntax_tree::Expression> {
        if !self.at(TokenKind::LeftParenthesis) {
            return Err(self.error_expected(&format!("`(` after `{keyword}`")));
        }
        self.advance();
        self.with_newlines_ignored(|parser| {
            let condition = parser.parse_expression()?;
            parser.expect(TokenKind::RightParenthesis, "`)`")?;
            Ok(condition)
        })
    }

    fn parse_if_statement(&mut self) -> ParseResult<IfStatement> {
        self.advance(); // `if`
        let condition = self.parse_parenthesized_condition("if")?;
        let then_block = self.parse_block()?;

        // `else` может стоять на следующей строке после `}`. Если его нет,
        // позиция возвращается назад, чтобы перевод строки завершил команду.
        let checkpoint = self.checkpoint();
        self.skip_line_breaks();
        let else_branch = if self.eat_keyword(Keyword::Else).is_some() {
            if self.at_keyword(Keyword::If) {
                Some(ElseBranch::If(Box::new(self.parse_if_statement()?)))
            } else {
                Some(ElseBranch::Block(self.parse_block()?))
            }
        } else {
            self.restore(checkpoint);
            None
        };

        Ok(IfStatement {
            condition,
            then_block,
            else_branch,
        })
    }

    fn parse_for_statement(&mut self) -> ParseResult<ForStatement> {
        self.advance(); // `for`
        if !self.at(TokenKind::LeftParenthesis) {
            return Err(self.error_expected("`(` after `for`"));
        }
        self.advance();

        let (variable, iterable) = self.with_newlines_ignored(|parser| {
            let passing = passing_mode(parser.current().kind);
            if passing.is_some() {
                parser.advance();
            }

            let (is_mutable, declared_type, name) = if parser.eat_keyword(Keyword::Let).is_some() {
                (false, None, parser.expect_identifier()?)
            } else if parser.eat_keyword(Keyword::Var).is_some() {
                (true, None, parser.expect_identifier()?)
            } else {
                let declared_type = parser.parse_type()?;
                (false, Some(declared_type), parser.expect_identifier()?)
            };

            parser.expect_keyword(Keyword::In, "`in`")?;
            let iterable = parser.parse_expression()?;
            parser.expect(TokenKind::RightParenthesis, "`)`")?;
            Ok((
                LoopVariable {
                    passing,
                    is_mutable,
                    declared_type,
                    name,
                },
                iterable,
            ))
        })?;

        let maximum_iterations = if self.eat_keyword(Keyword::MaximumIterations).is_some() {
            Some(self.parse_expression()?)
        } else {
            None
        };
        let body = self.parse_block()?;
        Ok(ForStatement {
            variable,
            iterable,
            maximum_iterations,
            body,
        })
    }

    /// `region frame capacity 16 * Megabyte` и блок. Слово `capacity` — не ключевое:
    /// оно особое только здесь, а в остальном коде остаётся обычным именем.
    /// `assembly {` или `assembly (in ...`/`(out ...`/`(clobber ...`: слово `assembly` —
    /// только здесь, иначе это обычное имя (например, вызов функции `assembly(x)`).
    fn is_assembly_start(&self) -> bool {
        if self.text_of(self.current()) != "assembly" {
            return false;
        }
        match self.nth(1).kind {
            // Скобка блока может стоять на следующей строке.
            TokenKind::LeftBrace => true,
            TokenKind::Newline => self.nth(2).kind == TokenKind::LeftBrace,
            TokenKind::LeftParenthesis => match self.nth(2).kind {
                TokenKind::Keyword(Keyword::In) | TokenKind::RightParenthesis => true,
                TokenKind::Identifier => {
                    matches!(self.text_of(self.nth(2)), "out" | "inout" | "clobber")
                        && self.nth(3).kind == TokenKind::Identifier
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// `assembly (in rcx = index, out rax = low, out rdx = high) { "rdmsr" }`.
    fn parse_assembly(&mut self) -> ParseResult<AssemblyStatement> {
        self.advance(); // `assembly`
        let operands = if self.at(TokenKind::LeftParenthesis) {
            let (operands, _) = self.parse_bracketed(
                TokenKind::LeftParenthesis,
                "`(`",
                TokenKind::RightParenthesis,
                "`)`",
                |parser| {
                    let token = parser.current();
                    let kind = match token.kind {
                        TokenKind::Keyword(Keyword::In) => AssemblyOperandKind::In,
                        TokenKind::Identifier => match parser.text_of(token) {
                            "out" => AssemblyOperandKind::Out,
                            "inout" => AssemblyOperandKind::InOut,
                            "clobber" => AssemblyOperandKind::Clobber,
                            _ => {
                                return Err(parser.error_expected(
                                    "`in`, `out`, `inout` or `clobber` and a register",
                                ));
                            }
                        },
                        _ => {
                            return Err(parser.error_expected(
                                "`in`, `out`, `inout` or `clobber` and a register",
                            ));
                        }
                    };
                    parser.advance();
                    let register = parser.expect_identifier()?;
                    let value = if kind == AssemblyOperandKind::Clobber {
                        None
                    } else {
                        parser.expect(TokenKind::Assign, "`=`")?;
                        Some(parser.parse_expression()?)
                    };
                    Ok(AssemblyOperand {
                        kind,
                        register,
                        value,
                    })
                },
            )?;
            operands
        } else {
            Vec::new()
        };
        let (instructions, _) = self.parse_braced_lines(|parser| {
            let token = parser.current();
            if token.kind != TokenKind::StringLiteral {
                return Err(parser.error_expected("a command of the processor in quotes"));
            }
            parser.advance();
            let text = parser.text_of(token);
            Ok((text[1..text.len() - 1].to_string(), token.span))
        })?;
        Ok(AssemblyStatement {
            operands,
            instructions,
        })
    }

    fn parse_region_statement(&mut self) -> ParseResult<RegionStatement> {
        self.advance(); // `region`
        let name = self.expect_identifier()?;
        let capacity_word = self.current();
        if capacity_word.kind != TokenKind::Identifier || self.text_of(capacity_word) != "capacity"
        {
            return Err(self.error_expected("`capacity` and the size of the region in bytes"));
        }
        self.advance();
        let capacity = self.parse_expression()?;
        // `in frame`: кусок другого региона.
        let parent = if self.eat_keyword(Keyword::In).is_some() {
            let parent = self.expect_identifier()?;
            Some(Expression {
                span: parent.span,
                kind: ExpressionKind::Name(parent),
            })
        } else {
            None
        };
        let body = self.parse_block()?;
        Ok(RegionStatement {
            name,
            capacity,
            parent,
            body,
        })
    }

    fn parse_while_statement(&mut self) -> ParseResult<WhileStatement> {
        self.advance(); // `while`
        let condition = self.parse_parenthesized_condition("while")?;
        let maximum_iterations = if self.eat_keyword(Keyword::MaximumIterations).is_some() {
            Some(self.parse_expression()?)
        } else {
            None
        };
        let body = self.parse_block()?;
        Ok(WhileStatement {
            condition,
            maximum_iterations,
            body,
        })
    }
}
