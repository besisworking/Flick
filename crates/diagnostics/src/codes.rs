//! Устойчивые коды сообщений компилятора: `unknown-name`, `type-mismatch`…
//!
//! Код — имя вида сообщения, которое не меняется, когда меняется его текст. По коду
//! программы (редактор, `flick fix`, ИИ) узнают, что случилось, а `flick explain <код>`
//! показывает объяснение с примером. Объяснения — в `explanations.md` рядом с этим файлом;
//! тест следит, чтобы у каждого кода было объяснение, а пример в нём давал этот код.

/// Код вида сообщения. Создаётся только здесь: список ниже — полный.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Code(&'static str);

impl Code {
    /// Имя кода: `unknown-name`.
    pub const fn name(self) -> &'static str {
        self.0
    }

    /// Код по имени.
    pub fn from_name(name: &str) -> Option<Code> {
        ALL.iter().copied().find(|code| code.0 == name)
    }

    /// Первое предложение объяснения — для списка кодов (`flick explain`).
    pub fn summary(self) -> String {
        let explanation = self.explanation();
        let paragraph = explanation.split("\n\n").next().unwrap_or("");
        let paragraph = paragraph.split_whitespace().collect::<Vec<_>>().join(" ");
        let end = [". ", ": "]
            .iter()
            .filter_map(|separator| paragraph.find(separator))
            .min();
        match end {
            Some(end) => format!("{}.", &paragraph[..end]),
            None => paragraph,
        }
    }

    /// Объяснение кода (Markdown: текст, неверный пример, как исправить, верный пример).
    pub fn explanation(self) -> &'static str {
        explanation_of(self.0).unwrap_or("")
    }
}

impl std::fmt::Display for Code {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

/// Все объяснения: разделы `## код`.
pub const EXPLANATIONS: &str = include_str!("explanations.md");

/// Текст раздела `## name` без заголовка.
fn explanation_of(name: &str) -> Option<&'static str> {
    let heading = format!("\n## {name}\n");
    let start = EXPLANATIONS.find(&heading)? + heading.len();
    let rest = &EXPLANATIONS[start..];
    let end = rest.find("\n## ").map_or(rest.len(), |end| end + 1);
    Some(rest[..end].trim())
}

macro_rules! diagnostic_codes {
    ($($constant:ident = $name:literal,)*) => {
        $(pub const $constant: Code = Code($name);)*
        /// Все коды по порядку объявления.
        pub const ALL: &[Code] = &[$($constant),*];
    };
}

diagnostic_codes! {
    // ----- Лексер -----
    UNCLOSED_TEXT_VALUE = "unclosed-text-value",
    STRAY_CARRIAGE_RETURN = "stray-carriage-return",
    BLOCK_COMMENT = "block-comment",
    MALFORMED_NUMBER = "malformed-number",
    LONE_CLOSING_BRACE = "lone-closing-brace",
    UNTERMINATED_TEXT = "unterminated-text",
    UNKNOWN_ESCAPE = "unknown-escape",
    SEMICOLON = "semicolon",
    UNEXPECTED_CHARACTER = "unexpected-character",
    NON_ASCII_NAME = "non-ascii-name",
    TAB_CHARACTER = "tab-character",

    // ----- Разбор -----
    MISSING_MODULE_DECLARATION = "missing-module-declaration",
    DUPLICATE_MODULE_DECLARATION = "duplicate-module-declaration",
    EXPECTED_END_OF_LINE = "expected-end-of-line",
    TRAILING_COMMA = "trailing-comma",
    UNEXPECTED_TOKEN = "unexpected-token",
    NEEDS_PARENTHESES = "needs-parentheses",
    MISPLACED_PUBLIC = "misplaced-public",
    DUPLICATE_EFFECT = "duplicate-effect",
    MISPLACED_THIS = "misplaced-this",
    INVALID_SHADER_SETTING = "invalid-shader-setting",
    INVALID_KERNEL_GROUP = "invalid-kernel-group",
    INVALID_EXTEND = "invalid-extend",
    CANNOT_ASSIGN = "cannot-assign",
    INVALID_TYPE_PARAMETERS = "invalid-type-parameters",
    INVALID_VALUE_LITERAL = "invalid-value-literal",

    // ----- Имена -----
    DUPLICATE_DECLARATION = "duplicate-declaration",
    NAMING_STYLE = "naming-style",
    UNKNOWN_NAME = "unknown-name",
    UNKNOWN_TYPE = "unknown-type",
    UNKNOWN_MODULE = "unknown-module",
    UNKNOWN_MODULE_MEMBER = "unknown-module-member",
    UNKNOWN_VARIANT = "unknown-variant",
    UNKNOWN_CONTRACT = "unknown-contract",
    UNKNOWN_PERMISSION = "unknown-permission",
    INVALID_IMPORT = "invalid-import",
    UNNECESSARY_IMPORT = "unnecessary-import",
    UNUSED_IMPORT = "unused-import",
    UNUSED_NAME = "unused-name",
    NOT_PUBLIC = "not-public",
    WRONG_KIND_OF_NAME = "wrong-kind-of-name",
    OUTSIDE_LOOP = "outside-loop",
    INVALID_CONTRACT = "invalid-contract",
    INVALID_PATTERN = "invalid-pattern",

    // ----- Типы -----
    TYPE_MISMATCH = "type-mismatch",
    UNKNOWN_MEMBER = "unknown-member",
    OPERATOR_NOT_SUPPORTED = "operator-not-supported",
    OPERAND_TYPES_DIFFER = "operand-types-differ",
    TYPE_ARGUMENT_COUNT = "type-argument-count",
    INVALID_TYPE_ARGUMENT = "invalid-type-argument",
    INVALID_ARGUMENTS = "invalid-arguments",
    CANNOT_INFER_TYPE = "cannot-infer-type",
    NOT_CALLABLE = "not-callable",
    BUILTIN_CALL = "builtin-call",
    LOSSY_CONVERSION = "lossy-conversion",
    CONTRACT_NOT_FULFILLED = "contract-not-fulfilled",
    INVALID_FULFILLS = "invalid-fulfills",
    VARIANT_DATA = "variant-data",
    METHOD_RECEIVER = "method-receiver",
    INVALID_FUNCTION_VALUE = "invalid-function-value",
    INVALID_DYNAMIC = "invalid-dynamic",
    RECURSIVE_TYPE = "recursive-type",
    OPERATOR_DECLARATION = "operator-declaration",
    CLEANUP_DECLARATION = "cleanup-declaration",
    RESOURCE_OWNERSHIP = "resource-ownership",
    NUMBER_OUT_OF_RANGE = "number-out-of-range",
    INVALID_TEXT_VALUE = "invalid-text-value",
    INVALID_INDEX = "invalid-index",
    ARRAY_LITERAL = "array-literal",
    VALUE_LENT = "value-lent",
    INVALID_TRY = "invalid-try",
    MISSING_RETURN = "missing-return",
    INVALID_RETURN = "invalid-return",
    VOID_VALUE = "void-value",
    IGNORED_RESULT = "ignored-result",
    UNUSED_VALUE = "unused-value",
    UNREACHABLE_CODE = "unreachable-code",
    INVALID_LOOP = "invalid-loop",
    INVALID_MATCH = "invalid-match",
    NON_EXHAUSTIVE_MATCH = "non-exhaustive-match",
    UNREACHABLE_ARM = "unreachable-arm",
    INVALID_PARALLEL = "invalid-parallel",

    // ----- Железо и видеокарта -----
    HARDWARE_ACCESS = "hardware-access",
    REGISTER_DECLARATION = "register-declaration",
    ASSEMBLY = "assembly",
    INTERRUPT_HANDLER = "interrupt-handler",
    KERNEL_DECLARATION = "kernel-declaration",
    SHADER_DECLARATION = "shader-declaration",
    GPU_CALL = "gpu-call",
    GROUP_SHARING = "group-sharing",

    // ----- Эффекты -----
    MISSING_EFFECT = "missing-effect",
    CONFLICTING_EFFECTS = "conflicting-effects",
    CONTRACT_EFFECTS = "contract-effects",
    REALTIME_VIOLATION = "realtime-violation",
    UNBOUNDED_LOOP = "unbounded-loop",
    UNBOUNDED_RECURSION = "unbounded-recursion",
    COMPILE_TIME_VIOLATION = "compile-time-violation",
    GPU_FUNCTION_CALLED = "gpu-function-called",
    GPU_RESTRICTION = "gpu-restriction",
    MISSING_PERMISSION = "missing-permission",

    // ----- Память -----
    REGION_ESCAPE = "region-escape",
    REGION_MISUSE = "region-misuse",
    READ_ONLY_DATA = "read-only-data",
    PARALLEL_CONFLICT = "parallel-conflict",
    EXCLUSIVE_ALIAS = "exclusive-alias",

    // ----- Перевод в IR -----
    NOT_SUPPORTED_YET = "not-supported-yet",
    CONSTANT_EVALUATION = "constant-evaluation",
    LET_ELSE_MUST_LEAVE = "let-else-must-leave",
    C_STYLE_INCREMENT = "c-style-increment",
}
