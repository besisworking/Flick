//! Разбор ссылок на типы (`int32`, `Array<Projectile>`, `engine.math.Vector3`)
//! и списков параметров типа у обобщённых объявлений (`struct Box<T>`).

use diagnostics::codes;
use lexer::{Keyword, TokenKind};
use source_files::Span;
use syntax_tree::{
    Effect, FunctionTypeReference, PassingMode, Path, TypeParameterDeclaration, TypeReference,
};

use crate::parser::{ParseResult, Parser};

/// Способ передачи, если токен является одним из слов `shared`, `exclusive`, `owned`.
pub(crate) fn passing_mode(kind: TokenKind) -> Option<PassingMode> {
    match kind {
        TokenKind::Keyword(Keyword::Shared) => Some(PassingMode::Shared),
        TokenKind::Keyword(Keyword::Exclusive) => Some(PassingMode::Exclusive),
        TokenKind::Keyword(Keyword::Owned) => Some(PassingMode::Owned),
        _ => None,
    }
}

impl Parser<'_> {
    pub(crate) fn parse_type(&mut self) -> ParseResult<TypeReference> {
        let token = self.current();
        if token.kind == TokenKind::Keyword(Keyword::Function)
            || crate::items::effect_kind(token.kind).is_some()
        {
            return self.parse_function_type();
        }
        // `dynamic Shape`: значение любого типа, который выполняет контракт.
        if token.kind == TokenKind::Keyword(Keyword::Dynamic) {
            self.advance();
            let mut contract = self.parse_type()?;
            contract.is_dynamic = true;
            contract.span = Span::new(token.span.start, contract.span.end);
            return Ok(contract);
        }
        let mut segments = match token.kind {
            TokenKind::Keyword(Keyword::Void) => {
                self.advance();
                return Ok(TypeReference {
                    path: Path {
                        segments: vec![self.name_from_token(token)],
                        span: token.span,
                    },
                    arguments: Vec::new(),
                    function: None,
                    is_dynamic: false,
                    span: token.span,
                });
            }
            TokenKind::Identifier => {
                self.advance();
                vec![self.name_from_token(token)]
            }
            _ => return Err(self.error_expected("a type")),
        };

        // Путь к типу из другого модуля: `engine.math.Vector3`.
        while self.at(TokenKind::Dot) && self.nth(1).kind == TokenKind::Identifier {
            self.advance(); // `.`
            segments.push(self.expect_identifier()?);
        }

        let start = token.span.start;
        let path = Path {
            segments,
            span: Span::new(start, self.previous_end()),
        };
        let arguments = if self.at(TokenKind::LessThan) {
            self.parse_type_argument_list()?
        } else {
            Vec::new()
        };

        Ok(TypeReference {
            path,
            arguments,
            function: None,
            is_dynamic: false,
            span: Span::new(start, self.previous_end()),
        })
    }

    /// `realtime function boolean(int32, int32)`: тип функции-значения. Эффекты — те же
    /// слова, что у объявлений; параметры — типы со способом передачи, без имён.
    fn parse_function_type(&mut self) -> ParseResult<TypeReference> {
        let start = self.current().span.start;
        let mut effects = Vec::new();
        while let Some(kind) = crate::items::effect_kind(self.current().kind) {
            let token = self.advance();
            effects.push(Effect {
                kind,
                span: token.span,
            });
        }
        let function_token = self.expect(TokenKind::Keyword(Keyword::Function), "`function`")?;
        let return_type = self.parse_type()?;
        let (parameters, _) = self.parse_bracketed(
            TokenKind::LeftParenthesis,
            "`(`",
            TokenKind::RightParenthesis,
            "`)`",
            |parser| {
                let passing = passing_mode(parser.current().kind);
                if passing.is_some() {
                    parser.advance();
                }
                Ok((passing, parser.parse_type()?))
            },
        )?;
        Ok(TypeReference {
            path: Path {
                segments: vec![self.name_from_token(function_token)],
                span: function_token.span,
            },
            arguments: Vec::new(),
            is_dynamic: false,
            function: Some(Box::new(FunctionTypeReference {
                effects,
                return_type,
                parameters,
            })),
            span: Span::new(start, self.previous_end()),
        })
    }

    /// Параметры типа после имени объявления: `<T>`, `<Key, Value>`, `<Comparable T>`.
    /// Если `<` нет, объявление не обобщённое и список пуст.
    pub(crate) fn parse_type_parameters(&mut self) -> ParseResult<Vec<TypeParameterDeclaration>> {
        if !self.at(TokenKind::LessThan) {
            return Ok(Vec::new());
        }
        let (type_parameters, brackets) = self.parse_bracketed(
            TokenKind::LessThan,
            "`<`",
            TokenKind::GreaterThan,
            "`>`",
            Self::parse_type_parameter,
        )?;
        if type_parameters.is_empty() {
            self.report_error(
                codes::INVALID_TYPE_PARAMETERS,
                brackets,
                "a list of type parameters cannot be empty",
                Some("remove `<>` if the declaration is not generic"),
            );
        }
        Ok(type_parameters)
    }

    /// `T`, `Comparable T` или `Comparable + Hashable T`: контракты, как и тип, пишутся
    /// перед именем.
    fn parse_type_parameter(&mut self) -> ParseResult<TypeParameterDeclaration> {
        let first = self.expect_identifier()?;
        let mut contracts = vec![first];
        while self.at(TokenKind::Plus) {
            self.advance();
            contracts.push(self.expect_identifier()?);
        }
        if self.at(TokenKind::Identifier) {
            let name = self.expect_identifier()?;
            return Ok(TypeParameterDeclaration { contracts, name });
        }
        if contracts.len() > 1 {
            let span = contracts[contracts.len() - 1].span;
            self.report_error(
                codes::INVALID_TYPE_PARAMETERS,
                span,
                "contracts must be followed by the name of the type parameter",
                Some("`<Comparable + Hashable T>`"),
            );
        }
        let name = contracts.pop().expect("there is the first name");
        Ok(TypeParameterDeclaration { contracts, name })
    }

    /// `<int32, Array<float32>>`. Закрывающие `>` лексер выдаёт по одному,
    /// поэтому вложенные списки `>>` разбираются без особых случаев.
    pub(crate) fn parse_type_argument_list(&mut self) -> ParseResult<Vec<TypeReference>> {
        self.expect(TokenKind::LessThan, "`<`")?;
        let mut arguments = vec![self.parse_type()?];
        while self.eat(TokenKind::Comma).is_some() {
            arguments.push(self.parse_type()?);
        }
        self.expect(TokenKind::GreaterThan, "`>`")?;
        Ok(arguments)
    }
}
