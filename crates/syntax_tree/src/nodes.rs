use source_files::Span;

// ----- Общие части -----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name {
    pub text: String,
    pub span: Span,
}

/// Имя через точки: `game.simulation`, `engine.collections.Array`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    pub segments: Vec<Name>,
    pub span: Span,
}

impl Path {
    pub fn to_dotted_string(&self) -> String {
        let segment_texts: Vec<&str> = self
            .segments
            .iter()
            .map(|segment| segment.text.as_str())
            .collect();
        segment_texts.join(".")
    }
}

/// Число в исходном тексте. Значение не вычисляется: текст хранится как написан
/// (`0x1C`, `1_000`), а переводить его в число будут следующие этапы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumberLiteral {
    pub text: String,
    pub span: Span,
}

/// Параметр типа обобщённого объявления: `T`, `Comparable T` (с контрактом — требованием к
/// типу, который подставят вместо `T`) или `Comparable + Hashable T` (с несколькими).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeParameterDeclaration {
    pub contracts: Vec<Name>,
    pub name: Name,
}

/// Ссылка на тип: `int32`, `Array<Projectile>`, `Result<void, DriverError>`,
/// `engine.math.Vector3` (путь к типу из другого модуля без `import`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeReference {
    pub path: Path,
    pub arguments: Vec<TypeReference>,
    /// Тип функции: `realtime function boolean(int32, int32)`. Тогда `path` — слово
    /// `function`, а `arguments` пусты.
    pub function: Option<Box<FunctionTypeReference>>,
    /// `dynamic Shape`: любое значение, которое выполняет контракт `Shape` (путь — к
    /// контракту); какой у него тип, известно только во время выполнения.
    pub is_dynamic: bool,
    pub span: Span,
}

/// `[эффекты] function Результат(Параметры)`: функция как значение.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionTypeReference {
    pub effects: Vec<Effect>,
    pub return_type: TypeReference,
    pub parameters: Vec<(Option<PassingMode>, TypeReference)>,
}

/// Как значение передаётся в параметр или цикл (правило C модели памяти).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PassingMode {
    Shared,
    Exclusive,
    Owned,
}

impl PassingMode {
    pub fn keyword(self) -> &'static str {
        match self {
            PassingMode::Shared => "shared",
            PassingMode::Exclusive => "exclusive",
            PassingMode::Owned => "owned",
        }
    }
}

// ----- Файл и объявления -----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxTree {
    /// `None`, если файл не начинается с объявления `module` (об этом есть сообщение об ошибке).
    pub module: Option<ModuleDeclaration>,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDeclaration {
    pub path: Path,
    pub span: Span,
}

/// Объявление верхнего уровня.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Диапазон подряд идущих документирующих комментариев `///` перед объявлением.
    pub documentation: Option<Span>,
    pub is_public: bool,
    pub kind: ItemKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemKind {
    Import(Path),
    Struct(StructDeclaration),
    Enum(EnumDeclaration),
    TypeAlias(TypeAliasDeclaration),
    Constant(ConstantDeclaration),
    Function(FunctionDeclaration),
    Registers(RegistersDeclaration),
    HardwarePermissions(Vec<Name>),
    Extend(ExtendDeclaration),
    Contract(ContractDeclaration),
}

/// `contract Shape { function float32 Area(this) ... }`: методы, которые обещает тип,
/// выполняющий контракт (`extend Circle fulfills Shape`). У методов контракта нет тела
/// (`body` пуст).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractDeclaration {
    pub name: Name,
    pub methods: Vec<FunctionDeclaration>,
    /// `resource contract`: значение `dynamic` этого контракта — ресурс (у него один
    /// владелец), и в нём может лежать ресурс.
    pub is_resource: bool,
}

/// `extend Vector3 { ... }`: методы типа. Каждый метод — объявление-функция (`ItemKind::Function`)
/// со своими `public` и документацией.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtendDeclaration {
    pub type_name: Name,
    /// `T` в `extend Box<T>`: имена параметров типа, под которыми тип виден в методах.
    pub type_parameters: Vec<TypeParameterDeclaration>,
    /// Контракты, которые выполняет тип: `extend Circle fulfills Shape, Drawable`.
    pub contracts: Vec<Name>,
    pub methods: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructDeclaration {
    /// `resource struct File`: значение-ресурс — у него один владелец, копий нет.
    pub is_resource: bool,
    pub name: Name,
    /// Параметры типа обобщённого объявления: `T` в `struct Box<T>`. Пусто у обычных.
    pub type_parameters: Vec<TypeParameterDeclaration>,
    pub fields: Vec<FieldDeclaration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDeclaration {
    /// `public` — поле видно другим модулям; без него — только модулю структуры.
    pub is_public: bool,
    pub type_reference: TypeReference,
    pub name: Name,
    /// `float32 mass = 1.0` (синтаксис 1.2): значение по умолчанию — константа;
    /// такое поле можно не писать в литерале значения.
    pub default: Option<Expression>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumDeclaration {
    /// `resource enum`: вариант несёт ресурс, поэтому и само значение — ресурс.
    pub is_resource: bool,
    pub name: Name,
    pub type_parameters: Vec<TypeParameterDeclaration>,
    pub variants: Vec<EnumVariant>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumVariant {
    pub name: Name,
    pub payload: Vec<VariantField>,
    pub span: Span,
}

/// Данные варианта: `KeyCode` (без имени) или `int32 deltaX` (с именем).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantField {
    pub type_reference: TypeReference,
    pub name: Option<Name>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeAliasDeclaration {
    /// `distinct type` создаёт новый тип, который нельзя смешивать с исходным.
    pub is_distinct: bool,
    pub name: Name,
    pub type_parameters: Vec<TypeParameterDeclaration>,
    pub aliased_type: TypeReference,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstantDeclaration {
    pub type_reference: TypeReference,
    pub name: Name,
    pub value: Expression,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionDeclaration {
    pub effects: Vec<Effect>,
    pub kind: FunctionKind,
    pub return_type: TypeReference,
    pub name: Name,
    pub type_parameters: Vec<TypeParameterDeclaration>,
    /// `this` у метода: `function float32 Length(shared this)`. У обычных функций — `None`.
    pub receiver: Option<Receiver>,
    pub parameters: Vec<Parameter>,
    pub body: Block,
    /// `test DivisionByZeroStops stops { ... }`: проверка проходит, только если программа
    /// останавливается (переполнение, выход за границы, ...).
    pub expects_stop: bool,
    /// `cleanup function void Close(owned this)`: метод, который освобождает ресурс. Его
    /// вызывает и сам компилятор, когда владелец ресурса кончается.
    pub is_cleanup: bool,
    /// `kernel(64) function void Scale(GpuThread thread, ...)`: вычислительное ядро
    /// видеокарты и размер его группы потоков.
    pub kernel: Option<KernelDeclaration>,
    /// `vertex function ...` / `fragment function ...`: шейдер видеокарты.
    pub shader: Option<ShaderDeclaration>,
    /// `operator(*) function Matrix4 Multiply(this, Matrix4 other)`: метод математического
    /// типа, который вызывает знак (`a * b`).
    pub operator: Option<OperatorDeclaration>,
}

/// Знак, который можно дать методу математического типа.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverloadedOperator {
    Add,
    /// `a - b` или, у метода без параметров, `-a`.
    Subtract,
    Multiply,
    Divide,
}

impl OverloadedOperator {
    pub fn symbol(self) -> &'static str {
        match self {
            OverloadedOperator::Add => "+",
            OverloadedOperator::Subtract => "-",
            OverloadedOperator::Multiply => "*",
            OverloadedOperator::Divide => "/",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperatorDeclaration {
    pub operator: OverloadedOperator,
    pub span: Span,
}

/// Вид шейдера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderStage {
    /// Вершинный: вершина модели → положение на экране и данные для пикселей.
    Vertex,
    /// Пиксельный: данные точки поверхности → цвет.
    Fragment,
}

impl ShaderStage {
    pub fn keyword(self) -> &'static str {
        match self {
            ShaderStage::Vertex => "vertex",
            ShaderStage::Fragment => "fragment",
        }
    }
}

/// `fragment(blend: alpha, faces: front) function ...`: настройки рисования пиксельного
/// шейдера (часть конвейера Vulkan, известны при сборке). `vertex(instance: unit)` —
/// вершинный шейдер для рисования копиями: параметр `unit` — данные своей копии
/// (`Gpu.DrawInstances`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderDeclaration {
    pub stage: ShaderStage,
    pub blending: Blending,
    pub faces: Faces,
    pub instance: Option<Name>,
    pub span: Span,
}

/// Как цвет пикселя ложится на цвет цели.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Blending {
    /// Заменяет прежний цвет (по умолчанию).
    #[default]
    Replace,
    /// Прозрачность: `цвет·a + прежний·(1 − a)` (у прозрачности: `a + прежняя·(1 − a)`).
    Alpha,
    /// Сложение (свет, искры): `цвет + прежний`.
    Add,
}

impl Blending {
    pub fn keyword(self) -> &'static str {
        match self {
            Blending::Replace => "replace",
            Blending::Alpha => "alpha",
            Blending::Add => "add",
        }
    }
}

/// Какие стороны треугольников рисуются. Лицевая — вершины идут против часовой стрелки
/// так, как их видно на экране.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Faces {
    /// Обе (по умолчанию).
    #[default]
    Both,
    /// Только лицевые: обратные стороны (изнанка закрытых моделей) не рисуются.
    Front,
}

impl Faces {
    pub fn keyword(self) -> &'static str {
        match self {
            Faces::Both => "both",
            Faces::Front => "front",
        }
    }
}

/// `kernel(x, y, z)`: размер группы потоков ядра (1–3 числа).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelDeclaration {
    pub group_size: Vec<u32>,
    pub span: Span,
}

/// Параметр `this` метода и способ его передачи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Receiver {
    pub passing: Option<PassingMode>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionKind {
    Function,
    Task,
    /// `test Name { ... }`: проверка, которую запускает `flick test`. Без параметров и
    /// результата (тип результата — `void`), вызывать её из кода нельзя.
    Test,
    /// `benchmark Name { ... }`: замер, который запускает `flick benchmark`. Устроен как
    /// проверка: без параметров, `void`, вызывать из кода нельзя.
    Benchmark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effect {
    pub kind: EffectKind,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectKind {
    Realtime,
    MayBlock,
    TouchesHardware,
    CompileTime,
    InterruptHandler,
}

impl EffectKind {
    pub fn keyword(self) -> &'static str {
        match self {
            EffectKind::Realtime => "realtime",
            EffectKind::MayBlock => "may_block",
            EffectKind::TouchesHardware => "touches_hardware",
            EffectKind::CompileTime => "compile_time",
            EffectKind::InterruptHandler => "interrupt_handler",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parameter {
    pub passing: Option<PassingMode>,
    pub type_reference: TypeReference,
    pub name: Name,
    pub span: Span,
}

// ----- Регистры устройств -----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistersDeclaration {
    pub name: Name,
    pub registers: Vec<RegisterDeclaration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterDeclaration {
    pub access: Option<RegisterAccess>,
    pub type_reference: TypeReference,
    pub name: Name,
    pub offset: NumberLiteral,
    pub fields: Vec<BitField>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterAccess {
    ReadOnly,
    WriteOnly,
    WriteOneToClear,
}

impl RegisterAccess {
    pub fn keyword(self) -> &'static str {
        match self {
            RegisterAccess::ReadOnly => "read_only",
            RegisterAccess::WriteOnly => "write_only",
            RegisterAccess::WriteOneToClear => "write_one_to_clear",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitField {
    pub name: Name,
    pub position: BitPosition,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BitPosition {
    /// `bit enable at 0`
    Single(NumberLiteral),
    /// `bits size at 16..19`
    Range {
        first: NumberLiteral,
        last: NumberLiteral,
    },
}

// ----- Команды -----

/// Блок команд в фигурных скобках.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub statements: Vec<Statement>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    pub kind: StatementKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatementKind {
    VariableDeclaration(VariableDeclaration),
    Assignment {
        target: Expression,
        /// Составное присваивание (`x += y`): операция над старым значением места
        /// и правой частью. Место вычисляется один раз. `None` — обычное `x = y`.
        operator: Option<BinaryOperator>,
        value: Expression,
    },
    Expression(Expression),
    If(IfStatement),
    For(ForStatement),
    While(WhileStatement),
    Loop(Block),
    Return(Option<Expression>),
    Break,
    Continue,
    Hardware(Block),
    /// `region frame capacity 16 * Megabyte` и блок: регион памяти, который живёт до конца
    /// блока (`memory-model-v1.md`). Его данные не могут пережить блок.
    Region(RegionStatement),
    /// `parallel { Task(a)  Task(b) }`: вызовы задач, которые не мешают друг другу и могут
    /// выполняться одновременно (`concurrency-v1.md`, раздел 3).
    Parallel(Block),
    /// `assembly (in rcx = index, out rax = low) { "rdmsr" }`: команды процессора как
    /// есть, с явными входами, выходами и затронутыми регистрами.
    Assembly(AssemblyStatement),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssemblyStatement {
    pub operands: Vec<AssemblyOperand>,
    /// Строки команд (синтаксис Intel), каждая со своим местом в тексте.
    pub instructions: Vec<(String, Span)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssemblyOperand {
    pub kind: AssemblyOperandKind,
    pub register: Name,
    /// Значение входа или место выхода; у `clobber` — нет.
    pub value: Option<Expression>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssemblyOperandKind {
    /// `in rcx = value`: значение кладётся в регистр перед командами.
    In,
    /// `out rax = place`: после команд регистр пишется в место.
    Out,
    /// `inout rax = place`: и то и другое.
    InOut,
    /// `clobber rdx`: команды портят регистр.
    Clobber,
}

impl AssemblyOperandKind {
    pub fn keyword(self) -> &'static str {
        match self {
            AssemblyOperandKind::In => "in",
            AssemblyOperandKind::Out => "out",
            AssemblyOperandKind::InOut => "inout",
            AssemblyOperandKind::Clobber => "clobber",
        }
    }
}

/// Объявление переменной. Все четыре записи (`let`, `var`, `Type`, `mutable Type`)
/// сводятся к двум признакам: изменяема ли переменная и указан ли тип.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableDeclaration {
    pub is_mutable: bool,
    pub declared_type: Option<TypeReference>,
    pub name: Name,
    pub initializer: Expression,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfStatement {
    pub condition: Expression,
    pub then_block: Block,
    pub else_branch: Option<ElseBranch>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElseBranch {
    /// `else if (...)`
    If(Box<IfStatement>),
    /// `else`
    Block(Block),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForStatement {
    pub variable: LoopVariable,
    pub iterable: Expression,
    /// `for (x in cursor) maximum_iterations 64`: обещание числа шагов (нужно `realtime`
    /// для цикла по курсору: его длину компилятор не знает).
    pub maximum_iterations: Option<Expression>,
    pub body: Block,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopVariable {
    pub passing: Option<PassingMode>,
    pub is_mutable: bool,
    pub declared_type: Option<TypeReference>,
    pub name: Name,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionStatement {
    pub name: Name,
    /// Ёмкость в байтах (`index`).
    pub capacity: Expression,
    /// `region scratch capacity N in frame`: память — кусок региона `frame`, после блока
    /// она возвращается ему (без запроса к системе — можно и в `realtime`).
    pub parent: Option<Expression>,
    pub body: Block,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhileStatement {
    pub condition: Expression,
    pub maximum_iterations: Option<Expression>,
    pub body: Block,
}

// ----- Выражения -----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expression {
    pub kind: ExpressionKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpressionKind {
    /// Литералы хранят текст как написан, значение вычислят следующие этапы.
    IntegerLiteral(String),
    FloatLiteral(String),
    StringLiteral(String),
    BooleanLiteral(bool),
    Name(Name),
    /// `this` внутри метода.
    This,
    Member {
        object: Box<Expression>,
        member: Name,
    },
    Call {
        callee: Box<Expression>,
        type_arguments: Vec<TypeReference>,
        arguments: Vec<Argument>,
    },
    Index {
        object: Box<Expression>,
        index: Box<Expression>,
    },
    Unary {
        operator: UnaryOperator,
        operand: Box<Expression>,
    },
    Binary {
        operator: BinaryOperator,
        left: Box<Expression>,
        right: Box<Expression>,
    },
    /// `условие ? a : b` (синтаксис 1.2): вычисляется только нужная ветвь.
    /// Вложенное условное выражение — только в скобках.
    Conditional {
        condition: Box<Expression>,
        when_true: Box<Expression>,
        when_false: Box<Expression>,
    },
    /// `try выражение`: ошибку выражения нужно вернуть из функции.
    Try(Box<Expression>),
    /// Выражение в круглых скобках. Узел сохранён, чтобы форматтер мог восстановить текст.
    Parenthesized(Box<Expression>),
    /// `Microseconds{500}` или `Projectile{position: origin, velocity: direction}`.
    ValueLiteral {
        type_reference: TypeReference,
        fields: Vec<Argument>,
    },
    /// `ok(значение)` или `ok()`.
    Success(Option<Box<Expression>>),
    /// `error(значение)`.
    Failure(Box<Expression>),
    Match(MatchExpression),
    /// `[2, 3, 5, 7]`: постоянная таблица. Элементы известны при компиляции, данные лежат
    /// в программе и не меняются.
    ArrayLiteral(Vec<Expression>),
    /// `$"Счёт: {score} из {total}"`: текст со значениями. Куски текста хранятся как
    /// написаны (с `\n` и другими; `{{` и `}}` — уже одной скобкой), между ними — выражения.
    TextTemplate(Vec<TemplatePart>),
    /// `(a, b) => выражение` или `(a, b) => { … }`: лямбда без сохранения (волна 3).
    /// Пишется только аргументом параметра-функции; типы параметров — из её типа.
    Lambda {
        parameters: Vec<Name>,
        body: Box<LambdaBody>,
    },
}

/// Тело лямбды: выражение или блок (с `return`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LambdaBody {
    Expression(Expression),
    Block(Block),
}

/// Часть текста со значениями.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplatePart {
    Text(String),
    /// `{time}` или `{time:2}` — дробное с двумя цифрами после точки.
    Value {
        value: Expression,
        fraction_digits: Option<NumberLiteral>,
    },
}

impl ExpressionKind {
    /// Значения текста со значениями (`score` и `total` в `$"{score} из {total}"`).
    pub fn template_values(parts: &[TemplatePart]) -> impl Iterator<Item = &Expression> {
        parts.iter().filter_map(|part| match part {
            TemplatePart::Value { value, .. } => Some(value),
            TemplatePart::Text(_) => None,
        })
    }
}

/// Аргумент вызова или поле значения: `500` или `timeout: 500`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Argument {
    pub name: Option<Name>,
    pub value: Expression,
    /// `split bodies` в вызове задачи `parallel`: массив делится на куски, задача идёт на
    /// каждом куске на своём ядре.
    pub is_split: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOperator {
    Negate,
    LogicalNot,
    BitwiseNot,
}

impl UnaryOperator {
    pub fn symbol(self) -> &'static str {
        match self {
            UnaryOperator::Negate => "-",
            UnaryOperator::LogicalNot => "!",
            UnaryOperator::BitwiseNot => "~",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOperator {
    Multiply,
    Divide,
    Remainder,
    Add,
    Subtract,
    ShiftLeft,
    ShiftRight,
    BitwiseAnd,
    BitwiseXor,
    BitwiseOr,
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    LogicalAnd,
    LogicalOr,
    Range,
}

impl BinaryOperator {
    pub fn symbol(self) -> &'static str {
        match self {
            BinaryOperator::Multiply => "*",
            BinaryOperator::Divide => "/",
            BinaryOperator::Remainder => "%",
            BinaryOperator::Add => "+",
            BinaryOperator::Subtract => "-",
            BinaryOperator::ShiftLeft => "<<",
            BinaryOperator::ShiftRight => ">>",
            BinaryOperator::BitwiseAnd => "&",
            BinaryOperator::BitwiseXor => "^",
            BinaryOperator::BitwiseOr => "|",
            BinaryOperator::Equal => "==",
            BinaryOperator::NotEqual => "!=",
            BinaryOperator::Less => "<",
            BinaryOperator::LessOrEqual => "<=",
            BinaryOperator::Greater => ">",
            BinaryOperator::GreaterOrEqual => ">=",
            BinaryOperator::LogicalAnd => "&&",
            BinaryOperator::LogicalOr => "||",
            BinaryOperator::Range => "..",
        }
    }
}

// ----- match -----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchExpression {
    /// Разбираемые значения: обычно одно, `match (first, second)` — несколько. Тогда шаблон
    /// ветки — набор `(шаблон, шаблон)` или `_`.
    pub scrutinees: Vec<Expression>,
    pub arms: Vec<MatchArm>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchArm {
    pub pattern: Pattern,
    /// `Some(speed) if speed > limit =>`: ветка подходит, только если условие истинно
    /// (переменные шаблона в нём уже видны).
    pub guard: Option<Expression>,
    pub body: MatchArmBody,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchArmBody {
    Expression(Expression),
    Block(Block),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatternKind {
    /// `_`
    Wildcard,
    /// Число, строка или `true`/`false`.
    Literal(Box<Expression>),
    /// Просто имя. Это либо вариант перечисления без данных (`WindowLostFocus`),
    /// либо новая переменная (`keyCode`): парсер не знает, какое именно, это определит анализ имён.
    Name(Path),
    /// Имя с данными в скобках: `KeyPressed(keyCode)`.
    Constructor { path: Path, arguments: Vec<Pattern> },
    /// Шаблоны нескольких разбираемых значений: `(Ok(level), Some(player))`. Только
    /// целиком в ветке `match` с несколькими значениями.
    Tuple(Vec<Pattern>),
    /// `KeyPressed(_) | KeyReleased(_)`: подходит, если подходит любой. Только целиком в
    /// ветке `match`; переменных такие шаблоны не вводят.
    Alternatives(Vec<Pattern>),
}
