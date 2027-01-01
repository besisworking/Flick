//! Разбор объявлений верхнего уровня: функции, структуры, перечисления, регистры и так далее.

use diagnostics::codes;
use lexer::{Keyword, TokenKind};
use source_files::Span;
use syntax_tree::{
    BitField, BitPosition, Blending, Block, ConstantDeclaration, ContractDeclaration, Effect,
    EffectKind, EnumDeclaration, EnumVariant, ExtendDeclaration, Faces, FieldDeclaration,
    FunctionDeclaration, FunctionKind, Item, ItemKind, KernelDeclaration, Name, NumberLiteral,
    OperatorDeclaration, OverloadedOperator, Parameter, Path, Receiver, RegisterAccess,
    RegisterDeclaration, RegistersDeclaration, ShaderDeclaration, ShaderStage, StructDeclaration,
    TypeAliasDeclaration, TypeReference, VariantField,
};

use crate::parser::{Abort, ParseResult, Parser};
use crate::types::passing_mode;

impl Parser<'_> {
    pub(crate) fn parse_item(&mut self) -> ParseResult<Item> {
        let documentation = self.documentation_before(self.current_index());
        let start = self.current().span.start;
        let public_token = self.eat_keyword(Keyword::Public);
        let token = self.current();

        let kind = match token.kind {
            TokenKind::Keyword(Keyword::Import) => {
                self.advance();
                ItemKind::Import(self.parse_path()?)
            }
            TokenKind::Keyword(Keyword::Struct) => ItemKind::Struct(self.parse_struct(false)?),
            TokenKind::Keyword(Keyword::Enum) => ItemKind::Enum(self.parse_enum(false)?),
            // `resource` — слово только перед `struct`, `enum` и `contract`.
            TokenKind::Identifier
                if self.text_of(token) == "resource"
                    && matches!(
                        self.nth(1).kind,
                        TokenKind::Keyword(Keyword::Struct | Keyword::Enum | Keyword::Contract)
                    ) =>
            {
                self.advance(); // `resource`
                match self.current().kind {
                    TokenKind::Keyword(Keyword::Struct) => {
                        ItemKind::Struct(self.parse_struct(true)?)
                    }
                    TokenKind::Keyword(Keyword::Contract) => {
                        ItemKind::Contract(self.parse_contract(true)?)
                    }
                    _ => ItemKind::Enum(self.parse_enum(true)?),
                }
            }
            TokenKind::Keyword(Keyword::Type | Keyword::Distinct) => {
                ItemKind::TypeAlias(self.parse_type_alias()?)
            }
            TokenKind::Keyword(Keyword::Constant) => ItemKind::Constant(self.parse_constant()?),
            TokenKind::Keyword(Keyword::Registers) => ItemKind::Registers(self.parse_registers()?),
            TokenKind::Keyword(Keyword::HardwarePermissions) => {
                ItemKind::HardwarePermissions(self.parse_hardware_permissions()?)
            }
            TokenKind::Keyword(Keyword::Module) => {
                self.report_error(
                    codes::DUPLICATE_MODULE_DECLARATION,
                    token.span,
                    "a file can only have one `module` declaration",
                    Some("the `module` declaration must be the first line of the file"),
                );
                return Err(Abort);
            }
            TokenKind::Keyword(Keyword::Function | Keyword::Task) => {
                ItemKind::Function(self.parse_function()?)
            }
            TokenKind::Keyword(Keyword::Extend) => ItemKind::Extend(self.parse_extend()?),
            TokenKind::Keyword(Keyword::Contract) => {
                ItemKind::Contract(self.parse_contract(false)?)
            }
            kind if effect_kind(kind).is_some() => ItemKind::Function(self.parse_function()?),
            TokenKind::Identifier
                if self.is_cleanup_word()
                    || self.is_kernel_word()
                    || self.is_operator_word()
                    || self.shader_word().is_some() =>
            {
                ItemKind::Function(self.parse_function()?)
            }
            // `test` — слово только здесь: `test Name` и блок. В остальных местах это
            // обычное имя (например, `module test`).
            TokenKind::Identifier
                if self.text_of(token) == "test" && self.nth(1).kind == TokenKind::Identifier =>
            {
                ItemKind::Function(self.parse_test(FunctionKind::Test)?)
            }
            // `benchmark` — так же: слово только перед именем замера.
            TokenKind::Identifier
                if self.text_of(token) == "benchmark"
                    && self.nth(1).kind == TokenKind::Identifier =>
            {
                ItemKind::Function(self.parse_test(FunctionKind::Benchmark)?)
            }
            _ => return Err(self.error_expected("a declaration")),
        };

        if let Some(public_token) = public_token
            && matches!(
                kind,
                ItemKind::Import(_) | ItemKind::HardwarePermissions(_) | ItemKind::Extend(_)
            )
        {
            let help = matches!(kind, ItemKind::Extend(_))
                .then_some("mark each method inside `extend` as `public` instead");
            self.report_error(
                codes::MISPLACED_PUBLIC,
                public_token.span,
                "`public` cannot be applied to this declaration",
                help,
            );
        }

        let end = self.previous_end();
        self.expect_end_of_line()?;
        Ok(Item {
            documentation,
            is_public: public_token.is_some(),
            kind,
            span: Span::new(start, end),
        })
    }

    // ----- Структуры и перечисления -----

    fn parse_struct(&mut self, is_resource: bool) -> ParseResult<StructDeclaration> {
        self.advance(); // `struct`
        let name = self.expect_identifier()?;
        let type_parameters = self.parse_type_parameters()?;
        let (fields, _) = self.parse_braced_lines(Self::parse_field)?;
        Ok(StructDeclaration {
            is_resource,
            name,
            type_parameters,
            fields,
        })
    }

    fn parse_field(&mut self) -> ParseResult<FieldDeclaration> {
        let start = self.current().span.start;
        let is_public = self.eat_keyword(Keyword::Public).is_some();
        let type_reference = self.parse_type()?;
        let name = self.expect_identifier()?;
        // `float32 mass = 1.0`: значение по умолчанию — константа.
        let default = if self.eat(TokenKind::Assign).is_some() {
            self.skip_line_breaks();
            Some(self.parse_expression()?)
        } else {
            None
        };
        Ok(FieldDeclaration {
            is_public,
            type_reference,
            name,
            default,
            span: Span::new(start, self.previous_end()),
        })
    }

    fn parse_enum(&mut self, is_resource: bool) -> ParseResult<EnumDeclaration> {
        self.advance(); // `enum`
        let name = self.expect_identifier()?;
        let type_parameters = self.parse_type_parameters()?;
        let (variants, _) = self.parse_braced_lines(Self::parse_enum_variant)?;
        Ok(EnumDeclaration {
            is_resource,
            name,
            type_parameters,
            variants,
        })
    }

    fn parse_enum_variant(&mut self) -> ParseResult<EnumVariant> {
        let name = self.expect_identifier()?;
        let start = name.span.start;
        let payload = if self.at(TokenKind::LeftParenthesis) {
            self.parse_bracketed(
                TokenKind::LeftParenthesis,
                "`(`",
                TokenKind::RightParenthesis,
                "`)`",
                Self::parse_variant_field,
            )?
            .0
        } else {
            Vec::new()
        };
        Ok(EnumVariant {
            name,
            payload,
            span: Span::new(start, self.previous_end()),
        })
    }

    /// Данные варианта: тип с именем (`int32 deltaX`) или только тип (`KeyCode`).
    fn parse_variant_field(&mut self) -> ParseResult<VariantField> {
        let type_reference = self.parse_type()?;
        let name = if self.at(TokenKind::Identifier) {
            Some(self.expect_identifier()?)
        } else {
            None
        };
        Ok(VariantField {
            type_reference,
            name,
        })
    }

    // ----- Типы и константы -----

    fn parse_type_alias(&mut self) -> ParseResult<TypeAliasDeclaration> {
        let is_distinct = self.eat_keyword(Keyword::Distinct).is_some();
        self.expect_keyword(Keyword::Type, "`type`")?;
        let name = self.expect_identifier()?;
        let type_parameters = self.parse_type_parameters()?;
        self.expect(TokenKind::Assign, "`=`")?;
        self.skip_line_breaks();
        let aliased_type = self.parse_type()?;
        Ok(TypeAliasDeclaration {
            is_distinct,
            name,
            type_parameters,
            aliased_type,
        })
    }

    fn parse_constant(&mut self) -> ParseResult<ConstantDeclaration> {
        self.advance(); // `constant`
        let type_reference = self.parse_type()?;
        let name = self.expect_identifier()?;
        self.expect(TokenKind::Assign, "`=`")?;
        self.skip_line_breaks();
        let value = self.parse_expression()?;
        Ok(ConstantDeclaration {
            type_reference,
            name,
            value,
        })
    }

    // ----- Функции -----

    fn parse_function(&mut self) -> ParseResult<FunctionDeclaration> {
        let mut declaration = self.parse_function_signature()?;
        declaration.body = self.parse_block()?;
        Ok(declaration)
    }

    /// Всё, кроме тела: эффекты, `function`/`task`, тип результата, имя, параметры.
    /// Тело остаётся пустым — его читает `parse_function` (у методов контракта его нет).
    fn parse_function_signature(&mut self) -> ParseResult<FunctionDeclaration> {
        // `kernel(64)` — слово только здесь: ядро видеокарты и размер группы.
        let kernel = if self.is_kernel_word() {
            Some(self.parse_kernel_declaration()?)
        } else {
            None
        };
        // `vertex` / `fragment` — слова только перед `function`.
        let shader = match self.shader_word() {
            Some(stage) => Some(self.parse_shader_declaration(stage)?),
            None => None,
        };
        // `operator(*)` — слово только перед методом математического типа.
        let operator = if self.is_operator_word() {
            Some(self.parse_operator_declaration()?)
        } else {
            None
        };
        // `cleanup` — слово только перед `function` (или эффектами) метода.
        let mut is_cleanup = self.is_cleanup_word();
        if is_cleanup {
            self.advance();
        }
        let mut effects: Vec<Effect> = Vec::new();
        while let Some(kind) = effect_kind(self.current().kind) {
            let token = self.advance();
            if effects.iter().any(|effect| effect.kind == kind) {
                self.report_error(
                    codes::DUPLICATE_EFFECT,
                    token.span,
                    format!("duplicate `{}`", kind.keyword()),
                    None,
                );
            } else {
                effects.push(Effect {
                    kind,
                    span: token.span,
                });
            }
        }

        // `may_block cleanup function ...` — слово можно писать и после эффектов.
        if !is_cleanup && self.is_cleanup_word() {
            is_cleanup = true;
            self.advance();
        }
        let kind = if self.eat_keyword(Keyword::Function).is_some() {
            FunctionKind::Function
        } else if self.eat_keyword(Keyword::Task).is_some() {
            FunctionKind::Task
        } else {
            return Err(self.error_expected("`function` or `task`"));
        };

        let return_type = self.parse_type()?;
        let name = self.expect_identifier()?;
        let type_parameters = self.parse_type_parameters()?;
        let (elements, _) = self.parse_bracketed(
            TokenKind::LeftParenthesis,
            "`(`",
            TokenKind::RightParenthesis,
            "`)`",
            Self::parse_parameter,
        )?;

        let mut receiver = None;
        let mut parameters = Vec::new();
        for (position, element) in elements.into_iter().enumerate() {
            match element {
                ParameterElement::Parameter(parameter) => parameters.push(parameter),
                ParameterElement::Receiver(this) if !self.is_inside_extend => {
                    self.report_error(
                        codes::MISPLACED_THIS,
                        this.span,
                        "`this` can only be a parameter of a method inside `extend`",
                        Some("declare methods in a block `extend TypeName { ... }`"),
                    );
                }
                ParameterElement::Receiver(this) if position != 0 => {
                    self.report_error(
                        codes::MISPLACED_THIS,
                        this.span,
                        "`this` must be the first parameter",
                        None,
                    );
                }
                ParameterElement::Receiver(this) => receiver = Some(this),
            }
        }
        let body = Block {
            statements: Vec::new(),
            span: Span::new(self.previous_end(), self.previous_end()),
        };

        Ok(FunctionDeclaration {
            effects,
            kind,
            return_type,
            name,
            type_parameters,
            receiver,
            parameters,
            body,
            expects_stop: false,
            is_cleanup,
            kernel,
            shader,
            operator,
        })
    }

    fn is_operator_word(&self) -> bool {
        let token = self.current();
        token.kind == TokenKind::Identifier
            && self.text_of(token) == "operator"
            && self.nth(1).kind == TokenKind::LeftParenthesis
    }

    /// `operator(+)`, `operator(-)`, `operator(*)`, `operator(/)`.
    fn parse_operator_declaration(&mut self) -> ParseResult<OperatorDeclaration> {
        let start = self.advance().span.start; // `operator`
        self.expect(TokenKind::LeftParenthesis, "`(`")?;
        let operator = match self.current().kind {
            TokenKind::Plus => OverloadedOperator::Add,
            TokenKind::Minus => OverloadedOperator::Subtract,
            TokenKind::Asterisk => OverloadedOperator::Multiply,
            TokenKind::Slash => OverloadedOperator::Divide,
            _ => return Err(self.error_expected("`+`, `-`, `*` or `/`")),
        };
        self.advance();
        self.expect(TokenKind::RightParenthesis, "`)`")?;
        Ok(OperatorDeclaration {
            operator,
            span: Span::new(start, self.previous_end()),
        })
    }

    /// `vertex function`, `fragment function` или `fragment(...) function`.
    fn shader_word(&self) -> Option<ShaderStage> {
        let token = self.current();
        if token.kind != TokenKind::Identifier
            || !matches!(
                self.nth(1).kind,
                TokenKind::Keyword(Keyword::Function) | TokenKind::LeftParenthesis
            )
        {
            return None;
        }
        match self.text_of(token) {
            "vertex" => Some(ShaderStage::Vertex),
            "fragment" => Some(ShaderStage::Fragment),
            _ => None,
        }
    }

    /// `fragment(blend: alpha, faces: front)`: настройки рисования — слово и значение.
    fn parse_shader_declaration(&mut self, stage: ShaderStage) -> ParseResult<ShaderDeclaration> {
        let word = self.advance();
        let mut declaration = ShaderDeclaration {
            stage,
            blending: Blending::default(),
            faces: Faces::default(),
            instance: None,
            span: word.span,
        };
        if self.current().kind != TokenKind::LeftParenthesis {
            return Ok(declaration);
        }
        let (settings, span) = self.parse_bracketed(
            TokenKind::LeftParenthesis,
            "`(`",
            TokenKind::RightParenthesis,
            "`)`",
            |parser| {
                let name = parser.expect(
                    TokenKind::Identifier,
                    "a drawing setting (`blend`, `faces`, `instance`)",
                )?;
                parser.expect(TokenKind::Colon, "`:`")?;
                let value = parser.expect(TokenKind::Identifier, "the value of the setting")?;
                Ok((
                    parser.text_of(name).to_string(),
                    parser.text_of(value).to_string(),
                    name.span.join(value.span),
                    value.span,
                ))
            },
        )?;
        declaration.span = word.span.join(span);
        let mut seen: Vec<String> = Vec::new();
        for (name, value, setting_span, value_span) in settings {
            if seen.contains(&name) {
                self.report_error(
                    codes::INVALID_SHADER_SETTING,
                    setting_span,
                    format!("`{name}` is set twice"),
                    None,
                );
                continue;
            }
            seen.push(name.clone());
            if stage == ShaderStage::Vertex {
                if name == "instance" {
                    declaration.instance = Some(syntax_tree::Name {
                        text: value,
                        span: value_span,
                    });
                } else {
                    self.report_error(codes::INVALID_SHADER_SETTING,
                        setting_span,
                        format!("a vertex shader has no setting `{name}`"),
                        Some("a vertex shader has only `instance: parameter` (drawing with copies); blending and faces are settings of the fragment shader"),
                    );
                }
                continue;
            }
            match (name.as_str(), value.as_str()) {
                ("blend", "replace") => declaration.blending = Blending::Replace,
                ("blend", "alpha") => declaration.blending = Blending::Alpha,
                ("blend", "add") => declaration.blending = Blending::Add,
                ("blend", _) => self.report_error(
                    codes::INVALID_SHADER_SETTING,
                    setting_span,
                    format!("unknown blending `{value}`"),
                    Some("`blend: replace`, `blend: alpha` or `blend: add`"),
                ),
                ("faces", "both") => declaration.faces = Faces::Both,
                ("faces", "front") => declaration.faces = Faces::Front,
                ("faces", _) => self.report_error(
                    codes::INVALID_SHADER_SETTING,
                    setting_span,
                    format!("unknown faces `{value}`"),
                    Some("`faces: both` or `faces: front`"),
                ),
                _ => self.report_error(
                    codes::INVALID_SHADER_SETTING,
                    setting_span,
                    format!("unknown drawing setting `{name}`"),
                    Some("a fragment shader has `blend` and `faces`"),
                ),
            }
        }
        Ok(declaration)
    }

    fn is_kernel_word(&self) -> bool {
        let token = self.current();
        token.kind == TokenKind::Identifier
            && self.text_of(token) == "kernel"
            && self.nth(1).kind == TokenKind::LeftParenthesis
    }

    /// `kernel(64)`, `kernel(8, 8)`, `kernel(4, 4, 4)`.
    fn parse_kernel_declaration(&mut self) -> ParseResult<KernelDeclaration> {
        let start = self.advance().span.start; // `kernel`
        let (sizes, _) = self.parse_bracketed(
            TokenKind::LeftParenthesis,
            "`(`",
            TokenKind::RightParenthesis,
            "`)`",
            |parser| {
                let token = parser.current();
                if token.kind != TokenKind::IntegerLiteral {
                    return Err(parser.error_expected("the number of threads in a group"));
                }
                parser.advance();
                let text: String = parser
                    .text_of(token)
                    .chars()
                    .filter(|character| *character != '_')
                    .collect();
                Ok((text.parse::<u32>().ok(), token.span))
            },
        )?;
        let span = Span::new(start, self.previous_end());
        let mut group_size = Vec::new();
        for (size, size_span) in sizes {
            match size {
                Some(size) if size > 0 => group_size.push(size),
                _ => self.report_error(
                    codes::INVALID_KERNEL_GROUP,
                    size_span,
                    "a group size is a positive decimal number",
                    None,
                ),
            }
        }
        if !(1..=3).contains(&group_size.len()) {
            self.report_error(
                codes::INVALID_KERNEL_GROUP,
                span,
                "a kernel group has 1, 2 or 3 dimensions: `kernel(64)`, `kernel(8, 8)`",
                None,
            );
        }
        Ok(KernelDeclaration { group_size, span })
    }

    fn is_cleanup_word(&self) -> bool {
        let token = self.current();
        token.kind == TokenKind::Identifier
            && self.text_of(token) == "cleanup"
            && (self.nth(1).kind == TokenKind::Keyword(Keyword::Function)
                || effect_kind(self.nth(1).kind).is_some())
    }

    /// `test SumOfSquaresIsCorrect { ... }` или `benchmark SortingTenThousand { ... }`:
    /// функция без параметров с результатом `void`.
    fn parse_test(&mut self, kind: FunctionKind) -> ParseResult<FunctionDeclaration> {
        let test_token = self.advance(); // `test` или `benchmark`
        let name = self.expect_identifier()?;
        // `test Name stops`: слово только здесь.
        let expects_stop = kind == FunctionKind::Test
            && self.current().kind == TokenKind::Identifier
            && self.text_of(self.current()) == "stops";
        if expects_stop {
            self.advance();
        }
        let body = self.parse_block()?;
        let void = Name {
            text: "void".to_string(),
            span: test_token.span,
        };
        Ok(FunctionDeclaration {
            effects: Vec::new(),
            kind,
            return_type: TypeReference {
                path: Path {
                    segments: vec![void],
                    span: test_token.span,
                },
                arguments: Vec::new(),
                function: None,
                is_dynamic: false,
                span: test_token.span,
            },
            name,
            type_parameters: Vec::new(),
            receiver: None,
            parameters: Vec::new(),
            body,
            expects_stop,
            is_cleanup: false,
            operator: None,
            kernel: None,
            shader: None,
        })
    }

    /// `extend Vector3 { ... }` или `extend Box<T> { ... }`.
    fn parse_extend(&mut self) -> ParseResult<ExtendDeclaration> {
        let extend_token = self.advance(); // `extend`
        if self.is_inside_extend {
            self.report_error(
                codes::INVALID_EXTEND,
                extend_token.span,
                "`extend` cannot be nested",
                None,
            );
        }
        let type_name = self.expect_identifier()?;
        let type_parameters = self.parse_type_parameters()?;
        let mut contracts = Vec::new();
        if self.eat_keyword(Keyword::Fulfills).is_some() {
            loop {
                contracts.push(self.expect_identifier()?);
                if self.eat(TokenKind::Comma).is_none() {
                    break;
                }
            }
        }
        self.skip_line_breaks();
        self.expect(TokenKind::LeftBrace, "`{`")?;
        let members = self.parse_extend_members();

        let mut methods = Vec::new();
        for member in members {
            if matches!(member.kind, ItemKind::Function(_)) {
                methods.push(member);
            } else {
                self.report_error(
                    codes::INVALID_EXTEND,
                    member.span,
                    "only functions can be declared inside `extend`",
                    None,
                );
            }
        }
        Ok(ExtendDeclaration {
            type_name,
            type_parameters,
            contracts,
            methods,
        })
    }

    /// `contract Shape { function float32 Area(this) }`: по одной подписи метода на строку.
    /// `resource contract` — `dynamic` такого контракта может держать ресурс.
    fn parse_contract(&mut self, is_resource: bool) -> ParseResult<ContractDeclaration> {
        self.advance(); // `contract`
        let name = self.expect_identifier()?;
        let was_inside_extend = std::mem::replace(&mut self.is_inside_extend, true);
        let methods = self.parse_braced_lines(Self::parse_function_signature);
        self.is_inside_extend = was_inside_extend;
        let (methods, _) = methods?;
        Ok(ContractDeclaration {
            name,
            methods,
            is_resource,
        })
    }

    /// Параметр (`exclusive Projectile projectile`) или `this` метода (`exclusive this`).
    fn parse_parameter(&mut self) -> ParseResult<ParameterElement> {
        let start = self.current().span.start;
        let passing = passing_mode(self.current().kind);
        if passing.is_some() {
            self.advance();
        }
        if let Some(this) = self.eat_keyword(Keyword::This) {
            return Ok(ParameterElement::Receiver(Receiver {
                passing,
                span: Span::new(start, this.span.end),
            }));
        }
        let type_reference = self.parse_type()?;
        let name = self.expect_identifier()?;
        Ok(ParameterElement::Parameter(Parameter {
            passing,
            type_reference,
            name,
            span: Span::new(start, self.previous_end()),
        }))
    }

    // ----- Железо -----

    fn parse_hardware_permissions(&mut self) -> ParseResult<Vec<Name>> {
        self.advance(); // `hardware_permissions`
        let (permissions, _) = self.parse_braced_lines(Self::expect_identifier)?;
        Ok(permissions)
    }

    fn parse_registers(&mut self) -> ParseResult<RegistersDeclaration> {
        self.advance(); // `registers`
        let name = self.expect_identifier()?;
        let (registers, _) = self.parse_braced_lines(Self::parse_register)?;
        Ok(RegistersDeclaration { name, registers })
    }

    fn parse_register(&mut self) -> ParseResult<RegisterDeclaration> {
        let start = self.current().span.start;
        let access = match self.current().kind {
            TokenKind::Keyword(Keyword::ReadOnly) => Some(RegisterAccess::ReadOnly),
            TokenKind::Keyword(Keyword::WriteOnly) => Some(RegisterAccess::WriteOnly),
            TokenKind::Keyword(Keyword::WriteOneToClear) => Some(RegisterAccess::WriteOneToClear),
            _ => None,
        };
        if access.is_some() {
            self.advance();
        }

        let type_reference = self.parse_type()?;
        let name = self.expect_identifier()?;
        self.expect_word("at", "`at` and the register offset")?;
        let offset = self.parse_number_literal()?;
        let header_end = self.previous_end();

        // Поля регистра необязательны. Если на следующей строке нет `{`,
        // регистр объявлен без полей, а перевод строки остаётся на месте как конец объявления.
        let checkpoint = self.checkpoint();
        self.skip_line_breaks();
        let (fields, end) = if self.at(TokenKind::LeftBrace) {
            let (fields, span) = self.parse_braced_lines(Self::parse_bit_field)?;
            (fields, span.end)
        } else {
            self.restore(checkpoint);
            (Vec::new(), header_end)
        };

        Ok(RegisterDeclaration {
            access,
            type_reference,
            name,
            offset,
            fields,
            span: Span::new(start, end),
        })
    }

    fn parse_bit_field(&mut self) -> ParseResult<BitField> {
        // `bit`, `bits` и `at` — слова только здесь: в остальном коде это обычные имена.
        let keyword = self.current();
        let word = if keyword.kind == TokenKind::Identifier {
            self.text_of(keyword)
        } else {
            ""
        };
        let is_range = match word {
            "bit" => false,
            "bits" => true,
            _ => return Err(self.error_expected("`bit` or `bits`")),
        };
        self.advance();

        let name = self.expect_identifier()?;
        self.expect_word("at", "`at` and the bit position")?;
        let first = self.parse_number_literal()?;
        let position = if is_range {
            self.expect(TokenKind::DotDot, "`..` between the first and the last bit")?;
            let last = self.parse_number_literal()?;
            BitPosition::Range { first, last }
        } else {
            BitPosition::Single(first)
        };

        Ok(BitField {
            name,
            position,
            span: Span::new(keyword.span.start, self.previous_end()),
        })
    }

    fn parse_number_literal(&mut self) -> ParseResult<NumberLiteral> {
        let token = self.current();
        if token.kind == TokenKind::IntegerLiteral {
            self.advance();
            Ok(NumberLiteral {
                text: self.text_of(token).to_string(),
                span: token.span,
            })
        } else {
            Err(self.error_expected("an integer"))
        }
    }
}

pub(crate) fn effect_kind(kind: TokenKind) -> Option<EffectKind> {
    match kind {
        TokenKind::Keyword(Keyword::Realtime) => Some(EffectKind::Realtime),
        TokenKind::Keyword(Keyword::MayBlock) => Some(EffectKind::MayBlock),
        TokenKind::Keyword(Keyword::TouchesHardware) => Some(EffectKind::TouchesHardware),
        TokenKind::Keyword(Keyword::CompileTime) => Some(EffectKind::CompileTime),
        TokenKind::Keyword(Keyword::InterruptHandler) => Some(EffectKind::InterruptHandler),
        _ => None,
    }
}

/// Элемент списка параметров: обычный параметр или `this`.
enum ParameterElement {
    Parameter(Parameter),
    Receiver(Receiver),
}
